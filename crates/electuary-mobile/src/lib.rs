//! Kotlin bindings for [`electuary_client`], made with UniFFI.
//!
//! The app supplies networking through [`Server`] and stores what [`Wallet::save`] returns. The
//! rules an app has to follow are in `kotlin/README.md`.

mod vault;
mod wallet;
mod wipe;

use std::sync::Arc;

use electuary_client::checkpoints;
use electuary_protocol::Fees;
use electuary_xsl::address;
use electuary_xsl::keys::phrase_from_entropy;
use electuary_xsl::params;
use electuary_xsl::subseed::SubSeed;
use futures_util::future::join_all;
use rand_core::{OsRng, RngCore};
use zeroize::{Zeroize, Zeroizing};

pub use vault::*;
pub use wallet::*;

#[global_allocator]
static ALLOCATOR: wipe::Wiping = wipe::Wiping;

uniffi::setup_scaffolding!("electuary");

// The calls Kotlin makes are exported only outside WebAssembly. electuary-wasm reaches this code
// through Rust instead, and exported functions could never be left out of its download.

/// Why a call failed. The message is written for the user, and never holds the recovery phrase
/// or a key.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum WalletError {
    /// The recovery phrase or device code isn't valid.
    #[error("{0}")]
    BadPhrase(String),
    /// The recovery phrase or device code is valid, but belongs to a different wallet than the
    /// saved one.
    #[error("that belongs to a different wallet")]
    WrongPhrase,
    /// The wallet is locked, and this needs its keys.
    #[error("the wallet is locked")]
    Locked,
    /// The wallet is syncing or being changed by another call. Wait, or cancel the sync.
    #[error("the wallet is busy; wait for the sync to finish, or cancel it")]
    Busy,
    /// Every server refused the transaction, so it wasn't sent.
    #[error("{0}")]
    Refused(String),
    /// No server confirmed it got the transaction, but one may have. Don't make a new payment
    /// in its place: sync to find out, or send the same one again.
    #[error("{0}")]
    Unsure(String),
    /// Anything else.
    #[error("{0}")]
    Failed(String),
}

impl From<electuary_client::Error> for WalletError {
    fn from(e: electuary_client::Error) -> Self {
        Self::Failed(e.0)
    }
}

fn failed(e: impl std::fmt::Display) -> WalletError {
    WalletError::Failed(e.to_string())
}

/// Why a request to a server failed.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum ServerError {
    /// The server answered, and said no: a 4xx status other than 429.
    #[error("{reason}")]
    Refused {
        /// What it said.
        reason: String,
    },
    /// Anything else: no connection, a timeout, a 429 or a 5xx status.
    #[error("{reason}")]
    Failed {
        /// What went wrong.
        reason: String,
    },
}

// What UniFFI turns any other exception from the app's code into.
impl From<uniffi::UnexpectedUniFFICallbackError> for ServerError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed { reason: e.reason }
    }
}

/// One Electuary server. The app implements this with its own HTTP client.
///
/// A sync makes up to 8 requests at once, and cancels the unfinished ones if it stops. When a
/// server answers 429 or 503 with a `Retry-After` header, pause every request to that server for
/// that long, then try again.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export(with_foreign))]
#[async_trait::async_trait]
pub trait Server: Send + Sync {
    /// The server's name for messages, such as its URL.
    fn label(&self) -> String;
    /// `GET` a path such as `/v1/status`, and return the body of a successful answer.
    async fn get(&self, path: String) -> Result<Vec<u8>, ServerError>;
    /// `POST` a binary body to a path, and return the body of a successful answer.
    async fn post(&self, path: String, body: Vec<u8>) -> Result<Vec<u8>, ServerError>;
}

/// An app's server, as the client library sees it.
pub(crate) struct Remote(pub Arc<dyn Server>);

impl Remote {
    fn error(&self, e: ServerError) -> electuary_client::Error {
        electuary_client::Error::new(format!("{}: {e}", self.0.label()))
    }
}

impl electuary_client::Server for Remote {
    fn label(&self) -> String {
        self.0.label()
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>, electuary_client::Error> {
        let answer = self.0.get(path.to_string()).await;
        answer.map_err(|e| self.error(e))
    }

    async fn post(&self, path: &str, body: &[u8]) -> Result<Vec<u8>, electuary_client::Error> {
        let answer = self.0.post(path.to_string(), body.to_vec()).await;
        answer.map_err(|e| self.error(e))
    }
}

/// How far a sync has got.
#[derive(Debug, Clone, uniffi::Enum)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(
        tag = "kind",
        rename_all = "camelCase",
        rename_all_fields = "camelCase"
    )
)]
pub enum Progress {
    /// Comparing servers.
    Servers,
    /// Downloading headers and filters.
    Headers { done: u64, total: u64 },
    /// Deriving keys, which is slow on phones.
    Keys { done: u32, total: u32 },
    /// Downloading blocks: real matches plus decoys.
    Blocks { done: u64, total: u64 },
    /// Checking unconfirmed transactions.
    Mempool,
}

impl From<electuary_client::Progress> for Progress {
    fn from(p: electuary_client::Progress) -> Self {
        use electuary_client::Progress as P;
        match p {
            P::Servers => Self::Servers,
            P::Headers { done, total } => Self::Headers { done, total },
            P::Keys { done, total } => Self::Keys { done, total },
            P::Blocks { done, total } => Self::Blocks {
                done: done as u64,
                total: total as u64,
            },
            P::Mempool => Self::Mempool,
        }
    }
}

/// Told how a long call is getting on. It can be called from several threads at once, so it
/// should return quickly, and it mustn't throw or call the wallet.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export(with_foreign))]
pub trait ProgressListener: Send + Sync {
    /// Something moved on.
    fn on_progress(&self, progress: Progress);
}

/// Which Scruple network a wallet is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "lowercase")
)]
pub enum Network {
    /// The real one.
    Mainnet,
    /// The public test network.
    Testnet,
    /// A private network for tests.
    Devnet,
}

impl From<Network> for params::Network {
    fn from(n: Network) -> Self {
        match n {
            Network::Mainnet => Self::Mainnet,
            Network::Testnet => Self::Testnet,
            Network::Devnet => Self::Devnet,
        }
    }
}

/// Make a new 24-word recovery phrase, as UTF-8 text. Fill the array with zeros once it has been
/// shown and stored.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
pub fn new_phrase() -> Vec<u8> {
    let mut entropy = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *entropy);
    let mut phrase = phrase_from_entropy(&entropy);
    let bytes = phrase.as_bytes().to_vec();
    phrase.zeroize();
    bytes
}

/// Check a device code (`xslsubA...`, a SIP-0003 sub-seed), as UTF-8 text, and give its number in
/// the wallet that made it. Throws `BadPhrase` if it's damaged, or is something else.
///
/// A device code gives a second device its own wallet, so that one phrase isn't used in two
/// places. It can spend that wallet's money, so protect and wipe it as you would a phrase.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
pub fn device_code_number(code: Vec<u8>) -> Result<u32, WalletError> {
    let code = Zeroizing::new(code);
    std::str::from_utf8(&code)
        .map_err(|_| "that isn't text".to_string())
        .and_then(|text| SubSeed::from_code(text.trim()))
        .map(|sub| sub.index())
        .map_err(WalletError::BadPhrase)
}

/// The birthday to give a wallet made now, so it skips blocks that can't concern it. Show it
/// with the phrase: restoring with it is much faster.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
pub fn new_wallet_birthday(network: Network) -> u64 {
    checkpoints::new_wallet_birthday(network.into())
}

/// The smallest amount, in grains, that a payment can send: nodes don't relay smaller ones, and
/// `prepare_payment` refuses them. Check it while the amount is typed, before anything is unlocked.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
pub fn smallest_payment() -> u64 {
    params::DUST_FLOOR
}

/// An address that has been read and checked.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct AddressInfo {
    /// The address in its usual form.
    pub address: String,
    /// Whether it belongs to a vault, rather than a single key.
    pub vault: bool,
}

/// Check that `text` is an address on `network`, for example as someone types or scans it.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
pub fn check_address(text: String, network: Network) -> Result<AddressInfo, WalletError> {
    let a = address::parse_address(text.trim(), network.into()).map_err(failed)?;
    Ok(AddressInfo {
        address: address::format_address(network.into(), a.version, &a.hash),
        vault: a.version == electuary_xsl::types::ADDR_VERSION_V2,
    })
}

/// Going rates for fees, in grains a byte.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct FeeRates {
    /// The least nodes relay.
    pub minimum: u64,
    /// Enough for a block soon.
    pub normal: u64,
    /// Enough for the next block.
    pub priority: u64,
}

/// The highest rate [`fee_rates`] gives, whatever servers say.
const MAX_FEE_RATE: u64 = 100;

/// Ask the wallet's servers for the going fee rates. The lowest answers win, up to a cap of 100
/// grains a byte, so that one server can't talk users into paying too much. Still show the user
/// the fee they end up with.
#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
pub async fn fee_rates(servers: Vec<Arc<dyn Server>>) -> Result<FeeRates, WalletError> {
    let servers: Vec<Remote> = servers.into_iter().map(Remote).collect();
    let answers = join_all(servers.iter().map(electuary_client::server::status)).await;
    let mut error = None;
    let mut fees = Vec::new();
    for answer in answers {
        match answer {
            Ok(status) => fees.push(status.fees),
            Err(e) => error = Some(e),
        }
    }
    lowest(&fees).ok_or_else(|| match error {
        Some(e) => e.into(),
        None => failed("the wallet has no servers"),
    })
}

fn lowest(fees: &[Fees]) -> Option<FeeRates> {
    let least = |rate: fn(&Fees) -> u64| fees.iter().map(rate).min();
    let minimum = least(|f| f.minimum)?.clamp(params::MIN_RELAY_FEE_PER_BYTE, MAX_FEE_RATE);
    let normal = least(|f| f.normal)?.clamp(minimum, MAX_FEE_RATE);
    let priority = least(|f| f.priority)?.clamp(normal, MAX_FEE_RATE);
    Some(FeeRates {
        minimum,
        normal,
        priority,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_server_can_raise_fees_alone() {
        let rates = |all: &[(u64, u64, u64)]| {
            let fees: Vec<Fees> = all
                .iter()
                .map(|&(minimum, normal, priority)| Fees {
                    minimum,
                    normal,
                    priority,
                })
                .collect();
            lowest(&fees).map(|f| (f.minimum, f.normal, f.priority))
        };
        assert_eq!(
            rates(&[(50, 1 << 60, u64::MAX), (1, 3, 9)]),
            Some((1, 3, 9))
        );
        assert_eq!(rates(&[(50, 1 << 60, u64::MAX)]), Some((50, 100, 100)));
        assert_eq!(rates(&[(0, 0, 0)]), Some((1, 1, 1)));
        assert_eq!(rates(&[]), None);
    }
}
