// The parts of HttpServer that have to be JavaScript. The rules about what to do with an answer
// are in http.rs.

export function now() {
  return Date.now();
}

export function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// The server's address as the browser reads it, without a trailing slash, or an error saying why
// it can't be used. Reading it first means the label shows where requests really go: a look-alike
// Unicode domain shows as xn--, and a backslash as the slash browsers take it for.
export function checkBase(text, allowUnencrypted) {
  let url;
  try {
    url = new URL(String(text).trim());
  } catch {
    throw new Error(`${text} isn't a server address`);
  }
  if (!url.hostname) throw new Error(`${text} isn't a server address`);
  if (url.username || url.password || url.search || url.hash) {
    throw new Error(`${text} isn't a plain server address`);
  }
  if (!(url.protocol === "https:" || (allowUnencrypted && url.protocol === "http:"))) {
    throw new Error(`${text} doesn't start with https://`);
  }
  return (url.origin + url.pathname).replace(/\/+$/, "");
}

// Make one request. Returns the answer's promise and a function that hangs up.
//
// The answer is [status, Retry-After or null, body]. The promise rejects if the connection fails,
// the answer is larger than maxBytes, or it hasn't fully arrived within timeoutMs.
export function exchange(url, body, timeoutMs, maxBytes) {
  const controller = new AbortController();
  const timer = setTimeout(
    () => controller.abort(new Error("the answer is taking far too long")),
    timeoutMs,
  );
  const promise = (async () => {
    try {
      const init = {
        method: body ? "POST" : "GET",
        // A redirect could send the wallet's requests to a server it didn't choose, so it's
        // handed back as an answer, which fails without being tried again.
        redirect: "manual",
        cache: "no-store",
        credentials: "omit",
        referrerPolicy: "no-referrer",
        signal: controller.signal,
      };
      // No Content-Type, so a web page's request needs no CORS preflight, which servers don't
      // answer. Servers read the body as bytes whatever it says.
      if (body) init.body = body;
      const response = await fetch(url, init);
      // Browsers hide a redirect's details, and give status 0.
      if (response.type === "opaqueredirect" || (response.status >= 300 && response.status < 400)) {
        return [response.status || 302, null, new TextEncoder().encode("redirected elsewhere")];
      }
      const length = Number(response.headers.get("content-length"));
      if (length > maxBytes) throw new Error("the answer is far too large");
      const reader = response.body ? response.body.getReader() : null;
      const parts = [];
      let size = 0;
      while (reader) {
        const { done, value } = await reader.read();
        if (done) break;
        size += value.length;
        if (size > maxBytes) {
          controller.abort();
          throw new Error("the answer is far too large");
        }
        parts.push(value);
      }
      const bytes = new Uint8Array(size);
      let at = 0;
      for (const part of parts) {
        bytes.set(part, at);
        at += part.length;
      }
      return [response.status, response.headers.get("retry-after"), bytes];
    } catch (e) {
      // An abort's reason is the clearer message.
      throw controller.signal.aborted && controller.signal.reason instanceof Error
        ? controller.signal.reason
        : e;
    } finally {
      clearTimeout(timer);
    }
  })();
  return { promise, abort: () => controller.abort() };
}
