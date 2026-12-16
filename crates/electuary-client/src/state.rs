//! The wallet's saved state, and the balance and history derived from it.
//!
//! The state holds no secrets: public keys, the chain the wallet has checked, the filters it has
//! downloaded and the wallet's own transactions. Apps should still store it encrypted, because it
//! reveals the wallet's addresses and payments.

use std::collections::{BTreeMap, HashMap, HashSet};

use electuary_xsl::params::Network;
use electuary_xsl::types::{address_hash_v1, OutPoint, Output, Transaction, PK_LEN};
use electuary_xsl::Hash32;
use serde::{Deserialize, Serialize};

use crate::checkpoints::Checkpoint;
use crate::vault::{vault_addresses, WalletVault};
use crate::Error;

/// Consecutive unused addresses kept on each chain (receive and change), as in Scruple's wallet.
pub const GAP_LIMIT: u32 = 20;

pub(crate) mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer, T: AsRef<[u8]>>(v: &T, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: TryFrom<Vec<u8>>>(
        d: D,
    ) -> Result<T, D::Error> {
        from_hex(&String::deserialize(d)?)
    }

    /// Bytes of the right length from hex.
    pub fn from_hex<T: TryFrom<Vec<u8>>, E: serde::de::Error>(s: &str) -> Result<T, E> {
        let bytes = hex::decode(s).map_err(E::custom)?;
        T::try_from(bytes).map_err(|_| E::custom("wrong length"))
    }
}

/// The chain's block hashes and filters, which grow with every block, packed into one base64url
/// string each: hashes back to back, and filters each after its varint length. That keeps the
/// wallet file about a third the size of a list of hex strings. Lists of hex strings, as early
/// versions wrote, still load.
mod packed {
    use electuary_xsl::codec::{read_varint, write_varint};
    use electuary_xsl::vault::{base64url_decode, base64url_encode};
    use electuary_xsl::Hash32;
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Packed(String),
        HexList(Vec<String>),
    }

    fn hex_list<T: TryFrom<Vec<u8>>, E: Error>(list: Vec<String>) -> Result<Vec<T>, E> {
        list.iter().map(|s| super::hex_bytes::from_hex(s)).collect()
    }

    pub mod hashes {
        use super::*;

        pub fn serialize<S: Serializer>(v: &[Hash32], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&base64url_encode(v.as_flattened()))
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Hash32>, D::Error> {
            match Stored::deserialize(d)? {
                Stored::HexList(list) => hex_list(list),
                Stored::Packed(text) => {
                    let bytes = base64url_decode(&text).map_err(D::Error::custom)?;
                    if bytes.len() % 32 != 0 {
                        return Err(D::Error::custom("block hashes have a partial hash"));
                    }
                    Ok(bytes.as_chunks::<32>().0.to_vec())
                }
            }
        }
    }

    /// Byte strings of any length: filters and raw transactions.
    pub mod blobs {
        use super::*;

        pub fn serialize<S: Serializer>(v: &[Vec<u8>], s: S) -> Result<S::Ok, S::Error> {
            let mut out = Vec::with_capacity(v.iter().map(|f| f.len() + 2).sum());
            for f in v {
                write_varint(&mut out, f.len() as u64);
                out.extend_from_slice(f);
            }
            s.serialize_str(&base64url_encode(&out))
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Vec<u8>>, D::Error> {
            match Stored::deserialize(d)? {
                Stored::HexList(list) => hex_list(list),
                Stored::Packed(text) => {
                    let bytes = base64url_decode(&text).map_err(D::Error::custom)?;
                    let mut rest = bytes.as_slice();
                    let mut out = Vec::new();
                    while !rest.is_empty() {
                        let (len, used) = read_varint(rest).map_err(D::Error::custom)?;
                        let f = usize::try_from(len)
                            .ok()
                            .and_then(|len| rest.get(used..used.checked_add(len)?))
                            .ok_or_else(|| D::Error::custom("a filter runs past the end"))?;
                        out.push(f.to_vec());
                        rest = &rest[used + f.len()..];
                    }
                    Ok(out)
                }
            }
        }
    }
}

/// An address followed without its keys, such as a public donation address. A sync finds the
/// transactions that pay or spend from it, as it does for the wallet's own addresses, but they
/// count towards no balance: it's for apps that tally an address, not wallets that spend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedAddress {
    /// The address's hash.
    #[serde(with = "hex_bytes")]
    pub addr_hash: Hash32,
    /// Whether a sync has finished looking for it in every block the wallet holds.
    pub searched: bool,
}

/// A derived key's public half.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyEntry {
    /// HD index: even for receive, odd for change.
    pub index: u32,
    /// The 83-byte public key.
    #[serde(with = "hex_bytes")]
    pub pubkey: [u8; PK_LEN],
}

impl KeyEntry {
    /// The key's v1 address hash.
    pub fn addr_hash(&self) -> Hash32 {
        address_hash_v1(&self.pubkey)
    }
}

/// A confirmed transaction that pays or spends from the wallet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletTx {
    /// Block height.
    pub height: u64,
    /// Index in the block.
    pub tx_index: u32,
    /// When the block was mined, in Unix seconds. `None` if saved by versions up to 0.2.0.
    #[serde(default)]
    pub time: Option<u64>,
    /// The raw transaction.
    #[serde(with = "hex_bytes")]
    pub raw: Vec<u8>,
}

/// A transaction the wallet sent that hasn't confirmed yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingTx {
    /// The raw transaction.
    #[serde(with = "hex_bytes")]
    pub raw: Vec<u8>,
    /// Unix time it was sent.
    pub sent_at: u64,
}

/// How much of the chain a wallet has searched for its payments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Searched {
    /// Every block below this height has had its filter checked...
    pub height: u64,
    /// ...for the first this many of the wallet's keys.
    pub keys: u32,
}

/// Everything a wallet keeps between runs, apart from its seed.
///
/// It's safe to save at any time, including after a sync that failed or was dropped partway:
/// the next one carries on from there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletState {
    /// The network.
    pub network: String,
    /// Derived public keys, by index from 0 without gaps.
    pub keys: Vec<KeyEntry>,
    /// The release checkpoint the wallet's chain starts after, or `None` when it starts at
    /// genesis. Set by the first sync.
    #[serde(default)]
    pub anchor: Option<Checkpoint>,
    /// The first block that can hold the wallet's coins, if known. A first sync starts at a
    /// checkpoint below it rather than at genesis.
    #[serde(default)]
    pub birthday: Option<u64>,
    /// Hash of every block from [`WalletState::base`] to the synced tip.
    #[serde(with = "packed::hashes")]
    pub block_hashes: Vec<Hash32>,
    /// Every block's filter, from [`WalletState::base`] to the synced tip.
    #[serde(with = "packed::blobs")]
    pub filters: Vec<Vec<u8>>,
    /// How far the search for payments has got. `None` for a new wallet, and for ones saved by
    /// versions that only kept finished syncs: they have searched everything they hold.
    #[serde(default)]
    pub searched: Option<Searched>,
    /// Blocks still to download, as heights: matches (`true`) and their decoys. Kept so that a
    /// sync that's interrupted asks for the same decoys again. With fresh ones each time, the
    /// real matches would stand out as the blocks that keep coming back.
    #[serde(default)]
    pub downloads: Vec<(u64, bool)>,
    /// Confirmed transactions involving the wallet, ordered by position on the chain.
    pub txs: Vec<WalletTx>,
    /// Sent transactions waiting to confirm.
    pub pending: Vec<PendingTx>,
    /// Other unconfirmed transactions involving the wallet, as of the last sync: payments to it,
    /// and spends made elsewhere with the same seed.
    #[serde(default, with = "packed::blobs")]
    pub unconfirmed: Vec<Vec<u8>>,
    /// Multisig vaults the wallet watches.
    #[serde(default)]
    pub vaults: Vec<WalletVault>,
    /// Vaults this wallet is making, waiting for cosigners to reply.
    #[serde(default)]
    pub setups: Vec<crate::pairing::Setup>,
    /// Invites this wallet replied to, waiting for the finished vault.
    #[serde(default)]
    pub joins: Vec<crate::pairing::Join>,
    /// Addresses followed without their keys: see [`WalletState::watch`].
    #[serde(default)]
    pub watching: Vec<WatchedAddress>,
}

/// Whose coins: the wallet's own keys, or one of its vaults (by position in
/// [`WalletState::vaults`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    /// The wallet's single-key addresses.
    Wallet,
    /// A multisig vault.
    Vault(usize),
}

impl WalletState {
    /// An empty state for `network`.
    pub fn new(network: Network) -> Self {
        Self {
            network: network.name().to_string(),
            keys: Vec::new(),
            anchor: None,
            birthday: None,
            block_hashes: Vec::new(),
            filters: Vec::new(),
            searched: None,
            downloads: Vec::new(),
            txs: Vec::new(),
            pending: Vec::new(),
            unconfirmed: Vec::new(),
            vaults: Vec::new(),
            setups: Vec::new(),
            joins: Vec::new(),
            watching: Vec::new(),
        }
    }

    /// Follow an address without its keys. The next sync looks for it in every block the wallet
    /// holds, so a wallet that does this should keep them all (a large
    /// [`crate::SyncOptions::keep_blocks`]). Returns false if it was already followed.
    pub fn watch(&mut self, addr_hash: Hash32) -> bool {
        if self.watching.iter().any(|w| w.addr_hash == addr_hash) {
            return false;
        }
        self.watching.push(WatchedAddress {
            addr_hash,
            searched: false,
        });
        true
    }

    /// Stop following an address, and forget the transactions that concerned only it.
    pub fn unwatch(&mut self, addr_hash: &Hash32) {
        self.watching.retain(|w| w.addr_hash != *addr_hash);
        let still = self.followed();
        self.txs.retain(|t| {
            Transaction::from_bytes(&t.raw).is_ok_and(|tx| {
                tx.outputs.iter().any(|o| still.contains(&o.addr_hash))
                    || tx.auth.iter().any(|a| still.contains(&a.addr_hash()))
            })
        });
    }

    /// Every address a sync keeps transactions for: the ones the wallet owns and the ones it
    /// watches.
    pub(crate) fn followed(&self) -> HashSet<Hash32> {
        let mut out = self.all_owned();
        out.extend(self.watching.iter().map(|w| w.addr_hash));
        out
    }

    /// Forget the chain and every confirmed payment, so that the next sync checks every block
    /// again. The wallet keeps its addresses, its vaults and the payments it has sent that haven't
    /// confirmed.
    pub fn rescan(&mut self) {
        self.anchor = None;
        self.birthday = None;
        self.block_hashes.clear();
        self.filters.clear();
        self.searched = Some(Searched { height: 0, keys: 0 });
        self.downloads.clear();
        self.txs.clear();
        self.unconfirmed.clear();
        for wv in &mut self.vaults {
            (wv.scanned, wv.searched) = (false, 0);
        }
        for w in &mut self.watching {
            w.searched = false;
        }
    }

    /// The wallet's network.
    pub fn network(&self) -> Result<Network, Error> {
        Network::from_name(&self.network)
            .ok_or_else(|| Error::new(format!("unknown network {:?}", self.network)))
    }

    /// Height of the last synced block, if any.
    pub fn tip_height(&self) -> Option<u64> {
        (self.block_hashes.len() as u64)
            .checked_sub(1)
            .map(|n| self.base() + n)
    }

    /// Every unconfirmed transaction: the wallet's own pending ones, then the others it saw.
    fn unconfirmed_raws(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.pending.iter().map(|p| &p.raw).chain(&self.unconfirmed)
    }

    /// Map from address hash to HD index.
    pub fn address_index(&self) -> HashMap<Hash32, u32> {
        self.owned(Account::Wallet)
    }

    /// Map from address hash to index for every address `account` owns: the wallet's derived
    /// keys, or a vault's whole pool.
    pub fn owned(&self, account: Account) -> HashMap<Hash32, u32> {
        match account {
            Account::Wallet => self.keys.iter().map(|k| (k.addr_hash(), k.index)).collect(),
            Account::Vault(v) => {
                let vault = &self.vaults[v].vault;
                vault_addresses(vault, vault.pool_size())
                    .into_iter()
                    .zip(0..)
                    .collect()
            }
        }
    }

    /// Every account: the wallet, then each vault.
    pub fn accounts(&self) -> impl Iterator<Item = Account> {
        std::iter::once(Account::Wallet).chain((0..self.vaults.len()).map(Account::Vault))
    }

    /// Addresses a sync must look for: the wallet's derived keys, each vault's addresses up
    /// to its gap limit, and the addresses it watches.
    pub fn watched(&self) -> HashSet<Hash32> {
        let mut out: HashSet<Hash32> = self.keys.iter().map(KeyEntry::addr_hash).collect();
        for v in 0..self.vaults.len() {
            let count = self.required_count(Account::Vault(v));
            out.extend(vault_addresses(&self.vaults[v].vault, count));
        }
        out.extend(self.watching.iter().map(|w| w.addr_hash));
        out
    }

    /// Every address any account owns.
    pub fn all_owned(&self) -> HashSet<Hash32> {
        self.accounts()
            .flat_map(|a| self.owned(a).into_keys())
            .collect()
    }

    /// Indices that received or spent anything, confirmed or pending.
    pub fn used_indices(&self) -> HashSet<u32> {
        self.used_in(Account::Wallet)
    }

    /// Indices of `account` that received or spent anything, confirmed or pending.
    pub fn used_in(&self, account: Account) -> HashSet<u32> {
        let by_addr = self.owned(account);
        let mut used = HashSet::new();
        for raw in self
            .txs
            .iter()
            .map(|t| &t.raw)
            .chain(self.unconfirmed_raws())
        {
            if let Ok(tx) = Transaction::from_bytes(raw) {
                let addrs = tx
                    .outputs
                    .iter()
                    .map(|o| o.addr_hash)
                    .chain(tx.auth.iter().map(|a| a.addr_hash()));
                used.extend(addrs.filter_map(|a| by_addr.get(&a).copied()));
            }
        }
        used
    }

    /// The highest index the gap limit requires on both chains.
    pub fn required_key_count(&self) -> u32 {
        self.required_count(Account::Wallet)
    }

    /// How many of `account`'s addresses the gap limit requires watching. A vault's is capped
    /// at its pool.
    pub fn required_count(&self, account: Account) -> u32 {
        let used = self.used_in(account);
        let top = |parity: u32| {
            used.iter()
                .filter(|i| *i % 2 == parity)
                .max()
                .map_or(parity, |i| i + 2)
        };
        // GAP_LIMIT unused indices of each parity after the highest used one.
        let n = top(0).max(top(1)) + 2 * GAP_LIMIT;
        match account {
            Account::Wallet => n,
            Account::Vault(v) => n.min(self.vaults[v].vault.pool_size()),
        }
    }

    /// The lowest unused index with the given parity (0 for receive, 1 for change).
    pub fn next_unused(&self, parity: u32) -> u32 {
        self.next_unused_in(Account::Wallet, parity)
            .expect("the wallet's keys are unbounded")
    }

    /// The lowest unused index of `account` with the given parity, or `None` when a vault has
    /// used its whole pool. A single-address vault always uses index 0.
    pub fn next_unused_in(&self, account: Account, parity: u32) -> Option<u32> {
        let used = self.used_in(account);
        let limit = match account {
            Account::Wallet => u32::MAX,
            Account::Vault(v) => {
                let pool = self.vaults[v].vault.pool_size();
                if pool == 1 {
                    return Some(0);
                }
                pool
            }
        };
        (0..)
            .map(|i| 2 * i + parity)
            .take_while(|i| *i < limit)
            .find(|i| !used.contains(i))
    }

    /// Every coin the wallet's own keys have held, with its status.
    pub fn coins(&self) -> Vec<WalletCoin> {
        self.coins_in(Account::Wallet)
    }

    /// Every coin `account` has held, with its status.
    pub fn coins_in(&self, account: Account) -> Vec<WalletCoin> {
        let by_addr = self.owned(account);
        let mut coins: BTreeMap<OutPoint, WalletCoin> = BTreeMap::new();
        for wtx in &self.txs {
            let Ok(tx) = Transaction::from_bytes(&wtx.raw) else {
                continue;
            };
            for input in &tx.inputs {
                if let Some(c) = coins.get_mut(input) {
                    c.spent = Spent::Confirmed;
                }
            }
            let txid = tx.txid();
            for (i, out) in tx.outputs.iter().enumerate() {
                if let Some(&index) = by_addr.get(&out.addr_hash) {
                    let outpoint = OutPoint {
                        height: wtx.height,
                        tx_index: wtx.tx_index,
                        out_index: i as u32,
                    };
                    coins.insert(
                        outpoint,
                        WalletCoin {
                            outpoint: Some(outpoint),
                            txid,
                            output: out.clone(),
                            key_index: index,
                            coinbase: tx.is_coinbase(),
                            spent: Spent::No,
                        },
                    );
                }
            }
        }
        let mut list: Vec<WalletCoin> = Vec::new();
        for raw in self.unconfirmed_raws() {
            let Ok(tx) = Transaction::from_bytes(raw) else {
                continue;
            };
            for input in &tx.inputs {
                if let Some(c) = coins.get_mut(input) {
                    if c.spent == Spent::No {
                        c.spent = Spent::Pending;
                    }
                }
            }
            let txid = tx.txid();
            for out in &tx.outputs {
                if let Some(&index) = by_addr.get(&out.addr_hash) {
                    list.push(WalletCoin {
                        outpoint: None,
                        txid,
                        output: out.clone(),
                        key_index: index,
                        coinbase: false,
                        spent: Spent::No,
                    });
                }
            }
        }
        coins.into_values().chain(list).collect()
    }

    /// Balance of the wallet's own keys, split by what can be spent now.
    pub fn balance(&self) -> Result<Balance, Error> {
        self.balance_in(Account::Wallet)
    }

    /// Balance of `account`, split by what can be spent now.
    pub fn balance_in(&self, account: Account) -> Result<Balance, Error> {
        let maturity = self.network()?.coinbase_maturity();
        let tip = self.tip_height().unwrap_or(0);
        let mut b = Balance::default();
        for c in self.coins_in(account) {
            let amount = c.output.amount;
            match (c.spent, c.outpoint) {
                (Spent::Confirmed, _) => {}
                (Spent::Pending, _) => b.outgoing = b.outgoing.saturating_add(amount),
                (Spent::No, None) => b.incoming = b.incoming.saturating_add(amount),
                (Spent::No, Some(op)) if c.coinbase && tip + 1 < op.height + maturity => {
                    b.immature = b.immature.saturating_add(amount)
                }
                (Spent::No, Some(_)) => b.spendable = b.spendable.saturating_add(amount),
            }
        }
        Ok(b)
    }

    /// The wallet's own transactions with their effect on its balance, oldest first.
    pub fn history(&self) -> Vec<HistoryEntry> {
        self.history_in(Account::Wallet)
    }

    /// `account`'s transactions with their effect on its balance, oldest first.
    pub fn history_in(&self, account: Account) -> Vec<HistoryEntry> {
        let by_addr = self.owned(account);
        let mut values: HashMap<OutPoint, u64> = HashMap::new();
        let mut out = Vec::new();
        let mut entry = |tx: &Transaction, block: Option<&WalletTx>| {
            let height = block.map(|b| b.height);
            let received: u64 = tx
                .outputs
                .iter()
                .filter(|o| by_addr.contains_key(&o.addr_hash))
                .map(|o| o.amount)
                .sum();
            let coins: Vec<u64> = tx
                .inputs
                .iter()
                .filter_map(|i| values.get(i).copied())
                .collect();
            let spent: u64 = coins.iter().sum();
            let total: u64 = tx.outputs.iter().map(|o| o.amount).sum();
            let paid_all = !tx.inputs.is_empty() && coins.len() == tx.inputs.len();
            if let Some(b) = block {
                for (i, o) in tx.outputs.iter().enumerate() {
                    if by_addr.contains_key(&o.addr_hash) {
                        let op = OutPoint {
                            height: b.height,
                            tx_index: b.tx_index,
                            out_index: i as u32,
                        };
                        values.insert(op, o.amount);
                    }
                }
            }
            // Transactions of the wallet's other accounts don't belong here.
            let touches = received > 0
                || spent > 0
                || tx.auth.iter().any(|a| by_addr.contains_key(&a.addr_hash()));
            touches.then(|| HistoryEntry {
                height,
                time: block.and_then(|b| b.time),
                txid: tx.txid(),
                net: received as i128 - spent as i128,
                fee: spent.checked_sub(total).filter(|_| paid_all),
                paid: tx
                    .outputs
                    .iter()
                    .filter(|o| by_addr.contains_key(&o.addr_hash) == (spent == 0))
                    .cloned()
                    .collect(),
                coinbase: tx.is_coinbase(),
            })
        };
        for wtx in &self.txs {
            if let Ok(tx) = Transaction::from_bytes(&wtx.raw) {
                out.extend(entry(&tx, Some(wtx)));
            }
        }
        for raw in self.unconfirmed_raws() {
            if let Ok(tx) = Transaction::from_bytes(raw) {
                out.extend(entry(&tx, None));
            }
        }
        out
    }

    /// Swap the pending transaction `old_txid` for its fee bump `new_raw`.
    pub fn replace_pending(&mut self, old_txid: &Hash32, new_raw: Vec<u8>, sent_at: u64) {
        self.pending
            .retain(|p| Transaction::from_bytes(&p.raw).map_or(true, |t| t.txid() != *old_txid));
        self.pending.push(PendingTx {
            raw: new_raw,
            sent_at,
        });
    }

    /// Height of the first block the wallet holds: genesis, or the block after its anchor.
    pub fn base(&self) -> u64 {
        self.anchor.map_or(0, |a| a.height + 1)
    }

    /// The height the next block will have.
    pub fn next_height(&self) -> u64 {
        self.base() + self.block_hashes.len() as u64
    }

    /// The hash of the block at `height`, if the wallet holds it or it's the anchor.
    pub fn hash_at(&self, height: u64) -> Option<Hash32> {
        match self.anchor {
            Some(a) if a.height == height => Some(a.block_hash),
            _ => height
                .checked_sub(self.base())
                .and_then(|i| self.block_hashes.get(i as usize).copied()),
        }
    }

    /// The filter of the block at `height`, if the wallet holds it.
    pub fn filter_at(&self, height: u64) -> Option<&[u8]> {
        height
            .checked_sub(self.base())
            .and_then(|i| self.filters.get(i as usize))
            .map(Vec::as_slice)
    }

    /// Drop everything from height `height` up, after a reorg.
    pub(crate) fn rewind_to(&mut self, height: u64) {
        let h = height.saturating_sub(self.base()) as usize;
        self.block_hashes.truncate(h);
        self.filters.truncate(h);
        self.txs.retain(|t| t.height < height);
        self.downloads.retain(|(h, _)| *h < height);
        if let Some(s) = &mut self.searched {
            s.height = s.height.min(height);
        }
    }
}

/// Whether a coin has been spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spent {
    /// Unspent.
    No,
    /// Spent by a transaction that hasn't confirmed.
    Pending,
    /// Spent on chain.
    Confirmed,
}

/// A coin the wallet holds or held.
#[derive(Debug, Clone)]
pub struct WalletCoin {
    /// Where it is on the chain; `None` while its transaction is pending.
    pub outpoint: Option<OutPoint>,
    /// The creating transaction.
    pub txid: Hash32,
    /// The output.
    pub output: Output,
    /// The key that owns it.
    pub key_index: u32,
    /// Whether it's a coinbase output.
    pub coinbase: bool,
    /// Spend status.
    pub spent: Spent,
}

/// A wallet balance in grains.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Balance {
    /// Confirmed and spendable.
    pub spendable: u64,
    /// Mined but not yet mature.
    pub immature: u64,
    /// Unconfirmed payments to the wallet, including change from its own pending transactions.
    pub incoming: u64,
    /// Confirmed coins that unconfirmed transactions spend.
    pub outgoing: u64,
}

/// One line of history.
#[derive(Debug, Clone)]
pub struct HistoryEntry {
    /// Block height, or `None` while pending.
    pub height: Option<u64>,
    /// When its block was mined, in Unix seconds, if it has one and the wallet recorded it.
    pub time: Option<u64>,
    /// The txid.
    pub txid: Hash32,
    /// Change in the wallet's balance, in grains (negative for sends, fee included).
    pub net: i128,
    /// The fee in grains, if this account paid all of it.
    pub fee: Option<u64>,
    /// For a payment out, everyone else it paid: empty if the account only paid itself. For a
    /// payment in, the account's own outputs.
    pub paid: Vec<Output>,
    /// Whether it's a coinbase.
    pub coinbase: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chain_packs_and_old_hex_lists_still_load() {
        let mut state = WalletState::new(electuary_xsl::params::Network::Devnet);
        state.block_hashes = vec![[1; 32], [2; 32], [3; 32]];
        state.filters = vec![vec![], vec![7; 3], vec![9; 300]];
        let json = serde_json::to_value(&state).unwrap();
        assert!(json["block_hashes"].is_string() && json["filters"].is_string());
        let back: WalletState = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back.block_hashes, state.block_hashes);
        assert_eq!(back.filters, state.filters);

        let mut old = json.clone();
        old["block_hashes"] = serde_json::json!(state
            .block_hashes
            .iter()
            .map(hex::encode)
            .collect::<Vec<_>>());
        old["filters"] =
            serde_json::json!(state.filters.iter().map(hex::encode).collect::<Vec<_>>());
        let back: WalletState = serde_json::from_value(old).unwrap();
        assert_eq!(back.block_hashes, state.block_hashes);
        assert_eq!(back.filters, state.filters);

        let mut bad = json;
        bad["filters"] = serde_json::json!(electuary_xsl::vault::base64url_encode(&[5, 1, 2]));
        assert!(serde_json::from_value::<WalletState>(bad).is_err());
    }
}
