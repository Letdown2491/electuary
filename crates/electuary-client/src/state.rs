//! The wallet's saved state, and the balance and history derived from it.
//!
//! The state holds no secrets: public keys, the chain the wallet has checked, the filters it has
//! downloaded and the wallet's own transactions. Apps should still store it encrypted, because it
//! reveals the wallet's addresses and payments.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use xsl_core::params::Network;
use xsl_core::types::{address_hash_v1, OutPoint, Output, Transaction, PK_LEN};
use xsl_core::Hash32;

use crate::checkpoints::Checkpoint;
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
        let s = String::deserialize(d)?;
        let bytes = hex::decode(&s).map_err(serde::de::Error::custom)?;
        T::try_from(bytes).map_err(|_| serde::de::Error::custom("wrong length"))
    }
}

mod hex_list {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer, T: AsRef<[u8]>>(v: &[T], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(v.iter().map(hex::encode))
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: TryFrom<Vec<u8>>>(
        d: D,
    ) -> Result<Vec<T>, D::Error> {
        Vec::<String>::deserialize(d)?
            .into_iter()
            .map(|s| {
                let bytes = hex::decode(&s).map_err(serde::de::Error::custom)?;
                T::try_from(bytes).map_err(|_| serde::de::Error::custom("wrong length"))
            })
            .collect()
    }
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

/// Everything a wallet keeps between runs, apart from its seed.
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
    #[serde(with = "hex_list")]
    pub block_hashes: Vec<Hash32>,
    /// Every block's filter, from [`WalletState::base`] to the synced tip.
    #[serde(with = "hex_list")]
    pub filters: Vec<Vec<u8>>,
    /// Confirmed transactions involving the wallet, ordered by position on the chain.
    pub txs: Vec<WalletTx>,
    /// Sent transactions waiting to confirm.
    pub pending: Vec<PendingTx>,
    /// Other unconfirmed transactions involving the wallet, as of the last sync: payments to it,
    /// and spends made elsewhere with the same seed.
    #[serde(default, with = "hex_list")]
    pub unconfirmed: Vec<Vec<u8>>,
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
            txs: Vec::new(),
            pending: Vec::new(),
            unconfirmed: Vec::new(),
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
        self.keys.iter().map(|k| (k.addr_hash(), k.index)).collect()
    }

    /// Indices that received or spent anything, confirmed or pending.
    pub fn used_indices(&self) -> HashSet<u32> {
        let by_addr = self.address_index();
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
        let used = self.used_indices();
        let top = |parity: u32| {
            used.iter()
                .filter(|i| *i % 2 == parity)
                .max()
                .map_or(parity, |i| i + 2)
        };
        // GAP_LIMIT unused indices of each parity after the highest used one.
        top(0).max(top(1)) + 2 * GAP_LIMIT
    }

    /// The lowest unused index with the given parity (0 for receive, 1 for change).
    pub fn next_unused(&self, parity: u32) -> u32 {
        let used = self.used_indices();
        (0..)
            .map(|i| 2 * i + parity)
            .find(|i| !used.contains(i))
            .expect("unbounded")
    }

    /// Every coin the wallet has held, with its status.
    pub fn coins(&self) -> Vec<WalletCoin> {
        let by_addr = self.address_index();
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

    /// Balance, split by what can be spent now.
    pub fn balance(&self) -> Result<Balance, Error> {
        let maturity = self.network()?.coinbase_maturity();
        let tip = self.tip_height().unwrap_or(0);
        let mut b = Balance::default();
        for c in self.coins() {
            let amount = c.output.amount;
            match (c.spent, c.outpoint) {
                (Spent::Confirmed, _) => {}
                (Spent::Pending, _) => b.outgoing += amount,
                (Spent::No, None) => b.incoming += amount,
                (Spent::No, Some(op)) if c.coinbase && tip + 1 < op.height + maturity => {
                    b.immature += amount
                }
                (Spent::No, Some(_)) => b.spendable += amount,
            }
        }
        Ok(b)
    }

    /// The wallet's transactions with their effect on the balance, oldest first.
    pub fn history(&self) -> Vec<HistoryEntry> {
        let by_addr = self.address_index();
        let mut values: HashMap<OutPoint, u64> = HashMap::new();
        let mut out = Vec::new();
        let mut entry = |tx: &Transaction, height: Option<u64>, tx_index: u32| {
            let received: u64 = tx
                .outputs
                .iter()
                .filter(|o| by_addr.contains_key(&o.addr_hash))
                .map(|o| o.amount)
                .sum();
            let spent: u64 = tx.inputs.iter().filter_map(|i| values.get(i)).sum();
            if let Some(h) = height {
                for (i, o) in tx.outputs.iter().enumerate() {
                    if by_addr.contains_key(&o.addr_hash) {
                        let op = OutPoint {
                            height: h,
                            tx_index,
                            out_index: i as u32,
                        };
                        values.insert(op, o.amount);
                    }
                }
            }
            HistoryEntry {
                height,
                txid: tx.txid(),
                net: received as i128 - spent as i128,
                coinbase: tx.is_coinbase(),
            }
        };
        for wtx in &self.txs {
            if let Ok(tx) = Transaction::from_bytes(&wtx.raw) {
                out.push(entry(&tx, Some(wtx.height), wtx.tx_index));
            }
        }
        for raw in self.unconfirmed_raws() {
            if let Ok(tx) = Transaction::from_bytes(raw) {
                out.push(entry(&tx, None, 0));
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
    /// The txid.
    pub txid: Hash32,
    /// Change in the wallet's balance, in grains (negative for sends, fee included).
    pub net: i128,
    /// Whether it's a coinbase.
    pub coinbase: bool,
}
