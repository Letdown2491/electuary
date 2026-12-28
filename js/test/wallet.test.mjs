import { test } from "node:test";
import assert from "node:assert/strict";
import {
  Wallet, newPhrase, newWalletBirthday, checkAddress, smallestPayment, encryptPhrase, decryptPhrase, deviceCodeNumber,
  PHRASE_A, PHRASE_B, bytes, text, wasm,
} from "./load.mjs";

// Device 1 of PHRASE_A, from SIP-0003.
const CODE_A1 = "xslsubAAQEAAADdpX_NsIenK_CIWQ_HLRGyCgtodNE-VFvfCY84YGHNXLWcRfBX9mbMQwZggJTZOcRZyI6kpfeihbg7KWuUha0QA87XVQ";

const wallet = (phrase) => Wallet.create(bytes(phrase), "devnet");

/** A server that answers every request the same way. */
const stub = (answer) => ({ label: () => "stub", get: answer, post: answer });

/** What `f` throws, or a failure if it doesn't. */
function caught(f) {
  try {
    f();
  } catch (e) {
    return e;
  }
  assert.fail("it didn't throw");
}

/** What `f` throws or rejects with, or a failure if it doesn't. */
async function thrown(f) {
  try {
    await f();
  } catch (e) {
    return e;
  }
  assert.fail("it didn't throw");
}

test("new phrases open wallets", () => {
  const phrase = newPhrase();
  assert.equal(text(phrase).split(" ").length, 24);
  assert.notDeepEqual(phrase, newPhrase());
  const w = Wallet.create(phrase, "mainnet", newWalletBirthday("mainnet"));
  assert.equal(w.tipHeight(), undefined);
  const address = w.receiveAddress();
  assert.deepEqual(checkAddress(` ${address}\n`, "mainnet"), { address, vault: false });
  assert.equal(checkAddress(address, "mainnet").address, address);
  assert.equal(w.receiveAddress({ kind: "main" }), address);
  assert.throws(() => checkAddress(address, "devnet"), { name: "WalletError" });
  w.free();
});

test("the smallest payment is nodes' dust floor", () => {
  assert.equal(smallestPayment(), 5000);
});

test("phrases can be typed loosely", () => {
  const address = wallet(PHRASE_B).receiveAddress();
  const typed = "  " + PHRASE_B.toUpperCase().replaceAll(" ", "\n ") + " ";
  assert.equal(wallet(typed).receiveAddress(), address);
});

test("device codes open their own wallet", () => {
  assert.equal(deviceCodeNumber(bytes(` ${CODE_A1}\n`)), 1);
  const w = wallet(CODE_A1);
  assert.notEqual(w.receiveAddress(), wallet(PHRASE_A).receiveAddress());
  const saved = w.save();
  assert.ok(!text(saved).includes("xslsub"));
  const locked = Wallet.openLocked(saved);
  assert.equal(caught(() => locked.unlock(bytes(PHRASE_A))).kind, "wrongPhrase");
  locked.unlock(bytes(CODE_A1));
  assert.equal(locked.isLocked(), false);
  for (const bad of [PHRASE_A, CODE_A1.slice(0, -1), CODE_A1.replace("AQEA", "AQIA")]) {
    assert.equal(caught(() => deviceCodeNumber(bytes(bad))).kind, "badPhrase");
  }
  assert.ok(!String(caught(() => wallet(CODE_A1.slice(0, -1)))).includes("xslsub"));
});

test("phrases stay out of errors", () => {
  for (const bad of [PHRASE_B.replace("title", "zebra"), `${PHRASE_B} xylophonist`, `hunter2 ${PHRASE_B}`]) {
    const e = caught(() => wallet(bad));
    assert.equal(e.name, "WalletError");
    assert.equal(e.kind, "badPhrase");
    for (const word of bad.split(" ").filter((w) => w.length > 4)) {
      assert.ok(!String(e).includes(word), `"${word}" is in: ${e}`);
    }
  }
});

test("saved wallets open only with their own phrase", () => {
  const a = wallet(PHRASE_A);
  const setup = a.createVault("Savings", 2, 2, "a", 2);
  const saved = a.save();
  assert.ok(!text(saved).includes("abandon"));
  const again = Wallet.open(bytes(PHRASE_A), saved);
  assert.deepEqual(again.vaultSetups(), [setup]);
  assert.deepEqual(again.save(), saved);
  // Even though the wallet has never synced.
  assert.equal(caught(() => Wallet.open(bytes(PHRASE_B), saved)).kind, "wrongPhrase");
  assert.equal(caught(() => Wallet.open(bytes(PHRASE_A), bytes("junk"))).kind, "failed");
});

test("locked wallets cannot use their keys", () => {
  const w = Wallet.openLocked(wallet(PHRASE_A).save());
  assert.ok(w.isLocked());
  // Its first address is stored, so it can still be paid.
  const address = w.receiveAddress();
  assert.equal(w.balance().spendable, 0);
  const kind = (f) => caught(f).kind;
  assert.equal(kind(() => w.preparePayment(address, { kind: "all" }, 1)), "locked");
  assert.equal(kind(() => w.createVault("Savings", 2, 2, "a", 2)), "locked");
  assert.equal(kind(() => w.unlock(bytes(PHRASE_B))), "wrongPhrase");
  assert.ok(w.isLocked());
  w.unlock(bytes(PHRASE_A));
  assert.ok(!w.isLocked());
  // It has no coins, but now it gets as far as looking for some.
  assert.equal(kind(() => w.preparePayment(address, { kind: "all" }, 1)), "failed");
  w.lock();
  assert.ok(w.isLocked());
});

test("numbers from JavaScript are checked", () => {
  const w = wallet(PHRASE_A);
  const address = w.receiveAddress();
  for (const bad of [-1, 1.5, NaN, Infinity, 2 ** 53]) {
    assert.throws(() => w.preparePayment(address, { kind: "all" }, bad), RangeError);
    assert.throws(() => w.preparePayment(address, { kind: "exact", grains: bad }, 1), /amount/);
  }
  assert.throws(() => w.preparePayment(address, { kind: "some" }, 1), TypeError);
  assert.throws(() => w.balance({ kind: "vault" }), TypeError);
  assert.throws(() => Wallet.create(bytes(PHRASE_A), "moon"), TypeError);
  // Small numbers are checked too, rather than wrapped around (258 would make a 2-of-2 vault).
  for (const [threshold, addresses] of [[258, 2], [-254, 2], [2.5, 2], [2, 65_538]]) {
    assert.throws(() => w.createVault("x", threshold, 2, "a", addresses), RangeError);
  }
});

test("stream messages say what to do", () => {
  const w = wallet(PHRASE_A);
  // A reorg from block 2, as docs/protocol-v1.md encodes it.
  const action = w.onStreamMessage(new Uint8Array([1, 3, 2]));
  assert.equal(action.kind, "sync");
  assert.ok(action.afterMs >= 1_000 && action.afterMs <= 5_000, `${action.afterMs}`);
  // A kind this version doesn't know.
  assert.deepEqual(w.onStreamMessage(new Uint8Array([1, 99])), { kind: "nothing" });
  assert.equal(caught(() => w.onStreamMessage(new Uint8Array())).kind, "failed");
});

test("two wallets make a vault", () => {
  const a = wallet(PHRASE_A);
  const b = wallet(PHRASE_B);
  const seen = [];
  const setup = a.createVault("Savings", 2, 2, "a", 20, (p) => seen.push(p));
  assert.equal(seen.length, 20);
  assert.deepEqual(seen.at(-1), { kind: "keys", done: 20, total: 20 });
  assert.ok(setup.mine);
  assert.deepEqual(b.readVaultInvite(setup.message), {
    name: "Savings", from: "a", threshold: 2, cosigners: 2, addresses: 20, joined: false, sharesKeys: false,
  });
  const reply = b.joinVault(setup.message, "b");
  assert.ok(b.readVaultInvite(setup.message).joined);

  const done = a.addVaultReply(reply);
  assert.equal(done.kind, "done");
  assert.deepEqual(new Set(done.vault.cosigners), new Set(["a", "b"]));
  const theirs = b.importVault(done.message);
  assert.deepEqual(theirs, { ...done.vault, me: "b" });
  assert.deepEqual([...a.vaultSetups(), ...b.vaultSetups()], []);

  const account = { kind: "vault", id: theirs.id };
  assert.equal(a.receiveAddress(account), b.receiveAddress(account));
  assert.ok(checkAddress(a.receiveAddress(account), "devnet").vault);
  assert.deepEqual(a.balance(account), { spendable: 0, immature: 0, incoming: 0, outgoing: 0 });

  // A third wallet can watch it from a backup.
  const c = Wallet.create(newPhrase(), "devnet");
  assert.equal(c.importVault(a.exportVault(theirs.id)).me, null);
});

test("an aborted sync lets go of the wallet", async () => {
  const w = wallet(PHRASE_A);
  let asked;
  const askedP = new Promise((r) => (asked = r));
  let dropped;
  const droppedP = new Promise((r) => (dropped = r));
  const server = stub((path, signal) => {
    asked();
    return new Promise((_, reject) => signal.addEventListener("abort", () => {
      dropped();
      reject(new Error("stopped"));
    }));
  });
  const controller = new AbortController();
  const sync = w.sync([server], { signal: controller.signal });
  await askedP;
  // While it runs, reading works and changing doesn't.
  assert.equal(w.balance().spendable, 0);
  assert.equal(caught(() => w.forgetPending("00".repeat(32))).kind, "busy");
  controller.abort(new Error("the user closed the popup"));
  assert.equal((await thrown(() => sync)).message, "the user closed the popup");
  // The app's own request is stopped too.
  await droppedP;
  assert.equal(w.forgetPending("00".repeat(32)), false);
});

test("syncs with signals leave nothing behind", async () => {
  const w = wallet(PHRASE_A);
  const added = [];
  const kept = new AbortController().signal;
  const add = kept.addEventListener.bind(kept);
  const remove = kept.removeEventListener.bind(kept);
  kept.addEventListener = (type, f, options) => { added.push(f); add(type, f, options); };
  kept.removeEventListener = (type, f, options) => { added.splice(added.indexOf(f), 1); remove(type, f, options); };
  const down = stub(() => Promise.reject(new Error("down")));
  const syncs = async (n, signal) => {
    for (let i = 0; i < n; i++) await thrown(() => w.sync([down], { signal: signal ?? new AbortController().signal }));
  };
  await syncs(3, kept);
  assert.equal(added.length, 0);
  // Each JavaScript value the library holds takes a slot in this table, so it grows if any leak.
  await syncs(50);
  const slots = wasm.__wbindgen_externrefs.length;
  await syncs(2_000);
  assert.equal(wasm.__wbindgen_externrefs.length, slots);
});

test("failures in the app's code are ordinary errors", async () => {
  const w = wallet(PHRASE_A);
  const failures = [
    () => Promise.reject(Object.assign(new Error("no signal"), { refused: false })),
    () => Promise.reject(Object.assign(new Error("404 not found"), { refused: true })),
    () => { throw new TypeError("a bug in the app"); },
    () => Promise.resolve("junk"),
    () => Promise.resolve(bytes("junk")),
  ];
  for (const failure of failures) {
    const e = await thrown(() => w.sync([stub(failure)]));
    assert.equal(e.name, "WalletError", String(e));
    assert.equal(e.kind, "failed");
    assert.ok(e.message);
  }
  assert.equal((await thrown(() => w.sync([]))).kind, "failed");
  // Not a server at all.
  assert.throws(() => w.sync([{}]), TypeError);
  assert.throws(() => w.sync("https://node1.electuary.xyz"), TypeError);
  assert.equal(w.forgetPending("00".repeat(32)), false);
});

test("phrases can be stored under a password", () => {
  const phrase = newPhrase();
  const sealed = encryptPhrase(phrase, "correct horse");
  assert.equal(typeof sealed, "string");
  assert.ok(!sealed.includes(text(phrase).split(" ")[0]));
  assert.deepEqual(decryptPhrase(sealed, "correct horse"), phrase);
  assert.throws(() => decryptPhrase(sealed, "wrong horse"), /wrong password/);
  assert.throws(() => encryptPhrase(phrase, ""), /empty/);
});
