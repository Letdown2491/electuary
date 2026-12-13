//! Times the slow parts of `electuary-client`: making keys, signing, restoring and catching up.
//!
//! Every run makes a throwaway wallet with no coins, and nothing is ever submitted. Run one
//! test per process, so the peak memory it reports belongs to that test alone.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use electuary_client::checkpoints::release_checkpoints;
use electuary_client::state::{KeyEntry, Searched, WalletTx};
use electuary_client::{
    build_payment, server, sync, Amount, Error, Progress, Server, SyncOptions, WalletState,
    KEEP_BLOCKS,
};
use electuary_xsl::address::Address;
use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::Network;
use electuary_xsl::types::{Block, Output, Transaction, TxAuth, ADDR_VERSION_V1};
use rand_core::{OsRng, RngCore};

const USAGE: &str = "usage: phone-benchmark <test> [--server URL]
  keys           make 40 wallet keys, one at a time
  vault          make a 500-key vault pool, on every core it may use
  sign           build and sign 20 payments
  restore-new    first sync of a wallet born after the newest checkpoint
  restore-full   first sync from the first block
  restore-busy   first sync of a wallet with a long history, borrowed from public addresses
  restore-huge   the same, with 400 public addresses instead of 20
  catch-up       sync after no time, an hour, a day and a week away, with and without payments
  blocks         download 50 random blocks";

/// Run the library's futures on this thread.
fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    thread_local! {
        static RUNTIME: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
    }
    RUNTIME.with(|rt| rt.block_on(f))
}

struct Http {
    base: String,
    client: reqwest::Client,
    received: Cell<u64>,
    requests: Cell<u32>,
    slowed: Cell<u32>,
    /// When the server last asked for a pause, the time it ends.
    resume: Cell<Instant>,
    /// Requests open now, and when the first of them was sent.
    open: Cell<(u32, Option<Instant>)>,
    /// Time with at least one request open.
    waiting: Cell<Duration>,
}

impl Http {
    fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').into(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("an HTTP client"),
            received: Cell::new(0),
            requests: Cell::new(0),
            slowed: Cell::new(0),
            resume: Cell::new(Instant::now()),
            open: Cell::new((0, None)),
            waiting: Cell::new(Duration::ZERO),
        }
    }

    /// `GET` a path, pausing every request when the server says to slow down.
    async fn fetch(&self, path: &str) -> Result<Vec<u8>, Error> {
        let url = format!("{}{path}", self.base);
        let error = |e: reqwest::Error| Error::new(format!("{path}: {e}"));
        for _ in 0..60 {
            tokio::time::sleep_until(self.resume.get().into()).await;
            let resp = self.client.get(&url).send().await.map_err(error)?;
            self.requests.set(self.requests.get() + 1);
            if resp.status() == 429 {
                self.slowed.set(self.slowed.get() + 1);
                let wait = resp.headers().get("retry-after");
                let wait = wait.and_then(|v| v.to_str().ok()?.parse().ok());
                let resume = Instant::now() + Duration::from_secs(wait.unwrap_or(1));
                self.resume.set(self.resume.get().max(resume));
                continue;
            }
            let body = resp.error_for_status().map_err(error)?;
            let body = body.bytes().await.map_err(error)?;
            self.received.set(self.received.get() + body.len() as u64);
            return Ok(body.into());
        }
        Err(Error::new(format!("{path}: told to slow down too often")))
    }

    fn report(&self) {
        println!(
            "  network: {} requests ({} told to slow down), {:.1} KB received (bodies only), {:.2} s waiting",
            self.requests.get(),
            self.slowed.get(),
            self.received.get() as f64 / 1e3,
            self.waiting.get().as_secs_f64()
        );
    }
}

impl Server for Http {
    fn label(&self) -> String {
        self.base.clone()
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>, Error> {
        let (n, since) = self.open.get();
        self.open
            .set((n + 1, since.or_else(|| Some(Instant::now()))));
        let answer = self.fetch(path).await;
        let (n, since) = self.open.get();
        self.open.set((n - 1, since.filter(|_| n > 1)));
        if let (1, Some(since)) = (n, since) {
            self.waiting.set(self.waiting.get() + since.elapsed());
        }
        answer
    }

    async fn post(&self, _: &str, _: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::new("the benchmark never submits anything"))
    }
}

fn new_seed() -> MasterSeed {
    let mut bytes = [0u8; 64];
    OsRng.fill_bytes(&mut bytes);
    MasterSeed::from_bytes(bytes)
}

fn options() -> SyncOptions {
    SyncOptions {
        now: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is past 1970")
            .as_secs(),
        decoys_per_match: 1,
        checkpoints: release_checkpoints(Network::Mainnet),
        keep_blocks: KEEP_BLOCKS,
        spare_keys: 0,
    }
}

/// Sync once, and print how long it took and how much of that went on making keys.
fn timed_sync(what: &str, state: &mut WalletState, seed: &MasterSeed, http: &Http) {
    let mut keys = Duration::ZERO;
    let mut making: Option<Instant> = None;
    let start = Instant::now();
    let report = block_on(sync(
        state,
        Some(seed),
        std::slice::from_ref(http),
        &options(),
        &mut OsRng,
        |p, _| {
            if let Some(t) = making.take() {
                keys += t.elapsed();
            }
            if matches!(p, Progress::Keys { .. }) {
                making = Some(Instant::now());
            }
        },
    ))
    .unwrap_or_else(|e| panic!("sync failed: {e}"));
    println!(
        "{what}: {:.2} s for blocks {} to {}, {:.2} s of it making keys ({} held)",
        start.elapsed().as_secs_f64(),
        state.base(),
        report.tip_height,
        keys.as_secs_f64(),
        state.keys.len()
    );
    println!(
        "  matched {} blocks, {} decoys",
        report.matched_blocks, report.decoy_blocks
    );
    http.report();
}

/// The middle and slowest of some times, in milliseconds.
fn print_times(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    println!(
        "{what}: {} runs, median {:.0} ms, slowest {:.0} ms",
        times.len(),
        ms(times[times.len() / 2]),
        ms(times[times.len() - 1])
    );
}

fn time(f: impl FnOnce()) -> Duration {
    let start = Instant::now();
    f();
    start.elapsed()
}

fn sign() {
    let seed = new_seed();
    let mut state = WalletState::new(Network::Mainnet);
    for index in 0..42 {
        let pubkey = seed.key_at(index).pubkey;
        state.keys.push(KeyEntry { index, pubkey });
    }
    // A made-up mining reward, so there's a coin to spend.
    let paid = Transaction {
        coinbase_height: Some(10),
        inputs: Vec::new(),
        outputs: vec![Output {
            addr_version: ADDR_VERSION_V1,
            addr_hash: state.keys[0].addr_hash(),
            amount: 1_000_000_000,
        }],
        auth: Vec::new(),
    };
    state.block_hashes = vec![[0; 32]; 200];
    state.filters = vec![Vec::new(); 200];
    state.txs.push(WalletTx {
        height: 10,
        tx_index: 0,
        time: None,
        raw: paid.to_bytes(),
    });
    let to = Address {
        network: Some(Network::Mainnet),
        version: ADDR_VERSION_V1,
        hash: [7; 32],
    };
    let times = (0..20)
        .map(|_| {
            time(|| {
                build_payment(&state, &seed, &to, Amount::Exact(1_000_000), 1, &mut OsRng)
                    .expect("the made-up coin is spendable");
            })
        })
        .collect();
    print_times("sign a one-coin payment", times);
}

/// The public keys that spend most often in 60 blocks spread over the chain: up to `count`,
/// busiest first. A wallet that holds them finds real blocks to download, without needing any coins.
fn busy_keys(state: &WalletState, http: &Http, count: usize) -> Vec<KeyEntry> {
    let mut spends: HashMap<_, u32> = HashMap::new();
    for i in 0..60 {
        let hash = &state.block_hashes[i * state.block_hashes.len() / 60];
        let raw = block_on(server::block(http, hash)).unwrap_or_else(|e| panic!("{e}"));
        let block = Block::from_bytes(&raw).expect("the server sends valid blocks");
        for auth in block.transactions.iter().flat_map(|t| &t.auth) {
            if let TxAuth::SingleSig { pubkey, .. } = auth {
                *spends.entry(*pubkey).or_default() += 1;
            }
        }
    }
    let mut keys: Vec<_> = spends.into_iter().collect();
    keys.sort_by_key(|(pubkey, n)| (std::cmp::Reverse(*n), *pubkey));
    keys.into_iter()
        .take(count)
        .zip(0..)
        .map(|((pubkey, _), index)| KeyEntry { index, pubkey })
        .collect()
}

/// Make the wallet forget its last `blocks` blocks, as if it hadn't synced since.
fn go_back(state: &mut WalletState, blocks: usize) {
    let keep = state.block_hashes.len().saturating_sub(blocks);
    state.block_hashes.truncate(keep);
    state.filters.truncate(keep);
    let height = state.next_height();
    state.txs.retain(|t| t.height < height);
    state.searched = Some(Searched {
        height,
        keys: state.keys.len() as u32,
    });
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let url = args
        .iter()
        .position(|a| a == "--server")
        .and_then(|i| args.get(i + 1))
        .map_or("https://node1.electuary.xyz", String::as_str);
    let http = Http::new(url);
    let mut state = WalletState::new(Network::Mainnet);
    match args.first().map(String::as_str) {
        Some("keys") => {
            let seed = new_seed();
            let times = (0..40).map(|i| time(|| drop(seed.key_at(i)))).collect();
            print_times("make a key", times);
        }
        Some("vault") => {
            let seed = new_seed();
            let t = time(|| drop(seed.vault_pool(1, 500, &|_| {})));
            println!("make a 500-key vault pool: {:.2} s", t.as_secs_f64());
        }
        Some("sign") => sign(),
        Some("restore-new") => {
            // Set the starting point, which the library otherwise picks at random from the
            // newest checkpoints, so that runs compare.
            state.anchor = release_checkpoints(Network::Mainnet).pop();
            timed_sync("restore, new wallet", &mut state, &new_seed(), &http);
        }
        Some("restore-full") => {
            timed_sync("restore, first block", &mut state, &new_seed(), &http);
            let saved = serde_json::to_vec(&state).expect("the state is plain data");
            println!("  saved wallet: {:.1} KB", saved.len() as f64 / 1e3);
        }
        Some(test @ ("restore-busy" | "restore-huge")) => {
            let count = if test == "restore-busy" { 20 } else { 400 };
            let seed = new_seed();
            timed_sync("(setting up)", &mut state, &seed, &http);
            let mut busy = WalletState::new(Network::Mainnet);
            busy.keys = busy_keys(&state, &http, count);
            timed_sync("restore, long history", &mut busy, &seed, &Http::new(url));
            println!("  {} transactions", busy.txs.len());
            print_times(
                "  work out the balance",
                (0..5)
                    .map(|_| {
                        time(|| {
                            std::hint::black_box(
                                busy.balance().expect("the history is consistent"),
                            );
                        })
                    })
                    .collect(),
            );
        }
        Some("catch-up") => {
            let seed = new_seed();
            timed_sync("(setting up)", &mut state, &seed, &http);
            let mut busy = WalletState::new(Network::Mainnet);
            busy.keys = busy_keys(&state, &http, 3);
            timed_sync("(setting up)", &mut busy, &seed, &http);
            for (wallet, what) in [(&state, "no payments"), (&busy, "payments")] {
                for (blocks, away) in [
                    (0, "no time"),
                    (12, "an hour"),
                    (288, "a day"),
                    (2_016, "a week"),
                ] {
                    let mut state = wallet.clone();
                    go_back(&mut state, blocks);
                    // A fresh connection, as an app would open after that long.
                    let what = format!("after {away}, {what}");
                    timed_sync(&what, &mut state, &seed, &Http::new(url));
                }
            }
        }
        Some("blocks") => {
            timed_sync("(setting up)", &mut state, &new_seed(), &http);
            let http = Http::new(url);
            let start = Instant::now();
            for _ in 0..50 {
                let i = OsRng.next_u32() as usize % state.block_hashes.len();
                block_on(server::block(&http, &state.block_hashes[i]))
                    .unwrap_or_else(|e| panic!("{e}"));
            }
            println!("50 blocks: {:.2} s", start.elapsed().as_secs_f64());
            http.report();
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        if let Some(peak) = status.lines().find_map(|l| l.strip_prefix("VmHWM:")) {
            println!("  peak memory: {}", peak.trim());
        }
    }
}
