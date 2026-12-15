import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import { HttpServer, text, bytes } from "./load.mjs";

/** Run `body` against a local server that answers with `answer(request, response, payload)`. */
async function serving(answer, body) {
  const server = http.createServer(async (req, res) => {
    const parts = [];
    for await (const part of req) parts.push(part);
    answer(req, res, Buffer.concat(parts).toString());
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  try {
    await body(new HttpServer(`http://127.0.0.1:${server.address().port}/`, true));
  } finally {
    server.closeAllConnections();
    await new Promise((r) => server.close(r));
  }
}

async function rejection(promise) {
  try {
    await promise;
  } catch (e) {
    return e;
  }
  assert.fail("it didn't fail");
}

test("requests carry their body, and no content type", async () => {
  await serving((req, res, payload) => {
    res.end(`${req.method} ${req.url} ${req.headers["content-type"]} ${payload}`);
  }, async (server) => {
    assert.equal(server.label(), `http://127.0.0.1:${new URL(server.label()).port}`);
    assert.equal(text(await server.get("/v1/status")), "GET /v1/status undefined ");
    assert.equal(text(await server.post("/v1/tx", bytes("hi"))), "POST /v1/tx undefined hi");
  });
});

test("every request waits out a pause", async () => {
  const arrivals = [];
  await serving((req, res) => {
    arrivals.push(performance.now());
    if (arrivals.length === 1) {
      res.writeHead(429, { "retry-after": "1" }).end();
    } else {
      res.end("ok");
    }
  }, async (server) => {
    const first = server.get("/a");
    await new Promise((r) => setTimeout(r, 300));
    const second = server.get("/b");
    assert.equal(text(await first), "ok");
    assert.equal(text(await second), "ok");
  });
  assert.equal(arrivals.length, 3);
  for (const later of arrivals.slice(1)) assert.ok(later - arrivals[0] >= 950, `${later - arrivals[0]}`);
});

test("dropped connections are tried again only for reading", async () => {
  const arrivals = [];
  // Hangs up halfway through its first answer for /a, and every answer for /tx.
  const listener = net.createServer((socket) => {
    let seen = "";
    socket.on("data", (chunk) => {
      seen += chunk;
      const end = seen.indexOf("\r\n\r\n");
      if (end < 0) return;
      const length = Number(/content-length: *(\d+)/i.exec(seen.slice(0, end))?.[1] ?? 0);
      if (seen.length < end + 4 + length) return;
      const path = seen.split(" ")[1];
      arrivals.push(path);
      const drop = path === "/tx" || arrivals.filter((a) => a === "/a").length === 1;
      const size = drop ? 100 : 2;
      socket.end(`HTTP/1.1 200 OK\r\nContent-Length: ${size}\r\nConnection: close\r\n\r\nok`);
    });
  });
  await new Promise((r) => listener.listen(0, "127.0.0.1", r));
  try {
    const server = new HttpServer(`http://127.0.0.1:${listener.address().port}`, true);
    await server.get("/first");
    assert.equal(text(await server.get("/a")), "ok");
    const e = await rejection(server.post("/tx", new Uint8Array(1)));
    assert.equal(e.refused, false, String(e));
  } finally {
    await new Promise((r) => listener.close(r));
  }
  assert.deepEqual(arrivals, ["/first", "/a", "/a", "/tx"]);
});

test("aborting hangs up at once", async () => {
  let closed;
  const hungUp = new Promise((r) => (closed = r));
  await serving((req) => {
    req.socket.on("close", closed);
  }, async (server) => {
    const controller = new AbortController();
    const request = server.get("/silent", controller.signal);
    await new Promise((r) => setTimeout(r, 300));
    const start = performance.now();
    controller.abort(new Error("enough"));
    assert.equal((await rejection(request)).message, "enough");
    await hungUp;
    assert.ok(performance.now() - start < 2_000);
  });
});

test("refusals differ from failures", async () => {
  await serving((req, res) => {
    switch (req.url) {
      case "/refused": return res.writeHead(400).end("bad\u001b[2Jtransaction\n");
      case "/busy": return res.writeHead(429).end("slow down");
      case "/elsewhere": return res.writeHead(302, { location: "/ok" }).end();
      case "/ok": return res.end("ok");
      case "/huge": return res.writeHead(200, { "content-length": String(33 << 20) }).end();
      default: return res.writeHead(502).end();
    }
  }, async (server) => {
    const refused = await rejection(server.post("/refused", new Uint8Array(1)));
    assert.equal(refused.message, "400 bad [2Jtransaction");
    assert.equal(refused.refused, true);
    for (const path of ["/busy", "/elsewhere", "/broken", "/huge"]) {
      const e = await rejection(server.get(path));
      assert.equal(e.refused, false, `${path}: ${e}`);
    }
  });
  const gone = await rejection(new HttpServer("http://127.0.0.1:1", true).get("/"));
  assert.equal(gone.refused, false);
});

test("only plain https addresses are accepted", () => {
  assert.equal(new HttpServer("https://example.org/").label(), "https://example.org");
  // Labels show where requests really go.
  assert.equal(new HttpServer("https://exаmple.org").label(), "https://xn--exmple-4nf.org");
  assert.equal(new HttpServer("https://evil.org\\@example.org").label(), "https://evil.org/@example.org");
  assert.equal(new HttpServer("HTTPS://Example.ORG:443/proxy/").label(), "https://example.org/proxy");
  for (const bad of ["http://example.org", "example.org", "https://", "https://a@b.org", "ftp://b.org", "", "https://b.org/?x", "https://b.org/#x"]) {
    assert.throws(() => new HttpServer(bad), Error, bad);
  }
});
