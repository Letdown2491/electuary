//! Electuary server: follows a trusted Scruple node and serves headers, block filters, blocks and a
//! live stream to light wallets, without learning which addresses they own.

mod api;
mod index;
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
    let index = Arc::new(RwLock::new(index::Index::new(network)));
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
    tokio::spawn(index::follow(rpc.clone(), index.clone(), stream.clone()));
    let app = api::router(api::AppState { index, rpc, stream });
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
