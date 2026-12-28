// Wallets on a real node and server. `JS=1 tools/devnet-e2e.sh` starts both and runs this.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { Wallet, HttpServer, newPhrase, feeRates } from "./load.mjs";

const XSL = 100_000_000;
/** Device 1 of the phrase "abandon ... art", from SIP-0003's test vectors. */
const DEVICE_CODE = new TextEncoder().encode(
  "xslsubAAQEAAADdpX_NsIenK_CIWQ_HLRGyCgtodNE-VFvfCY84YGHNXLWcRfBX9mbMQwZggJTZOcRZyI6kpfeihbg7KWuUha0QA87XVQ",
);
const url = process.env.ELECTUARY_DEVNET ?? "";

async function rpc(method, params) {
  const cookie = readFileSync(process.env.ELECTUARY_DEVNET_COOKIE, "utf8").trim();
  const response = await fetch(process.env.ELECTUARY_DEVNET_RPC, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Scruple-Cookie": cookie },
    body: JSON.stringify({ method, params }),
  });
  return response.json();
}

async function rejection(promise) {
  try {
    await promise;
  } catch (e) {
    return e;
  }
  assert.fail("it didn't fail");
}

const pause = (ms) => new Promise((r) => setTimeout(r, ms));

test("wallets receive, pay and share a vault", { skip: !url && "ELECTUARY_DEVNET isn't set" }, async () => {
  const server = new HttpServer(url, true);
  const servers = [server];

  /** Mine `blocks` to `address`, and wait for the server to have them. */
  async function mine(address, blocks) {
    await rpc("mine", { address, blocks, threads: Number(process.env.ELECTUARY_DEVNET_THREADS) });
    const { height } = (await rpc("info", {})).result;
    for (const end = Date.now() + 30_000; ; await pause(250)) {
      try {
        await server.get(`/v1/filter-header/${height}`);
        return;
      } catch (e) {
        if (Date.now() > end) throw e;
      }
    }
  }
  const spendable = (w, account) => w.balance(account).spendable;

  const phrase = newPhrase();
  let a = Wallet.create(phrase.slice(), "devnet");
  // The other wallet runs on a device code instead of a phrase.
  const b = Wallet.create(DEVICE_CODE.slice(), "devnet");
  const bAddress = b.receiveAddress();
  await mine(a.receiveAddress(), 2);
  await mine(bAddress, 3);

  // The extension is stopped after the first block comes in. It saves, and opens again later.
  let blocks = 0;
  let stuck;
  const stuckP = new Promise((r) => (stuck = r));
  const slow = {
    label: () => server.label(),
    get: (path, signal) => {
      if (path.startsWith("/v1/block/") && ++blocks > 1) {
        stuck();
        return new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
      }
      return server.get(path, signal);
    },
    post: (path, body, signal) => server.post(path, body, signal),
  };
  const controller = new AbortController();
  const sync = a.sync([slow], { signal: controller.signal });
  await stuckP;
  controller.abort(new Error("stopped"));
  await rejection(sync);
  const saved = a.save();
  a.free();
  a = Wallet.open(phrase.slice(), saved);
  assert.notEqual(a.tipHeight(), undefined, "the stopped sync's headers were lost");
  const progress = new Set();
  const report = await a.sync(servers, { onProgress: (p) => progress.add(p.kind) });
  assert.ok(progress.has("servers") && progress.has("headers"), [...progress].join());
  // With one server, nothing else could agree.
  assert.deepEqual(report.warnings, []);
  assert.equal(report.agreed.length, 1);
  // Blocks near the tip don't count, so this short chain may have nothing to compare.
  assert.notEqual((await a.checkServer(server)).agrees, false);
  assert.equal(spendable(a), 2 * XSL);
  assert.equal(a.history().filter((h) => h.coinbase).length, 2);

  // Two payments made from the same coins: the second is refused, and not kept.
  const fees = await feeRates(servers);
  assert.ok(fees.minimum >= 1, JSON.stringify(fees));
  const first = a.preparePayment(bAddress, { kind: "exact", grains: XSL / 2 }, 1);
  const second = a.preparePayment(bAddress, { kind: "all" }, 1);
  assert.equal(first.details().address, bAddress);
  assert.deepEqual((await a.submit(servers, first)).acceptedBy, [url]);
  const refused = await rejection(a.submit(servers, second));
  assert.equal(refused.kind, "refused", String(refused));
  assert.deepEqual(a.pending(), [first.details().txid]);

  // In the background, the other wallet stays locked. It finds payments all the same. It has
  // never synced with its phrase, so it has no spare addresses, and says it needs it.
  const locked = Wallet.openLocked(b.save());
  assert.ok((await locked.sync(servers)).needsUnlock);
  // The server lists new payments every few seconds.
  for (const end = Date.now() + 30_000; locked.balance().incoming === 0; ) {
    assert.ok(Date.now() < end, "the payment never showed up");
    await pause(500);
    await locked.sync(servers);
  }
  assert.equal(locked.balance().incoming, XSL / 2);
  assert.ok(locked.isLocked());
  locked.free();

  // The other wallet sees it coming, and the sender raises its fee.
  await b.sync(servers);
  assert.equal(b.balance().incoming, XSL / 2);
  const bump = a.prepareBump(first.details().txid, 5);
  assert.ok(bump.details().fee > first.details().fee);
  await a.submitBump(servers, bump);
  assert.deepEqual(a.pending(), [bump.details().txid]);
  await mine(bAddress, 1);
  await a.sync(servers);
  assert.deepEqual(a.pending(), []);
  assert.equal(spendable(a), 2 * XSL - XSL / 2 - bump.details().fee);

  // A vault, paid into over a connection that drops before the answer arrives.
  const setup = a.createVault("JavaScript", 2, 2, "a", 10);
  const done = a.addVaultReply(b.joinVault(setup.message, "b"));
  assert.equal(done.kind, "done");
  b.importVault(done.message);
  const vault = { kind: "vault", id: done.vault.id };
  const lossy = {
    label: () => server.label(),
    get: (path, signal) => server.get(path, signal),
    post: async (path, body, signal) => {
      await server.post(path, body, signal);
      throw new Error("the connection dropped");
    },
  };
  const funding = a.preparePayment(b.receiveAddress(vault), { kind: "exact", grains: XSL }, 1);
  const unsure = await rejection(a.submit([lossy], funding));
  assert.equal(unsure.kind, "unsure", String(unsure));
  assert.deepEqual(a.pending(), [funding.details().txid]);
  console.log("sending it again:", await a.resubmit(servers, funding.details().txid).catch((e) => e));
  assert.deepEqual(a.pending(), [funding.details().txid]);
  await mine(bAddress, 1);
  await a.sync(servers);
  await b.sync(servers);
  assert.deepEqual(a.pending(), []);
  assert.equal(spendable(a, vault), XSL);
  assert.equal(spendable(b, vault), XSL);

  // One cosigner proposes and signs, the other signs and sends.
  const coins = a.coins(vault).map((c) => c.id);
  const proposal = a.proposeVaultPayment(done.vault.id, bAddress, { kind: "exact", grains: XSL / 4 }, 1, coins);
  assert.deepEqual(a.openVaultPayments(done.vault.id), []);
  assert.deepEqual(proposal.paid, [{ address: bAddress, amount: XSL / 4 }]);
  const half = a.signVaultPayment(proposal.message);
  assert.deepEqual(half.signedBy, ["a"]);
  assert.deepEqual(a.openVaultPayments(done.vault.id), [half]);
  assert.equal(half.ready, false);
  const early = await rejection(a.submitVaultPayment(servers, half.message));
  assert.equal(early.kind, "failed", String(early));
  assert.deepEqual(b.reviewVaultPayment(half.message), half);
  const full = b.signVaultPayment(half.message);
  assert.ok(full.ready);
  assert.equal((await b.submitVaultPayment(servers, full.message)).txid, full.txid);
  assert.deepEqual(b.openVaultPayments(done.vault.id), []);
  await mine(bAddress, 1);
  for (const w of [a, b]) {
    await w.sync(servers);
    assert.equal(spendable(w, vault), XSL - XSL / 4 - full.fee);
    assert.deepEqual(w.openVaultPayments(done.vault.id), []);
  }

  // Restored from its phrase or its code, each wallet comes out the same.
  for (const [wallet, secret] of [[a, phrase], [b, DEVICE_CODE]]) {
    const restored = Wallet.create(secret, "devnet");
    await restored.sync(servers);
    assert.deepEqual(restored.balance(), wallet.balance());
    assert.deepEqual(restored.history(), wallet.history());
  }
});
