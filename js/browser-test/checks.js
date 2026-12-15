// Checks of what browsers do differently from Node.js: fetch across origins, redirects, aborting,
// randomness, Argon2's memory, and workers. run.mjs runs them in each browser.
import init, { newPhrase, Wallet, HttpServer, encryptPhrase, decryptPhrase } from "../pkg/electuary.js";

const base = new URLSearchParams(location.search).get("server");
const checks = [];
const check = (name, f) => checks.push({ name, f });

function assert(ok, message) {
  if (!ok) throw new Error(message);
}

async function rejection(promise) {
  try {
    await promise;
  } catch (e) {
    return e;
  }
  throw new Error("it should have failed");
}

const seen = async () => (await fetch(`${base}/seen`)).json();
const server = () => new HttpServer(base, true);

check("phrases come from the browser's randomness", () => {
  const a = new TextDecoder().decode(newPhrase());
  const b = new TextDecoder().decode(newPhrase());
  assert(a.split(" ").length === 24, a);
  assert(a !== b, "two phrases were the same");
});

check("wallets save and open", () => {
  const phrase = newPhrase();
  const wallet = Wallet.create(phrase, "devnet");
  const again = Wallet.open(phrase, wallet.save());
  assert(again.receiveAddress() === wallet.receiveAddress(), "a different address");
});

check("phrases encrypt and decrypt", () => {
  const phrase = newPhrase();
  const sealed = encryptPhrase(phrase, "hunter2");
  assert(decryptPhrase(sealed, "hunter2").join() === phrase.join(), "a different phrase");
  let wrong;
  try {
    decryptPhrase(sealed, "hunter3");
  } catch (e) {
    wrong = e;
  }
  assert(/wrong password/.test(wrong?.message), `${wrong}`);
});

check("vaults make keys", () => {
  const setup = Wallet.create(newPhrase(), "devnet").createVault("v", 2, 2, "a", 4);
  assert(setup.mine && setup.threshold === 2, JSON.stringify(setup));
});

check("GET works across origins", async () => {
  const body = await server().get("/ok");
  assert(body instanceof Uint8Array && body.join() === "1,2,3", `${body}`);
});

check("POST works across origins, with no preflight", async () => {
  const body = await server().post("/echo", new Uint8Array([9, 8, 7]));
  assert(body.join() === "9,8,7", `${body}`);
  const asked = (await seen()).filter((r) => r.path === "/echo");
  assert(asked.every((r) => r.method === "POST"), JSON.stringify(asked));
});

check("redirects are refused, not followed", async () => {
  const before = (await seen()).length;
  const e = await rejection(server().get("/redirect"));
  assert(e.name === "ServerError", `${e}`);
  const after = (await seen()).slice(before);
  assert(after.length === 1 && after[0].path === "/redirect", JSON.stringify(after));
});

const id = Math.random().toString(36).slice(2);

check("a busy server is waited for, as long as it asks", async () => {
  const start = performance.now();
  const body = await server().get(`/busy?id=${id}`);
  assert(body.join() === "4", `${body}`);
  const waited = performance.now() - start;
  assert(waited >= 900 && waited < 4_000, `it waited ${waited} ms`);
});

check("a busy server that hides how long to wait is waited for anyway", async () => {
  const start = performance.now();
  const body = await server().get(`/old/busy?id=${id}`);
  assert(body.join() === "4", `${body}`);
  assert(performance.now() - start >= 4_500, "it didn't wait");
});

check("refusals say so", async () => {
  const e = await rejection(server().get("/refuse"));
  assert(e.refused === true && /bad tx/.test(e.message), `${e.message} refused=${e.refused}`);
});

check("aborting hangs up", async () => {
  const controller = new AbortController();
  const request = server().get("/hang", controller.signal);
  await new Promise((r) => setTimeout(r, 300));
  controller.abort(new Error("closed the popup"));
  assert((await rejection(request)).message === "closed the popup", "a different reason");
  for (let i = 0; i < 50; i++) {
    if ((await seen()).some((r) => r.path === "/hang" && r.closed)) return;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("the server never saw the connection close");
});

check("it runs in a worker", async () => {
  const worker = new Worker(new URL("worker.js", import.meta.url), { type: "module" });
  const result = await new Promise((resolve, reject) => {
    worker.onmessage = (e) => resolve(e.data);
    worker.onerror = (e) => reject(new Error(e.message || "the worker failed"));
  });
  worker.terminate();
  assert(result.same && result.address, JSON.stringify(result));
});

window.run = async () => {
  await init();
  const results = [];
  for (const { name, f } of checks) {
    try {
      await f();
      results.push({ name, ok: true });
    } catch (e) {
      results.push({ name, ok: false, error: e instanceof Error ? `${e.name}: ${e.message}` : String(e) });
    }
  }
  return results;
};
