//! The HTTP API wallets use. Provisional (`/v0`) until the light protocol spec is written; see
//! `docs/light-api-v0.md`.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use xsl_core::codec::write_varint;
use xsl_core::params::MAX_TX_SIZE;
use xsl_core::types::Block;

use crate::index::SharedIndex;
use crate::rpc::Rpc;

/// Most headers or filters one request returns.
pub const MAX_RANGE: u64 = 2_000;

#[derive(Clone)]
pub struct AppState {
    pub index: SharedIndex,
    pub rpc: Rpc,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v0/info", get(info))
        .route("/v0/headers", get(headers))
        .route("/v0/filters", get(filters))
        .route("/v0/filter-header/{height}", get(filter_header))
        .route("/v0/block/{height}", get(block))
        .route("/v0/tx", post(submit_tx))
        .layer(DefaultBodyLimit::max(MAX_TX_SIZE))
        .layer(axum::middleware::map_response(cors))
        .with_state(state)
}

/// Let browser wallets on any origin read responses. Nothing here depends on cookies.
async fn cors(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn binary(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
}

async fn info(State(s): State<AppState>) -> Response {
    let idx = s.index.read().unwrap();
    let Some(tip) = idx.entries.last() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "still starting up");
    };
    Json(json!({
        "network": idx.network.name(),
        "genesis_hash": hex::encode(idx.network.genesis_hash()),
        "height": idx.entries.len() - 1,
        "tip_hash": hex::encode(tip.hash),
        "filter_header": hex::encode(tip.filter_header),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct Range {
    from: u64,
    count: Option<u64>,
}

/// Clamp a requested range to what exists. `None` if it starts past the tip.
fn clamp(range: &Range, len: usize) -> Option<std::ops::Range<usize>> {
    let start = usize::try_from(range.from).ok()?;
    if start >= len {
        return None;
    }
    let count = range.count.unwrap_or(MAX_RANGE).clamp(1, MAX_RANGE) as usize;
    Some(start..(start + count).min(len))
}

async fn headers(State(s): State<AppState>, Query(range): Query<Range>) -> Response {
    let idx = s.index.read().unwrap();
    let Some(r) = clamp(&range, idx.entries.len()) else {
        return error(StatusCode::NOT_FOUND, "no headers from that height");
    };
    binary(idx.entries[r].iter().flat_map(|e| e.header).collect())
}

async fn filters(State(s): State<AppState>, Query(range): Query<Range>) -> Response {
    let idx = s.index.read().unwrap();
    let Some(r) = clamp(&range, idx.entries.len()) else {
        return error(StatusCode::NOT_FOUND, "no filters from that height");
    };
    let mut out = Vec::new();
    for e in &idx.entries[r] {
        write_varint(&mut out, e.filter.len() as u64);
        out.extend_from_slice(&e.filter);
    }
    binary(out)
}

async fn filter_header(State(s): State<AppState>, Path(height): Path<u64>) -> Response {
    let idx = s.index.read().unwrap();
    match usize::try_from(height)
        .ok()
        .and_then(|h| idx.entries.get(h))
    {
        Some(e) => Json(json!({
            "height": height,
            "block_hash": hex::encode(e.hash),
            "filter_header": hex::encode(e.filter_header),
        }))
        .into_response(),
        None => error(StatusCode::NOT_FOUND, "no block at that height"),
    }
}

async fn block(State(s): State<AppState>, Path(height): Path<u64>) -> Response {
    let hash = {
        let idx = s.index.read().unwrap();
        match usize::try_from(height)
            .ok()
            .and_then(|h| idx.entries.get(h))
        {
            Some(e) => e.hash,
            None => return error(StatusCode::NOT_FOUND, "no block at that height"),
        }
    };
    let resp = match s
        .rpc
        .call("get_block", json!({ "hash": hex::encode(hash) }))
        .await
    {
        Ok(r) => r,
        Err(e) => return error(StatusCode::BAD_GATEWAY, e),
    };
    let Ok(raw) = hex::decode(resp["raw_hex"].as_str().unwrap_or("")) else {
        return error(StatusCode::BAD_GATEWAY, "bad block from node");
    };
    match Block::from_bytes(&raw) {
        Ok(b) if b.header.block_hash() == hash => binary(raw),
        _ => error(StatusCode::BAD_GATEWAY, "node returned the wrong block"),
    }
}

async fn submit_tx(State(s): State<AppState>, body: Bytes) -> Response {
    if xsl_core::types::Transaction::from_bytes(&body).is_err() {
        return error(StatusCode::BAD_REQUEST, "not a valid transaction");
    }
    match s
        .rpc
        .call("submit_tx", json!({ "tx_hex": hex::encode(&body) }))
        .await
    {
        Ok(r) => Json(json!({ "txid": r["txid"], "fee": r["fee"] })).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, e),
    }
}
