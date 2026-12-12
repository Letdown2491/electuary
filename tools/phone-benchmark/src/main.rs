//! Times the slow parts of `electuary-client`: making keys, signing, restoring and catching up.
//!
//! Every run makes a throwaway wallet with no coins, and nothing is ever submitted. Run one
//! test per process, so the peak memory it reports belongs to that test alone.

use std::cell::Cell;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use electuary_client::checkpoints::release_checkpoints;
use electuary_client::state::WalletTx;
use electuary_client::{
    build_payment, server, sync, Amount, Error, Progress, Server, SyncOptions, WalletState,
};
use electuary_xsl::address::Address;
use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::Network;
use electuary_xsl::types::{Output, Transaction, ADDR_VERSION_V1};
use rand_core::{OsRng, RngCore};

const USAGE: &str = "usage: phone-benchmark <test> [--server URL]
  keys           make 40 wallet keys, one at a time
  vault          make a 500-key vault pool, on every core it may use
  sign           build and sign 20 payments
  restore-new    first sync of a wallet born after the newest checkpoint
  restore-full   first sync from the first block
  catch-up       sync after a day (288 blocks) away
  blocks         download 50 random blocks";

/// Blocks in a day at Scruple's five-minute target.
const DAY: usize = 288;
const MAX_RESPONSE: u64 = 32 << 20;

struct Http {
    base: String,
    agent: ureq::Agent,
    received: Cell<u64>,
    requests: Cell<u32>,
    waiting: Cell<Duration>,
}

impl Http {
    fn new(base: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .max_redirects(0)
            .build()
            .into();
        Self {
            base: base.trim_end_matches('/').into(),
            agent,
            received: Cell::new(0),
            requests: Cell::new(0),
            waiting: Cell::new(Duration::ZERO),
        }
    }

    fn report(&self) {
        println!(
            "  network: {} requests, {:.1} KB received (bodies only), {:.2} s waiting",
            self.requests.get(),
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
        let start = Instant::now();
        let body = self
            .agent
            .get(format!("{}{path}", self.base))
            .call()
            .and_then(|mut r| r.body_mut().with_config().limit(MAX_RESPONSE).read_to_vec())
            .map_err(|e| Error::new(format!("{path}: {e}")))?;
        self.waiting.set(self.waiting.get() + start.elapsed());
        self.requests.set(self.requests.get() + 1);
        self.received.set(self.received.get() + body.len() as u64);
        Ok(body)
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
    }
}

/// Sync once, and print how long it took and how much of that went on making keys.
fn timed_sync(what: &str, state: &mut WalletState, seed: &MasterSeed, http: &Http) {
    let mut keys = Duration::ZERO;
    let mut making: Option<Instant> = None;
    let start = Instant::now();
    let report = pollster::block_on(sync(
        state,
        seed,
        std::slice::from_ref(http),
        &options(),
        &mut OsRng,
        |p| {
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
        state
            .keys
            .push(electuary_client::state::KeyEntry { index, pubkey });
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
        Some("catch-up") => {
            let seed = new_seed();
            timed_sync("(setting up)", &mut state, &seed, &http);
            let keep = state.block_hashes.len().saturating_sub(DAY);
            state.block_hashes.truncate(keep);
            state.filters.truncate(keep);
            // A fresh connection, as an app would open after a day.
            timed_sync("catch up on a day", &mut state, &seed, &Http::new(url));
        }
        Some("blocks") => {
            timed_sync("(setting up)", &mut state, &new_seed(), &http);
            let http = Http::new(url);
            let start = Instant::now();
            for _ in 0..50 {
                let i = OsRng.next_u32() as usize % state.block_hashes.len();
                pollster::block_on(server::block(&http, &state.block_hashes[i]))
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
