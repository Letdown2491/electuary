//! electuary-tally: counts donations to public Scruple addresses, for the scruple-donate widget.
//!
//! It follows the chain from Electuary servers as a wallet does, watching the addresses it's
//! asked about rather than keys of its own, and answers `GET /v1/tally/<address>` with what each
//! has been given. See `widget/README.md` for the answer's format.

mod http;
mod tally;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser;
use electuary_client::{release_checkpoints, sync, SyncOptions, WalletState};
use electuary_xsl::address::{format_address, parse_address};
use electuary_xsl::params::Network;
use electuary_xsl::Hash32;
use rand_core::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::http::HttpServer;
use crate::tally::{
    client_key, stale, tallies, Admissions, Limits, Refusal, RequestLimiter, Tally,
};

/// The public servers, for mainnet.
const MAINNET_SERVERS: &[&str] = &[
    "https://node1.electuary.xyz",
    "https://electuary.ruxit.tech",
];
/// How often to look for new blocks when nothing else wakes the sync.
const POLL: Duration = Duration::from_secs(60);
/// How long a request for a new address waits for it to be counted.
const FIRST_COUNT: Duration = Duration::from_secs(8);
/// The longest it goes without saving when only the times addresses were asked about changed.
const SAVE_EVERY: Duration = Duration::from_secs(3600);
const DAY: u64 = 86_400;
/// How long after the last sync the health check fails.
const STALE_AFTER: u64 = 900;

#[derive(Parser)]
#[command(
    version,
    about = "Counts donations to public Scruple addresses for the scruple-donate widget"
)]
struct Cli {
    /// The network: mainnet, testnet or devnet.
    #[arg(long, env = "TALLY_NETWORK", default_value = "mainnet")]
    network: String,
    /// An Electuary server to follow the chain from, or several separated by commas. Give at
    /// least two, so that each checks the others. Mainnet defaults to the public ones.
    #[arg(long = "server", env = "TALLY_SERVERS", value_delimiter = ',')]
    servers: Vec<String>,
    /// Address and port to answer on.
    #[arg(long, env = "TALLY_LISTEN", default_value = "127.0.0.1:8090")]
    listen: SocketAddr,
    /// Where to keep the chain's filters and what it has found.
    #[arg(long, env = "TALLY_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Take each client's IP address from the X-Forwarded-For header. Only set this behind a
    /// reverse proxy that sets the header, or clients could choose their own address.
    #[arg(long, env = "TALLY_BEHIND_PROXY")]
    behind_proxy: bool,
    /// The most addresses it counts at once.
    #[arg(long, env = "TALLY_MAX_ADDRESSES", default_value_t = 10_000)]
    max_addresses: usize,
    /// New addresses it takes on each hour, from everyone.
    #[arg(long, env = "TALLY_NEW_PER_HOUR", default_value_t = 200)]
    new_per_hour: usize,
    /// New addresses it takes on each hour from one client.
    #[arg(long, env = "TALLY_NEW_PER_HOUR_PER_CLIENT", default_value_t = 10)]
    new_per_hour_per_client: usize,
    /// Requests each client can make a minute.
    #[arg(long, env = "TALLY_REQUESTS_PER_MINUTE", default_value_t = 60)]
    requests_per_minute: u32,
    /// Days to keep counting an address after anyone last asked about it.
    #[arg(long, env = "TALLY_FORGET_AFTER_DAYS", default_value_t = 90)]
    forget_after_days: u64,
}

/// What requests and the sync share.
#[derive(Default)]
struct Shared {
    /// Totals of every address that has been counted.
    tallies: HashMap<Hash32, Tally>,
    /// Every address being counted or waiting to be.
    watching: HashSet<Hash32>,
    /// Addresses taken on since the sync last looked.
    queued: Vec<Hash32>,
    /// Addresses dropped to make room since the sync last looked.
    dropped: Vec<Hash32>,
    /// When each watched address was last asked about.
    asked: HashMap<Hash32, u64>,
    admissions: Admissions,
    requests: RequestLimiter,
    /// The chain's height as of the last sync.
    height: Option<u64>,
    /// When the last sync finished, in Unix seconds.
    synced_at: Option<u64>,
}

struct App {
    shared: Mutex<Shared>,
    /// Wakes the sync to count new addresses.
    wake: tokio::sync::Notify,
    /// Bumped after every sync, for requests waiting on a new address.
    counted: tokio::sync::watch::Sender<u64>,
    network: Network,
    limits: Limits,
    requests_per_minute: u32,
    behind_proxy: bool,
}

/// The data file.
#[derive(Serialize, Deserialize)]
struct Saved {
    state: WalletState,
    /// When each watched address was last asked about, by its hash in hex.
    asked: HashMap<String, u64>,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("electuary-tally: {message}");
    std::process::exit(1)
}

fn load(path: &FsPath, network: Network) -> (WalletState, HashMap<Hash32, u64>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (WalletState::new(network), HashMap::new())
        }
        Err(e) => fail(format!("can't read {}: {e}", path.display())),
    };
    let saved: Saved = match serde_json::from_str(&text) {
        Ok(s) => s,
        Err(e) => {
            // Everything in it can be found again on the chain, so start afresh rather than stop.
            let aside = path.with_extension(format!("damaged-{}", unix_now()));
            eprintln!(
                "{} is damaged ({e}); moving it to {} and starting again",
                path.display(),
                aside.display()
            );
            std::fs::rename(path, &aside)
                .unwrap_or_else(|e| fail(format!("can't move {}: {e}", path.display())));
            return (WalletState::new(network), HashMap::new());
        }
    };
    if saved.state.network != network.name() {
        fail(format!(
            "{} is for {}, not {}",
            path.display(),
            saved.state.network,
            network.name()
        ));
    }
    let asked = saved
        .asked
        .iter()
        .filter_map(|(h, t)| Some((hex_hash(h)?, *t)))
        .collect();
    (saved.state, asked)
}

fn hex_hash(text: &str) -> Option<Hash32> {
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    (text.len() == 64).then_some(out)
}

fn to_hex(hash: &Hash32) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Write the data file whole, or not at all.
fn save(path: &FsPath, state: &WalletState, asked: &HashMap<Hash32, u64>) {
    let saved = Saved {
        state: state.clone(),
        asked: asked.iter().map(|(h, t)| (to_hex(h), *t)).collect(),
    };
    let tmp = path.with_extension("tmp");
    // On disk before it replaces the old file, so a crash leaves one whole file or the other.
    let write = |bytes: Vec<u8>| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()
    };
    let result = serde_json::to_vec(&saved)
        .map_err(std::io::Error::other)
        .and_then(write)
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = result {
        eprintln!("couldn't save {}: {e}", path.display());
    }
}

/// Follow the chain for ever, counting the watched addresses after every sync.
fn follow(
    app: Arc<App>,
    servers: Vec<HttpServer>,
    path: PathBuf,
    mut state: WalletState,
    forget_after: u64,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let mut changed = false;
        let mut saved_at = Instant::now();
        loop {
            let now = unix_now();
            {
                let mut s = app.shared.lock().unwrap();
                for h in std::mem::take(&mut s.dropped) {
                    state.unwatch(&h);
                    changed = true;
                }
                for h in std::mem::take(&mut s.queued) {
                    changed |= state.watch(h);
                }
                for h in stale(&s.asked, now, forget_after) {
                    s.asked.remove(&h);
                    s.watching.remove(&h);
                    s.tallies.remove(&h);
                    state.unwatch(&h);
                    changed = true;
                }
            }
            let opts = SyncOptions {
                now,
                // The addresses are public already: they're on the websites that ask about them.
                decoys_per_match: 0,
                checkpoints: release_checkpoints(app.network),
                // Every block's filter stays, so a new address can be looked for at once.
                keep_blocks: u64::MAX,
                spare_keys: 0,
            };
            let before = (state.tip_height(), state.txs.len());
            match sync(&mut state, None, &servers, &opts, &mut OsRng, |_, _| {}).await {
                Ok(report) => {
                    for w in &report.warnings {
                        eprintln!("warning: {w}");
                    }
                    let counted = tallies(&state);
                    {
                        let mut s = app.shared.lock().unwrap();
                        s.tallies = counted;
                        s.height = state.tip_height();
                        s.synced_at = Some(unix_now());
                    }
                    app.counted.send_modify(|n| *n += 1);
                    changed |= (state.tip_height(), state.txs.len()) != before;
                }
                Err(e) => eprintln!("sync failed: {e}"),
            }
            if changed || saved_at.elapsed() > SAVE_EVERY {
                let asked = app.shared.lock().unwrap().asked.clone();
                save(&path, &state, &asked);
                (changed, saved_at) = (false, Instant::now());
            }
            tokio::select! {
                () = app.wake.notified() => {}
                () = tokio::time::sleep(POLL) => {}
            }
        }
    });
}

fn found(address: &str, t: Tally) -> Response {
    let body = json!({
        "address": address,
        "received": t.received.to_string(),
        "gifts": t.gifts,
        "latest": t.latest,
    });
    ([(header::CACHE_CONTROL, "public, max-age=60")], Json(body)).into_response()
}

fn refuse(status: StatusCode, message: &str, retry_after: Option<u64>) -> Response {
    let mut r = (status, Json(json!({ "error": message }))).into_response();
    if let Some(wait) = retry_after {
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(wait));
    }
    r
}

/// The client's IP address: the last one in X-Forwarded-For when behind a proxy, which is the
/// one the proxy added.
fn client_ip(headers: &HeaderMap, peer: IpAddr, behind_proxy: bool) -> IpAddr {
    let forwarded = || {
        headers
            .get("x-forwarded-for")?
            .to_str()
            .ok()?
            .rsplit(',')
            .next()?
            .trim()
            .parse()
            .ok()
    };
    behind_proxy.then(forwarded).flatten().unwrap_or(peer)
}

async fn tally_route(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(text): Path<String>,
) -> Response {
    let now = unix_now();
    let client = client_key(client_ip(&headers, peer.ip(), app.behind_proxy));
    let allowed = app
        .shared
        .lock()
        .unwrap()
        .requests
        .check(now, &client, app.requests_per_minute);
    if let Err(wait) = allowed {
        return refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "too many requests",
            Some(wait),
        );
    }
    let addr = match parse_address(&text, app.network) {
        Ok(a) if a.network.is_some() => a,
        Ok(_) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "this is the older hex form of an address; use the newer one, without a colon",
                None,
            )
        }
        Err(e) => return refuse(StatusCode::BAD_REQUEST, &e, None),
    };
    let address = format_address(app.network, addr.version, &addr.hash);
    let hash = addr.hash;
    let mut counted = app.counted.subscribe();
    {
        let mut s = app.shared.lock().unwrap();
        if let Some(t) = s.tallies.get(&hash).copied() {
            s.asked.insert(hash, now);
            return found(&address, t);
        }
        if !s.watching.contains(&hash) {
            let s = &mut *s;
            match s
                .admissions
                .admit(now, &client, &app.limits, &s.asked, &s.tallies)
            {
                Ok(None) => {}
                Ok(Some(old)) => {
                    s.watching.remove(&old);
                    s.tallies.remove(&old);
                    s.asked.remove(&old);
                    s.dropped.push(old);
                }
                Err(Refusal::Full) => {
                    return refuse(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "this server counts as many addresses as it can",
                        None,
                    )
                }
                Err(Refusal::Busy(wait)) => {
                    return refuse(
                        StatusCode::TOO_MANY_REQUESTS,
                        "too many new addresses lately",
                        Some(wait),
                    )
                }
            }
            s.watching.insert(hash);
            s.queued.push(hash);
            app.wake.notify_one();
        }
        s.asked.insert(hash, now);
    }
    // A new address is usually counted within seconds, so wait a little before saying so.
    let first = tokio::time::timeout(FIRST_COUNT, async {
        loop {
            let t = app.shared.lock().unwrap().tallies.get(&hash).copied();
            if t.is_some() || counted.changed().await.is_err() {
                return t;
            }
        }
    })
    .await;
    match first {
        Ok(Some(t)) => found(&address, t),
        _ => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "still counting; ask again shortly",
            Some(15),
        ),
    }
}

async fn health(State(app): State<Arc<App>>) -> Response {
    let s = app.shared.lock().unwrap();
    let body = json!({
        "network": app.network.name(),
        "height": s.height,
        "addresses": s.watching.len(),
        "counted": s.tallies.len(),
        "synced_at": s.synced_at,
    });
    // A sync every minute or so, unless every server is down or the chain stopped.
    let ok = s.synced_at.is_some_and(|t| t + STALE_AFTER > unix_now());
    drop(s);
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

async fn index() -> &'static str {
    concat!(
        "electuary-tally ",
        env!("CARGO_PKG_VERSION"),
        "\n\nCounts donations to Scruple addresses for the scruple-donate widget.\n",
        "Ask GET /v1/tally/<address>. More at https://electuary.xyz/showcase.html\n"
    )
}

/// Headers every answer gets: any site can read it, and nothing should guess its type.
async fn common_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Browsers hide it from other sites' pages otherwise, and the widget waits as it says.
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("retry-after"),
    );
    r
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let network = Network::from_name(&cli.network)
        .unwrap_or_else(|| fail(format!("unknown network {:?}", cli.network)));
    let urls: Vec<String> = if cli.servers.is_empty() && network == Network::Mainnet {
        MAINNET_SERVERS.iter().map(|s| s.to_string()).collect()
    } else {
        cli.servers.clone()
    };
    if urls.is_empty() {
        fail("give the servers to follow with --server");
    }
    if urls.len() < 2 {
        eprintln!("warning: with one server, nothing checks what it says");
    }
    let dir = cli
        .data_dir
        .clone()
        .or_else(|| dirs::data_dir().map(|d| d.join("electuary-tally")))
        .unwrap_or_else(|| fail("no data directory; give one with --data-dir"));
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| fail(format!("can't create {}: {e}", dir.display())));
    let path = dir.join(format!("{}.json", network.name()));
    let (state, mut asked) = load(&path, network);

    let now = unix_now();
    let watching: HashSet<Hash32> = state.watching.iter().map(|w| w.addr_hash).collect();
    for h in &watching {
        asked.entry(*h).or_insert(now);
    }
    asked.retain(|h, _| watching.contains(h));
    let shared = Shared {
        tallies: tallies(&state),
        watching,
        asked,
        height: None,
        ..Shared::default()
    };
    let app = Arc::new(App {
        shared: Mutex::new(shared),
        wake: tokio::sync::Notify::new(),
        counted: tokio::sync::watch::channel(0).0,
        network,
        limits: Limits {
            max_addresses: cli.max_addresses,
            per_hour: cli.new_per_hour,
            per_hour_per_client: cli.new_per_hour_per_client,
        },
        requests_per_minute: cli.requests_per_minute,
        behind_proxy: cli.behind_proxy,
    });

    let servers: Vec<HttpServer> = urls.iter().map(|u| HttpServer::new(u)).collect();
    let follower = app.clone();
    let forget_after = cli.forget_after_days * DAY;
    let following =
        std::thread::spawn(move || follow(follower, servers, path, state, forget_after));
    // It only stops by panicking. Rather than serve totals that no longer change, stop, so that
    // whatever runs the service starts it again.
    std::thread::spawn(move || {
        let _ = following.join();
        fail("stopped following the chain");
    });

    let router = Router::new()
        .route("/", get(index))
        .route("/v1/tally/{address}", get(tally_route))
        .route("/v1/health", get(health))
        .layer(axum::middleware::map_response(common_headers))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .unwrap_or_else(|e| fail(format!("can't listen on {}: {e}", cli.listen)));
    eprintln!(
        "electuary-tally {} counting {} donations on http://{}",
        env!("CARGO_PKG_VERSION"),
        network.name(),
        cli.listen
    );
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap_or_else(|e| fail(e));
}
