//! Private light-wallet client for Scruple.
//!
//! The wallet never tells a server which addresses it owns. It syncs and checks headers,
//! matches compact block filters on the device, downloads whole blocks when a filter matches
//! (mixed with decoys), compares servers to catch one that lies, and builds and signs
//! transactions locally.
//!
//! The crate does no file or network I/O of its own: apps implement [`Server`] for their
//! transport (two methods, `get` and `post`) and store [`WalletState`] themselves, so it can run natively and in WASM.

pub mod send;
pub mod server;
pub mod state;
pub mod sync;

pub use send::{build_payment, Amount, Payment};
pub use server::Server;
pub use state::{Balance, HistoryEntry, WalletState};
pub use sync::{match_batch, sync, BatchMatch, Progress, SyncOptions, SyncReport};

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
