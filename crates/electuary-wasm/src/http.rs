//! [`HttpServer`]: a server over HTTPS with the browser's own `fetch`, following the same rules as
//! the Kotlin library's `HttpServer`.

use std::cell::Cell;
use std::rc::Rc;

use js_sys::{Promise, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{future_to_promise, JsFuture};

#[wasm_bindgen(module = "/src/http.js")]
extern "C" {
    fn now() -> f64;
    fn sleep(ms: f64) -> Promise;
    #[wasm_bindgen(catch, js_name = checkBase)]
    fn check_base(text: &str, allow_unencrypted: bool) -> Result<String, JsValue>;
    fn exchange(url: &str, body: Option<Uint8Array>, timeout_ms: f64, max_bytes: f64) -> JsValue;
}

/// Longest pause a server can ask for before the wallet gives up on it, in seconds.
const MAX_PAUSE_SECONDS: f64 = 30.0;
/// The pause to take, once, when a busy server's `Retry-After` can't be read, in seconds. Browsers
/// hide it from other origins unless the server exposes it, as servers before 0.4.0 don't.
const UNSEEN_PAUSE_SECONDS: f64 = 5.0;
/// Longest one request keeps trying, in milliseconds.
const PATIENCE: f64 = 120_000.0;
/// Longest one answer can take to arrive, in milliseconds.
const LONGEST_ANSWER: f64 = 60_000.0;
/// How long to wait before each new try after a dropped connection, in milliseconds.
const RETRY_DELAYS: [f64; 3] = [500.0, 2_000.0, 5_000.0];
/// Far above the largest block. More is a server trying to exhaust the browser's memory.
const MAX_ANSWER: f64 = (32 << 20) as f64;

struct Inner {
    base: String,
    /// When the server last asked for a pause, the time it ends, in milliseconds since 1970.
    resume_at: Cell<f64>,
    /// Whether the server has ever answered. If not, there's no point in trying it again.
    reached: Cell<bool>,
}

/// A server over HTTPS, with nothing but the browser's `fetch`.
///
/// It waits out the pauses a busy server asks for, tries again when a connection drops, and
/// refuses redirects and answers that are too large or too slow. Write your own server object to
/// use a proxy or another transport.
#[wasm_bindgen]
pub struct HttpServer {
    inner: Rc<Inner>,
}

#[wasm_bindgen]
impl HttpServer {
    /// `url` is the server's address, such as `https://node1.electuary.xyz`.
    ///
    /// Set `allowUnencrypted` to accept `http://` addresses. Anyone on the network can then see
    /// which blocks the wallet fetches, so keep it for tests. Throws if the address can't be used.
    #[wasm_bindgen(constructor)]
    pub fn new(
        url: &str,
        #[wasm_bindgen(js_name = allowUnencrypted)] allow_unencrypted: Option<bool>,
    ) -> Result<HttpServer, JsValue> {
        let base = check_base(url, allow_unencrypted.unwrap_or(false))?;
        Ok(Self {
            inner: Rc::new(Inner {
                base,
                resume_at: Cell::new(0.0),
                reached: Cell::new(false),
            }),
        })
    }

    /// The server's address, for messages.
    pub fn label(&self) -> String {
        self.inner.base.clone()
    }

    /// `GET` a path such as `/v1/status`, and return the body of a successful answer. Aborting
    /// `signal` hangs up.
    #[wasm_bindgen(unchecked_return_type = "Promise<Uint8Array>")]
    pub fn get(
        &self,
        path: String,
        #[wasm_bindgen(unchecked_optional_param_type = "AbortSignal")] signal: Option<JsValue>,
    ) -> Promise {
        let inner = self.inner.clone();
        let work = async move { request(&inner, &path, None).await.map(Into::into) };
        future_to_promise(crate::signal::abortable(signal, work))
    }

    /// `POST` a binary body to a path, and return the body of a successful answer. A payment
    /// is never sent twice, so a dropped connection isn't tried again. Aborting `signal` hangs up.
    #[wasm_bindgen(unchecked_return_type = "Promise<Uint8Array>")]
    pub fn post(
        &self,
        path: String,
        body: Vec<u8>,
        #[wasm_bindgen(unchecked_optional_param_type = "AbortSignal")] signal: Option<JsValue>,
    ) -> Promise {
        let inner = self.inner.clone();
        let work = async move { request(&inner, &path, Some(body)).await.map(Into::into) };
        future_to_promise(crate::signal::abortable(signal, work))
    }
}

/// An error a server object can throw: `refused` says the server answered and said no.
pub(crate) fn throwable(message: &str, refused: bool) -> JsValue {
    let e = js_sys::Error::new(message);
    e.set_name("ServerError");
    let _ = Reflect::set(&e, &"refused".into(), &refused.into());
    e.into()
}

/// Hangs up a request that nobody is waiting for any more.
struct HangUp(js_sys::Function);

impl Drop for HangUp {
    fn drop(&mut self) {
        let _ = self.0.call0(&JsValue::NULL);
    }
}

struct Answer {
    status: u16,
    retry_after: Option<f64>,
    body: Vec<u8>,
}

async fn wait(ms: f64) {
    let _ = JsFuture::from(sleep(ms)).await;
}

/// Make one request, and hang up if the caller stops waiting for it.
async fn send(url: &str, body: Option<&[u8]>, timeout_ms: f64) -> Result<Answer, String> {
    let body = body.map(Uint8Array::from);
    let call = exchange(url, body, timeout_ms, MAX_ANSWER);
    let field = |name: &str| Reflect::get(&call, &name.into()).unwrap_or(JsValue::UNDEFINED);
    let _hang_up = HangUp(field("abort").into());
    let promise: Promise = field("promise").into();
    let answer = JsFuture::from(promise).await.map_err(|e| {
        Reflect::get(&e, &"message".into())
            .ok()
            .and_then(|m| m.as_string())
            .unwrap_or_else(|| "the connection failed".into())
    })?;
    let answer = js_sys::Array::from(&answer);
    Ok(Answer {
        status: answer.get(0).as_f64().unwrap_or(0.0) as u16,
        retry_after: answer
            .get(1)
            .as_string()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|s| s as f64),
        body: Uint8Array::new(&answer.get(2)).to_vec(),
    })
}

async fn request(inner: &Inner, path: &str, body: Option<Vec<u8>>) -> Result<Vec<u8>, JsValue> {
    let url = format!("{}{path}", inner.base);
    let give_up = now() + PATIENCE;
    let mut drops = 0;
    let mut guessed = false;
    loop {
        // Requests overlap, so they all wait here. If the rest carried on, they'd use up the
        // server's allowance as it refilled and leave this one waiting.
        loop {
            let left = inner.resume_at.get() - now();
            if left <= 0.0 {
                break;
            }
            wait(left + 1.0).await;
        }
        let timeout = (give_up - now()).clamp(1_000.0, LONGEST_ANSWER);
        let answer = match send(&url, body.as_deref(), timeout).await {
            Ok(answer) => answer,
            Err(e) => {
                // Connections drop. Only reading is tried again: whether a payment got through
                // is for the wallet to work out.
                let again = inner.reached.get() && drops < RETRY_DELAYS.len() && now() < give_up;
                if body.is_none() && again {
                    wait(RETRY_DELAYS[drops]).await;
                    drops += 1;
                    continue;
                }
                return Err(throwable(&e, false));
            }
        };
        inner.reached.set(true);
        if (200..300).contains(&answer.status) {
            return Ok(answer.body);
        }

        let busy = answer.status == 429 || answer.status == 503;
        let pause = answer
            .retry_after
            .or_else(|| (!guessed).then_some(UNSEEN_PAUSE_SECONDS))
            .map(|s| s.max(1.0))
            .filter(|&s| s <= MAX_PAUSE_SECONDS);
        if let (true, Some(pause)) = (busy, pause) {
            guessed |= answer.retry_after.is_none();
            let until = now() + pause * 1_000.0;
            if until < give_up {
                inner.resume_at.set(inner.resume_at.get().max(until));
                continue;
            }
        }
        let reason = format!("{} {}", answer.status, printable(&answer.body));
        let refused = (400..500).contains(&answer.status) && answer.status != 429;
        return Err(throwable(reason.trim(), refused));
    }
}

/// A server's message, safe to show.
fn printable(body: &[u8]) -> String {
    String::from_utf8_lossy(&body[..body.len().min(1_200)])
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::printable;

    #[test]
    fn server_messages_are_cut_and_cleaned() {
        assert_eq!(printable(b"  bad\ntx\x07 "), "bad tx");
        assert_eq!(printable(&[b'a'; 5_000]).len(), 300);
        assert_eq!(printable(&[0xff, b'x']), "\u{fffd}x");
    }
}
