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

impl Server for HttpServer {
    fn label(&self) -> String {
        self.base.clone()
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>, Error> {
        let resp = self
            .client
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .map_err(|e| Error::new(format!("{}: {e}", self.base)))?;
        self.finish(path, resp).await
    }

    async fn post(&self, path: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        let resp = self
            .client
            .post(format!("{}{path}", self.base))
            .header("content-type", "application/octet-stream")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|e| Error::new(format!("{}: {e}", self.base)))?;
        self.finish(path, resp).await
    }
}
