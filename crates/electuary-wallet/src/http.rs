//! `Server` over the `/v0` HTTP API.

use std::time::Duration;

use electuary_client::{Error, Server, ServerInfo};
use serde_json::Value;
use xsl_core::Hash32;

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

    async fn get(&self, path: &str) -> Result<reqwest::Response, Error> {
        let resp = self
            .client
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .map_err(|e| Error::new(format!("{}: {e}", self.base)))?;
        if resp.status().is_success() {
            Ok(resp)
        } else {
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            Err(Error::new(format!(
                "{}{path}: {status} {}",
                self.base,
                body["error"].as_str().unwrap_or("")
            )))
        }
    }

    async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, Error> {
        let resp = self.get(path).await?;
        Ok(resp.bytes().await.map_err(Error::new)?.to_vec())
    }

    async fn get_json(&self, path: &str) -> Result<Value, Error> {
        self.get(path).await?.json().await.map_err(Error::new)
    }
}

fn hash(v: &Value) -> Result<Hash32, Error> {
    v.as_str()
        .and_then(|s| hex::decode(s).ok())
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| Error::new("server sent a malformed hash"))
}

impl Server for HttpServer {
    fn label(&self) -> String {
        self.base.clone()
    }

    async fn info(&self) -> Result<ServerInfo, Error> {
        let v = self.get_json("/v0/info").await?;
        Ok(ServerInfo {
            network: v["network"].as_str().unwrap_or("").to_string(),
            genesis_hash: hash(&v["genesis_hash"])?,
            height: v["height"]
                .as_u64()
                .ok_or_else(|| Error::new("server sent no height"))?,
            tip_hash: hash(&v["tip_hash"])?,
            filter_header: hash(&v["filter_header"])?,
        })
    }

    async fn headers(&self, from: u64, count: u64) -> Result<Vec<u8>, Error> {
        self.get_bytes(&format!("/v0/headers?from={from}&count={count}"))
            .await
    }

    async fn filters(&self, from: u64, count: u64) -> Result<Vec<u8>, Error> {
        self.get_bytes(&format!("/v0/filters?from={from}&count={count}"))
            .await
    }

    async fn filter_header(&self, height: u64) -> Result<(Hash32, Hash32), Error> {
        let v = self
            .get_json(&format!("/v0/filter-header/{height}"))
            .await?;
        Ok((hash(&v["block_hash"])?, hash(&v["filter_header"])?))
    }

    async fn block(&self, height: u64) -> Result<Vec<u8>, Error> {
        self.get_bytes(&format!("/v0/block/{height}")).await
    }

    async fn submit_tx(&self, tx: &[u8]) -> Result<Hash32, Error> {
        let resp = self
            .client
            .post(format!("{}/v0/tx", self.base))
            .header("content-type", "application/octet-stream")
            .body(tx.to_vec())
            .send()
            .await
            .map_err(|e| Error::new(format!("{}: {e}", self.base)))?;
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            hash(&v["txid"])
        } else {
            Err(Error::new(format!(
                "{} rejected the transaction: {}",
                self.base,
                v["error"].as_str().unwrap_or("unknown error")
            )))
        }
    }
}
