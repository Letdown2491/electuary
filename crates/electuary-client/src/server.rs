//! What the wallet needs from an Electuary server, and the protocol v1 requests built on it.
//!
//! Apps supply only the transport, as [`Server::get`] and [`Server::post`]. Everything a server
//! sends is decoded strictly here, so every transport gets the same checks. None of these
//! requests names an address: the only wallet-specific ones are block and mempool-batch
//! downloads, which the sync mixes with decoys, and transaction submission.

use electuary_protocol::{
    decode_alerts, decode_checkpoints, decode_filter_bundle, decode_filter_header,
    decode_header_bundle, decode_mempool, decode_tx_list, DsProofAlert, MempoolBatch, Page, Status,
};
use electuary_xsl::types::BlockHeader;
use electuary_xsl::Hash32;

use crate::Error;

/// One Electuary server, as a transport for protocol v1 (`docs/protocol-v1.md`).
#[allow(async_fn_in_trait)]
pub trait Server {
    /// A label for messages, such as the server's URL.
    fn label(&self) -> String;
    /// `GET` a path such as `/v1/status` and return the body. Any status other than success is
    /// an error, except a 429 or 503 with a `Retry-After` header: long restores go over
    /// servers' limits, so pause every request to that server for that long, then retry.
    ///
    /// A sync calls this again before earlier calls finish, up to
    /// [`crate::sync::MAX_REQUESTS`] at once, and drops the unfinished ones if it fails. A
    /// version that blocks its thread still works, but fetches one thing at a time.
    async fn get(&self, path: &str) -> Result<Vec<u8>, Error>;
    /// `POST` a binary body to a path and return the response body.
    async fn post(&self, path: &str, body: &[u8]) -> Result<Vec<u8>, Error>;
}

fn bad<S: Server>(server: &S, what: &str, e: impl std::fmt::Display) -> Error {
    Error::new(format!("{} sent a bad {what}: {e}", server.label()))
}

/// `GET /v1/status`.
pub async fn status<S: Server>(s: &S) -> Result<Status, Error> {
    let raw = s.get("/v1/status").await?;
    Status::from_bytes(&raw).map_err(|e| bad(s, "status", e))
}

/// The 1,000 headers of bundle `i`.
pub async fn header_bundle<S: Server>(s: &S, i: u64) -> Result<Vec<BlockHeader>, Error> {
    let raw = s.get(&format!("/v1/headers/{i}")).await?;
    decode_header_bundle(&raw).map_err(|e| bad(s, "header bundle", e))
}

/// The 1,000 filters of bundle `i`.
pub async fn filter_bundle<S: Server>(s: &S, i: u64) -> Result<Vec<Vec<u8>>, Error> {
    let raw = s.get(&format!("/v1/filters/{i}")).await?;
    decode_filter_bundle(i, &raw).map_err(|e| bad(s, "filter bundle", e))
}

/// Page `p`: blocks `100·p` up to the tip, at most 100.
pub async fn page<S: Server>(s: &S, p: u64) -> Result<Page, Error> {
    let raw = s.get(&format!("/v1/page/{p}")).await?;
    let page = Page::from_bytes(&raw).map_err(|e| bad(s, "page", e))?;
    if page.index != p || page.entries.is_empty() {
        return Err(bad(s, "page", format!("asked for {p}, got {}", page.index)));
    }
    Ok(page)
}

/// Filter headers at heights 999, 1999, ... up to the server's tip.
pub async fn checkpoints<S: Server>(s: &S) -> Result<Vec<Hash32>, Error> {
    let raw = s.get("/v1/checkpoints").await?;
    decode_checkpoints(&raw).map_err(|e| bad(s, "checkpoint list", e))
}

/// The block hash and filter header at `height`.
pub async fn filter_header<S: Server>(s: &S, height: u64) -> Result<(Hash32, Hash32), Error> {
    let raw = s.get(&format!("/v1/filter-header/{height}")).await?;
    decode_filter_header(&raw).map_err(|e| bad(s, "filter header", e))
}

/// The raw block with this hash. The caller checks it.
pub async fn block<S: Server>(s: &S, hash: &Hash32) -> Result<Vec<u8>, Error> {
    s.get(&format!("/v1/block/{}", hex::encode(hash))).await
}

/// Every mempool batch with transactions still unconfirmed.
pub async fn mempool<S: Server>(s: &S) -> Result<Vec<MempoolBatch>, Error> {
    let raw = s.get("/v1/mempool").await?;
    decode_mempool(&raw).map_err(|e| bad(s, "mempool list", e))
}

/// The transactions of one mempool batch still unconfirmed.
pub async fn mempool_batch<S: Server>(s: &S, batch_id: u64) -> Result<Vec<Vec<u8>>, Error> {
    let raw = s.get(&format!("/v1/mempool/{batch_id}")).await?;
    decode_tx_list(&raw).map_err(|e| bad(s, "mempool batch", e))
}

/// Double-spend attempts the server's node knows of.
pub async fn dsproofs<S: Server>(s: &S) -> Result<Vec<DsProofAlert>, Error> {
    let raw = s.get("/v1/dsproofs").await?;
    decode_alerts(&raw).map_err(|e| bad(s, "double-spend list", e))
}

fn txid<S: Server>(s: &S, raw: &[u8]) -> Result<Hash32, Error> {
    raw.try_into().map_err(|_| bad(s, "txid", "not 32 bytes"))
}

/// Submit a raw transaction; returns its txid as the node reports it.
pub async fn submit_tx<S: Server>(s: &S, tx: &[u8]) -> Result<Hash32, Error> {
    txid(s, &s.post("/v1/tx", tx).await?)
}

/// Submit a raw `TxBump`; returns the new transaction's txid.
pub async fn submit_bump<S: Server>(s: &S, bump: &[u8]) -> Result<Hash32, Error> {
    txid(s, &s.post("/v1/bump", bump).await?)
}
