//! `Server` over HTTPS, and the live stream over WebSocket.

use std::sync::Mutex;
use std::time::Duration;

use electuary_client::{Error, Server};
use electuary_protocol::StreamMessage;
use futures_util::StreamExt;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

/// The largest answer the wallet reads. The biggest real ones are blocks, which nodes cap well
/// below this; anything larger is a server trying to exhaust the wallet's memory.
const MAX_RESPONSE: usize = 32 << 20;
/// The largest live-stream message the wallet accepts.
const MAX_STREAM_MESSAGE: usize = 1 << 20;
/// How long to wait for a live stream to open.
const STREAM_CONNECT: Duration = Duration::from_secs(30);
/// The longest silence on a live stream. Servers ping every 30 seconds, so after this the
/// connection is dead, even if nothing said so.
const STREAM_SILENCE: Duration = Duration::from_secs(120);

pub struct HttpServer {
    base: String,
    client: reqwest::Client,
    /// When the server last asked for a pause, the time it ends. Every request waits for it.
    resume: Mutex<Instant>,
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
            resume: Mutex::new(Instant::now()),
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
        let connect = tokio_tungstenite::connect_async_with_config(&url, Some(config), false);
        let (mut ws, _) = tokio::time::timeout(STREAM_CONNECT, connect)
            .await
            .map_err(|_| Error::new(format!("{url}: the server didn't answer")))?
            .map_err(|e| Error::new(format!("{url}: {e}")))?;
        let (tx, rx) = tokio::sync::mpsc::channel(256);
        tokio::spawn(async move {
            while let Ok(Some(Ok(msg))) = tokio::time::timeout(STREAM_SILENCE, ws.next()).await {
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

/// Longest pause a server can ask for before the wallet gives up on it.
const MAX_WAIT: Duration = Duration::from_secs(30);
/// Longest one request keeps retrying while the server asks for pauses.
const PATIENCE: Duration = Duration::from_secs(120);

impl HttpServer {
    /// Send a request, waiting and retrying when the server answers 429 or 503 with a
    /// Retry-After it can live with. A sync has several requests open, so they all pause
    /// together: if the rest carried on, they'd use up the server's allowance as it refilled
    /// and leave this one waiting.
    async fn send(
        &self,
        path: &str,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, Error> {
        let give_up = Instant::now() + PATIENCE;
        loop {
            let resume = *self.resume.lock().unwrap();
            tokio::time::sleep_until(resume).await;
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
                .map(|w| Duration::from_secs(w.max(1)))
                .filter(|w| *w <= MAX_WAIT);
            match wait {
                Some(w) if busy && Instant::now() + w < give_up => {
                    let mut resume = self.resume.lock().unwrap();
                    *resume = (*resume).max(Instant::now() + w);
                }
                _ => return self.finish(path, resp).await,
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A server that refuses its first `refusals` requests, asking for a second's pause, and
    /// the times every request reached it.
    async fn busy_server(refusals: usize) -> (String, Arc<Mutex<Vec<Instant>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let arrivals = Arc::new(Mutex::new(Vec::new()));
        let log = arrivals.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while socket.read(&mut buf).await.is_ok_and(|n| n > 0) {
                        let n = {
                            let mut log = log.lock().unwrap();
                            log.push(Instant::now());
                            log.len()
                        };
                        let answer = if n > refusals {
                            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok"
                        } else {
                            "HTTP/1.1 429 Too Many Requests\r\nretry-after: 1\r\ncontent-length: 0\r\n\r\n"
                        };
                        if socket.write_all(answer.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (url, arrivals)
    }

    #[tokio::test]
    async fn every_request_waits_out_a_pause() {
        let (url, arrivals) = busy_server(1).await;
        let server = HttpServer::new(&url);
        let later = async {
            // Sent once the first request has been refused.
            tokio::time::sleep(Duration::from_millis(300)).await;
            server.get("/v1/block/b").await
        };
        let (first, second) = tokio::join!(server.get("/v1/block/a"), later);
        assert_eq!(
            (first.unwrap(), second.unwrap()),
            (b"ok".into(), b"ok".into())
        );
        let arrivals = arrivals.lock().unwrap();
        assert_eq!(arrivals.len(), 3);
        for a in &arrivals[1..] {
            assert!(*a - arrivals[0] >= Duration::from_millis(950));
        }
    }

    #[tokio::test]
    async fn a_long_restore_outlasts_repeated_pauses() {
        let (url, arrivals) = busy_server(5).await;
        let answer = HttpServer::new(&url).get("/v1/block/a").await;
        assert_eq!(answer.unwrap(), b"ok");
        assert_eq!(arrivals.lock().unwrap().len(), 6);
    }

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
