//! Syncing a wallet: headers, filters, cross-server checks, matching and block downloads.

use std::collections::BTreeSet;

use rand_core::RngCore;
use xsl_core::codec::read_varint;
use xsl_core::filter::{
    block_filter, filter_hash, filter_header, filter_matches_any, GENESIS_PREV_FILTER_HEADER,
};
use xsl_core::keys::MasterSeed;
use xsl_core::params::{MAX_FUTURE_BLOCK_TIME, MEDIAN_TIME_SPAN};
use xsl_core::types::{Block, BlockHeader, Transaction};
use xsl_core::Hash32;

use crate::server::{Server, ServerInfo};
use crate::state::{KeyEntry, WalletState, WalletTx};
use crate::Error;

/// How far back each sync re-checks the chain for reorgs.
pub const REORG_WINDOW: u64 = 100;
/// Headers or filters per request.
const BATCH: u64 = 2_000;

/// Settings for one sync.
pub struct SyncOptions {
    /// The current Unix time, for the future-timestamp check.
    pub now: u64,
    /// Random extra blocks downloaded for each real match, to hide which blocks the wallet
    /// wants.
    pub decoys_per_match: u32,
}

/// Progress messages, for apps to show.
#[derive(Debug, Clone)]
pub enum Progress {
    /// Comparing servers.
    Servers,
    /// Downloading headers up to a height.
    Headers { done: u64, total: u64 },
    /// Downloading filters up to a height.
    Filters { done: u64, total: u64 },
    /// Deriving keys (slow on phones).
    Keys { done: u32, total: u32 },
    /// Downloading blocks: real matches plus decoys.
    Blocks { done: usize, total: usize },
}

/// What a sync did.
#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    /// Tip height after the sync.
    pub tip_height: u64,
    /// Blocks dropped by a reorg.
    pub reorged_blocks: u64,
    /// Blocks whose filter matched the wallet.
    pub matched_blocks: usize,
    /// Decoy blocks downloaded.
    pub decoy_blocks: usize,
    /// Transactions found that the wallet didn't know.
    pub new_txs: usize,
    /// Problems worth showing that didn't stop the sync.
    pub warnings: Vec<String>,
}

/// Derive keys until the wallet has `count` of them.
fn derive_keys(
    state: &mut WalletState,
    seed: &MasterSeed,
    count: u32,
    progress: &mut impl FnMut(Progress),
) {
    let start = state.keys.len() as u32;
    for index in start..count {
        progress(Progress::Keys {
            done: index - start,
            total: count - start,
        });
        state.keys.push(KeyEntry {
            index,
            pubkey: seed.key_at(index).pubkey,
        });
    }
}

fn median(values: &[u64]) -> u64 {
    let mut v = values.to_vec();
    v.sort_unstable();
    v[v.len() / 2]
}

/// Check one server's identity and return its tip.
async fn check_server<S: Server>(server: &S, state: &WalletState) -> Result<ServerInfo, Error> {
    let info = server.info().await?;
    let network = state.network()?;
    if info.network != network.name() {
        return Err(Error::new(format!(
            "{} serves {}, not {}",
            server.label(),
            info.network,
            network.name()
        )));
    }
    if info.genesis_hash != network.genesis_hash() {
        return Err(Error::new(format!(
            "{} has the wrong genesis block",
            server.label()
        )));
    }
    Ok(info)
}

/// Download and check headers from `primary`, handling reorgs. Returns the blocks dropped.
async fn sync_headers<S: Server>(
    state: &mut WalletState,
    primary: &S,
    tip: u64,
    now: u64,
    progress: &mut impl FnMut(Progress),
) -> Result<u64, Error> {
    let ours = state.block_hashes.len() as u64;
    let start = ours.saturating_sub(REORG_WINDOW);
    if tip + 1 < start {
        return Ok(0);
    }
    let mut headers: Vec<BlockHeader> = Vec::new();
    let mut next = start;
    while next <= tip {
        progress(Progress::Headers {
            done: next,
            total: tip,
        });
        let raw = primary.headers(next, BATCH.min(tip + 1 - next)).await?;
        if raw.is_empty() || raw.len() % BlockHeader::LEN != 0 {
            return Err(Error::new(format!(
                "{} sent a bad header batch",
                primary.label()
            )));
        }
        for chunk in raw.chunks(BlockHeader::LEN) {
            headers.push(BlockHeader::from_bytes(chunk).map_err(Error::new)?);
        }
        next = start + headers.len() as u64;
    }
    headers.truncate((tip + 1 - start) as usize);

    // Link and sanity-check the headers.
    let genesis = state.network()?.genesis_hash();
    let mut prev = if start == 0 {
        None
    } else {
        Some(state.block_hashes[start as usize - 1])
    };
    let mut hashes = Vec::with_capacity(headers.len());
    for (i, h) in headers.iter().enumerate() {
        let height = start + i as u64;
        let hash = h.block_hash();
        match prev {
            None if hash != genesis => {
                return Err(Error::new("server's chain has the wrong genesis"))
            }
            Some(p) if h.prev_hash != p => {
                return Err(Error::new(if i == 0 {
                    format!(
                        "the chain changed more than {REORG_WINDOW} blocks deep; restore the wallet again to rescan"
                    )
                } else {
                    format!(
                        "{} sent headers that don't link at {height}",
                        primary.label()
                    )
                }))
            }
            _ => {}
        }
        if i >= MEDIAN_TIME_SPAN {
            let window: Vec<u64> = headers[i - MEDIAN_TIME_SPAN..i]
                .iter()
                .map(|h| h.timestamp)
                .collect();
            if h.timestamp <= median(&window) {
                return Err(Error::new(format!(
                    "block {height}'s timestamp isn't above the median of the previous {MEDIAN_TIME_SPAN}"
                )));
            }
        }
        if h.timestamp > now + MAX_FUTURE_BLOCK_TIME {
            return Err(Error::new(format!(
                "block {height} is timestamped too far in the future"
            )));
        }
        hashes.push(hash);
        prev = Some(hash);
    }

    // Find where our chain and the server's part ways.
    let fork = (0..hashes.len())
        .find(|&i| state.block_hashes.get(start as usize + i) != Some(&hashes[i]))
        .map(|i| start + i as u64);
    let mut dropped = 0;
    if let Some(fork) = fork {
        dropped = ours.saturating_sub(fork);
        state.rewind_to(fork);
        state
            .block_hashes
            .extend_from_slice(&hashes[(fork - start) as usize..]);
    }
    Ok(dropped)
}

/// Download filters up to the synced tip from `primary`.
async fn sync_filters<S: Server>(
    state: &mut WalletState,
    primary: &S,
    progress: &mut impl FnMut(Progress),
) -> Result<(), Error> {
    let tip = state.block_hashes.len() as u64;
    while (state.filters.len() as u64) < tip {
        let from = state.filters.len() as u64;
        progress(Progress::Filters {
            done: from,
            total: tip,
        });
        let raw = primary.filters(from, BATCH.min(tip - from)).await?;
        let mut pos = 0;
        let before = state.filters.len();
        while pos < raw.len() && (state.filters.len() as u64) < tip {
            let (len, used) = read_varint(&raw[pos..])
                .map_err(|e| Error::new(format!("bad filter batch: {e}")))?;
            pos += used;
            let end = pos
                .checked_add(len as usize)
                .filter(|&e| e <= raw.len())
                .ok_or_else(|| Error::new("truncated filter batch"))?;
            state.filters.push(raw[pos..end].to_vec());
            pos = end;
        }
        if state.filters.len() == before {
            return Err(Error::new(format!("{} sent no filters", primary.label())));
        }
    }
    Ok(())
}

/// Filter header at every height, recomputed from the downloaded filters.
fn filter_headers(state: &WalletState) -> Vec<Hash32> {
    let mut prev = GENESIS_PREV_FILTER_HEADER;
    state
        .filters
        .iter()
        .map(|f| {
            prev = filter_header(&filter_hash(f), &prev);
            prev
        })
        .collect()
}

/// Compare every server's chain and filter header with ours at the highest height both have.
async fn compare_servers<S: Server>(
    state: &WalletState,
    servers: &[(&S, ServerInfo)],
    report: &mut SyncReport,
) -> Result<(), Error> {
    let headers = filter_headers(state);
    let Some(our_tip) = state.tip_height() else {
        return Ok(());
    };
    let mut disagreements = Vec::new();
    for (server, info) in servers {
        let h = info.height.min(our_tip);
        let (block_hash, fheader) = match server.filter_header(h).await {
            Ok(v) => v,
            Err(e) => {
                report.warnings.push(format!("{}: {e}", server.label()));
                continue;
            }
        };
        if block_hash != state.block_hashes[h as usize] {
            report.warnings.push(format!(
                "{} is on a different chain at block {h}; it may be mid-reorg",
                server.label()
            ));
        } else if fheader != headers[h as usize] {
            disagreements.push(server.label());
        }
    }
    if !disagreements.is_empty() {
        return Err(Error::new(format!(
            "filters from {} don't match the ones this wallet checked; one of your servers is lying or broken, so the sync stopped",
            disagreements.join(", ")
        )));
    }
    Ok(())
}

/// Heights in `range` whose filter matches any of `keys`.
fn matching_heights(
    state: &WalletState,
    range: std::ops::Range<usize>,
    keys: &[Hash32],
) -> Result<Vec<u64>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for h in range {
        let key = state.block_hashes[h];
        let matched = filter_matches_any(&key, &state.filters[h], keys)
            .map_err(|e| Error::new(format!("bad filter at block {h}: {e}")))?;
        if matched {
            out.push(h as u64);
        }
    }
    Ok(out)
}

/// Download a block from a random server and check it against our header and filter.
async fn fetch_block<S: Server>(
    state: &WalletState,
    servers: &[(&S, ServerInfo)],
    height: u64,
    rng: &mut impl RngCore,
) -> Result<Block, Error> {
    let candidates: Vec<&S> = servers
        .iter()
        .filter(|(_, i)| i.height >= height)
        .map(|(s, _)| *s)
        .collect();
    if candidates.is_empty() {
        return Err(Error::new(format!("no server has block {height}")));
    }
    let server = candidates[rng.next_u32() as usize % candidates.len()];
    let raw = server.block(height).await?;
    let block = Block::from_bytes(&raw).map_err(Error::new)?;
    let h = height as usize;
    if block.header.block_hash() != state.block_hashes[h] {
        return Err(Error::new(format!(
            "{} sent the wrong block for height {height}",
            server.label()
        )));
    }
    if !block.merkle_root_matches() {
        return Err(Error::new(format!(
            "{} sent block {height} with transactions that don't match its header",
            server.label()
        )));
    }
    if block_filter(&block) != state.filters[h] {
        return Err(Error::new(format!(
            "the filter for block {height} doesn't match the block; a server is lying"
        )));
    }
    Ok(block)
}

/// Keep the transactions in `block` that pay or spend from the wallet. Returns how many were new.
fn take_wallet_txs(state: &mut WalletState, height: u64, block: &Block) -> usize {
    let ours: std::collections::HashSet<Hash32> =
        state.keys.iter().map(KeyEntry::addr_hash).collect();
    let mut added = 0;
    for (i, tx) in block.transactions.iter().enumerate() {
        let relevant = tx.outputs.iter().any(|o| ours.contains(&o.addr_hash))
            || tx.auth.iter().any(|a| ours.contains(&a.addr_hash()));
        let known = state
            .txs
            .iter()
            .any(|t| t.height == height && t.tx_index == i as u32);
        if relevant && !known {
            state.txs.push(WalletTx {
                height,
                tx_index: i as u32,
                raw: tx.to_bytes(),
            });
            added += 1;
        }
    }
    state.txs.sort_by_key(|t| (t.height, t.tx_index));
    added
}

/// Bring the wallet up to date with the servers.
///
/// Needs the seed only to derive more addresses when the gap limit requires it.
pub async fn sync<S: Server>(
    state: &mut WalletState,
    seed: &MasterSeed,
    servers: &[S],
    opts: &SyncOptions,
    rng: &mut impl RngCore,
    mut progress: impl FnMut(Progress),
) -> Result<SyncReport, Error> {
    let mut report = SyncReport::default();
    progress(Progress::Servers);
    let mut live: Vec<(&S, ServerInfo)> = Vec::new();
    for s in servers {
        match check_server(s, state).await {
            Ok(info) => live.push((s, info)),
            Err(e) => report.warnings.push(format!("{}: {e}", s.label())),
        }
    }
    let (primary, primary_info) = live
        .iter()
        .max_by_key(|(_, i)| i.height)
        .map(|(s, i)| (*s, i.clone()))
        .ok_or_else(|| {
            Error::new(format!(
                "no server could be reached: {}",
                report.warnings.join("; ")
            ))
        })?;
    if live.len() < 2 {
        report.warnings.push(
            "only one server checked; add a second, independent server to catch a lying one".into(),
        );
    }

    // Headers and filters. A reorg truncates the filters, so count them after the headers.
    report.reorged_blocks =
        sync_headers(state, primary, primary_info.height, opts.now, &mut progress).await?;
    let old_filters = state.filters.len();
    sync_filters(state, primary, &mut progress).await?;
    if state.tip_height() == Some(primary_info.height)
        && filter_headers(state).last() != Some(&primary_info.filter_header)
    {
        return Err(Error::new(format!(
            "{}'s filters don't match its own filter header",
            primary.label()
        )));
    }
    compare_servers(state, &live, &mut report).await?;

    // Match filters, download blocks, and widen the address window until it stops growing.
    let tip = state.filters.len();
    let mut scanned_keys = state.keys.len();
    let mut scanned_height = old_filters.min(tip);
    loop {
        let required = state.required_key_count();
        derive_keys(state, seed, required, &mut progress);
        let old_keys: Vec<Hash32> = state.keys[scanned_keys..]
            .iter()
            .map(KeyEntry::addr_hash)
            .collect();
        let all_keys: Vec<Hash32> = state.keys.iter().map(KeyEntry::addr_hash).collect();
        let mut matches: BTreeSet<u64> = BTreeSet::new();
        matches.extend(matching_heights(state, 0..scanned_height, &old_keys)?);
        matches.extend(matching_heights(state, scanned_height..tip, &all_keys)?);
        scanned_keys = state.keys.len();
        scanned_height = tip;

        let mut fetches: Vec<(u64, bool)> = matches.iter().map(|&h| (h, true)).collect();
        for _ in 0..matches.len() * opts.decoys_per_match as usize {
            let h = u64::from(rng.next_u32()) % tip as u64;
            if !matches.contains(&h) {
                fetches.push((h, false));
            }
        }
        // Shuffle so real and decoy downloads are interleaved.
        for i in (1..fetches.len()).rev() {
            fetches.swap(i, rng.next_u32() as usize % (i + 1));
        }
        for (n, (height, real)) in fetches.iter().enumerate() {
            progress(Progress::Blocks {
                done: n,
                total: fetches.len(),
            });
            let block = fetch_block(state, &live, *height, rng).await?;
            if *real {
                report.matched_blocks += 1;
                report.new_txs += take_wallet_txs(state, *height, &block);
            } else {
                report.decoy_blocks += 1;
            }
        }
        if state.required_key_count() as usize <= state.keys.len() {
            break;
        }
    }

    // Settle pending transactions.
    let confirmed: Vec<Transaction> = state
        .txs
        .iter()
        .filter_map(|t| Transaction::from_bytes(&t.raw).ok())
        .collect();
    let confirmed_ids: std::collections::HashSet<Hash32> =
        confirmed.iter().map(Transaction::txid).collect();
    let spent: std::collections::HashSet<_> =
        confirmed.iter().flat_map(|t| t.inputs.clone()).collect();
    state.pending.retain(|p| {
        let Ok(tx) = Transaction::from_bytes(&p.raw) else {
            return false;
        };
        if confirmed_ids.contains(&tx.txid()) {
            return false;
        }
        if tx.inputs.iter().any(|i| spent.contains(i)) {
            report.warnings.push(format!(
                "pending transaction {} can no longer confirm: its coins were spent elsewhere",
                hex::encode(tx.txid())
            ));
            return false;
        }
        true
    });
    report.tip_height = state.tip_height().unwrap_or(0);
    Ok(report)
}
