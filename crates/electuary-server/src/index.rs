//! Follows the node's best chain and keeps every block's header, filter and filter header.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::json;
use xsl_core::filter::{block_filter, filter_hash, filter_header, GENESIS_PREV_FILTER_HEADER};
use xsl_core::params::Network;
use xsl_core::types::{Block, BlockHeader};
use xsl_core::Hash32;

use crate::rpc::Rpc;

/// What the server knows about one block.
pub struct Entry {
    /// The 85-byte header.
    pub header: [u8; BlockHeader::LEN],
    /// The block hash.
    pub hash: Hash32,
    /// The serialized v1 filter.
    pub filter: Vec<u8>,
    /// The filter header.
    pub filter_header: Hash32,
}

/// The chain as the server follows it, from genesis to the tip.
pub struct Index {
    /// The network the node runs.
    pub network: Network,
    /// One entry per height.
    pub entries: Vec<Entry>,
}

pub type SharedIndex = Arc<RwLock<Index>>;

fn hash_from_hex(s: &str) -> Result<Hash32, String> {
    hex::decode(s)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| format!("bad hash from node: {s:?}"))
}

/// The node's block hash at `height`, if it has one.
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

/// Fetch and decode the node's block at `height`.
async fn node_block_at(rpc: &Rpc, height: u64) -> Result<Block, String> {
    let resp = rpc.call("get_block", json!({ "height": height })).await?;
    let raw = hex::decode(resp["raw_hex"].as_str().unwrap_or(""))
        .map_err(|e| format!("bad block hex from node: {e}"))?;
    Block::from_bytes(&raw).map_err(|e| format!("can't decode block {height}: {e}"))
}

/// Bring the index level with the node. Returns the number of blocks added.
async fn sync_once(rpc: &Rpc, index: &SharedIndex) -> Result<u64, String> {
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
    if index.read().unwrap().entries.last().map(|e| e.hash) == Some(node_tip) {
        return Ok(0);
    }

    // Roll back anything the node no longer has on its best chain.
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
        index.write().unwrap().entries.pop();
        eprintln!("reorg: dropped block {height}");
    }

    let mut added = 0;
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
            Some((prev_hash, _)) if block.header.prev_hash != prev_hash => {
                // The node reorganized while we were catching up; start again next round.
                return Ok(added);
            }
            Some((_, fh)) => fh,
        };
        if !block.merkle_root_matches() {
            return Err(format!("block {next} from the node fails its Merkle root"));
        }
        let filter = block_filter(&block);
        let entry = Entry {
            header: block.header.to_bytes(),
            hash,
            filter_header: filter_header(&filter_hash(&filter), &prev_filter_header),
            filter,
        };
        index.write().unwrap().entries.push(entry);
        added += 1;
        if next % 1_000 == 0 {
            eprintln!("indexed block {next} of {node_height}");
        }
    }
    Ok(added)
}

/// Follow the node forever, polling once a second.
pub async fn follow(rpc: Rpc, index: SharedIndex) {
    let mut last_error = String::new();
    loop {
        match sync_once(&rpc, &index).await {
            Ok(n) => {
                if n > 0 {
                    let idx = index.read().unwrap();
                    eprintln!("tip is now block {}", idx.entries.len() - 1);
                }
                last_error.clear();
            }
            Err(e) => {
                if e != last_error {
                    eprintln!("error: {e}");
                    last_error = e;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
