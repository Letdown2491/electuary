//! Electuary server: follows a trusted Scruple node and serves headers, block filters, blocks and a
//! live stream to wallets, without learning which addresses they own.

mod api;
mod chainfile;
mod index;
mod limits;
mod ops;
mod rpc;
mod status;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use clap::{Parser, Subcommand};
use electuary_xsl::params::Network;

/// Serve Scruple wallets from a node you run.
///
/// Every option can also be set with the environment variable shown, which suits containers.
#[derive(Parser)]
#[command(name = "electuary", version)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Network the node runs: mainnet, testnet or devnet.
    #[arg(long, env = "ELECTUARY_NETWORK", default_value = "mainnet")]
    network: String,
    /// The node's RPC address. A testnet node listens on 127.0.0.1:28332.
    #[arg(long, env = "ELECTUARY_RPC", default_value = "127.0.0.1:18332")]
    rpc: String,
    /// The node's RPC cookie file (`.cookie` in its data folder), or a file holding the token the
    /// node was started with (`--rpc-token`).
    #[arg(long, env = "ELECTUARY_RPC_COOKIE", conflicts_with = "rpc_token")]
    rpc_cookie: Option<PathBuf>,
    /// A fixed RPC token, the token itself rather than a file; for a file, use --rpc-cookie.
    #[arg(long, env = "SCRUPLE_RPC_TOKEN", hide_env_values = true)]
    rpc_token: Option<String>,
    /// Folder for the server's chain file (default: <data dir>/electuary/server).
    #[arg(long, env = "ELECTUARY_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Address to serve wallets on. Put a TLS reverse proxy in front for remote wallets.
    #[arg(
        long,
        global = true,
        env = "ELECTUARY_LISTEN",
        default_value = "127.0.0.1:8750"
    )]
    listen: String,
    /// Address to serve Prometheus metrics on, at /metrics. Off unless given; keep it private.
    #[arg(long, global = true, env = "ELECTUARY_METRICS_LISTEN")]
    metrics_listen: Option<String>,
    /// Read each client's address from the X-Forwarded-For header that your reverse proxy sets.
    /// Turn this on only behind a proxy; otherwise clients could pick their own address.
    #[arg(long, env = "ELECTUARY_TRUST_PROXY")]
    trust_proxy: bool,
    /// Most live-stream connections at once.
    #[arg(long, env = "ELECTUARY_MAX_STREAMS", default_value_t = 2_000)]
    max_streams: usize,
    /// Most live-stream connections from one address (or IPv6 /64) at once.
    #[arg(long, env = "ELECTUARY_MAX_STREAMS_PER_IP", default_value_t = 4)]
    max_streams_per_ip: usize,
    /// Requests a second per client for chain data, after a burst of six times as many.
    #[arg(long, env = "ELECTUARY_REQUESTS_PER_SEC", default_value_t = 50.0)]
    requests_per_sec: f64,
    /// Block downloads a second per client, after a burst of ten times as many.
    #[arg(long, env = "ELECTUARY_BLOCKS_PER_SEC", default_value_t = 10.0)]
    blocks_per_sec: f64,
    /// Seconds between transaction submissions per client, after a burst of 10.
    #[arg(long, env = "ELECTUARY_SECONDS_PER_SUBMISSION", default_value_t = 5.0)]
    seconds_per_submission: f64,
}

#[derive(Subcommand)]
enum Command {
    /// Show a running server's health and counters, then exit. Give the same --listen and
    /// --metrics-listen as the server (or the same environment); counters need the metrics address.
    /// Exits with 1 when the server isn't healthy or can't be reached.
    Status,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    if let Some(Command::Status) = args.command {
        let code = status::run(&args.listen, args.metrics_listen.as_deref()).await;
        std::process::exit(code);
    }
    ops::mark_start();
    let Some(network) = Network::from_name(&args.network) else {
        eprintln!("error: unknown network {:?}", args.network);
        std::process::exit(2);
    };
    let auth = match (args.rpc_cookie, args.rpc_token) {
        (Some(path), _) => rpc::Auth::CookieFile(path),
        (None, Some(token)) => rpc::Auth::Token(token),
        (None, None) => {
            eprintln!("error: give --rpc-cookie <node data folder>/.cookie, or --rpc-token");
            std::process::exit(2);
        }
    };
    let rpc = rpc::Rpc::new(&args.rpc, auth);
    let data_dir = args.data_dir.unwrap_or_else(|| {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("electuary")
            .join("server")
    });
    let path = data_dir.join(format!("{}.chain", network.name()));
    let (mut chain, saved) = chainfile::ChainFile::open(&path, network).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });
    let mut idx = index::Index::new(network);
    let kept = idx.load(saved);
    if let Err(e) = chain.truncate(kept) {
        eprintln!("error: {}: {e}", path.display());
        std::process::exit(1);
    }
    if kept > 0 {
        eprintln!("loaded {kept} blocks from {}", path.display());
    }
    let index = Arc::new(RwLock::new(idx));
    // Room for a burst of blocks; a wallet that falls further behind is disconnected and
    // catches up over HTTPS.
    let (stream, _) = tokio::sync::broadcast::channel(1024);

    let listener = match tokio::net::TcpListener::bind(&args.listen).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: can't listen on {}: {e}", args.listen);
            std::process::exit(1);
        }
    };
    eprintln!(
        "electuary {} for {} serving on http://{}",
        env!("CARGO_PKG_VERSION"),
        network.name(),
        args.listen
    );
    let follower = tokio::spawn(index::follow(
        rpc.clone(),
        index.clone(),
        stream.clone(),
        chain,
    ));
    if args.requests_per_sec <= 0.0
        || args.blocks_per_sec <= 0.0
        || args.seconds_per_submission <= 0.0
    {
        eprintln!("error: rate limits must be above zero");
        std::process::exit(2);
    }
    let limits = Arc::new(limits::Limits::new(limits::Config {
        trust_proxy: args.trust_proxy,
        max_streams: args.max_streams,
        max_streams_per_client: args.max_streams_per_ip,
        general: limits::Rate {
            burst: 6.0 * args.requests_per_sec,
            per_sec: args.requests_per_sec,
        },
        blocks: limits::Rate {
            burst: 10.0 * args.blocks_per_sec,
            per_sec: args.blocks_per_sec,
        },
        submit: limits::Rate {
            burst: 10.0,
            per_sec: 1.0 / args.seconds_per_submission,
        },
    }));
    let pruned = limits.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            pruned.prune();
        }
    });
    let state = api::AppState::new(index, rpc, stream, limits);
    if let Some(addr) = &args.metrics_listen {
        let metrics = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("error: can't listen on {addr}: {e}");
                std::process::exit(1);
            }
        };
        eprintln!("metrics on http://{addr}/metrics");
        let app = ops::metrics_router(state.clone());
        tokio::spawn(async move { axum::serve(metrics, app).await });
    }
    let app = api::router(state);
    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::select! {
        result = axum::serve(listener, service) => {
            if let Err(e) = result {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        // The follower only ends by panicking. Serving a chain that no longer moves would mislead
        // wallets, so stop and let the service manager restart the server.
        _ = follower => {
            eprintln!("error: the chain follower stopped unexpectedly");
            std::process::exit(1);
        }
        () = shutdown_signal() => eprintln!("shutting down"),
    }
}

/// Ctrl-C, or SIGTERM from systemd or `docker stop`. In a container the server is process 1,
/// which the kernel never stops for a signal it doesn't handle.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = term => {}
    }
}
