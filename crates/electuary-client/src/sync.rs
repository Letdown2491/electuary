//! Syncing a wallet: headers and filters, cross-server checks, matching, block downloads and the
//! mempool, as `docs/protocol-v1.md` sections 7 to 9 describe.

use std::collections::{BTreeSet, HashSet};

use electuary_protocol::{
    published_bundles, BatchBody, DsProofAlert, MempoolBatch, Status, PAGE_SIZE,
};
use electuary_xsl::filter::{
    block_filter, filter_hash, filter_header, filter_matches_any, mempool_filter_key, BUNDLE_SIZE,
    GENESIS_PREV_FILTER_HEADER,
};
use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::{MAX_FUTURE_BLOCK_TIME, MEDIAN_TIME_SPAN};
use electuary_xsl::pow::{next_target_bits, work_from_bits, LWMA_WINDOW, TARGET_BLOCK_TIME, U256};
use electuary_xsl::types::{Block, BlockHeader, Transaction};
use electuary_xsl::Hash32;
use futures_util::future::{join, join_all, try_join};
use futures_util::stream::{self, StreamExt, TryStreamExt};
use rand_core::RngCore;

use crate::checkpoints::{starting_checkpoint, Checkpoint};
use crate::server::{self, Server};
use crate::state::{Account, KeyEntry, Searched, WalletState, WalletTx};
use crate::Error;

/// How far back each sync re-checks the chain for reorgs.
pub const REORG_WINDOW: u64 = 100;

/// The most requests a sync has open at once. Nearly all the time a download takes is the round
/// trip, so a few at a time is far quicker than one by one. It's below the 10 blocks a second
/// that servers up to 0.2.0 allow each client (later ones allow 50), so when a server says to
/// slow down and every request pauses for a second, they can all go through afterwards.
pub const MAX_REQUESTS: usize = 8;

/// Settings for one sync.
pub struct SyncOptions {
    /// The current Unix time, for the future-timestamp check.
    pub now: u64,
    /// Random extra blocks downloaded for each real match, to hide which blocks the wallet
    /// wants.
    pub decoys_per_match: u32,
    /// Blocks the chain must pass through: [`crate::checkpoints::release_checkpoints`] for the wallet's network.
    pub checkpoints: Vec<Checkpoint>,
    /// How many recent blocks to keep hashes and filters for, normally [`KEEP_BLOCKS`]. Older
    /// ones are dropped once they've been searched, which stops the wallet's file growing.
    pub keep_blocks: u64,
    /// Addresses to derive beyond the ones the gap limit needs, whenever there's a seed. Half of
    /// them are for receiving, and each lets a wallet that syncs without its seed be paid once
    /// more before it needs it. 0 for a wallet that always has its seed.
    pub spare_keys: u32,
}

/// A good value for [`SyncOptions::keep_blocks`]: about five weeks, which take 700 KB saved.
pub const KEEP_BLOCKS: u64 = 10_000;

/// Progress messages, for apps to show.
#[derive(Debug, Clone)]
pub enum Progress {
    /// Comparing servers.
    Servers,
    /// Downloading headers and filters up to a height.
    Headers { done: u64, total: u64 },
    /// Deriving keys (slow on phones).
    Keys { done: u32, total: u32 },
    /// Downloading blocks: real matches plus decoys.
    Blocks { done: usize, total: usize },
    /// Checking unconfirmed transactions.
    Mempool,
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
    /// Unconfirmed transactions involving the wallet.
    pub unconfirmed_txs: usize,
    /// Whether the wallet needs more addresses than it has, and had no seed to derive them. It
    /// may miss payments until it syncs with one.
    pub needs_seed: bool,
    /// Labels of the servers whose chain and filters are the ones this wallet now holds. With
    /// fewer than two, nothing double-checked the answers.
    pub agreed: Vec<String>,
    /// Problems worth showing that didn't stop the sync.
    pub warnings: Vec<String>,
}

/// The highest tip a real chain could have reached by `now`: twice one block per target time
/// since genesis, plus a margin. Difficulty keeps the real average close to the target, so only a
/// made-up chain gets past this, and without the cap a server could make a wallet download fake
/// headers until it ran out of memory.
fn max_plausible_height(network: electuary_xsl::params::Network, now: u64) -> u64 {
    let genesis = network.genesis_block().header.timestamp;
    now.saturating_sub(genesis) / TARGET_BLOCK_TIME * 2 + 10_000
}

/// A server that passed the identity check, with its status.
struct Live<'a, S> {
    server: &'a S,
    status: Status,
}

/// Derive keys until the wallet has `count` of them. The next sync looks for the new ones in
/// every block.
pub fn derive_keys(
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

/// One slice of the chain, as servers publish it.
#[derive(Clone, Copy)]
enum Slice {
    /// The headers and filters of 1,000 blocks.
    Bundle(u64),
    /// Up to 100 blocks.
    Page(u64),
}

/// The slices covering heights `start..=tip`, in height order: whole bundles where they're
/// published and start on a bundle boundary, pages everywhere else.
fn slices(start: u64, tip: u64) -> Vec<Slice> {
    let bundles = published_bundles(tip);
    let mut out = Vec::new();
    let mut next = start;
    while next <= tip {
        if next.is_multiple_of(BUNDLE_SIZE) && next / BUNDLE_SIZE < bundles {
            out.push(Slice::Bundle(next / BUNDLE_SIZE));
            next += BUNDLE_SIZE;
        } else {
            let page = next / PAGE_SIZE;
            out.push(Slice::Page(page));
            next = (page + 1) * PAGE_SIZE;
        }
    }
    out
}

/// Headers and filters for heights `start..=tip` from `primary`. Several slices download at
/// once, but they're always asked for in height order, so every wallet's sync looks the same.
async fn fetch_chain<S: Server>(
    primary: &S,
    start: u64,
    tip: u64,
    progress: &mut impl FnMut(Progress),
) -> Result<Vec<(BlockHeader, Vec<u8>)>, Error> {
    let mut out: Vec<(BlockHeader, Vec<u8>)> = Vec::new();
    progress(Progress::Headers {
        done: start,
        total: tip,
    });
    // A bundle takes two requests, so half as many slices as requests.
    let mut downloads = stream::iter(slices(start, tip))
        .map(|slice| async move {
            match slice {
                Slice::Bundle(i) => {
                    let (headers, filters) = try_join(
                        server::header_bundle(primary, i),
                        server::filter_bundle(primary, i),
                    )
                    .await?;
                    Ok::<_, Error>((slice, headers.into_iter().zip(filters).collect()))
                }
                Slice::Page(p) => {
                    let page = server::page(primary, p).await?;
                    let entries = page.entries.into_iter().map(|e| (e.header, e.filter));
                    Ok((slice, entries.collect::<Vec<_>>()))
                }
            }
        })
        .buffered(MAX_REQUESTS / 2);
    while let Some((slice, entries)) = downloads.try_next().await? {
        let next = start + out.len() as u64;
        if let Slice::Page(p) = slice {
            // The last page only has to reach the tip; the others must be full.
            let end = ((p + 1) * PAGE_SIZE - 1).min(tip);
            let has = p * PAGE_SIZE + entries.len() as u64;
            if has <= end {
                return Err(Error::new(format!(
                    "{} sent page {p} without block {}",
                    primary.label(),
                    has.max(next)
                )));
            }
            out.extend(entries.into_iter().skip((next - p * PAGE_SIZE) as usize));
        } else {
            out.extend(entries);
        }
        progress(Progress::Headers {
            done: (start + out.len() as u64).min(tip),
            total: tip,
        });
    }
    out.truncate((tip + 1 - start) as usize);
    Ok(out)
}

/// What the first header being checked must follow.
#[derive(Clone, Copy)]
enum Link {
    /// It's the genesis block.
    Genesis,
    /// It follows this block.
    After(Hash32),
    /// Nothing known: a checkpoint further along ties the headers down.
    Checkpoint,
}

/// What the header at `start` must follow, from the wallet's chain.
fn link_for(state: &WalletState, start: u64) -> Result<Link, Error> {
    match start.checked_sub(1) {
        None => Ok(Link::Genesis),
        Some(h) => state
            .hash_at(h)
            .map(Link::After)
            .ok_or_else(|| Error::new(format!("the wallet doesn't hold block {h}"))),
    }
}

/// Check that `headers` (from height `start`) follow `link` and each other, pass through every
/// checkpoint, and follow Scruple's timestamp and difficulty rules.
fn check_headers(
    state: &WalletState,
    primary: &str,
    start: u64,
    headers: &[BlockHeader],
    link: Link,
    opts: &SyncOptions,
) -> Result<Vec<Hash32>, Error> {
    let network = state.network()?;
    let now = opts.now;
    let mut hashes = Vec::with_capacity(headers.len());
    for (i, h) in headers.iter().enumerate() {
        let height = start + i as u64;
        let hash = h.block_hash();
        let prev = if i == 0 {
            link
        } else {
            Link::After(hashes[i - 1])
        };
        match prev {
            Link::Genesis if hash != network.genesis_hash() => {
                return Err(Error::new("the server's chain has the wrong genesis"))
            }
            Link::After(p) if h.prev_hash != p => {
                return Err(Error::new(if i == 0 {
                    format!(
                        "the chain changed more than {REORG_WINDOW} blocks deep; restore the wallet again to rescan"
                    )
                } else {
                    format!("{primary} sent headers that don't link at {height}")
                }))
            }
            _ => {}
        }
        if let Some(cp) = opts.checkpoints.iter().find(|c| c.height == height) {
            if cp.block_hash != hash {
                return Err(Error::new(format!(
                    "{primary}'s chain doesn't pass through this release's checkpoint at block {height}"
                )));
            }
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
        // Difficulty needs the previous 61 headers, or all of them near genesis. Later syncs
        // fetch from 100 blocks back, so blocks near the start were checked by an earlier one.
        if height > 0 && (start == 0 || i > LWMA_WINDOW) {
            let recent = &headers[i.saturating_sub(LWMA_WINDOW + 1)..i];
            if h.target_bits != next_target_bits(network, recent) {
                return Err(Error::new(format!(
                    "block {height} has the wrong difficulty; {primary} may be serving a fake chain"
                )));
            }
        }
        hashes.push(hash);
    }
    if matches!(link, Link::Checkpoint)
        && !opts
            .checkpoints
            .iter()
            .any(|c| c.height >= start && c.height < start + hashes.len() as u64)
    {
        return Err(Error::new(
            "headers checked with no checkpoint to tie them down",
        ));
    }
    Ok(hashes)
}

/// What [`sync_chain`] did.
struct ChainSync {
    /// Blocks dropped by a reorg.
    dropped: u64,
    /// Height up to which the wallet's chain is unchanged.
    unchanged: usize,
    /// Height of the first header in `headers`.
    start: u64,
    /// The primary's headers from `start` to its tip, all checked.
    headers: Vec<BlockHeader>,
}

/// Download and check headers and filters from `primary`, handling reorgs.
async fn sync_chain<S: Server>(
    state: &mut WalletState,
    primary: &S,
    tip: u64,
    opts: &SyncOptions,
    rng: &mut impl RngCore,
    progress: &mut impl FnMut(Progress),
) -> Result<ChainSync, Error> {
    // Older states could hold filters for fewer blocks than headers; resync those blocks.
    if state.filters.len() < state.block_hashes.len() {
        state.rewind_to(state.base() + state.filters.len() as u64);
    }
    // A first sync with a birthday starts at a checkpoint below it. The difficulty check needs
    // the blocks just before the checkpoint too, so fetch those and check that they lead to it.
    let mut anchor = None;
    if state.block_hashes.is_empty() && state.anchor.is_none() {
        if let Some(birthday) = state.birthday {
            anchor = starting_checkpoint(&opts.checkpoints, birthday, tip, rng);
        }
    }
    let ours = state.next_height();
    let mut start = ours.saturating_sub(REORG_WINDOW).max(state.base());
    let mut link = link_for(state, start)?;
    let mut context = 0;
    if let Some(cp) = anchor {
        let from = cp.height.saturating_sub(LWMA_WINDOW as u64 + 1);
        context = (cp.height + 1 - from) as usize;
        link = if from == 0 {
            Link::Genesis
        } else {
            Link::Checkpoint
        };
        start = from;
    }
    let mut done = ChainSync {
        dropped: 0,
        unchanged: ours as usize,
        start,
        headers: Vec::new(),
    };
    if tip + 1 < start {
        return Ok(done);
    }
    let mut fetched = fetch_chain(primary, start, tip, progress).await?;
    let headers: Vec<BlockHeader> = fetched.iter().map(|(h, _)| h.clone()).collect();
    let mut hashes = check_headers(state, &primary.label(), start, &headers, link, opts)?;
    let mut headers = headers;
    if let Some(cp) = anchor {
        // Keep only what follows the checkpoint.
        fetched.drain(..context);
        hashes.drain(..context);
        headers.drain(..context);
        state.anchor = Some(cp);
        start = cp.height + 1;
        done.start = start;
        done.unchanged = start as usize;
    }

    // Find where our chain and the server's part ways.
    let fork = (0..hashes.len())
        .find(|&i| state.hash_at(start + i as u64) != Some(hashes[i]))
        .map(|i| start + i as u64);
    done.headers = headers;
    let Some(fork) = fork else {
        return Ok(done);
    };
    done.dropped = ours.saturating_sub(fork);
    done.unchanged = fork as usize;
    state.rewind_to(fork);
    let from = (fork - start) as usize;
    state.block_hashes.extend_from_slice(&hashes[from..]);
    state
        .filters
        .extend(fetched.into_iter().skip(from).map(|(_, f)| f));
    Ok(done)
}

/// Total work of `headers`, as Scruple counts it.
fn chain_work(headers: &[BlockHeader]) -> U256 {
    headers.iter().fold(U256::ZERO, |sum, h| {
        sum.saturating_add(work_from_bits(h.target_bits).unwrap_or(U256::ONE))
    })
}

/// Whether every server's tip is the wallet's own, with the same filters behind it.
fn is_current<S>(state: &WalletState, live: &[Live<'_, S>]) -> bool {
    let (Some(height), Some(hash)) = (state.tip_height(), state.block_hashes.last()) else {
        return false;
    };
    let filters = filter_headers(state).last().copied();
    live.iter().all(|l| {
        let tip = &l.status.tip;
        tip.height == height && tip.block_hash == *hash && Some(tip.filter_header) == filters
    })
}

/// Drop the oldest blocks' hashes and filters, keeping about `keep` of them. They're only needed
/// to look for addresses the wallet didn't know of when it searched them. The gap limit means a
/// single device never hands out such an address, and `keep` leaves weeks for two devices that
/// share a phrase to hear of each other's payments.
fn prune(state: &mut WalletState, keep: u64) {
    // A reorg check needs the last 100, and the difficulty check 61 before them.
    let keep = keep.max(2 * REORG_WINDOW);
    let held = state.block_hashes.len() as u64;
    // A margin, so that it isn't done for every new block.
    if held <= keep.saturating_add(keep / 5) {
        return;
    }
    let drop = (held - keep) as usize;
    let anchor = Checkpoint {
        height: state.base() + drop as u64 - 1,
        block_hash: state.block_hashes[drop - 1],
        filter_header: filter_headers(state)[drop - 1],
    };
    state.block_hashes.drain(..drop);
    state.filters.drain(..drop);
    state.anchor = Some(anchor);
}

/// Look for a server on a different chain with more work than the one just synced from the
/// primary. Returns its position in `live`. Only forks within the re-checked window count;
/// deeper ones would need a fresh restore anyway.
async fn heavier_chain<S: Server>(
    state: &WalletState,
    live: &[Live<'_, S>],
    synced: &ChainSync,
    opts: &SyncOptions,
    report: &mut SyncReport,
) -> Result<Option<usize>, Error> {
    let Some(our_tip) = state.tip_height() else {
        return Ok(None);
    };
    let start = synced.start;
    if synced.headers.is_empty() {
        return Ok(None);
    }
    for (n, l) in live.iter().enumerate() {
        let (s, tip) = (l.server, l.status.tip.height);
        if tip > our_tip || tip < start || state.hash_at(tip) == Some(l.status.tip.block_hash) {
            continue;
        }
        // Find the first height where its chain leaves ours.
        let differs = |h: u64| async move {
            server::filter_header(s, h)
                .await
                .map(|(hash, _)| Some(hash) != state.hash_at(h))
        };
        let checked: Result<Option<u64>, Error> = async {
            if differs(start).await? {
                return Ok(None);
            }
            let (mut low, mut high) = (start + 1, tip);
            while low < high {
                let mid = low + (high - low) / 2;
                if differs(mid).await? {
                    high = mid;
                } else {
                    low = mid + 1;
                }
            }
            Ok(Some(low))
        }
        .await;
        let fork = match checked {
            Ok(Some(f)) => f,
            Ok(None) => {
                report.warnings.push(format!(
                    "{} is on a chain that split more than {REORG_WINDOW} blocks ago; ignoring it",
                    s.label()
                ));
                continue;
            }
            Err(e) => {
                report.warnings.push(e.to_string());
                continue;
            }
        };
        // Check its branch as carefully as our own, then compare the work since the split.
        let shared = (fork - start) as usize;
        let theirs: Result<Vec<BlockHeader>, Error> = async {
            let branch = fetch_chain(s, fork, tip, &mut |_| {}).await?;
            let mut combined = synced.headers[..shared].to_vec();
            combined.extend(branch.into_iter().map(|(h, _)| h));
            check_headers(
                state,
                &s.label(),
                start,
                &combined,
                link_for(state, start)?,
                opts,
            )?;
            Ok(combined.split_off(shared))
        }
        .await;
        match theirs {
            Ok(theirs) if chain_work(&theirs) > chain_work(&synced.headers[shared..]) => {
                return Ok(Some(n))
            }
            Ok(_) => {}
            Err(e) => report.warnings.push(e.to_string()),
        }
    }
    Ok(None)
}

/// The filter header just before the wallet's first block.
fn base_filter_header(state: &WalletState) -> Hash32 {
    state
        .anchor
        .map_or(GENESIS_PREV_FILTER_HEADER, |a| a.filter_header)
}

/// Filter header at every height the wallet holds (index 0 is [`WalletState::base`]),
/// recomputed from the downloaded filters.
fn filter_headers(state: &WalletState) -> Vec<Hash32> {
    let mut prev = base_filter_header(state);
    state
        .filters
        .iter()
        .map(|f| {
            prev = filter_header(&filter_hash(f), &prev);
            prev
        })
        .collect()
}

/// Download the block with `hash` from the first server that sends a valid one: right hash,
/// matching Merkle root.
async fn download_verified<S: Server>(
    servers: &[&S],
    hash: &Hash32,
    height: u64,
) -> Result<Block, Error> {
    let mut errors = Vec::new();
    for s in servers {
        match server::block(*s, hash).await {
            Ok(raw) => match Block::from_bytes(&raw) {
                Ok(b) if b.header.block_hash() == *hash && b.merkle_root_matches() => return Ok(b),
                _ => errors.push(format!("{} sent a bad block {height}", s.label())),
            },
            Err(e) => errors.push(e.to_string()),
        }
    }
    Err(Error::new(format!(
        "couldn't download block {height}: {}",
        errors.join("; ")
    )))
}

/// A server's filter header disagrees with ours at `height`. Find the first block where they
/// part, download it, and work out who is right. Returns `Ok(())` when the other server is wrong.
async fn settle_disagreement<S: Server>(
    state: &WalletState,
    ours: &[Hash32],
    primary: &S,
    other: &S,
    mut height: u64,
) -> Result<(), Error> {
    // Invariant: the headers differ at `height`. Bisect for the first height where they do.
    let base = state.base();
    let ours_at = |h: u64| ours[(h - base) as usize];
    let mut low = base;
    while low < height {
        let mid = low + (height - low) / 2;
        let (hash, theirs) = server::filter_header(other, mid).await?;
        if Some(hash) != state.hash_at(mid) {
            return Err(Error::new(format!(
                "{} changed chains while being checked",
                other.label()
            )));
        }
        if theirs == ours_at(mid) {
            low = mid + 1;
        } else {
            height = mid;
        }
    }
    let hash = state.hash_at(height).expect("held");
    let block = download_verified(&[other, primary], &hash, height).await?;
    let prev = if height == base {
        base_filter_header(state)
    } else {
        ours_at(height - 1)
    };
    if filter_header(&filter_hash(&block_filter(&block)), &prev) == ours_at(height) {
        Ok(())
    } else {
        Err(Error::new(format!(
            "{}'s filter for block {height} doesn't match the block; it's lying or broken, so the sync stopped",
            primary.label()
        )))
    }
}

/// Compare every other server's filter headers with ours: at the highest height both have, and
/// at every checkpoint. A server found to be wrong is dropped with a warning; if our primary is
/// the one that's wrong, the sync stops.
async fn compare_servers<'a, S: Server>(
    state: &WalletState,
    primary: &S,
    servers: Vec<Live<'a, S>>,
    report: &mut SyncReport,
) -> Result<Vec<Live<'a, S>>, Error> {
    let Some(our_tip) = state.tip_height() else {
        return Ok(servers);
    };
    let ours = filter_headers(state);
    let base = state.base();
    let mut kept = Vec::new();
    for live in servers {
        let s = live.server;
        if std::ptr::eq(s, primary) {
            report.agreed.push(s.label());
            kept.push(live);
            continue;
        }
        let h = live.status.tip.height.min(our_tip);
        if h < base {
            // It's behind where this wallet starts; there's nothing to compare yet.
            kept.push(live);
            continue;
        }
        let mut first_bad = None;
        match server::filter_header(s, h).await {
            Ok((hash, _)) if Some(hash) != state.hash_at(h) => {
                report.warnings.push(format!(
                    "{} is on a different chain at block {h}; it may be mid-reorg",
                    s.label()
                ));
                continue;
            }
            Ok((_, fh)) if fh != ours[(h - base) as usize] => first_bad = Some(h),
            Ok(_) => {}
            Err(e) => {
                report.warnings.push(e.to_string());
                continue;
            }
        }
        match server::checkpoints(s).await {
            Ok(cps) => {
                for (n, cp) in cps.iter().enumerate() {
                    let at = (n as u64 + 1) * BUNDLE_SIZE - 1;
                    if at >= base && at <= h && *cp != ours[(at - base) as usize] {
                        first_bad = Some(first_bad.map_or(at, |b: u64| b.min(at)));
                        break;
                    }
                }
            }
            Err(e) => report.warnings.push(e.to_string()),
        }
        match first_bad {
            None => {
                report.agreed.push(s.label());
                kept.push(live);
            }
            Some(at) => {
                settle_disagreement(state, &ours, primary, s, at).await?;
                report.warnings.push(format!(
                    "{} serves filters that don't match the blocks; it's lying or broken, so this wallet stopped using it",
                    s.label()
                ));
            }
        }
    }
    Ok(kept)
}

/// What [`check_server`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerCheck {
    /// The server's newest block.
    pub tip_height: u64,
    /// Whether it agrees with the wallet about the chain and its filters. `None` if they hold no
    /// blocks in common yet, so there's nothing to compare.
    pub agrees: Option<bool>,
}

/// Check a server before the wallet starts using it: that it answers, serves the wallet's
/// network, and agrees with what the wallet already holds. Reveals nothing about the wallet but
/// roughly how recently it synced.
pub async fn check_server<S: Server>(state: &WalletState, s: &S) -> Result<ServerCheck, Error> {
    let status = server::status(s).await?;
    if status.genesis_hash != state.network()?.genesis_hash() {
        return Err(Error::new(format!(
            "{} serves a different network",
            s.label()
        )));
    }
    let tip_height = status.tip.height;
    // The newest blocks can differ between honest servers, so look a little below them. A filter
    // header covers every filter before it.
    let common = state.tip_height().unwrap_or(0).min(tip_height);
    let agrees = match common.checked_sub(SETTLED).filter(|&h| h >= state.base()) {
        Some(h) => {
            let ours = filter_headers(state)[(h - state.base()) as usize];
            let (hash, theirs) = server::filter_header(s, h).await?;
            Some(state.hash_at(h) == Some(hash) && theirs == ours)
        }
        None => None,
    };
    Ok(ServerCheck { tip_height, agrees })
}

/// Blocks this far below the tip are unlikely to be replaced.
const SETTLED: u64 = 6;

/// Heights in `range` whose filter matches any of `keys`.
fn matching_heights(
    state: &WalletState,
    range: std::ops::Range<u64>,
    keys: &[Hash32],
) -> Result<Vec<u64>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for h in range.start.max(state.base())..range.end {
        let (Some(key), Some(filter)) = (state.hash_at(h), state.filter_at(h)) else {
            break;
        };
        let matched = filter_matches_any(&key, filter, keys)
            .map_err(|e| Error::new(format!("bad filter at block {h}: {e}")))?;
        if matched {
            out.push(h);
        }
    }
    Ok(out)
}

/// Pick one of `servers` at random.
fn pick<'a, S>(servers: &[&'a S], rng: &mut impl RngCore) -> &'a S {
    servers[rng.next_u32() as usize % servers.len()]
}

/// Pick a random server that has the block at `height`.
fn pick_for<'a, S>(
    servers: &[Live<'a, S>],
    height: u64,
    rng: &mut impl RngCore,
) -> Result<&'a S, Error> {
    let candidates: Vec<&S> = servers
        .iter()
        .filter(|l| l.status.tip.height >= height)
        .map(|l| l.server)
        .collect();
    if candidates.is_empty() {
        return Err(Error::new(format!("no server has block {height}")));
    }
    Ok(pick(&candidates, rng))
}

/// Whether `tx` pays or spends from any of `ours`.
fn involves(tx: &Transaction, ours: &HashSet<Hash32>) -> bool {
    tx.outputs.iter().any(|o| ours.contains(&o.addr_hash))
        || tx.auth.iter().any(|a| ours.contains(&a.addr_hash()))
}

/// The transactions in `block` that pay or spend from `ours`, every address the wallet owns.
fn wallet_txs(ours: &HashSet<Hash32>, height: u64, block: &Block) -> Vec<WalletTx> {
    (0..)
        .zip(&block.transactions)
        .filter(|(_, tx)| involves(tx, ours))
        .map(|(tx_index, tx)| WalletTx {
            height,
            tx_index,
            time: Some(block.header.timestamp),
            raw: tx.to_bytes(),
        })
        .collect()
}

/// Add `found` to the wallet's transactions, in chain order. Returns how many were new.
fn keep_txs(state: &mut WalletState, found: Vec<WalletTx>) -> usize {
    let mut added = 0;
    for tx in found {
        let at = (tx.height, tx.tx_index);
        if let Err(i) = state
            .txs
            .binary_search_by_key(&at, |t| (t.height, t.tx_index))
        {
            state.txs.insert(i, tx);
            added += 1;
        }
    }
    added
}

/// Download everything in the wallet's list of blocks, and keep the transactions that concern
/// it. Each block leaves the list as soon as it's dealt with, so nothing is lost or repeated if
/// the sync stops partway.
async fn download_blocks<S: Server>(
    state: &mut WalletState,
    live: &[Live<'_, S>],
    rng: &mut impl RngCore,
    report: &mut SyncReport,
    progress: &mut impl FnMut(Progress, Option<&WalletState>),
) -> Result<(), Error> {
    if state.downloads.is_empty() {
        return Ok(());
    }
    let mut picked = Vec::with_capacity(state.downloads.len());
    for &(height, real) in &state.downloads {
        let hash = state
            .hash_at(height)
            .ok_or_else(|| Error::new(format!("the wallet doesn't hold block {height}")))?;
        picked.push((height, real, hash, pick_for(live, height, rng)?));
    }
    let total = picked.len();
    progress(Progress::Blocks { done: 0, total }, Some(state));
    // Built once: keys are only derived between downloads, and a vault can have 20,000 addresses.
    let ours = state.followed();
    // Collected before any is polled: a closure kept in the stream would stop the sync from being
    // `Send`, and apps with threads need it to be.
    let requests: Vec<_> = picked
        .into_iter()
        .map(|(height, real, hash, server)| async move {
            let block = download_verified(&[server], &hash, height).await?;
            Ok::<_, Error>((height, real, block))
        })
        .collect();
    let mut downloads = stream::iter(requests).buffer_unordered(MAX_REQUESTS);
    let mut done = 0;
    while let Some((height, real, block)) = downloads.try_next().await? {
        if Some(block_filter(&block).as_slice()) != state.filter_at(height) {
            // The block is right, as its hash shows, so the filter we hold is wrong. Drop it, and
            // what follows, so the next sync fetches it again.
            state.rewind_to(height);
            return Err(Error::new(format!(
                "the filter for block {height} doesn't match the block; a server is lying"
            )));
        }
        // Only a real match is searched; a decoy's contents are never looked at.
        if real {
            report.matched_blocks += 1;
            report.new_txs += keep_txs(state, wallet_txs(&ours, height, &block));
        } else {
            report.decoy_blocks += 1;
        }
        if let Some(i) = state.downloads.iter().position(|d| *d == (height, real)) {
            state.downloads.remove(i);
        }
        done += 1;
        progress(Progress::Blocks { done, total }, Some(state));
    }
    Ok(())
}

/// More grains than there will be for centuries.
const IMPOSSIBLE: u64 = 1 << 53;

/// Read a transaction from a mempool, if it involves any of `ours`. Nothing proves that these are
/// real, so one that moves an impossible number of coins is left out. It could only come from a
/// lying server, and would break the sums that balances and history are made of.
fn unconfirmed_tx(raw: &[u8], ours: &HashSet<Hash32>) -> Option<Transaction> {
    let tx = Transaction::from_bytes(raw).ok()?;
    let total = tx
        .outputs
        .iter()
        .fold(0u64, |sum, o| sum.saturating_add(o.amount));
    (total < IMPOSSIBLE && involves(&tx, ours)).then_some(tx)
}

/// Find the wallet's unconfirmed transactions in `primary`'s mempool. Batches sent as filters
/// are downloaded only when they match, from a random server, along with decoy batches.
async fn scan_mempool<S: Server>(
    state: &WalletState,
    primary: &S,
    servers: &[Live<'_, S>],
    decoys_per_match: u32,
    rng: &mut impl RngCore,
) -> Result<Vec<Vec<u8>>, Error> {
    let keys: Vec<Hash32> = state.watched().into_iter().collect();
    let ours = state.all_owned();
    let batches = server::mempool(primary).await?;
    let mut found = Vec::new();
    let mut fetch: Vec<(u64, bool)> = Vec::new();
    let mut filtered = Vec::new();
    for b in &batches {
        match &b.body {
            BatchBody::Full(txs) => found.extend(txs.iter().cloned()),
            BatchBody::Filter { filter, .. } => {
                filtered.push(b.batch_id);
                let key = mempool_filter_key(b.batch_id);
                if filter_matches_any(&key, filter, &keys).map_err(|e| {
                    Error::new(format!(
                        "{} sent a bad mempool filter: {e}",
                        primary.label()
                    ))
                })? {
                    fetch.push((b.batch_id, true));
                }
            }
        }
    }
    let real = fetch.len();
    for _ in 0..real * decoys_per_match as usize {
        let id = filtered[rng.next_u32() as usize % filtered.len()];
        if !fetch.iter().any(|(f, _)| *f == id) {
            fetch.push((id, false));
        }
    }
    for i in (1..fetch.len()).rev() {
        fetch.swap(i, rng.next_u32() as usize % (i + 1));
    }
    let all: Vec<&S> = servers.iter().map(|l| l.server).collect();
    for (id, is_real) in fetch {
        // Batches can confirm between the listing and the download; that's not an error.
        if let Ok(txs) = server::mempool_batch(pick(&all, rng), id).await {
            if is_real {
                found.extend(txs);
            }
        }
    }
    let confirmed: HashSet<Hash32> = state
        .txs
        .iter()
        .filter_map(|t| Transaction::from_bytes(&t.raw).ok())
        .map(|t| t.txid())
        .collect();
    let mut seen = HashSet::new();
    Ok(found
        .into_iter()
        .filter(|raw| {
            unconfirmed_tx(raw, &ours).is_some_and(|tx| {
                let txid = tx.txid();
                !confirmed.contains(&txid) && seen.insert(txid)
            })
        })
        .collect())
}

/// Bring the wallet up to date with the servers.
///
/// Needs the seed only to derive more addresses when the gap limit requires it. Without one it
/// looks for the addresses the wallet has already derived, so an app can sync in the background
/// while the seed stays locked away. The next sync with a seed looks for the rest.
///
/// `progress` is also given the wallet whenever it holds work worth saving, so that a long sync
/// can survive the app being killed.
///
/// If it fails, or the future is dropped to cancel it, `state` is still good: save it, and the
/// next sync carries on from there. New headers and filters are added only once every server's
/// answers have been compared.
pub async fn sync<S: Server>(
    state: &mut WalletState,
    seed: Option<&MasterSeed>,
    servers: &[S],
    opts: &SyncOptions,
    rng: &mut impl RngCore,
    mut progress: impl FnMut(Progress, Option<&WalletState>),
) -> Result<SyncReport, Error> {
    let mut report = SyncReport::default();
    progress(Progress::Servers, None);
    let genesis = state.network()?.genesis_hash();
    let mut live: Vec<Live<'_, S>> = Vec::new();
    // All at once, so that one that's down holds nothing else up.
    let statuses = join_all(servers.iter().map(|s| server::status(s))).await;
    for (s, status) in servers.iter().zip(statuses) {
        match status {
            Ok(status) if status.genesis_hash != genesis => report
                .warnings
                .push(format!("{} serves a different network", s.label())),
            Ok(status) if status.tip.height > max_plausible_height(state.network()?, opts.now) => {
                report.warnings.push(format!(
                    "{} claims a chain far longer than could exist by now; ignoring it",
                    s.label()
                ))
            }
            Ok(status) => live.push(Live { server: s, status }),
            Err(e) => report.warnings.push(e.to_string()),
        }
    }
    // The highest server is the primary to start with; on a tie, the last one listed.
    let (mut primary, mut primary_status) = live
        .iter()
        .max_by_key(|l| l.status.tip.height)
        .map(|l| (l.server, l.status.clone()))
        .ok_or_else(|| {
            Error::new(format!(
                "no server could be reached: {}",
                report.warnings.join("; ")
            ))
        })?;
    let tip = primary_status.tip.height;
    let held = state.next_height() as usize;
    let mut checked = state.clone();
    if checked.searched.is_none() {
        // Versions up to 0.2.0 didn't record this, and only kept finished syncs.
        checked.searched = Some(Searched {
            height: held as u64,
            keys: state.keys.len() as u32,
        });
        // They could miss payments to a vault when its address window grew, so look again.
        for wv in &mut checked.vaults {
            (wv.scanned, wv.searched) = (false, 0);
        }
    }
    let chain = &mut checked;
    let (from, live) = if is_current(chain, &live) {
        // Every server is where the wallet already is. A filter header covers all the filters
        // before it, so there's nothing left to compare either.
        report.agreed = live.iter().map(|l| l.server.label()).collect();
        (tip.saturating_sub(REORG_WINDOW), live)
    } else {
        let synced = sync_chain(chain, primary, tip, opts, rng, &mut |p| progress(p, None)).await?;
        let mut unchanged = synced.unchanged;
        // A lower server can still be on the chain with more work; if so, follow it instead.
        if let Some(n) = heavier_chain(chain, &live, &synced, opts, &mut report).await? {
            report.warnings.push(format!(
                "following {}: its chain has more work than {}'s",
                live[n].server.label(),
                primary.label()
            ));
            primary = live[n].server;
            primary_status = live[n].status.clone();
            let again = sync_chain(
                chain,
                primary,
                primary_status.tip.height,
                opts,
                rng,
                &mut |p| progress(p, None),
            )
            .await?;
            unchanged = unchanged.min(again.unchanged);
        }
        // Count only blocks the wallet held before this sync, not ones it took and then replaced.
        report.reorged_blocks = held.saturating_sub(unchanged) as u64;
        if chain.block_hashes.last() != Some(&primary_status.tip.block_hash)
            || filter_headers(chain).last() != Some(&primary_status.tip.filter_header)
        {
            return Err(Error::new(format!(
                "{}'s headers or filters don't match its own status",
                primary.label()
            )));
        }
        let live = compare_servers(chain, primary, live, &mut report).await?;
        (synced.start, live)
    };
    *state = checked;
    progress(
        Progress::Headers {
            done: primary_status.tip.height,
            total: primary_status.tip.height,
        },
        Some(state),
    );

    // Finish what an interrupted sync left, then match filters, download blocks, and widen the
    // address window until it stops growing. `searched` and `downloads` change together, so
    // between them they always account for every block the wallet holds.
    download_blocks(state, &live, rng, &mut report, &mut progress).await?;
    let base = state.base();
    let tip = state.next_height();
    let mut searched = state.searched.expect("set before the chain was synced");
    searched.height = searched.height.clamp(base, tip);
    // Addresses already looked for up to that height: the wallet's keys and its vaults'
    // addresses. Newly imported vaults are looked for from the start.
    let mut scanned: HashSet<Hash32> = state
        .keys
        .iter()
        .take(searched.keys as usize)
        .map(KeyEntry::addr_hash)
        .collect();
    for wv in &state.vaults {
        let count = if wv.scanned {
            wv.vault.pool_size()
        } else {
            wv.searched
        };
        scanned.extend(crate::vault::vault_addresses(&wv.vault, count));
    }
    // Watched addresses that a finished sync looked for everywhere.
    scanned.extend(
        state
            .watching
            .iter()
            .filter(|w| w.searched)
            .map(|w| w.addr_hash),
    );
    // Where this sync's requests for headers and filters began, as servers see it.
    let from = (from / PAGE_SIZE * PAGE_SIZE)
        .min(searched.height)
        .max(base);
    loop {
        if let Some(seed) = seed {
            let wanted = state.required_key_count() + opts.spare_keys;
            derive_keys(state, seed, wanted, &mut |p| progress(p, None));
        }
        let watched = state.watched();
        let new_keys: Vec<Hash32> = watched.difference(&scanned).copied().collect();
        let all_keys: Vec<Hash32> = watched.iter().copied().collect();
        let older: BTreeSet<u64> = matching_heights(state, base..searched.height, &new_keys)?
            .into_iter()
            .collect();
        let newer: BTreeSet<u64> = matching_heights(state, searched.height..tip, &all_keys)?
            .into_iter()
            .collect();
        // Only these have been looked for in every block now. A vault's other addresses, which an
        // earlier sync counted as done, haven't been looked for in the new blocks.
        scanned = watched;

        // A decoy has to be as likely a match as the real one. Servers see how far back this sync
        // reaches, so a match in a new block can't hide behind a block from long before that.
        let mut fetches: Vec<(u64, bool)> = older.union(&newer).map(|&h| (h, true)).collect();
        let mut chosen: HashSet<u64> = older.union(&newer).copied().collect();
        for (matches, range) in [(&older, base..tip), (&newer, from..tip)] {
            for _ in 0..matches.len() * opts.decoys_per_match as usize {
                // A short range can run out of other blocks, so don't look forever.
                let other = (0..32)
                    .map(|_| range.start + u64::from(rng.next_u32()) % (range.end - range.start))
                    .find(|h| !chosen.contains(h));
                if let Some(h) = other {
                    chosen.insert(h);
                    fetches.push((h, false));
                }
            }
        }
        // Shuffle so real and decoy downloads are interleaved.
        for i in (1..fetches.len()).rev() {
            fetches.swap(i, rng.next_u32() as usize % (i + 1));
        }
        searched = Searched {
            height: tip,
            keys: state.keys.len() as u32,
        };
        // Counted before the downloads below, which can raise it.
        let counts: Vec<u32> = (0..state.vaults.len())
            .map(|v| state.required_count(Account::Vault(v)))
            .collect();
        for (wv, count) in state.vaults.iter_mut().zip(counts) {
            (wv.scanned, wv.searched) = (false, count);
        }
        state.searched = Some(searched);
        state.downloads = fetches;
        download_blocks(state, &live, rng, &mut report, &mut progress).await?;
        // Done once the wallet has every key its gap limit needs and nothing new to look for.
        report.needs_seed = state.required_key_count() as usize > state.keys.len();
        if (seed.is_none() || !report.needs_seed) && state.watched().is_subset(&scanned) {
            break;
        }
    }
    for wv in &mut state.vaults {
        wv.scanned = true;
    }
    for w in &mut state.watching {
        w.searched = true;
    }
    // Blocks that still have to be searched for addresses the wallet couldn't derive must stay.
    if !report.needs_seed {
        prune(state, opts.keep_blocks);
    }

    // Settle pending transactions.
    let confirmed: Vec<Transaction> = state
        .txs
        .iter()
        .filter_map(|t| Transaction::from_bytes(&t.raw).ok())
        .collect();
    let confirmed_ids: HashSet<Hash32> = confirmed.iter().map(Transaction::txid).collect();
    let spent: HashSet<_> = confirmed.iter().flat_map(|t| t.inputs.clone()).collect();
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

    // Unconfirmed transactions. A failure here only costs the unconfirmed view.
    progress(Progress::Mempool, None);
    let (mempool, alerts) = join(
        scan_mempool(state, primary, &live, opts.decoys_per_match, rng),
        server::dsproofs(primary),
    )
    .await;
    match mempool {
        Ok(txs) => {
            let pending: HashSet<Hash32> = state
                .pending
                .iter()
                .filter_map(|p| Transaction::from_bytes(&p.raw).ok())
                .map(|t| t.txid())
                .collect();
            state.unconfirmed = txs
                .into_iter()
                .filter(|raw| {
                    Transaction::from_bytes(raw).is_ok_and(|t| !pending.contains(&t.txid()))
                })
                .collect();
            report.unconfirmed_txs = state.unconfirmed.len();
        }
        Err(e) => report
            .warnings
            .push(format!("couldn't check unconfirmed transactions: {e}")),
    }
    // Double-spend attempts against the wallet's coins or unconfirmed transactions.
    match alerts {
        Ok(alerts) => report
            .warnings
            .extend(alerts.iter().filter_map(|a| alert_concerns(state, a))),
        Err(e) => report
            .warnings
            .push(format!("couldn't check for double-spends: {e}")),
    }
    // Open vault payments whose coins are now spent are done with, one way or another.
    crate::cosign::prune(state);
    report.tip_height = state.tip_height().unwrap_or(0);
    Ok(report)
}

/// If a double-spend alert touches this wallet, say how, for showing to the user.
pub fn alert_concerns(state: &WalletState, alert: &DsProofAlert) -> Option<String> {
    let ours = |txid: &Hash32| {
        state
            .pending
            .iter()
            .map(|p| &p.raw)
            .chain(&state.unconfirmed)
            .filter_map(|raw| Transaction::from_bytes(raw).ok())
            .any(|t| t.txid() == *txid)
    };
    let coin = state
        .accounts()
        .flat_map(|a| state.coins_in(a))
        .any(|c| c.outpoint == Some(alert.outpoint));
    let short = |t: &Hash32| hex::encode(&t[..8]);
    if coin || ours(&alert.original_txid) || ours(&alert.conflicting_txid) {
        Some(format!(
            "double-spend attempt: transactions {} and {} both spend coin {}:{}:{}; don't count on either until one confirms",
            short(&alert.original_txid),
            short(&alert.conflicting_txid),
            alert.outpoint.height,
            alert.outpoint.tx_index,
            alert.outpoint.out_index
        ))
    } else {
        None
    }
}

/// What a mempool batch from the live stream means for the wallet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchMatch {
    /// Nothing for this wallet.
    Nothing,
    /// The batch was sent in full; these transactions involve the wallet.
    Found(Vec<Vec<u8>>),
    /// The batch was sent as a filter that matches; sync (after a random delay) to fetch it
    /// along with decoys.
    Fetch,
}

/// Match a live mempool batch against the wallet's addresses, without any request.
pub fn match_batch(state: &WalletState, batch: &MempoolBatch) -> Result<BatchMatch, Error> {
    let ours = state.watched();
    match &batch.body {
        BatchBody::Full(txs) => {
            let found: Vec<Vec<u8>> = txs
                .iter()
                .filter(|raw| unconfirmed_tx(raw, &ours).is_some())
                .cloned()
                .collect();
            Ok(if found.is_empty() {
                BatchMatch::Nothing
            } else {
                BatchMatch::Found(found)
            })
        }
        BatchBody::Filter { filter, .. } => {
            let keys: Vec<Hash32> = ours.into_iter().collect();
            let key = mempool_filter_key(batch.batch_id);
            let matched = filter_matches_any(&key, filter, &keys)
                .map_err(|e| Error::new(format!("bad mempool filter: {e}")))?;
            Ok(if matched {
                BatchMatch::Fetch
            } else {
                BatchMatch::Nothing
            })
        }
    }
}
