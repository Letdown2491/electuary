//! A client for the Scruple node's JSON-RPC.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

/// Why a node call failed.
#[derive(Debug)]
pub enum RpcError {
    /// The node couldn't be reached or answered with something other than its JSON. The detail
    /// can name the node's address, so it goes to the server's log, not to wallets.
    Unreachable(String),
    /// The node answered with an error, such as a rejected transaction.
    Node(String),
}

impl RpcError {
    /// What a wallet may be told.
    pub fn public(&self) -> String {
        match self {
            Self::Unreachable(_) => "this server's node isn't answering; try again shortly".into(),
            Self::Node(msg) => msg.clone(),
        }
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(msg) | Self::Node(msg) => f.write_str(msg),
        }
    }
}

impl From<RpcError> for String {
    fn from(e: RpcError) -> Self {
        e.to_string()
    }
}

/// How the server authenticates to the node.
#[derive(Clone)]
pub enum Auth {
    /// A cookie file, read again on every call so a node restart doesn't break the server.
    CookieFile(PathBuf),
    /// A fixed token.
    Token(String),
}

/// Connection details for one node.
#[derive(Clone)]
pub struct Rpc {
    url: String,
    auth: Auth,
    client: reqwest::Client,
}

impl Rpc {
    /// `addr` is `host:port` or an `http://` URL.
    pub fn new(addr: &str, auth: Auth) -> Self {
        let url = if addr.starts_with("http://") || addr.starts_with("https://") {
            addr.trim_end_matches('/').to_string() + "/"
        } else {
            format!("http://{}/", addr.trim_end_matches('/'))
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .expect("HTTP client");
        Self { url, auth, client }
    }

    fn token(&self) -> Result<String, RpcError> {
        match &self.auth {
            Auth::Token(t) => Ok(t.clone()),
            Auth::CookieFile(path) => std::fs::read_to_string(path)
                .map(|s| s.trim().to_string())
                .map_err(|e| {
                    RpcError::Unreachable(format!("can't read RPC cookie {}: {e}", path.display()))
                }),
        }
    }

    /// Call `method` and return its `result`.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let resp = self
            .client
            .post(&self.url)
            .header("X-Scruple-Cookie", self.token()?)
            .json(&json!({ "method": method, "params": params }))
            .send()
            .await
            .map_err(|e| RpcError::Unreachable(format!("node RPC {method}: {e}")))?;
        let status = resp.status();
        let mut body: Value = resp.json().await.map_err(|e| {
            RpcError::Unreachable(format!("node RPC {method}: bad response ({status}): {e}"))
        })?;
        if body["ok"].as_bool() == Some(true) {
            Ok(body["result"].take())
        } else {
            Err(RpcError::Node(format!(
                "{method}: {}",
                body["error"].as_str().unwrap_or("unknown error")
            )))
        }
    }
}
