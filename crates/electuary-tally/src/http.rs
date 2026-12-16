//! Electuary servers over HTTPS, as the sync needs them.

use std::sync::Mutex;
use std::time::Duration;

use electuary_client::{Error, Server};
use tokio::time::Instant;

/// The largest answer read. The biggest real ones are blocks, which nodes cap well below this.
const MAX_RESPONSE: usize = 32 << 20;
/// Longest pause a server can ask for before a request gives up.
const MAX_WAIT: Duration = Duration::from_secs(30);
/// Longest one request keeps retrying while the server asks for pauses.
const PATIENCE: Duration = Duration::from_secs(120);

pub struct HttpServer {
    base: String,
    client: reqwest::Client,
    /// When the server last asked for a pause, the time it ends. Every request waits for it.
    resume: Mutex<Instant>,
}

impl HttpServer {
    pub fn new(url: &str) -> Self {
        Self {
            base: url.trim_end_matches('/').to_string(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .connect_timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("HTTP client"),
            resume: Mutex::new(Instant::now()),
        }
    }

    /// Send a request, pausing and retrying when the server answers 429 or 503 with a
    /// Retry-After it can live with.
    async fn send(
        &self,
        path: &str,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, Error> {
        let give_up = Instant::now() + PATIENCE;
        let fail = |e: &dyn std::fmt::Display| Error::new(format!("{}{path}: {e}", self.base));
        loop {
            let resume = *self.resume.lock().unwrap();
            tokio::time::sleep_until(resume).await;
            let mut resp = build().send().await.map_err(|e| fail(&e))?;
            let status = resp.status();
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .map(|w| Duration::from_secs(w.max(1)))
                .filter(|w| *w <= MAX_WAIT);
            match wait {
                Some(w) if matches!(status.as_u16(), 429 | 503) && Instant::now() + w < give_up => {
                    let mut resume = self.resume.lock().unwrap();
                    *resume = (*resume).max(Instant::now() + w);
                    continue;
                }
                _ => {}
            }
            if !status.is_success() {
                return Err(fail(&status));
            }
            if resp
                .content_length()
                .is_some_and(|n| n > MAX_RESPONSE as u64)
            {
                return Err(fail(&"the answer is far too large"));
            }
            let mut body = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| fail(&e))? {
                if body.len() + chunk.len() > MAX_RESPONSE {
                    return Err(fail(&"the answer is far too large"));
                }
                body.extend_from_slice(&chunk);
            }
            return Ok(body);
        }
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
