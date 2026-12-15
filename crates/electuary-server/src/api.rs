//! The HTTPS requests and live stream of protocol v1 (`docs/protocol-v1.md`).

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use electuary_protocol::{
    encode_alerts, encode_checkpoints, encode_filter_bundle, encode_filter_header, encode_tx_list,
    published_bundles, BlockEntry, Page, Status, StreamMessage, Tip, MAX_SUBMISSION, PAGE_SIZE,
};
use electuary_xsl::check;
use electuary_xsl::filter::{BUNDLE_SIZE, FINALITY_DEPTH};
use electuary_xsl::types::{Block, OutPoint, Output, SpentOutput, Transaction, TxBump};
use electuary_xsl::Hash32;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::index::{Index, SharedIndex, Stream};
use crate::limits::{self, SharedLimits};
use crate::rpc::{Rpc, RpcError};

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";
/// How often the server pings stream connections, and how long it waits for an answer.
const PING_EVERY: Duration = Duration::from_secs(30);
const PING_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a stream message may take to send before the wallet counts as gone. A wallet that
/// stops reading would otherwise hold its connection forever.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a request waits for its turn at the node before it's told to come back.
const QUEUE_WAIT: Duration = Duration::from_secs(20);
/// Memory for recently served blocks, which many wallets fetch soon after they're mined.
const BLOCK_CACHE_BYTES: usize = 32 << 20;

#[derive(Clone)]
pub struct AppState {
    pub index: SharedIndex,
    pub rpc: Rpc,
    pub stream: Stream,
    pub limits: SharedLimits,
    /// Block downloads waiting on the node at once; the rest queue.
    pub node_calls: Arc<Semaphore>,
    /// Coin lookups for transaction checks at once, across all clients. Each can make the node
    /// list every coin of an address, so few run together.
    pub lookups: Arc<Semaphore>,
    /// Signature checks at once, one per core.
    pub checks: Arc<Semaphore>,
    pub blocks: Arc<Mutex<BlockCache>>,
}

impl AppState {
    pub fn new(index: SharedIndex, rpc: Rpc, stream: Stream, limits: SharedLimits) -> Self {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        Self {
            index,
            rpc,
            stream,
            limits,
            node_calls: Arc::new(Semaphore::new(16)),
            lookups: Arc::new(Semaphore::new(4)),
            checks: Arc::new(Semaphore::new(cores)),
            blocks: Arc::new(Mutex::new(BlockCache::default())),
        }
    }
}

/// Blocks served lately, oldest dropped first once they pass [`BLOCK_CACHE_BYTES`].
#[derive(Default)]
pub struct BlockCache {
    blocks: HashMap<Hash32, Bytes>,
    order: VecDeque<Hash32>,
    bytes: usize,
}

impl BlockCache {
    fn get(&self, hash: &Hash32) -> Option<Bytes> {
        self.blocks.get(hash).cloned()
    }

    fn put(&mut self, hash: Hash32, raw: Bytes) {
        if raw.len() > BLOCK_CACHE_BYTES || self.blocks.contains_key(&hash) {
            return;
        }
        self.bytes += raw.len();
        self.blocks.insert(hash, raw);
        self.order.push_back(hash);
        while self.bytes > BLOCK_CACHE_BYTES {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(b) = self.blocks.remove(&old) {
                self.bytes -= b.len();
            }
        }
    }
}

/// Wait up to [`QUEUE_WAIT`] for a turn under `sem`.
async fn turn(sem: &Semaphore) -> Result<SemaphorePermit<'_>, Response> {
    match tokio::time::timeout(QUEUE_WAIT, sem.acquire()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => Err(busy()),
    }
}

fn busy() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, HeaderValue::from_static("5"))],
        "this server is busy; try again shortly",
    )
        .into_response()
}

/// A node error as a response: what the node said, or a gateway error if it didn't answer.
fn node_error(e: &RpcError, rejected: StatusCode) -> Response {
    let status = match e {
        RpcError::Unreachable(_) => StatusCode::BAD_GATEWAY,
        RpcError::Node(_) => rejected,
    };
    text(status, e.public())
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1/status", get(status))
        .route("/v1/headers/{i}", get(header_bundle))
        .route("/v1/filters/{i}", get(filter_bundle))
        .route("/v1/page/{p}", get(page))
        .route("/v1/checkpoints", get(checkpoints))
        .route("/v1/filter-header/{height}", get(filter_header))
        .route("/v1/block/{hash}", get(block))
        .route("/v1/mempool", get(mempool))
        .route("/v1/mempool/{batch_id}", get(mempool_batch))
        .route("/v1/dsproofs", get(dsproofs))
        .route("/v1/tx", post(submit_tx))
        .route("/v1/bump", post(submit_bump))
        .route("/v1/stream", get(stream))
        .route("/health", get(crate::ops::health))
        .layer(DefaultBodyLimit::max(MAX_SUBMISSION))
        .layer(axum::middleware::from_fn_with_state(
            state.limits.clone(),
            limits::rate_limit,
        ))
        .layer(axum::middleware::map_response(cors))
        .with_state(state)
}

/// Let browser wallets on any origin read responses, and the pause asked for when the server is
/// busy, which browsers otherwise hide from them. Nothing here depends on cookies.
async fn cors(mut resp: Response) -> Response {
    let headers = resp.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("retry-after"),
    );
    resp
}

fn text(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        msg.into(),
    )
        .into_response()
}

fn not_found() -> Response {
    text(StatusCode::NOT_FOUND, "not found")
}

fn binary(bytes: impl Into<Bytes>, cache: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, cache),
        ],
        bytes.into(),
    )
        .into_response()
}

fn current_status(idx: &Index) -> Option<Status> {
    let tip = idx.entries.last()?;
    Some(Status {
        genesis_hash: idx.network.genesis_hash(),
        tip: Tip {
            height: idx.entries.len() as u64 - 1,
            block_hash: tip.hash,
            filter_header: tip.filter_header,
        },
        fees: idx.fees,
    })
}

async fn status(State(s): State<AppState>) -> Response {
    match current_status(&s.index.read().unwrap()) {
        Some(st) => binary(st.to_bytes(), NO_CACHE),
        None => text(StatusCode::SERVICE_UNAVAILABLE, "still starting up"),
    }
}

/// The heights of bundle `i`, if it's published.
fn bundle_range(idx: &Index, i: u64) -> Option<std::ops::Range<usize>> {
    if i >= published_bundles(idx.tip()?) {
        return None;
    }
    let start = (i * BUNDLE_SIZE) as usize;
    Some(start..start + BUNDLE_SIZE as usize)
}

async fn header_bundle(State(s): State<AppState>, Path(i): Path<u64>) -> Response {
    let idx = s.index.read().unwrap();
    let Some(r) = bundle_range(&idx, i) else {
        return not_found();
    };
    let bytes: Vec<u8> = idx.entries[r]
        .iter()
        .flat_map(|e| e.header.to_bytes())
        .collect();
    binary(bytes, IMMUTABLE)
}

async fn filter_bundle(State(s): State<AppState>, Path(i): Path<u64>) -> Response {
    let idx = s.index.read().unwrap();
    let Some(r) = bundle_range(&idx, i) else {
        return not_found();
    };
    let filters: Vec<Vec<u8>> = idx.entries[r].iter().map(|e| e.filter.clone()).collect();
    binary(encode_filter_bundle(i, &filters), IMMUTABLE)
}

async fn page(State(s): State<AppState>, Path(p): Path<u64>, headers: HeaderMap) -> Response {
    let idx = s.index.read().unwrap();
    let Some(tip) = idx.tip() else {
        return not_found();
    };
    let Some(start) = p.checked_mul(PAGE_SIZE).filter(|&h| h <= tip) else {
        return not_found();
    };
    let end = (start + PAGE_SIZE - 1).min(tip);
    let entries = &idx.entries[start as usize..=end as usize];
    let etag = format!("\"{}\"", hex::encode(entries[entries.len() - 1].hash));
    let settled = end == start + PAGE_SIZE - 1 && tip - end >= FINALITY_DEPTH;
    let cache = if settled { IMMUTABLE } else { NO_CACHE };
    let tag = HeaderValue::from_str(&etag).expect("hex etag");
    if headers.get(header::IF_NONE_MATCH) == Some(&tag) {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, tag),
                (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            ],
        )
            .into_response();
    }
    let body = Page {
        index: p,
        entries: entries
            .iter()
            .map(|e| BlockEntry {
                header: e.header.clone(),
                filter: e.filter.clone(),
            })
            .collect(),
    }
    .to_bytes();
    let mut resp = binary(body, cache);
    resp.headers_mut().insert(header::ETAG, tag);
    resp
}

async fn checkpoints(State(s): State<AppState>) -> Response {
    let idx = s.index.read().unwrap();
    let cps: Vec<Hash32> = idx
        .entries
        .iter()
        .skip(BUNDLE_SIZE as usize - 1)
        .step_by(BUNDLE_SIZE as usize)
        .map(|e| e.filter_header)
        .collect();
    binary(encode_checkpoints(&cps), NO_CACHE)
}

async fn filter_header(State(s): State<AppState>, Path(height): Path<u64>) -> Response {
    let idx = s.index.read().unwrap();
    match usize::try_from(height)
        .ok()
        .and_then(|h| idx.entries.get(h))
    {
        Some(e) => binary(encode_filter_header(&e.hash, &e.filter_header), NO_CACHE),
        None => not_found(),
    }
}

async fn block(State(s): State<AppState>, Path(hash_hex): Path<String>) -> Response {
    let Some(hash) =
        electuary_xsl::hash_from_hex(&hash_hex).filter(|_| hash_hex == hash_hex.to_lowercase())
    else {
        return not_found();
    };
    // Only blocks on the chain the server follows; anything else would let a wallet probe the
    // node's side branches.
    if !s.index.read().unwrap().heights.contains_key(&hash) {
        return not_found();
    }
    if let Some(raw) = s.blocks.lock().unwrap().get(&hash) {
        return binary(raw, IMMUTABLE);
    }
    let _permit = match turn(&s.node_calls).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let resp = match s.rpc.call("get_block", json!({ "hash": hash_hex })).await {
        Ok(r) => r,
        Err(e) => return node_error(&e, StatusCode::BAD_GATEWAY),
    };
    let Ok(raw) = hex::decode(resp["raw_hex"].as_str().unwrap_or("")) else {
        return text(StatusCode::BAD_GATEWAY, "bad block from node");
    };
    match Block::from_bytes(&raw) {
        Ok(b) if b.header.block_hash() == hash => {
            let raw = Bytes::from(raw);
            s.blocks.lock().unwrap().put(hash, raw.clone());
            binary(raw, IMMUTABLE)
        }
        _ => text(StatusCode::BAD_GATEWAY, "node returned the wrong block"),
    }
}

async fn mempool(State(s): State<AppState>) -> Response {
    // Built once per change by the follower, not on every request.
    let bytes = s.index.read().unwrap().mempool_bytes.clone();
    binary(bytes, NO_CACHE)
}

async fn mempool_batch(State(s): State<AppState>, Path(batch_id): Path<u64>) -> Response {
    let idx = s.index.read().unwrap();
    let Some((_, txids)) = idx.batches.iter().find(|(id, _)| *id == batch_id) else {
        return not_found();
    };
    let txs: Vec<Vec<u8>> = txids
        .iter()
        .filter_map(|t| idx.mempool.get(t).map(|m| m.raw.clone()))
        .collect();
    if txs.is_empty() {
        return not_found();
    }
    binary(encode_tx_list(&txs), NO_CACHE)
}

async fn dsproofs(State(s): State<AppState>) -> Response {
    let idx = s.index.read().unwrap();
    binary(encode_alerts(&idx.alerts), NO_CACHE)
}

fn txid_response(txid: &serde_json::Value) -> Response {
    match txid.as_str().and_then(electuary_xsl::hash_from_hex) {
        Some(t) => binary(t.to_vec(), NO_CACHE),
        None => text(StatusCode::BAD_GATEWAY, "the node returned no txid"),
    }
}

async fn submit_tx(State(s): State<AppState>, body: Bytes) -> Response {
    let Ok(tx) = Transaction::from_bytes(&body) else {
        return text(StatusCode::BAD_REQUEST, "not a valid transaction");
    };
    if let Err(resp) = precheck(&s, tx).await {
        return resp;
    }
    match s
        .rpc
        .call("submit_tx", json!({ "tx_hex": hex::encode(&body) }))
        .await
    {
        Ok(r) => txid_response(&r["txid"]),
        Err(e) => node_error(&e, StatusCode::BAD_REQUEST),
    }
}

/// A 32-byte hash from the node's JSON, which writes them as arrays of numbers.
fn json_hash(v: &serde_json::Value) -> Option<Hash32> {
    let bytes: Vec<u8> = v
        .as_array()?
        .iter()
        .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect::<Option<_>>()?;
    bytes.try_into().ok()
}

/// Check a transaction the way the node will, signatures included, so junk never reaches it.
/// Looks up the coins it spends with one call to the node. Answers with the response to send
/// when the transaction fails or can't be checked.
async fn precheck(s: &AppState, tx: Transaction) -> Result<(), Response> {
    let reject = |e: String| text(StatusCode::BAD_REQUEST, e);
    check::check_shape(&tx).map_err(reject)?;
    let (spend_height, maturity) = {
        let idx = s.index.read().unwrap();
        let tip = idx.tip().ok_or_else(busy)?;
        (tip + 1, idx.network.coinbase_maturity())
    };
    let addrs: Vec<String> = tx.auth.iter().map(|a| hex::encode(a.addr_hash())).collect();
    let utxos = {
        let _permit = turn(&s.lookups).await?;
        s.rpc
            .call("utxos", json!({ "addr_hashes": addrs }))
            .await
            .map_err(|e| node_error(&e, StatusCode::BAD_GATEWAY))?
    };
    let mut found = std::collections::HashMap::new();
    for u in utxos.as_array().map(Vec::as_slice).unwrap_or_default() {
        let parsed = (|| {
            let op = &u["outpoint"];
            let out = &u["utxo"]["output"];
            let outpoint = OutPoint {
                height: op["height"].as_u64()?,
                tx_index: u32::try_from(op["tx_index"].as_u64()?).ok()?,
                out_index: u32::try_from(op["out_index"].as_u64()?).ok()?,
            };
            let coin = check::SpentCoin {
                spent: SpentOutput {
                    txid: json_hash(&u["utxo"]["txid"])?,
                    output: Output {
                        addr_version: u8::try_from(out["addr_version"].as_u64()?).ok()?,
                        addr_hash: json_hash(&out["addr_hash"])?,
                        amount: out["amount"].as_u64()?,
                    },
                },
                coinbase: u["utxo"]["is_coinbase"].as_bool()?,
                height: outpoint.height,
            };
            Some((outpoint, coin))
        })();
        let (op, coin) = parsed.ok_or_else(|| {
            text(
                StatusCode::BAD_GATEWAY,
                "the node described a coin in a way this server doesn't understand",
            )
        })?;
        found.insert(op, coin);
    }
    let coins = tx
        .inputs
        .iter()
        .map(|op| found.remove(op))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            reject("spends a coin that doesn't exist, is already spent, or isn't covered by its signatures".into())
        })?;
    // Signature checks take milliseconds each, so they run off the async threads, one per core.
    let _permit = turn(&s.checks).await?;
    tokio::task::spawn_blocking(move || check::check_spend(&tx, &coins, spend_height, maturity))
        .await
        .map_err(|_| text(StatusCode::INTERNAL_SERVER_ERROR, "the check failed"))?
        .map(|_| ())
        .map_err(reject)
}

async fn submit_bump(State(s): State<AppState>, body: Bytes) -> Response {
    let Ok(bump) = TxBump::from_bytes(&body) else {
        return text(StatusCode::BAD_REQUEST, "not a valid fee bump");
    };
    // The replacement spends confirmed coins like any transaction, so the same check applies.
    // The node then checks the bump's own rules: higher fee, outputs kept, shrink proofs.
    if let Err(resp) = precheck(&s, bump.tx).await {
        return resp;
    }
    match s
        .rpc
        .call("bump_tx", json!({ "bump_hex": hex::encode(&body) }))
        .await
    {
        Ok(r) => {
            // The node relays bumps to its peers but doesn't report them, so the stream only
            // carries bumps submitted here.
            let _ = s
                .stream
                .send(Bytes::from(StreamMessage::Bump(body.to_vec()).to_bytes()));
            txid_response(&r["txid"])
        }
        Err(e) => node_error(&e, StatusCode::BAD_REQUEST),
    }
}

async fn stream(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let slot = match limits::stream_slot(&s.limits, peer, &headers) {
        Ok(slot) => slot,
        Err(resp) => return resp,
    };
    ws.max_message_size(4096)
        .on_upgrade(move |socket| async move {
            run_stream(s, socket).await;
            drop(slot);
        })
}

async fn run_stream(s: AppState, mut socket: WebSocket) {
    // Subscribe before reading the status, so nothing falls between the two.
    let mut rx = s.stream.subscribe();
    let Some(welcome) = current_status(&s.index.read().unwrap()) else {
        send(&mut socket, Message::Close(None)).await;
        return;
    };
    let hello = Bytes::from(StreamMessage::Welcome(welcome).to_bytes());
    if !send(&mut socket, Message::Binary(hello)).await {
        return;
    }
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    let mut last_pong = Instant::now();
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(bytes) => {
                    if !send(&mut socket, Message::Binary(bytes)).await {
                        return;
                    }
                }
                // Too far behind: the wallet reconnects and catches up over HTTPS.
                Err(RecvError::Lagged(_)) | Err(RecvError::Closed) => {
                    send(&mut socket, Message::Close(None)).await;
                    return;
                }
            },
            _ = ping.tick() => {
                if last_pong.elapsed() > PING_TIMEOUT
                    || !send(&mut socket, Message::Ping(Bytes::new())).await
                {
                    return;
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Pong(_))) => last_pong = Instant::now(),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                // Wallets send nothing else; anything they do send is ignored.
                Some(Ok(_)) => {}
            },
        }
    }
}

/// Send on a stream, giving up after [`SEND_TIMEOUT`]. Returns whether it went.
async fn send(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(msg)).await,
        Ok(Ok(()))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn browsers_on_other_origins_can_read_answers_and_pauses() {
        let resp = cors(text(StatusCode::TOO_MANY_REQUESTS, "slow down")).await;
        let header = |name| resp.headers().get(name).and_then(|v| v.to_str().ok());
        assert_eq!(header(header::ACCESS_CONTROL_ALLOW_ORIGIN), Some("*"));
        assert_eq!(
            header(header::ACCESS_CONTROL_EXPOSE_HEADERS),
            Some("retry-after")
        );
    }
}
