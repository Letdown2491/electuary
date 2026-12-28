//! Follows the node: its best chain (headers, filters, filter headers) and its mempool (batched
//! for the stream), and turns every change into stream messages.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use electuary_protocol::{
    encode_mempool, BatchBody, BlockEntry, DsProofAlert, Fees, MempoolBatch, StreamMessage,
    FULL_BATCH_LIMIT,
};
use electuary_xsl::filter::{
    block_filter, build_filter, filter_hash, filter_header, mempool_filter_key,
    GENESIS_PREV_FILTER_HEADER,
};
use electuary_xsl::params::{Network, MIN_RELAY_FEE_PER_BYTE};
use electuary_xsl::types::{Block, BlockHeader, Transaction};
use electuary_xsl::Hash32;
use serde_json::json;
use tokio::sync::broadcast;

use crate::chainfile::{ChainFile, SavedBlock};
use crate::rpc::{Rpc, RpcError};

/// How long the follower waits between polls when the tip doesn't move.
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// The shortest time between polls, so a node whose tip moves constantly (during its initial
/// sync, say) can't keep the follower polling flat out.
const MIN_POLL_GAP: Duration = Duration::from_millis(250);
/// How long before asking a node that had no `wait_tip` again, in case it has been upgraded.
const WAIT_TIP_RECHECK: Duration = Duration::from_secs(600);

/// Bytes of transactions a block can hold, for fee estimates.
const BLOCK_BYTES: u64 = 1_000_000;
/// Most new mempool transactions fetched per poll, so a flood never delays new blocks. The rest
/// wait for the next poll, at most a second later.
const MAX_FETCH_PER_POLL: usize = 500;
/// Mempool transactions asked for per `mempool` call: the most Scruple's node lists at once. A
/// node from before it had pages (0.1.1 and older) ignores this and lists everything.
const MEMPOOL_PAGE: usize = 10_000;

/// What the server knows about one block.
pub struct Entry {
    pub header: BlockHeader,
    pub hash: Hash32,
    pub filter: Vec<u8>,
    pub filter_header: Hash32,
}

/// An unconfirmed transaction the server has batched.
pub struct MempoolTx {
    pub raw: Vec<u8>,
    pub fee: u64,
    /// Polls in a row the node hasn't listed it; evicted at 2.
    missing: u8,
}

/// The chain and mempool as the server follows them.
pub struct Index {
    pub network: Network,
    pub entries: Vec<Entry>,
    pub heights: HashMap<Hash32, u64>,
    pub mempool: HashMap<Hash32, MempoolTx>,
    /// Batch ids in order, each with its txids.
    pub batches: Vec<(u64, Vec<Hash32>)>,
    pub fees: Fees,
    /// Double-spend attempts the node currently knows of.
    pub alerts: Vec<DsProofAlert>,
    /// When the node last answered a full poll.
    pub last_poll: Option<std::time::Instant>,
    /// Polls that failed, for metrics.
    pub node_errors: u64,
    /// The `/v1/mempool` answer, rebuilt whenever the mempool changes.
    pub mempool_bytes: Bytes,
}

impl Index {
    pub fn new(network: Network) -> Self {
        Self {
            network,
            entries: Vec::new(),
            heights: HashMap::new(),
            mempool: HashMap::new(),
            batches: Vec::new(),
            fees: Fees {
                minimum: MIN_RELAY_FEE_PER_BYTE,
                normal: MIN_RELAY_FEE_PER_BYTE,
                priority: MIN_RELAY_FEE_PER_BYTE,
            },
            alerts: Vec::new(),
            last_poll: None,
            node_errors: 0,
            mempool_bytes: Bytes::from(encode_mempool(&[])),
        }
    }

    /// Load blocks saved by an earlier run, recomputing hashes and filter headers. Stops at the
    /// first block that doesn't link, and returns how many were kept.
    pub fn load(&mut self, blocks: Vec<SavedBlock>) -> u64 {
        let mut prev_fh = GENESIS_PREV_FILTER_HEADER;
        for (height, (header, filter)) in blocks.into_iter().enumerate() {
            let hash = header.block_hash();
            let links = match self.entries.last() {
                None => hash == self.network.genesis_hash(),
                Some(p) => header.prev_hash == p.hash,
            };
            if !links {
                break;
            }
            prev_fh = filter_header(&filter_hash(&filter), &prev_fh);
            self.heights.insert(hash, height as u64);
            self.entries.push(Entry {
                header,
                hash,
                filter,
                filter_header: prev_fh,
            });
        }
        self.entries.len() as u64
    }

    /// Tip height, if any block is indexed.
    pub fn tip(&self) -> Option<u64> {
        (self.entries.len() as u64).checked_sub(1)
    }

    /// A batch as it stands now: its transactions still in the mempool, in full while they're
    /// small, otherwise as a filter. `None` once none are left.
    pub fn batch(&self, batch_id: u64) -> Option<MempoolBatch> {
        let (_, txids) = self.batches.iter().find(|(id, _)| *id == batch_id)?;
        let txs: Vec<&Vec<u8>> = txids
            .iter()
            .filter_map(|t| self.mempool.get(t).map(|m| &m.raw))
            .collect();
        if txs.is_empty() {
            return None;
        }
        let size: usize = txs.iter().map(|t| t.len()).sum();
        let body = if size <= FULL_BATCH_LIMIT {
            BatchBody::Full(txs.into_iter().cloned().collect())
        } else {
            let mut elements = Vec::new();
            for raw in &txs {
                if let Ok(tx) = Transaction::from_bytes(raw) {
                    elements.extend(tx.outputs.iter().map(|o| o.addr_hash));
                    elements.extend(tx.auth.iter().map(|a| a.addr_hash()));
                }
            }
            BatchBody::Filter {
                tx_count: txs.len() as u64,
                filter: build_filter(&mempool_filter_key(batch_id), &elements),
            }
        };
        Some(MempoolBatch { batch_id, body })
    }

    /// Rebuild the `/v1/mempool` answer after the mempool changed.
    fn refresh_mempool(&mut self) {
        let batches: Vec<MempoolBatch> = self
            .batches
            .iter()
            .filter_map(|(id, _)| self.batch(*id))
            .collect();
        self.mempool_bytes = Bytes::from(encode_mempool(&batches));
    }

    /// Fee estimates from the mempool: the rate at the edge of the next block, and of the next
    /// three, never below the relay minimum.
    fn estimate_fees(&self) -> Fees {
        let mut rates: Vec<(u64, u64)> = self
            .mempool
            .values()
            .map(|m| (m.fee / (m.raw.len() as u64).max(1), m.raw.len() as u64))
            .collect();
        rates.sort_unstable_by_key(|r| std::cmp::Reverse(r.0));
        let rate_at = |depth: u64| {
            let mut total = 0;
            for (rate, size) in &rates {
                total += size;
                if total >= depth {
                    return (*rate).max(MIN_RELAY_FEE_PER_BYTE);
                }
            }
            MIN_RELAY_FEE_PER_BYTE
        };
        let normal = rate_at(3 * BLOCK_BYTES);
        Fees {
            minimum: MIN_RELAY_FEE_PER_BYTE,
            normal,
            priority: rate_at(BLOCK_BYTES).max(normal),
        }
    }
}

pub type SharedIndex = Arc<RwLock<Index>>;

/// Where stream messages go: every connected wallet.
pub type Stream = broadcast::Sender<Bytes>;

fn send(stream: &Stream, msg: StreamMessage) {
    // No receivers just means no wallets are connected.
    let _ = stream.send(Bytes::from(msg.to_bytes()));
}

fn hash_from_hex(s: &str) -> Result<Hash32, String> {
    electuary_xsl::hash_from_hex(s).ok_or_else(|| format!("bad hash from node: {s:?}"))
}

async fn node_hash_at(rpc: &Rpc, height: u64) -> Result<Option<Hash32>, String> {
    let resp = rpc
        .call("get_headers", json!({ "from_height": height, "count": 1 }))
        .await?;
    match resp["headers"].as_array().and_then(|h| h.first()) {
        Some(h) if h["height"].as_u64() == Some(height) => {
            Ok(Some(hash_from_hex(h["hash"].as_str().unwrap_or(""))?))
        }
        _ => Ok(None),
    }
}

async fn node_block_at(rpc: &Rpc, height: u64) -> Result<Block, String> {
    let resp = rpc.call("get_block", json!({ "height": height })).await?;
    let raw = hex::decode(resp["raw_hex"].as_str().unwrap_or(""))
        .map_err(|e| format!("bad block hex from node: {e}"))?;
    Block::from_bytes(&raw).map_err(|e| format!("can't decode block {height}: {e}"))
}

/// Bring the chain level with the node. Returns the txids confirmed by new blocks.
async fn sync_chain(
    rpc: &Rpc,
    index: &SharedIndex,
    stream: &Stream,
    chain: &mut ChainFile,
) -> Result<HashSet<Hash32>, String> {
    let info = rpc.call("info", json!({})).await?;
    let network = index.read().unwrap().network;
    if info["network"].as_str() != Some(network.name()) {
        return Err(format!(
            "the node runs {}, but the server was started for {}",
            info["network"],
            network.name()
        ));
    }
    let node_height = info["height"].as_u64().ok_or("node info has no height")?;
    let node_tip = hash_from_hex(info["tip_hash"].as_str().unwrap_or(""))?;
    let mut confirmed = HashSet::new();
    if index.read().unwrap().entries.last().map(|e| e.hash) == Some(node_tip) {
        return Ok(confirmed);
    }

    // Roll back anything the node no longer has on its best chain.
    let mut fork = None;
    loop {
        let tip = {
            let idx = index.read().unwrap();
            idx.entries
                .last()
                .map(|e| (idx.entries.len() as u64 - 1, e.hash))
        };
        let Some((height, hash)) = tip else { break };
        if height <= node_height && node_hash_at(rpc, height).await? == Some(hash) {
            break;
        }
        let mut idx = index.write().unwrap();
        idx.entries.pop();
        idx.heights.remove(&hash);
        fork = Some(height);
    }
    if let Some(fork_height) = fork {
        eprintln!("reorg: replacing blocks from {fork_height}");
        chain
            .truncate(fork_height)
            .map_err(|e| format!("can't update the chain file: {e}"))?;
        send(stream, StreamMessage::Reorg { fork_height });
    }

    let mut added = 0u64;
    loop {
        let (next, prev) = {
            let idx = index.read().unwrap();
            let prev = idx.entries.last().map(|e| (e.hash, e.filter_header));
            (idx.entries.len() as u64, prev)
        };
        if next > node_height {
            break;
        }
        let block = node_block_at(rpc, next).await?;
        let hash = block.header.block_hash();
        let prev_filter_header = match prev {
            None if hash != network.genesis_hash() => {
                return Err("the node's genesis block isn't the expected one".into())
            }
            None => GENESIS_PREV_FILTER_HEADER,
            // The node reorganized while we were catching up; carry on next round.
            Some((prev_hash, _)) if block.header.prev_hash != prev_hash => break,
            Some((_, fh)) => fh,
        };
        if !block.merkle_root_matches() {
            return Err(format!("block {next} from the node fails its Merkle root"));
        }
        let filter = block_filter(&block);
        let fh = filter_header(&filter_hash(&filter), &prev_filter_header);
        confirmed.extend(block.transactions.iter().map(Transaction::txid));
        // Disk first, so the file never falls behind what wallets have seen.
        chain
            .put(next, &block.header, &filter)
            .map_err(|e| format!("can't write the chain file: {e}"))?;
        {
            let mut idx = index.write().unwrap();
            idx.heights.insert(hash, next);
            idx.entries.push(Entry {
                header: block.header.clone(),
                hash,
                filter: filter.clone(),
                filter_header: fh,
            });
        }
        // Then tell wallets, so anything they ask for next is already served.
        send(
            stream,
            StreamMessage::Block {
                height: next,
                entry: BlockEntry {
                    header: block.header,
                    filter,
                },
                filter_header: fh,
            },
        );
        added += 1;
        if next % 1_000 == 0 {
            chain
                .flush()
                .map_err(|e| format!("can't write the chain file: {e}"))?;
            eprintln!("indexed block {next} of {node_height}");
        }
    }
    if added > 0 {
        chain
            .flush()
            .map_err(|e| format!("can't write the chain file: {e}"))?;
        eprintln!(
            "tip is now block {}",
            index.read().unwrap().entries.len() - 1
        );
    }
    Ok(confirmed)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Every transaction in the node's mempool, with its fee. The node lists them in pages, so this
/// asks until it has as many as the node counts.
async fn list_mempool(rpc: &Rpc) -> Result<HashMap<Hash32, u64>, String> {
    let mut listed = HashMap::new();
    let mut offset = 0;
    loop {
        let params = json!({ "offset": offset, "limit": MEMPOOL_PAGE });
        let resp = rpc.call("mempool", params).await?;
        let txs = resp["txs"].as_array().ok_or("node mempool has no txs")?;
        listed.extend(txs.iter().filter_map(|t| {
            let txid = hash_from_hex(t["txid"].as_str()?).ok()?;
            Some((txid, t["fee"].as_u64().unwrap_or(0)))
        }));
        offset += txs.len();
        let count = resp["count"].as_u64().unwrap_or(0);
        if txs.is_empty() || offset as u64 >= count {
            return Ok(listed);
        }
    }
}

/// Batch new mempool transactions and evict ones that left without confirming. Returns whether
/// the mempool changed.
async fn sync_mempool(
    rpc: &Rpc,
    index: &SharedIndex,
    stream: &Stream,
    confirmed: &HashSet<Hash32>,
) -> Result<bool, String> {
    let listed = list_mempool(rpc).await?;

    // Confirmed transactions leave quietly; others leave after two polls missing, so a block
    // the server hasn't indexed yet doesn't look like an eviction.
    let mut evicted = Vec::new();
    {
        let mut idx = index.write().unwrap();
        idx.mempool.retain(|txid, _| !confirmed.contains(txid));
        for (txid, m) in idx.mempool.iter_mut() {
            m.missing = if listed.contains_key(txid) {
                0
            } else {
                m.missing + 1
            };
            if m.missing >= 2 {
                evicted.push(*txid);
            }
        }
        for txid in &evicted {
            idx.mempool.remove(txid);
        }
        let live: HashSet<Hash32> = idx.mempool.keys().copied().collect();
        idx.batches
            .retain(|(_, txids)| txids.iter().any(|t| live.contains(t)));
    }
    let changed = !evicted.is_empty();
    if changed {
        send(stream, StreamMessage::Evict(evicted));
    }

    let new: Vec<(Hash32, u64)> = {
        let idx = index.read().unwrap();
        listed
            .iter()
            .filter(|(t, _)| !idx.mempool.contains_key(*t) && !confirmed.contains(*t))
            .map(|(t, f)| (*t, *f))
            .take(MAX_FETCH_PER_POLL)
            .collect()
    };
    let mut fetched = Vec::new();
    for (txid, fee) in new {
        // A transaction can confirm or leave between the listing and this call; skip it.
        if let Ok(r) = rpc
            .call("get_tx", json!({ "txid": hex::encode(txid) }))
            .await
        {
            if let Ok(raw) = hex::decode(r["raw_hex"].as_str().unwrap_or("")) {
                fetched.push((txid, raw, fee));
            }
        }
    }
    if fetched.is_empty() {
        return Ok(changed);
    }
    let batch = {
        let mut idx = index.write().unwrap();
        let last = idx.batches.last().map_or(0, |(id, _)| *id);
        let batch_id = now_ms().max(last + 1);
        let txids = fetched.iter().map(|(t, _, _)| *t).collect();
        for (txid, raw, fee) in fetched {
            idx.mempool.insert(
                txid,
                MempoolTx {
                    raw,
                    fee,
                    missing: 0,
                },
            );
        }
        idx.batches.push((batch_id, txids));
        idx.batch(batch_id)
    };
    if let Some(b) = batch {
        send(stream, StreamMessage::Mempool(b));
    }
    Ok(true)
}

fn parse_outpoint(s: &str) -> Option<electuary_xsl::types::OutPoint> {
    let mut parts = s.split(':');
    let op = electuary_xsl::types::OutPoint {
        height: parts.next()?.parse().ok()?,
        tx_index: parts.next()?.parse().ok()?,
        out_index: parts.next()?.parse().ok()?,
    };
    parts.next().is_none().then_some(op)
}

/// Pick up the node's double-spend proofs and announce new ones. The node only reports a
/// summary of each, so that's what wallets get.
async fn sync_alerts(rpc: &Rpc, index: &SharedIndex, stream: &Stream) -> Result<(), String> {
    let resp = rpc.call("dsproofs", json!({})).await?;
    let alerts: Vec<DsProofAlert> = resp
        .as_array()
        .ok_or("node dsproofs isn't a list")?
        .iter()
        .filter_map(|p| {
            Some(DsProofAlert {
                outpoint: parse_outpoint(p["outpoint"].as_str()?)?,
                original_txid: hash_from_hex(p["original_txid"].as_str()?).ok()?,
                conflicting_txid: hash_from_hex(p["conflicting_txid"].as_str()?).ok()?,
            })
        })
        .collect();
    let new: Vec<DsProofAlert> = {
        let mut idx = index.write().unwrap();
        let new = alerts
            .iter()
            .filter(|a| !idx.alerts.contains(a))
            .cloned()
            .collect();
        idx.alerts = alerts;
        new
    };
    for a in new {
        send(stream, StreamMessage::DsProofAlert(a));
    }
    Ok(())
}

/// Whether the node is older than Scruple 0.1.0 and has no `wait_tip`.
fn lacks_wait_tip(e: &RpcError) -> bool {
    matches!(e, RpcError::Node(msg) if msg.contains("unknown RPC method"))
}

/// Wait until the node's tip moves away from `tip`, or `POLL_INTERVAL` passes. Returns false if
/// the node has no `wait_tip`, after sleeping instead.
async fn wait_for_new_tip(rpc: &Rpc, tip: Hash32) -> bool {
    let params = json!({
        "tip_hash": hex::encode(tip),
        "timeout_ms": POLL_INTERVAL.as_millis() as u64,
    });
    match rpc.call("wait_tip", params).await {
        Ok(_) => true,
        Err(e) => {
            // A busy or restarting node, or a tip it no longer knows: the next poll sorts it out.
            tokio::time::sleep(POLL_INTERVAL).await;
            !lacks_wait_tip(&e)
        }
    }
}

/// Follow the node forever. Between polls, the node holds a `wait_tip` call open until a new block
/// arrives, so the server hears of it at once; the mempool is polled at least once a second.
/// Nodes before Scruple 0.1.0 are polled once a second, and asked again every ten minutes in case
/// they have been upgraded.
pub async fn follow(rpc: Rpc, index: SharedIndex, stream: Stream, mut chain: ChainFile) {
    let mut last_error = String::new();
    // When the node last turned out to have no `wait_tip`.
    let mut no_wait_tip: Option<tokio::time::Instant> = None;
    loop {
        let started = tokio::time::Instant::now();
        let result = async {
            let confirmed = sync_chain(&rpc, &index, &stream, &mut chain).await?;
            if !confirmed.is_empty() {
                let fees = {
                    let mut idx = index.write().unwrap();
                    idx.mempool.retain(|t, _| !confirmed.contains(t));
                    idx.fees = idx.estimate_fees();
                    idx.fees
                };
                send(&stream, StreamMessage::Fees(fees));
            }
            let changed = sync_mempool(&rpc, &index, &stream, &confirmed).await?;
            if changed || !confirmed.is_empty() {
                let mut idx = index.write().unwrap();
                idx.fees = idx.estimate_fees();
                idx.refresh_mempool();
            }
            sync_alerts(&rpc, &index, &stream).await
        }
        .await;
        let ok = result.is_ok();
        match result {
            Ok(()) => {
                last_error.clear();
                index.write().unwrap().last_poll = Some(std::time::Instant::now());
            }
            Err(e) => {
                index.write().unwrap().node_errors += 1;
                if e != last_error {
                    eprintln!("error: {e}");
                    last_error = e;
                }
            }
        }
        let tip = index.read().unwrap().entries.last().map(|e| e.hash);
        match tip {
            // After a failed poll, the tip may not be the node's, and waiting on it would return
            // at once.
            Some(tip) if ok && no_wait_tip.is_none_or(|t| t.elapsed() >= WAIT_TIP_RECHECK) => {
                if wait_for_new_tip(&rpc, tip).await {
                    if no_wait_tip.take().is_some() {
                        eprintln!("the node has wait_tip now, so new blocks arrive at once");
                    }
                } else {
                    if no_wait_tip.is_none() {
                        eprintln!(
                            "the node has no wait_tip (Scruple before 0.1.0), so polling once a second"
                        );
                    }
                    no_wait_tip = Some(tokio::time::Instant::now());
                }
            }
            _ => tokio::time::sleep(POLL_INTERVAL).await,
        }
        tokio::time::sleep_until(started + MIN_POLL_GAP).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::Auth;
    use axum::{routing::post, Json, Router};
    use serde_json::Value;

    /// A node with `total` unconfirmed transactions that lists at most `page` per call, or all of
    /// them whatever it's asked if `page` is `None`, as nodes did before they had pages.
    async fn node_with_mempool(total: usize, page: Option<usize>) -> Rpc {
        let answer = move |Json(req): Json<Value>| async move {
            let asked = |name: &str| req["params"][name].as_u64().unwrap() as usize;
            let (from, to) = match page {
                Some(page) => {
                    let from = asked("offset").min(total);
                    (from, total.min(from + asked("limit").min(page)))
                }
                None => (0, total),
            };
            let txs: Vec<Value> = (from..to)
                .map(|i| json!({ "txid": format!("{i:064x}"), "fee": i }))
                .collect();
            Json(json!({ "ok": true, "result": { "count": total, "txs": txs } }))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let app = Router::new().route("/", post(answer));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Rpc::new(&addr, Auth::Token("t".into()))
    }

    #[tokio::test]
    async fn the_whole_mempool_is_listed_however_the_node_pages_it() {
        for (total, page) in [
            (0, Some(1_000)),
            (1_000, Some(1_000)),
            (2_500, Some(1_000)),
            (10_001, Some(MEMPOOL_PAGE)),
            (10_001, None),
        ] {
            let listed = list_mempool(&node_with_mempool(total, page).await)
                .await
                .unwrap();
            assert_eq!(listed.len(), total, "pages of {page:?}");
            assert!(listed.values().all(|fee| *fee < total as u64));
        }
    }

    #[test]
    fn only_an_unknown_method_means_no_wait_tip() {
        let old_node = RpcError::Node("wait_tip: unknown RPC method: wait_tip".into());
        assert!(lacks_wait_tip(&old_node));
        let unknown_tip =
            RpcError::Node("wait_tip: unknown tip_hash: no such block header on this node".into());
        assert!(!lacks_wait_tip(&unknown_tip));
        assert!(!lacks_wait_tip(&RpcError::Unreachable(
            "node RPC wait_tip: timed out".into()
        )));
    }
}
