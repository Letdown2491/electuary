//! `Server` over HTTPS, and the live stream over WebSocket.

use std::time::Duration;

use electuary_client::{Error, Server};
use electuary_protocol::StreamMessage;
use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::Message;

pub struct HttpServer {
    base: String,
    client: reqwest::Client,
}

impl HttpServer {
    pub fn new(url: &str) -> Self {
        Self {
            base: url.trim_end_matches('/').to_string(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .expect("HTTP client"),
        }
    }

    async fn finish(&self, path: &str, resp: reqwest::Response) -> Result<Vec<u8>, Error> {
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .map_err(|e| Error::new(format!("{}{path}: {e}", self.base)))?;
        if status.is_success() {
            Ok(body.to_vec())
        } else {
            Err(Error::new(format!(
                "{}{path}: {status} {}",
                self.base,
                String::from_utf8_lossy(&body).trim()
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
        let (mut ws, _) = tokio_tungstenite::connect_async(&url)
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
