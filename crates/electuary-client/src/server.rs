//! What the wallet needs from an Electuary server. Apps supply the transport.

use xsl_core::Hash32;

use crate::Error;

/// A server's view of the chain tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    /// Network name (`mainnet`, `testnet`, `devnet`).
    pub network: String,
    /// The genesis block hash.
    pub genesis_hash: Hash32,
    /// Tip height.
    pub height: u64,
    /// Tip block hash.
    pub tip_hash: Hash32,
    /// Filter header at the tip.
    pub filter_header: Hash32,
}

/// One Electuary server, as the `/v0` HTTP API exposes it (`docs/light-api-v0.md`).
///
/// None of these calls names an address: the only wallet-specific requests are block downloads,
/// which the sync mixes with decoys, and transaction submission.
#[allow(async_fn_in_trait)]
pub trait Server {
    /// A label for messages, such as the server's URL.
    fn label(&self) -> String;
    /// The server's tip.
    async fn info(&self) -> Result<ServerInfo, Error>;
    /// Up to `count` raw 85-byte headers from height `from`.
    async fn headers(&self, from: u64, count: u64) -> Result<Vec<u8>, Error>;
    /// Up to `count` filters from height `from`, each as `varint(len) || filter`.
    async fn filters(&self, from: u64, count: u64) -> Result<Vec<u8>, Error>;
    /// The block hash and filter header at `height`.
    async fn filter_header(&self, height: u64) -> Result<(Hash32, Hash32), Error>;
    /// The raw block at `height`.
    async fn block(&self, height: u64) -> Result<Vec<u8>, Error>;
    /// Submit a raw transaction; returns its txid as the node reports it.
    async fn submit_tx(&self, tx: &[u8]) -> Result<Hash32, Error>;
}
