//! The wallet itself: opening, saving, syncing, receiving and paying.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use web_time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use electuary_client::checkpoints::release_checkpoints;
use electuary_client::live::{self, Live};
use electuary_client::state::{KeyEntry, PendingTx, Spent};
use electuary_client::{self as client, Amount, SyncOptions, WalletState};
use electuary_protocol::StreamMessage;
use electuary_xsl::address::{format_address, parse_address};
use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params;
use electuary_xsl::types::{Transaction, TxBump};
use electuary_xsl::{hash_from_hex, Hash32};
use futures_util::future::join_all;
use rand_core::{OsRng, RngCore};
use zeroize::Zeroizing;

use crate::vault::PaidTo;
use crate::{failed, Network, ProgressListener, Remote, Server, ServerError, WalletError};

/// Which of a wallet's balances to look at.
#[derive(Debug, Clone, uniffi::Enum)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(
        tag = "kind",
        rename_all = "camelCase",
        rename_all_fields = "camelCase"
    )
)]
pub enum Account {
    /// The wallet's own addresses.
    Main,
    /// One of its vaults, by [`VaultInfo::id`](crate::VaultInfo::id).
    Vault { id: String },
}

/// A balance, in grains. One XSL is 100,000,000 grains.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct Balance {
    /// Confirmed and spendable.
    pub spendable: u64,
    /// Mined but not yet mature.
    pub immature: u64,
    /// Unconfirmed payments coming in, including change from the wallet's own.
    pub incoming: u64,
    /// Confirmed coins that unconfirmed payments spend.
    pub outgoing: u64,
}

/// One line of history.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct HistoryEntry {
    /// The transaction's id.
    pub txid: String,
    /// The block it's in, or null until it confirms.
    pub height: Option<u64>,
    /// When that block was mined, in seconds since 1970. Null until it confirms, and for payments
    /// saved by older versions.
    pub time: Option<u64>,
    /// Change in the balance, in grains. Negative for payments out, fee included.
    pub net: i64,
    /// The fee in grains, if this account paid all of it.
    pub fee: Option<u64>,
    /// For a payment out, everyone else it paid: empty if the account only paid itself. For a
    /// payment in, the account's own addresses that were paid.
    pub paid: Vec<PaidTo>,
    /// Whether it's a mining reward.
    pub coinbase: bool,
}

/// An unspent coin.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct Coin {
    /// Where it is on the chain, as `height:transaction:output`.
    pub id: String,
    /// Its value in grains.
    pub amount: u64,
    /// Whether it's a mining reward.
    pub coinbase: bool,
}

/// How much to pay.
#[derive(Debug, Clone, uniffi::Enum)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(
        tag = "kind",
        rename_all = "camelCase",
        rename_all_fields = "camelCase"
    )
)]
pub enum SendAmount {
    /// This many grains, with the fee on top.
    Exact { grains: u64 },
    /// Everything spendable, less the fee.
    All,
}

impl From<SendAmount> for Amount {
    fn from(a: SendAmount) -> Self {
        match a {
            SendAmount::Exact { grains } => Self::Exact(grains),
            SendAmount::All => Self::All,
        }
    }
}

/// What a sync did.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct SyncReport {
    /// The newest block's height.
    pub tip_height: u64,
    /// Blocks replaced by a reorg.
    pub reorged_blocks: u64,
    /// Confirmed transactions the wallet didn't know.
    pub new_txs: u64,
    /// Unconfirmed transactions involving the wallet.
    pub unconfirmed_txs: u64,
    /// Whether the wallet was locked and has to look for more addresses than it has. Until it's
    /// unlocked and synced, it may miss payments to addresses that haven't been used yet.
    pub needs_unlock: bool,
    /// Labels of the servers that agreed with each other. With fewer than two, nothing
    /// double-checked the answers, so suggest that the user adds another.
    pub agreed: Vec<String>,
    /// Things the user should hear about, such as servers that disagree or a double-spend.
    pub warnings: Vec<String>,
}

/// What [`Wallet::check_server`] found.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct ServerCheck {
    /// The server's newest block.
    pub tip_height: u64,
    /// Whether it agrees with the wallet about the chain. Null if there's nothing to compare yet,
    /// as before the first sync.
    pub agrees: Option<bool>,
}

/// What to do about a message from the live stream.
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
pub enum StreamAction {
    /// Nothing.
    Nothing,
    /// The wallet changed: save it, and show the new balance.
    Changed,
    /// Sync after this many milliseconds. The delay is random, to hide which message prompted
    /// the sync, so don't skip it. If a sync is already due, that one is enough.
    Sync { after_ms: u64 },
    /// Tell the user now.
    Warn { text: String },
}

/// What a payment does, to show before it's sent.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct PaymentDetails {
    /// The transaction's id.
    pub txid: String,
    /// The recipient's address.
    pub address: String,
    /// Grains the recipient gets.
    pub amount: u64,
    /// The fee in grains.
    pub fee: u64,
    /// Change back to the wallet, in grains.
    pub change: u64,
    /// The transaction's size in bytes.
    pub size: u64,
}

/// A signed payment that hasn't been sent. Nothing happens until [`Wallet::submit`].
#[derive(uniffi::Object)]
pub struct Payment {
    tx: Transaction,
    details: PaymentDetails,
}

#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
impl Payment {
    /// What it does.
    pub fn details(&self) -> PaymentDetails {
        self.details.clone()
    }
}

/// What raising a fee does, to show before it's sent.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct FeeBumpDetails {
    /// The new transaction's id.
    pub txid: String,
    /// The id of the one it replaces.
    pub replaces: String,
    /// The old fee in grains.
    pub old_fee: u64,
    /// The new fee in grains.
    pub fee: u64,
    /// Extra coins it spends to cover the fee. With none, the fee comes out of the change.
    pub added_coins: u64,
}

/// A signed fee increase that hasn't been sent. Nothing happens until [`Wallet::submit_bump`].
#[derive(uniffi::Object)]
pub struct FeeBump {
    bump: TxBump,
    old: Hash32,
    details: FeeBumpDetails,
}

#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
impl FeeBump {
    /// What it does.
    pub fn details(&self) -> FeeBumpDetails {
        self.details.clone()
    }
}

/// A transaction that at least one server accepted.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct Sent {
    /// The transaction's id.
    pub txid: String,
    /// The servers that accepted it.
    pub accepted_by: Vec<String>,
    /// What went wrong with the others.
    pub warnings: Vec<String>,
}

/// An open wallet, safe to use from any thread. Keep one per wallet for the whole app, background
/// work included: two would overwrite each other's changes.
///
/// It can be locked, which drops the keys from memory. A locked wallet can do everything except
/// sign, add vaults, and derive new addresses: those fail with [`WalletError::Locked`].
///
/// Only one call can change the wallet at a time. The others fail with [`WalletError::Busy`],
/// while calls that only read carry on, and see a long sync's progress every few seconds.
#[derive(uniffi::Object)]
pub struct Wallet {
    /// `None` while the wallet is locked.
    seed: Mutex<Option<Arc<MasterSeed>>>,
    pub(crate) network: params::Network,
    state: Mutex<WalletState>,
    busy: AtomicBool,
}

/// A copy of the wallet's state to work on. Dropping it puts it back, however the work ended,
/// so a cancelled sync keeps what it has done.
pub(crate) struct Working<'a> {
    wallet: &'a Wallet,
    state: WalletState,
}

impl Deref for Working<'_> {
    type Target = WalletState;
    fn deref(&self) -> &WalletState {
        &self.state
    }
}

impl DerefMut for Working<'_> {
    fn deref_mut(&mut self) -> &mut WalletState {
        &mut self.state
    }
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        std::mem::swap(&mut *self.wallet.read(), &mut self.state);
        self.wallet.busy.store(false, Ordering::Release);
    }
}

impl Wallet {
    pub(crate) fn read(&self) -> MutexGuard<'_, WalletState> {
        // The state is only ever swapped whole, so it's good even if a holder panicked.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The keys, or an error if the wallet is locked.
    pub(crate) fn seed(&self) -> Result<Arc<MasterSeed>, WalletError> {
        self.try_seed().ok_or(WalletError::Locked)
    }

    fn try_seed(&self) -> Option<Arc<MasterSeed>> {
        let seed = self.seed.lock().unwrap_or_else(|e| e.into_inner());
        seed.clone()
    }

    fn set_seed(&self, seed: Option<Arc<MasterSeed>>) {
        *self.seed.lock().unwrap_or_else(|e| e.into_inner()) = seed;
    }

    /// Start changing the wallet.
    pub(crate) fn work(&self) -> Result<Working<'_>, WalletError> {
        if self.busy.swap(true, Ordering::Acquire) {
            return Err(WalletError::Busy);
        }
        Ok(Working {
            wallet: self,
            state: self.read().clone(),
        })
    }

    pub(crate) fn account(
        &self,
        state: &WalletState,
        account: &Account,
    ) -> Result<client::Account, WalletError> {
        Ok(match account {
            Account::Main => client::Account::Wallet,
            Account::Vault { id } => client::Account::Vault(crate::vault::position(state, id)?),
        })
    }

    /// Record `tx` as pending and send it. Used for the wallet's own payments and its vaults'.
    pub(crate) async fn send(
        &self,
        servers: Vec<Arc<dyn Server>>,
        tx: &Transaction,
    ) -> Result<Sent, WalletError> {
        need_servers(&servers)?;
        let (txid, raw) = (tx.txid(), tx.to_bytes());
        let mut state = self.work()?;
        // Recorded first: if the app is stopped halfway, the payment may be out already.
        if !is_pending(&state, &txid) {
            state.pending.push(PendingTx {
                raw: raw.clone(),
                sent_at: now(),
            });
        }
        let result = broadcast(&servers, "/v1/tx", &txid, &raw).await;
        if matches!(result, Err(WalletError::Refused(_))) {
            forget(&mut state, &txid);
        }
        result
    }
}

/// How often a running sync updates what the app sees.
const SHOW_EVERY: Duration = Duration::from_secs(2);

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn parse_txid(txid: &str) -> Result<Hash32, WalletError> {
    hash_from_hex(txid.trim()).ok_or_else(|| failed("a transaction id is 64 hex characters"))
}

fn need_servers(servers: &[Arc<dyn Server>]) -> Result<(), WalletError> {
    if servers.is_empty() {
        return Err(failed("the wallet has no servers"));
    }
    Ok(())
}

fn is_pending(state: &WalletState, txid: &Hash32) -> bool {
    pending_raw(state, txid).is_some()
}

fn pending_raw<'a>(state: &'a WalletState, txid: &Hash32) -> Option<&'a [u8]> {
    state
        .pending
        .iter()
        .find(|p| Transaction::from_bytes(&p.raw).is_ok_and(|t| t.txid() == *txid))
        .map(|p| p.raw.as_slice())
}

/// Stop keeping a pending transaction. Returns whether it was there.
fn forget(state: &mut WalletState, txid: &Hash32) -> bool {
    let before = state.pending.len();
    state
        .pending
        .retain(|p| !Transaction::from_bytes(&p.raw).is_ok_and(|t| t.txid() == *txid));
    state.pending.len() != before
}

/// Post a transaction to every server at once.
async fn broadcast(
    servers: &[Arc<dyn Server>],
    path: &str,
    txid: &Hash32,
    raw: &[u8],
) -> Result<Sent, WalletError> {
    let answers = join_all(
        servers
            .iter()
            .map(|s| async move { (s.label(), s.post(path.to_string(), raw.to_vec()).await) }),
    )
    .await;
    let mut sent = Sent {
        txid: hex::encode(txid),
        accepted_by: Vec::new(),
        warnings: Vec::new(),
    };
    let mut all_refused = true;
    for (label, answer) in answers {
        match answer {
            Ok(_) => sent.accepted_by.push(label),
            Err(e) => {
                all_refused &= matches!(e, ServerError::Refused { .. });
                sent.warnings.push(format!("{label}: {e}"));
            }
        }
    }
    let why = sent.warnings.join("; ");
    if !sent.accepted_by.is_empty() {
        Ok(sent)
    } else if all_refused {
        Err(WalletError::Refused(format!(
            "no server accepted the transaction, so it wasn't sent: {why}"
        )))
    } else {
        Err(WalletError::Unsure(format!(
            "no server confirmed it got the transaction, but it may have been sent: {why}"
        )))
    }
}

fn read_phrase(phrase: Vec<u8>) -> Result<MasterSeed, WalletError> {
    let phrase = Zeroizing::new(phrase);
    let text = std::str::from_utf8(&phrase)
        .map_err(|_| WalletError::BadPhrase("that isn't text".into()))?;
    MasterSeed::from_typed(text).map_err(WalletError::BadPhrase)
}

/// Enough for 20 payments to a locked wallet, as half of them are for change.
const SPARE_KEYS: u32 = 40;

#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
impl Wallet {
    /// Make a wallet from a recovery phrase, as UTF-8 text.
    ///
    /// A device code (`xslsubA...`, a SIP-0003 sub-seed) works here and wherever else a phrase
    /// does. It opens a separate wallet from the one whose phrase made it, so the two can be used
    /// at once. See [`device_code_number`](crate::device_code_number). The code may have been used
    /// before, so give it a birthday only if the user knows one, never [`new_wallet_birthday`](crate::new_wallet_birthday).
    ///
    /// `birthday` is a block height from before the wallet's first payment. A new wallet uses
    /// [`new_wallet_birthday`](crate::new_wallet_birthday). To restore one without knowing it,
    /// leave it null, and the first sync checks every block.
    #[uniffi::constructor]
    pub fn create(
        phrase: Vec<u8>,
        network: Network,
        birthday: Option<u64>,
    ) -> Result<Arc<Self>, WalletError> {
        let network = network.into();
        let seed = read_phrase(phrase)?;
        // A sync would add this too, but with it there from the start, `open` can always tell
        // whether a phrase is the right one.
        let first = KeyEntry {
            index: 0,
            pubkey: seed.key_at(0).pubkey,
        };
        Ok(Arc::new(Self {
            seed: Mutex::new(Some(Arc::new(seed))),
            network,
            state: Mutex::new(WalletState {
                birthday,
                keys: vec![first],
                ..WalletState::new(network)
            }),
            busy: AtomicBool::new(false),
        }))
    }

    /// Open a wallet from its recovery phrase and what [`Wallet::save`] returned.
    #[uniffi::constructor]
    pub fn open(phrase: Vec<u8>, saved: Vec<u8>) -> Result<Arc<Self>, WalletError> {
        let wallet = Self::open_locked(saved)?;
        wallet.unlock(phrase)?;
        Ok(wallet)
    }

    /// Open a wallet from what [`Wallet::save`] returned, without its recovery phrase.
    #[uniffi::constructor]
    pub fn open_locked(saved: Vec<u8>) -> Result<Arc<Self>, WalletError> {
        let state: WalletState = serde_json::from_slice(&saved).map_err(|_| {
            failed("the saved wallet can't be read; it's damaged, or from a newer version")
        })?;
        if state.keys.is_empty() {
            return Err(failed("the saved wallet is damaged: it has no keys"));
        }
        Ok(Arc::new(Self {
            seed: Mutex::new(None),
            network: state.network()?,
            state: Mutex::new(state),
            busy: AtomicBool::new(false),
        }))
    }

    /// Unlock the wallet with its recovery phrase.
    pub fn unlock(&self, phrase: Vec<u8>) -> Result<(), WalletError> {
        let seed = read_phrase(phrase)?;
        let first = self.read().keys[0].clone();
        if seed.key_at(first.index).pubkey != first.pubkey {
            return Err(WalletError::WrongPhrase);
        }
        self.set_seed(Some(Arc::new(seed)));
        Ok(())
    }

    /// Drop the keys from memory. A call that's already using them keeps them until it ends.
    pub fn lock(&self) {
        self.set_seed(None);
    }

    /// Whether the wallet is locked.
    pub fn is_locked(&self) -> bool {
        self.try_seed().is_none()
    }

    /// Everything the wallet knows except its recovery phrase, for the app to store. It can't
    /// spend, but it does show every address and payment, so keep it private.
    ///
    /// Save after every sync, finished or not, and after every call that changes the wallet. It
    /// also works during a sync, and includes what the sync had done a few seconds ago.
    pub fn save(&self) -> Vec<u8> {
        serde_json::to_vec(&*self.read()).expect("wallet state is always valid JSON")
    }

    /// The newest block the wallet holds, or null before its first sync.
    pub fn tip_height(&self) -> Option<u64> {
        self.read().tip_height()
    }

    /// Catch up with the chain. Give it every server the user has chosen, since comparing them
    /// is what catches one that lies.
    ///
    /// Cancelling it, or losing the connection, loses nothing: the next sync carries on from
    /// there. Run it on a background dispatcher, because it also does heavy computing.
    ///
    /// It works while the wallet is locked, but only looks for the addresses it already has. See
    /// [`SyncReport::needs_unlock`].
    pub async fn sync(
        &self,
        servers: Vec<Arc<dyn Server>>,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<SyncReport, WalletError> {
        need_servers(&servers)?;
        let servers: Vec<Remote> = servers.into_iter().map(Remote).collect();
        let options = SyncOptions {
            now: now(),
            decoys_per_match: 1,
            checkpoints: release_checkpoints(self.network),
            keep_blocks: client::KEEP_BLOCKS,
            spare_keys: SPARE_KEYS,
        };
        let mut state = self.work()?;
        let seed = self.try_seed();
        let mut shown: Option<Instant> = None;
        let report = client::sync(
            &mut state,
            seed.as_deref(),
            &servers,
            &options,
            &mut OsRng,
            |p, changed| {
                // Let the app see and save a long sync's work as it goes.
                if let Some(state) = changed {
                    if shown.is_none_or(|t| t.elapsed() > SHOW_EVERY) {
                        *self.read() = state.clone();
                        shown = Some(Instant::now());
                    }
                }
                if let Some(l) = &listener {
                    l.on_progress(p.into());
                }
            },
        )
        .await?;
        Ok(SyncReport {
            tip_height: report.tip_height,
            reorged_blocks: report.reorged_blocks,
            new_txs: report.new_txs as u64,
            unconfirmed_txs: report.unconfirmed_txs as u64,
            needs_unlock: report.needs_seed,
            agreed: report.agreed,
            warnings: report.warnings,
        })
    }

    /// Check a server before the user adds it: that it answers, that it's on the wallet's network,
    /// and whether it agrees with what the wallet already holds. It works during a sync.
    pub async fn check_server(&self, server: Arc<dyn Server>) -> Result<ServerCheck, WalletError> {
        let state = self.read().clone();
        let check = client::check_server(&state, &Remote(server)).await?;
        Ok(ServerCheck {
            tip_height: check.tip_height,
            agrees: check.agrees,
        })
    }

    /// Forget every block and confirmed payment, so that the next sync checks the whole chain
    /// again. The balance is wrong until it has. Addresses, vaults and pending payments stay.
    pub fn rescan(&self) -> Result<(), WalletError> {
        self.work()?.rescan();
        Ok(())
    }

    /// Take in a binary message from a server's live stream, at `wss://<server>/v1/stream`, while
    /// the app is open.
    pub fn on_stream_message(&self, message: Vec<u8>) -> Result<StreamAction, WalletError> {
        let message = StreamMessage::from_bytes(&message)
            .map_err(|e| failed(format!("the server sent a bad message: {e}")))?;
        let Ok(mut state) = self.work() else {
            // A sync is running, and may have passed this point already. Another will catch it.
            return Ok(StreamAction::Sync {
                after_ms: 2_000 + u64::from(OsRng.next_u32()) % 8_000,
            });
        };
        Ok(match live::on_message(&mut state, &message, &mut OsRng)? {
            Live::Nothing => StreamAction::Nothing,
            Live::Changed => StreamAction::Changed,
            Live::SyncIn(wait) => StreamAction::Sync {
                after_ms: wait.as_millis() as u64,
            },
            Live::Warning(text) => StreamAction::Warn { text },
        })
    }

    /// An account's balance.
    pub fn balance(&self, account: Account) -> Result<Balance, WalletError> {
        let state = self.read();
        let b = state.balance_in(self.account(&state, &account)?)?;
        Ok(Balance {
            spendable: b.spendable,
            immature: b.immature,
            incoming: b.incoming,
            outgoing: b.outgoing,
        })
    }

    /// An account's transactions, oldest first.
    pub fn history(&self, account: Account) -> Result<Vec<HistoryEntry>, WalletError> {
        let state = self.read();
        let entries = state.history_in(self.account(&state, &account)?);
        entries
            .into_iter()
            .map(|e| {
                Ok(HistoryEntry {
                    txid: hex::encode(e.txid),
                    height: e.height,
                    time: e.time,
                    net: e.net.try_into().map_err(failed)?,
                    fee: e.fee,
                    paid: e
                        .paid
                        .iter()
                        .map(|o| PaidTo {
                            address: format_address(self.network, o.addr_version, &o.addr_hash),
                            amount: o.amount,
                        })
                        .collect(),
                    coinbase: e.coinbase,
                })
            })
            .collect()
    }

    /// An account's confirmed, unspent coins.
    pub fn coins(&self, account: Account) -> Result<Vec<Coin>, WalletError> {
        let state = self.read();
        let coins = state.coins_in(self.account(&state, &account)?);
        Ok(coins
            .into_iter()
            .filter(|c| c.spent == Spent::No)
            .filter_map(|c| {
                let at = c.outpoint?;
                Some(Coin {
                    id: format!("{}:{}:{}", at.height, at.tx_index, at.out_index),
                    amount: c.output.amount,
                    coinbase: c.coinbase,
                })
            })
            .collect())
    }

    /// The next address to be paid at. It stays the same until something pays it.
    pub fn receive_address(&self, account: Account) -> Result<String, WalletError> {
        let state = self.read();
        let account = self.account(&state, &account)?;
        let index = state
            .next_unused_in(account, 0)
            .ok_or_else(|| failed("every address in this vault has been used"))?;
        let (version, hash) = match account {
            client::Account::Vault(v) => (2, state.vaults[v].vault.addr_hash_at(index)),
            client::Account::Wallet => (
                1,
                match state.keys.iter().find(|k| k.index == index) {
                    Some(k) => k.addr_hash(),
                    // The first sync derives the rest.
                    None => self.seed()?.key_at(index).address_hash(),
                },
            ),
        };
        Ok(format_address(self.network, version, &hash))
    }

    /// Build and sign a payment from the wallet's own coins, without sending it. Sync first.
    pub fn prepare_payment(
        &self,
        address: String,
        amount: SendAmount,
        fee_rate: u64,
    ) -> Result<Arc<Payment>, WalletError> {
        let to = parse_address(address.trim(), self.network).map_err(failed)?;
        let seed = self.seed()?;
        // While there's a seed to hand, replace the spare addresses used since the last time.
        if let Ok(mut state) = self.work() {
            let wanted = state.required_key_count() + SPARE_KEYS;
            client::derive_keys(&mut state, &seed, wanted, &mut |_| {});
        }
        let state = self.read().clone();
        let p = client::build_payment(&state, &seed, &to, amount.into(), fee_rate, &mut OsRng)?;
        Ok(Arc::new(Payment {
            details: PaymentDetails {
                txid: hex::encode(p.tx.txid()),
                address: format_address(self.network, to.version, &to.hash),
                amount: p.amount,
                fee: p.fee,
                change: p.change,
                size: p.tx.to_bytes().len() as u64,
            },
            tx: p.tx,
        }))
    }

    /// Send a payment through every server.
    ///
    /// On [`WalletError::Refused`] it wasn't sent. On [`WalletError::Unsure`], or if the call is
    /// cancelled, it may have been, so the wallet keeps it as pending: sync to find out, or use
    /// [`Wallet::resubmit`].
    pub async fn submit(
        &self,
        servers: Vec<Arc<dyn Server>>,
        payment: Arc<Payment>,
    ) -> Result<Sent, WalletError> {
        self.send(servers, &payment.tx).await
    }

    /// Send a pending transaction again. This is always safe: it can't pay twice.
    pub async fn resubmit(
        &self,
        servers: Vec<Arc<dyn Server>>,
        txid: String,
    ) -> Result<Sent, WalletError> {
        need_servers(&servers)?;
        let txid = parse_txid(&txid)?;
        let raw = pending_raw(&self.read(), &txid)
            .ok_or_else(|| failed("the wallet has no pending transaction with that id"))?
            .to_vec();
        broadcast(&servers, "/v1/tx", &txid, &raw).await
    }

    /// Transactions this wallet sent that haven't confirmed.
    pub fn pending(&self) -> Vec<String> {
        self.read()
            .pending
            .iter()
            .filter_map(|p| Transaction::from_bytes(&p.raw).ok())
            .map(|t| hex::encode(t.txid()))
            .collect()
    }

    /// Stop keeping a pending transaction, so its coins can be spent again. This doesn't take it
    /// back: if it reached the network, it can still confirm. Returns whether it was there.
    pub fn forget_pending(&self, txid: String) -> Result<bool, WalletError> {
        let txid = parse_txid(&txid)?;
        Ok(forget(&mut *self.work()?, &txid))
    }

    /// Build and sign a higher fee for one of the wallet's pending payments, without sending it.
    pub fn prepare_bump(&self, txid: String, fee_rate: u64) -> Result<Arc<FeeBump>, WalletError> {
        let old = parse_txid(&txid)?;
        let state = self.read().clone();
        let b = client::build_bump(&state, &*self.seed()?, &old, fee_rate, &mut OsRng)?;
        Ok(Arc::new(FeeBump {
            details: FeeBumpDetails {
                txid: hex::encode(b.bump.tx.txid()),
                replaces: hex::encode(old),
                old_fee: b.old_fee,
                fee: b.fee,
                added_coins: b.added_coins as u64,
            },
            old,
            bump: b.bump,
        }))
    }

    /// Send a fee increase through every server. Unless one accepts it, the wallet goes on
    /// treating the old payment as the pending one. On [`WalletError::Unsure`] either of them may
    /// confirm, but never both.
    pub async fn submit_bump(
        &self,
        servers: Vec<Arc<dyn Server>>,
        bump: Arc<FeeBump>,
    ) -> Result<Sent, WalletError> {
        need_servers(&servers)?;
        let mut state = self.work()?;
        let txid = bump.bump.tx.txid();
        let sent = broadcast(&servers, "/v1/bump", &txid, &bump.bump.to_bytes()).await?;
        state.replace_pending(&bump.old, bump.bump.tx.to_bytes(), now());
        Ok(sent)
    }
}
