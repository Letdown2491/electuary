//! `Server` over HTTPS, and the live stream over WebSocket.

use std::time::Duration;

use electuary_client::{Error, Server};
use electuary_protocol::StreamMessage;
use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

/// The largest answer the wallet reads. The biggest real ones are blocks, which nodes cap well
/// below this; anything larger is a server trying to exhaust the wallet's memory.
const MAX_RESPONSE: usize = 32 << 20;
/// The largest live-stream message the wallet accepts.
const MAX_STREAM_MESSAGE: usize = 1 << 20;

pub struct HttpServer {
    base: String,
    client: reqwest::Client,
}

/// Whether `url` is usable as a server, with a warning to show if it's risky.
pub fn check_url(url: &str) -> Result<Option<String>, String> {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        return if r.is_empty() {
            Err(format!("{url:?} has no host"))
        } else {
            Ok(None)
        };
    } else if let Some(r) = url.strip_prefix("http://") {
        r
    } else {
        return Err(format!("{url:?} isn't an http:// or https:// URL"));
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let name = if let Some(v6) = host.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    let local = name == "localhost"
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    Ok((!local).then(|| {
        format!("{url} isn't encrypted: anyone on the network path can see which blocks this wallet fetches. Use https:// for servers on other machines.")
    }))
}

/// Server text made safe to print: no control characters, which could rewrite the terminal,
/// and not too long.
fn printable(body: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(body)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect();
    text.trim().to_string()
}

impl HttpServer {
    pub fn new(url: &str) -> Self {
        Self {
            base: url.trim_end_matches('/').to_string(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .connect_timeout(Duration::from_secs(15))
                // A redirect could send the wallet's requests to a server it didn't choose.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("HTTP client"),
        }
    }

    async fn finish(&self, path: &str, mut resp: reqwest::Response) -> Result<Vec<u8>, Error> {
        let status = resp.status();
        let too_big = || Error::new(format!("{}{path}: the answer is far too large", self.base));
        if resp
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err(too_big());
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| Error::new(format!("{}{path}: {e}", self.base)))?
        {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return Err(too_big());
            }
            body.extend_from_slice(&chunk);
        }
        if status.is_success() {
            Ok(body)
        } else {
            Err(Error::new(format!(
                "{}{path}: {status} {}",
                self.base,
                printable(&body)
            )))
        }
    }

    /// Open the live stream. Messages arrive on the returned channel until the connection ends.
    pub async fn stream(&self) -> Result<tokio::sync::mpsc::Receiver<StreamMessage>, Error> {
        let url = if let Some(rest) = self.base.strip_prefix("https://") {
            format!("wss://{rest}/v1/stream")
        } else if let Some(rest) = self.base.strip_prefix("http://") {
            format!("ws://{rest}/v1/stream")
        } else {
            return Err(Error::new(format!("{} isn't an http(s) URL", self.base)));
        };
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_STREAM_MESSAGE))
            .max_frame_size(Some(MAX_STREAM_MESSAGE));
        let (mut ws, _) = tokio_tungstenite::connect_async_with_config(&url, Some(config), false)
            .await
            .map_err(|e| Error::new(format!("{url}: {e}")))?;
        let (tx, rx) = tokio::sync::mpsc::channel(256);
        tokio::spawn(async move {
            while let Some(Ok(msg)) = ws.next().await {
                // Pings are answered by the library; wallets send nothing else.
                if let Message::Binary(bytes) = msg {
                    let Ok(m) = StreamMessage::from_bytes(&bytes) else {
                        break;
                    };
                    if tx.send(m).await.is_err() {
                        break;
                    }
                }
            }
        });
        Ok(rx)
    }
}

/// Times to retry a request the server asked us to slow down on.
const RETRIES: usize = 3;
/// Longest wait a server can ask for before the wallet gives up on it.
const MAX_WAIT: u64 = 30;

impl HttpServer {
    /// Send a request, waiting and retrying when the server answers 429 or 503 with a
    /// Retry-After it can live with.
    async fn send(
        &self,
        path: &str,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, Error> {
        for attempt in 0..=RETRIES {
            let resp = build()
                .send()
                .await
                .map_err(|e| Error::new(format!("{}: {e}", self.base)))?;
            let busy = matches!(resp.status().as_u16(), 429 | 503);
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|w| *w <= MAX_WAIT);
            match wait {
                Some(w) if busy && attempt < RETRIES => {
                    tokio::time::sleep(Duration::from_secs(w.max(1))).await;
                }
                _ => return self.finish(path, resp).await,
            }
        }
        unreachable!("the last attempt always returns")
    }
}

impl Server for HttpServer {
    fn label(&self) -> String {
        self.base.clone()
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>, Error> {
        let url = format!("{}{path}", self.base);
        self.send(path, || self.client.get(&url)).await
    }

    async fn post(&self, path: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        let url = format!("{}{path}", self.base);
        self.send(path, || {
            self.client
                .post(&url)
                .header("content-type", "application/octet-stream")
                .body(body.to_vec())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_checked_and_plain_http_warned_about() {
        assert_eq!(check_url("https://example.org"), Ok(None));
        for local in [
            "http://127.0.0.1:8750",
            "http://localhost:8750/",
            "http://[::1]:8750",
        ] {
            assert_eq!(check_url(local), Ok(None), "{local}");
        }
        assert!(check_url("http://example.org").unwrap().is_some());
        assert!(check_url("http://localhost.evil.org").unwrap().is_some());
        assert!(check_url("http://127.0.0.1@evil.org").unwrap().is_some());
        assert!(check_url("ftp://example.org").is_err());
        assert!(check_url("example.org").is_err());
        assert_eq!(printable(b"bad\x1b[2Jthing\n"), "bad [2Jthing");
    }
}
