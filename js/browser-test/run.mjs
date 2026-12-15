// Runs checks.js in headless Chromium, Firefox and WebKit, against a stand-in for an Electuary
// server on another origin, as browsers see the real ones. Run js/build.sh first, then:
//
//   npm run test:browsers                       all three
//   npm run test:browsers -- chromium firefox   some of them
//
// It needs the browsers Playwright downloads: npx playwright install --with-deps
import http from "node:http";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium, firefox, webkit } from "playwright";

const root = path.resolve(fileURLToPath(import.meta.url), "../..");
const types = { ".html": "text/html", ".js": "text/javascript", ".mjs": "text/javascript", ".wasm": "application/wasm" };

// The page and the library, served from js/.
const site = http.createServer(async (req, res) => {
  const file = path.join(root, decodeURIComponent(new URL(req.url, "http://x").pathname));
  try {
    if (!file.startsWith(root + path.sep)) throw new Error("outside");
    const body = await readFile(file);
    res.writeHead(200, { "content-type": types[path.extname(file)] ?? "application/octet-stream" });
    res.end(body);
  } catch {
    res.writeHead(404).end();
  }
});

// The stand-in server. Like the real one, it allows any origin and doesn't answer preflights, and
// it records what it was asked so the page can check that too.
const seen = [];
const asked = new Set();
const server = http.createServer((req, res) => {
  const { pathname, search } = new URL(req.url, "http://x");
  const entry = { method: req.method, path: pathname, contentType: req.headers["content-type"] ?? null, closed: false };
  if (pathname !== "/seen") seen.push(entry);
  res.on("close", () => (entry.closed = !res.writableFinished));
  // /old/... answers as servers before 0.4.0 did, without exposing Retry-After.
  const old = pathname.startsWith("/old/");
  const route = old ? pathname.slice(4) : pathname;
  const send = (status, body, headers = {}) => {
    const cors = old ? {} : { "access-control-expose-headers": "retry-after" };
    res.writeHead(status, { "access-control-allow-origin": "*", ...cors, ...headers });
    res.end(body);
  };
  if (req.method === "OPTIONS") return send(405, "");
  switch (route) {
    case "/seen": return send(200, JSON.stringify(seen), { "content-type": "application/json" });
    case "/ok": return send(200, Buffer.from([1, 2, 3]));
    case "/echo": {
      const parts = [];
      req.on("data", (p) => parts.push(p));
      req.on("end", () => send(200, Buffer.concat(parts)));
      return;
    }
    case "/redirect": return send(302, "", { location: "/ok" });
    // Busy the first time each ?id asks.
    case "/busy": {
      const first = !asked.has(pathname + search);
      asked.add(pathname + search);
      return first ? send(429, "slow down", { "retry-after": "1" }) : send(200, Buffer.from([4]));
    }
    case "/refuse": return send(400, "bad tx");
    case "/hang": return; // Never answers.
    default: return send(404, "no such thing");
  }
});

await new Promise((r) => site.listen(0, "127.0.0.1", r));
await new Promise((r) => server.listen(0, "127.0.0.1", r));
// "localhost" and "127.0.0.1" are different origins, so every request is cross-origin.
const page = `http://127.0.0.1:${site.address().port}/browser-test/page.html`;
const base = `http://localhost:${server.address().port}`;

const engines = { chromium, firefox, webkit };
const names = process.argv.slice(2).length ? process.argv.slice(2) : Object.keys(engines);
let failed = 0;
for (const name of names) {
  const browser = await engines[name].launch();
  console.log(`# ${name} ${browser.version()}`);
  const tab = await browser.newPage();
  const errors = [];
  tab.on("pageerror", (e) => errors.push(String(e)));
  await tab.goto(`${page}?server=${encodeURIComponent(base)}`);
  await tab.waitForFunction(() => window.run, null, { timeout: 30_000 });
  const results = await tab.evaluate(() => window.run());
  for (const r of results) {
    console.log(`${r.ok ? "ok" : "not ok"} - ${r.name}${r.ok ? "" : `\n    ${r.error}`}`);
    if (!r.ok) failed++;
  }
  for (const e of errors) {
    console.log(`not ok - the page threw\n    ${e}`);
    failed++;
  }
  await browser.close();
}
site.close();
server.close();
console.log(failed ? `# ${failed} failed` : "# all passed");
process.exit(failed ? 1 : 0);
