//! Private wallet client for Scruple, for use with Electuary servers.
//!
//! The wallet never tells a server which addresses it owns. It syncs and checks headers,
//! matches compact block filters on the device, downloads whole blocks when a filter matches
//! (mixed with decoys), compares servers to catch one that lies, and builds and signs
//! transactions locally. It also makes, joins, watches and cosigns multisig vaults in the
//! formats Scruple's wallets use ([`vault`], [`pairing`], [`cosign`]).
//!
//! The crate does no file or network I/O of its own: apps implement [`Server`] for their
//! transport (two methods, `get` and `post`) and store [`WalletState`] themselves, so it can run natively and in WASM.

pub mod bump;
pub mod checkpoints;
pub mod cosign;
pub mod live;
pub mod pairing;
#[cfg(feature = "password")]
pub mod password;
pub mod send;
pub mod server;
pub mod state;
pub mod sync;
pub mod vault;

pub use bump::{build_bump, FeeBump};
pub use checkpoints::{release_checkpoints, Checkpoint};
pub use send::{build_payment, Amount, Payment};
pub use server::Server;
pub use state::{Account, Balance, HistoryEntry, WalletState, WatchedAddress};
pub use sync::{
    alert_concerns, check_server, derive_keys, match_batch, sync, BatchMatch, Progress,
    ServerCheck, SyncOptions, SyncReport, KEEP_BLOCKS,
};
pub use vault::{add_vault, parse_vault, WalletVault};

/// A wallet error, with a message meant for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl Error {
    /// Make an error from anything printable.
    pub fn new(msg: impl std::fmt::Display) -> Self {
        Self(msg.to_string())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The address hash of the wallet's key at `index`, which must already be derived.
pub(crate) fn key_hash(
    state: &state::WalletState,
    index: u32,
) -> Result<electuary_xsl::Hash32, Error> {
    state
        .keys
        .iter()
        .find(|k| k.index == index)
        .map(state::KeyEntry::addr_hash)
        .ok_or_else(|| Error::new("no change address derived; sync first"))
}
