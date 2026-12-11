//! Electuary server: follows a trusted Scruple node and serves headers, block filters, blocks and a
//! live stream to light wallets, without learning which addresses they own.

mod api;
mod chainfile;
mod index;
mod limits;
mod rpc;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use clap::Parser;
use xsl_core::params::Network;

/// Serve Scruple light wallets from a node you run.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Network the node runs: mainnet, testnet or devnet.
    #[arg(long, default_value = "mainnet")]
    network: String,
    /// The node's RPC address.
    #[arg(long, default_value = "127.0.0.1:18332")]
    rpc: String,
    /// The node's RPC cookie file (usually `.cookie` in its data folder).
    #[arg(long, conflicts_with = "rpc_token")]
    rpc_cookie: Option<PathBuf>,
    /// A fixed RPC token instead of a cookie file.
    #[arg(long, env = "SCRUPLE_RPC_TOKEN", hide_env_values = true)]
    rpc_token: Option<String>,
    /// Folder for the server's chain file (default: <data dir>/electuary/server).
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Read each client's address from the X-Forwarded-For header that your reverse proxy sets.
    /// Turn this on only behind a proxy; otherwise clients could pick their own address.
    #[arg(long)]
    trust_proxy: bool,
    /// Most live-stream connections at once.
    #[arg(long, default_value_t = 2_000)]
    max_streams: usize,
    /// Most live-stream connections from one address (or IPv6 /64) at once.
    #[arg(long, default_value_t = 4)]
    max_streams_per_ip: usize,
    /// Address to serve wallets on. Put a TLS reverse proxy in front for remote wallets.
    #[arg(long, default_value = "127.0.0.1:8750")]
    listen: String,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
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
    tokio::spawn(index::follow(
        rpc.clone(),
        index.clone(),
        stream.clone(),
        chain,
    ));
    let limits = Arc::new(limits::Limits::new(
        args.trust_proxy,
        args.max_streams,
        args.max_streams_per_ip,
    ));
    let pruned = limits.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            pruned.prune();
        }
    });
    let app = api::router(api::AppState {
        index,
        rpc,
        stream,
        limits,
        node_calls: Arc::new(tokio::sync::Semaphore::new(16)),
    });
    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    if let Err(e) = axum::serve(listener, service).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
