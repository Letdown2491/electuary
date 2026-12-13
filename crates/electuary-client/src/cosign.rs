//! Cosigning vault payments: proposing them, checking and signing what other cosigners send,
//! and finishing them, in the formats Scruple's wallets use.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use electuary_xsl::address::Address;
use electuary_xsl::check::{check_spend, SpentCoin};
use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::{Network, DUST_FLOOR, MAX_TX_SIZE, MIN_RELAY_FEE_PER_BYTE};
use electuary_xsl::partial::{MultisigDescriptor, PartialInput, PartialSig, PartialTx, Progress};
use electuary_xsl::types::{
    OutPoint, Output, SpentOutput, Transaction, ADDR_VERSION_V2, MAX_TX_IO, PK_LEN, SIG_LEN,
};
use electuary_xsl::vault::Vault;
use electuary_xsl::Hash32;
use rand_core::{CryptoRng, RngCore};
use serde::{Deserialize, Serialize};

use crate::send::Amount;
use crate::state::{Account, Spent, WalletState};
use crate::Error;

// Scruple's `partial.json`, field for field. Hashes are arrays of numbers, keys and signatures
// hex, and unknown fields are refused where Scruple refuses them.

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonPartialTx {
    spent_inputs: Vec<JsonInput>,
    outputs: Vec<JsonOutput>,
    multisig_descriptors: Vec<JsonDescriptor>,
    #[serde(default)]
    signatures: Vec<JsonSig>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonInput {
    outpoint: JsonOutPoint,
    utxo: JsonUtxo,
}

#[derive(Serialize, Deserialize)]
struct JsonOutPoint {
    height: u64,
    tx_index: u32,
    out_index: u32,
}

#[derive(Serialize, Deserialize)]
struct JsonUtxo {
    txid: Hash32,
    output: JsonOutput,
    is_coinbase: bool,
}

#[derive(Serialize, Deserialize)]
struct JsonOutput {
    addr_version: u8,
    addr_hash: Hash32,
    amount: u64,
}

#[derive(Serialize, Deserialize)]
struct JsonDescriptor {
    threshold: u8,
    pubkeys: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct JsonSig {
    addr_hash_hex: String,
    pubkey_hex: String,
    sig_hex: String,
}

impl From<&Output> for JsonOutput {
    fn from(o: &Output) -> Self {
        Self {
            addr_version: o.addr_version,
            addr_hash: o.addr_hash,
            amount: o.amount,
        }
    }
}

impl From<JsonOutput> for Output {
    fn from(o: JsonOutput) -> Self {
        Self {
            addr_version: o.addr_version,
            addr_hash: o.addr_hash,
            amount: o.amount,
        }
    }
}

fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    hex::decode_to_slice(s.trim(), &mut out).ok()?;
    Some(out)
}

/// Write a payment as Scruple's `partial.json`.
pub fn payment_json(p: &PartialTx) -> String {
    let json = JsonPartialTx {
        spent_inputs: p
            .inputs
            .iter()
            .map(|i| JsonInput {
                outpoint: JsonOutPoint {
                    height: i.outpoint.height,
                    tx_index: i.outpoint.tx_index,
                    out_index: i.outpoint.out_index,
                },
                utxo: JsonUtxo {
                    txid: i.spent.txid,
                    output: (&i.spent.output).into(),
                    is_coinbase: i.coinbase,
                },
            })
            .collect(),
        outputs: p.outputs.iter().map(JsonOutput::from).collect(),
        multisig_descriptors: p
            .descriptors
            .iter()
            .map(|d| JsonDescriptor {
                threshold: d.threshold,
                pubkeys: d.pubkeys.iter().map(hex::encode).collect(),
            })
            .collect(),
        signatures: p
            .signatures
            .iter()
            .map(|s| JsonSig {
                addr_hash_hex: hex::encode(s.addr_hash),
                pubkey_hex: hex::encode(s.pubkey),
                sig_hex: hex::encode(s.sig),
            })
            .collect(),
    };
    serde_json::to_string_pretty(&json).expect("plain data serializes")
}

fn parse_json(text: &str) -> Result<PartialTx, Error> {
    let json: JsonPartialTx = serde_json::from_str(text)
        .map_err(|e| Error::new(format!("that isn't a payment file Electuary can read: {e}")))?;
    let descriptors = json
        .multisig_descriptors
        .into_iter()
        .map(|d| {
            let pubkeys = d
                .pubkeys
                .iter()
                .map(|h| {
                    let mut pk = [0u8; PK_LEN];
                    hex::decode_to_slice(h, &mut pk)
                        .map(|()| pk)
                        .map_err(|_| Error::new("a vault key in the payment isn't valid"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(MultisigDescriptor {
                threshold: d.threshold,
                pubkeys,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let p = PartialTx {
        inputs: json
            .spent_inputs
            .into_iter()
            .map(|i| PartialInput {
                outpoint: OutPoint {
                    height: i.outpoint.height,
                    tx_index: i.outpoint.tx_index,
                    out_index: i.outpoint.out_index,
                },
                spent: SpentOutput {
                    txid: i.utxo.txid,
                    output: i.utxo.output.into(),
                },
                coinbase: i.utxo.is_coinbase,
            })
            .collect(),
        outputs: json.outputs.into_iter().map(Output::from).collect(),
        descriptors,
        // Scruple keeps signatures it can't read and skips them later; dropping them here
        // changes nothing it would do with them.
        signatures: json
            .signatures
            .iter()
            .filter_map(|s| {
                Some(PartialSig {
                    addr_hash: from_hex::<32>(&s.addr_hash_hex)?,
                    pubkey: from_hex::<PK_LEN>(&s.pubkey_hex)?,
                    sig: from_hex::<SIG_LEN>(&s.sig_hex)?,
                })
            })
            .collect(),
    };
    p.validate().map_err(Error::new)?;
    Ok(p)
}

/// Read a payment from Scruple's `partial.json` or an `xslms1:p:` message. A message names its
/// network, which must be `network`; a file doesn't.
pub fn parse_payment(text: &str, network: Network) -> Result<PartialTx, Error> {
    let text = text.trim();
    if text
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("xslms1:"))
    {
        let (net, p) = PartialTx::from_xslms(text).map_err(Error::new)?;
        if net != network {
            return Err(Error::new(format!(
                "that payment is for {}, not {}",
                net.name(),
                network.name()
            )));
        }
        Ok(p)
    } else {
        parse_json(text)
    }
}

// Proposing, reviewing, signing and finishing vault payments.

/// A vault payment this wallet proposed, before anyone signs it.
#[derive(Debug, Clone)]
pub struct Proposal {
    /// The payment, unsigned.
    pub payment: PartialTx,
    /// Grains the recipient gets.
    pub amount: u64,
    /// Fee in grains.
    pub fee: u64,
    /// Change back to the vault, in grains.
    pub change: u64,
    /// Size of the finished transaction in bytes.
    pub size: usize,
}

/// What a payment does, as a cosigner should see it before signing.
#[derive(Debug, Clone)]
pub struct Review {
    /// The vault it spends from, by position in [`WalletState::vaults`].
    pub vault: usize,
    /// Outputs that leave the vault.
    pub paid: Vec<Output>,
    /// Grains that go back to the vault's own addresses.
    pub change: u64,
    /// Fee in grains.
    pub fee: u64,
    /// Size of the finished transaction in bytes.
    pub size: usize,
    /// Anything a cosigner should know before signing.
    pub warnings: Vec<String>,
    /// Signatures collected and needed, per address.
    pub progress: Vec<Progress>,
}

fn varint_len(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// The signed size of a payment spending `coins` from vault addresses to `outputs`.
fn vault_spend_size(
    coins: &[PartialInput],
    outputs: &[Output],
    descs: &BTreeMap<Hash32, MultisigDescriptor>,
) -> usize {
    let addrs: BTreeSet<Hash32> = coins.iter().map(|c| c.spent.output.addr_hash).collect();
    let auth: usize = addrs
        .iter()
        .filter_map(|h| descs.get(h))
        .map(MultisigDescriptor::auth_len)
        .sum();
    let mut inputs: Vec<OutPoint> = coins.iter().map(|c| c.outpoint).collect();
    inputs.sort();
    let tx = Transaction {
        coinbase_height: None,
        inputs,
        outputs: outputs.to_vec(),
        auth: Vec::new(),
    };
    // The unsigned encoding ends with a one-byte zero auth count.
    tx.to_bytes().len() - 1 + varint_len(addrs.len() as u64) + auth
}

/// Coins kept for payments still open in vault `v`.
fn reserved(state: &WalletState, v: usize) -> BTreeSet<OutPoint> {
    state.vaults[v]
        .open
        .iter()
        .flat_map(|p| p.inputs.iter().map(|i| i.outpoint))
        .collect()
}

/// The vault index change should go to: the lowest unused odd one that no open payment uses.
fn change_index(state: &WalletState, v: usize) -> Result<u32, Error> {
    let vault = &state.vaults[v].vault;
    if vault.pool_size() == 1 {
        return Ok(0);
    }
    let used = state.used_in(Account::Vault(v));
    let in_open: HashSet<Hash32> = state.vaults[v]
        .open
        .iter()
        .flat_map(|p| p.outputs.iter().map(|o| o.addr_hash))
        .collect();
    (0..)
        .map(|i| 2 * i + 1)
        .take_while(|i| *i < vault.pool_size())
        .find(|i| !used.contains(i) && !in_open.contains(&vault.addr_hash_at(*i)))
        .ok_or_else(|| Error::new("every change address in this vault's pool has been used"))
}

/// Confirmed, mature, unspent coins of vault `v` that no open payment holds: all of them, or
/// exactly those in `only`.
fn spendable(
    state: &WalletState,
    v: usize,
    only: Option<&[OutPoint]>,
) -> Result<Vec<PartialInput>, Error> {
    let maturity = state.network()?.coinbase_maturity();
    let next_height = state.tip_height().map_or(0, |h| h + 1);
    let reserved = reserved(state, v);
    let coins: Vec<PartialInput> = state
        .coins_in(Account::Vault(v))
        .into_iter()
        .filter(|c| c.spent == Spent::No)
        .filter_map(|c| {
            let op = c.outpoint?;
            let immature = c.coinbase && next_height < op.height + maturity;
            (!immature && !reserved.contains(&op)).then_some(PartialInput {
                outpoint: op,
                spent: SpentOutput {
                    txid: c.txid,
                    output: c.output,
                },
                coinbase: c.coinbase,
            })
        })
        .collect();
    let Some(only) = only else {
        return Ok(coins);
    };
    only.iter()
        .map(|op| {
            coins
                .iter()
                .find(|c| c.outpoint == *op)
                .cloned()
                .ok_or_else(|| {
                    Error::new(format!(
                        "{}:{}:{} isn't a spendable coin of this vault: it may be spent, \
                         unconfirmed, not yet mature, or held by another open payment",
                        op.height, op.tx_index, op.out_index
                    ))
                })
        })
        .collect()
}

enum PlanError {
    /// Not enough money in the coins tried so far; more coins may help.
    Short(String),
    /// More coins won't help.
    Stop(String),
}

/// Propose a payment from vault `v` to `to`, choosing coins, the fee and change exactly as
/// Scruple's wallet does, so every cosigner's wallet would build the same payment. With
/// `only`, it spends exactly those coins.
pub fn propose(
    state: &WalletState,
    v: usize,
    to: &Address,
    amount: Amount,
    fee_rate: u64,
    only: Option<&[OutPoint]>,
) -> Result<Proposal, Error> {
    let vault = &state.vaults[v].vault;
    let rate = fee_rate.max(MIN_RELAY_FEE_PER_BYTE);
    let amount = match amount {
        Amount::Exact(a) if a < DUST_FLOOR => {
            return Err(Error::new(format!(
                "the smallest payment nodes relay is {DUST_FLOOR} grains"
            )))
        }
        Amount::Exact(a) => Some(a),
        Amount::All => None,
    };
    let index_of = state.owned(Account::Vault(v));
    let mut owned = spendable(state, v, only)?;
    owned.retain(|c| c.spent.output.amount > 0 && c.spent.output.addr_version == ADDR_VERSION_V2);
    if owned.is_empty() {
        return Err(Error::new("nothing in this vault is spendable yet"));
    }
    let descs: BTreeMap<Hash32, MultisigDescriptor> = owned
        .iter()
        .filter_map(|c| {
            let h = c.spent.output.addr_hash;
            let i = *index_of.get(&h)?;
            Some((
                h,
                MultisigDescriptor {
                    threshold: vault.threshold,
                    pubkeys: vault.pubkeys_at(i),
                },
            ))
        })
        .collect();
    let change_hash = vault.addr_hash_at(change_index(state, v)?);
    let recipient = |amount| Output {
        addr_version: to.version,
        addr_hash: to.hash,
        amount,
    };
    let change_out = |amount| Output {
        addr_version: ADDR_VERSION_V2,
        addr_hash: change_hash,
        amount,
    };
    let fee_at = |bytes: usize| -> Result<u64, PlanError> {
        (bytes as u64)
            .checked_mul(rate)
            .ok_or_else(|| PlanError::Stop("the fee is too large".into()))
    };
    let too_big = || {
        PlanError::Stop(format!(
            "the payment would be over the {MAX_TX_SIZE}-byte limit; spend fewer coins"
        ))
    };

    // Outputs, fee, amount sent, change and size for a given set of coins.
    type Plan = (Vec<Output>, u64, u64, u64, usize);
    let plan = |sel: &[PartialInput]| -> Result<Plan, PlanError> {
        if sel.len() > MAX_TX_IO as usize {
            return Err(PlanError::Stop("the payment needs too many coins".into()));
        }
        let total: u64 = sel
            .iter()
            .try_fold(0u64, |s, c| s.checked_add(c.spent.output.amount))
            .ok_or_else(|| PlanError::Stop("the coins add up to too much".into()))?;
        let size = |outs: &[Output]| vault_spend_size(sel, outs, &descs);
        match amount {
            None => {
                let mut estimate = total;
                let mut best = None;
                for _ in 0..4 {
                    let b = size(&[recipient(estimate)]);
                    if b > MAX_TX_SIZE {
                        return Err(too_big());
                    }
                    let fee = fee_at(b)?;
                    if total <= fee {
                        return Err(PlanError::Short("the vault holds less than the fee".into()));
                    }
                    let send = total - fee;
                    let actual = size(&[recipient(send)]);
                    if actual > b {
                        break;
                    }
                    best = Some((actual, fee, send));
                    if actual == b {
                        break;
                    }
                    estimate = send;
                }
                let (bytes, fee, send) =
                    best.ok_or_else(|| PlanError::Stop("couldn't settle on a fee".into()))?;
                if send < DUST_FLOOR {
                    return Err(PlanError::Short(
                        "after the fee, too little is left to send".into(),
                    ));
                }
                Ok((vec![recipient(send)], fee, send, 0, bytes))
            }
            Some(amt) => {
                let mut best_two = None;
                let mut blocked = false;
                if total > amt {
                    let mut estimate = total - amt;
                    for _ in 0..4 {
                        let b2 = size(&[recipient(amt), change_out(estimate)]);
                        if b2 > MAX_TX_SIZE {
                            blocked = true;
                            break;
                        }
                        let fee = fee_at(b2)?;
                        let Some(target) = amt.checked_add(fee) else {
                            return Err(PlanError::Stop("the amount is too large".into()));
                        };
                        if total < target || total - target < DUST_FLOOR {
                            break;
                        }
                        let change = total - target;
                        let actual = size(&[recipient(amt), change_out(change)]);
                        if actual > b2 {
                            break;
                        }
                        best_two = Some((actual, fee, change));
                        if actual == b2 {
                            break;
                        }
                        estimate = change;
                    }
                }
                if let Some((bytes, fee, change)) = best_two {
                    return Ok((
                        vec![recipient(amt), change_out(change)],
                        fee,
                        amt,
                        change,
                        bytes,
                    ));
                }
                let b1 = size(&[recipient(amt)]);
                if b1 > MAX_TX_SIZE {
                    return Err(too_big());
                }
                let need = fee_at(b1)?;
                let target = amt
                    .checked_add(need)
                    .ok_or_else(|| PlanError::Stop("the amount is too large".into()))?;
                if total < target {
                    return Err(PlanError::Short(format!(
                        "not enough spendable in the vault: {total} grains, and this needs {target}"
                    )));
                }
                let fee = total - amt;
                if blocked && fee - need >= DUST_FLOOR {
                    return Err(PlanError::Stop(format!(
                        "change would push the payment over the {MAX_TX_SIZE}-byte limit, and \
                         leaving it out would add {} grains to the fee; spend fewer coins, or \
                         send everything",
                        fee - need
                    )));
                }
                Ok((vec![recipient(amt)], fee, amt, 0, b1))
            }
        }
    };

    owned.sort_by(|a, b| {
        b.spent
            .output
            .amount
            .cmp(&a.spent.output.amount)
            .then_with(|| a.outpoint.cmp(&b.outpoint))
    });
    let (selected, (outputs, fee, sent, change, size)) = match (only.is_some(), amount) {
        (false, Some(amt)) => {
            let mut picked = Vec::new();
            let mut total = 0u64;
            let mut last = None;
            let mut solved = None;
            for coin in owned {
                total = total.saturating_add(coin.spent.output.amount);
                picked.push(coin);
                if total >= amt {
                    match plan(&picked) {
                        Ok(p) => {
                            solved = Some(p);
                            break;
                        }
                        Err(PlanError::Short(e)) => last = Some(e),
                        Err(PlanError::Stop(e)) => return Err(Error::new(e)),
                    }
                }
            }
            let p = solved.ok_or_else(|| {
                Error::new(last.unwrap_or_else(|| {
                    format!("not enough spendable in the vault: {total} grains, plus the fee")
                }))
            })?;
            (picked, p)
        }
        _ => {
            let p =
                plan(&owned).map_err(|(PlanError::Short(e) | PlanError::Stop(e))| Error::new(e))?;
            (owned, p)
        }
    };
    let used: Vec<MultisigDescriptor> = selected
        .iter()
        .filter_map(|c| descs.get(&c.spent.output.addr_hash).cloned())
        .collect();
    let payment = PartialTx::new(selected, outputs, used).map_err(Error::new)?;
    Ok(Proposal {
        payment,
        amount: sent,
        fee,
        change,
        size,
    })
}

/// The vault a payment spends from: the one owning most of its coins.
pub fn find_vault(state: &WalletState, p: &PartialTx) -> Option<usize> {
    (0..state.vaults.len())
        .map(|v| {
            let owned = state.owned(Account::Vault(v));
            let n = p
                .inputs
                .iter()
                .filter(|i| owned.contains_key(&i.spent.output.addr_hash))
                .count();
            (n, v)
        })
        .filter(|(n, _)| *n > 0)
        .max_by_key(|(n, v)| (*n, std::cmp::Reverse(*v)))
        .map(|(_, v)| v)
}

/// The cosigner of `vault` who owns `pubkey` at address `index`. The index comes from
/// [`WalletState::owned`], which is worth building once for many lookups.
pub fn cosigner_of(vault: &Vault, index: u32, pubkey: &[u8; PK_LEN]) -> Option<usize> {
    vault
        .cosigners
        .iter()
        .position(|c| c.pool.get(index as usize) == Some(pubkey))
}

/// The cosigners, by position, who have signed for every one of the vault's addresses in a
/// payment.
pub fn signers(state: &WalletState, review: &Review) -> Vec<usize> {
    let vault = &state.vaults[review.vault].vault;
    let owned = state.owned(Account::Vault(review.vault));
    (0..vault.cosigners.len())
        .filter(|&c| {
            review
                .progress
                .iter()
                .filter_map(|p| Some((p, *owned.get(&p.addr_hash)?)))
                .all(|(p, index)| {
                    p.signed
                        .iter()
                        .any(|pk| cosigner_of(vault, index, pk) == Some(c))
                })
        })
        .collect()
}

/// Fees above this many grains a byte get a warning: the minimum is 1.
const HIGH_FEE_RATE: u64 = 20;

/// Check a payment against the wallet's own view of the chain and say what it does.
pub fn review(state: &WalletState, p: &PartialTx) -> Result<Review, Error> {
    let v = find_vault(state, p)
        .ok_or_else(|| Error::new("this payment doesn't spend from any vault in this wallet"))?;
    let owned = state.owned(Account::Vault(v));
    let mut warnings = Vec::new();

    let mut paid = Vec::new();
    let mut change = 0u64;
    for o in &p.outputs {
        if o.addr_version == ADDR_VERSION_V2 && owned.contains_key(&o.addr_hash) {
            change = change.saturating_add(o.amount);
        } else {
            paid.push(o.clone());
        }
    }

    let known: HashMap<OutPoint, crate::state::WalletCoin> = state
        .coins_in(Account::Vault(v))
        .into_iter()
        .filter_map(|c| Some((c.outpoint?, c)))
        .collect();
    let (mut foreign, mut unknown, mut wrong, mut spent) = (0, 0, 0, 0);
    for i in &p.inputs {
        if !owned.contains_key(&i.spent.output.addr_hash) {
            foreign += 1;
            continue;
        }
        match known.get(&i.outpoint) {
            None => unknown += 1,
            Some(c) if c.txid != i.spent.txid || c.output != i.spent.output => wrong += 1,
            Some(c) if c.spent != Spent::No => spent += 1,
            Some(_) => {}
        }
    }
    let coins = |n: usize| {
        if n == 1 {
            "1 coin".to_string()
        } else {
            format!("{n} coins")
        }
    };
    if foreign > 0 {
        warnings.push(format!(
            "it also spends {} that aren't this vault's, which need other signatures",
            coins(foreign)
        ));
    }
    if unknown > 0 {
        warnings.push(format!(
            "it spends {} your wallet doesn't know about: sync, or ask whoever proposed it",
            coins(unknown)
        ));
    }
    if wrong > 0 {
        warnings.push(format!(
            "it describes {} differently from the chain your wallet follows, so the network \
             would reject it",
            coins(wrong)
        ));
    }
    if spent > 0 {
        warnings.push(format!("{} it spends are already spent", coins(spent)));
    }

    let fee = p.fee();
    let size = p.signed_size().map_err(Error::new)?;
    let rate = fee / size.max(1) as u64;
    let paid_total: u64 = paid.iter().map(|o| o.amount).fold(0, u64::saturating_add);
    if rate > HIGH_FEE_RATE {
        warnings.push(format!(
            "the fee is {rate} grains a byte, far above the usual 1"
        ));
    } else if paid_total > 0 && fee.saturating_mul(10) > paid_total {
        warnings.push("the fee is more than a tenth of the amount paid".into());
    }
    if paid.is_empty() {
        warnings.push("it pays nobody: every output goes back to the vault".into());
    }

    Ok(Review {
        vault: v,
        paid,
        change,
        fee,
        size,
        warnings,
        progress: p.progress().map_err(Error::new)?,
    })
}

/// Add this wallet's signatures to a payment from one of its vaults. Returns how many were
/// added. Only the addresses of the vault [`review`] describes are signed: never the wallet's
/// own single-key coins, nor another vault's, which a proposer could otherwise slip into the
/// payment.
pub fn sign(
    state: &WalletState,
    seed: &MasterSeed,
    p: &mut PartialTx,
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<usize, Error> {
    let v = find_vault(state, p)
        .ok_or_else(|| Error::new("this payment doesn't spend from any vault in this wallet"))?;
    let me = state.vaults[v]
        .me
        .ok_or_else(|| Error::new("this wallet only watches the vault, so it can't sign"))?;
    let owned = state.owned(Account::Vault(v));
    let vault = &state.vaults[v].vault;
    p.sign(
        |version, addr, pk| {
            let pk = pk.filter(|_| version == ADDR_VERSION_V2)?;
            let index = *owned.get(addr)?;
            (vault.cosigners[me].pool[index as usize] == *pk)
                .then(|| seed.vault_key_at(vault.account, index))
        },
        rng,
    )
    .map_err(Error::new)
}

/// Keep a payment among its vault's open ones, combining it with any earlier copy, so its
/// coins aren't proposed again.
pub fn remember(state: &mut WalletState, p: &PartialTx) {
    let Some(v) = find_vault(state, p) else {
        return;
    };
    let open = &mut state.vaults[v].open;
    match open.iter_mut().find(|o| o.txid() == p.txid()) {
        Some(o) => {
            let _ = o.merge(p);
        }
        None => open.push(p.clone()),
    }
}

/// The open payment with this txid, from any vault.
pub fn open_payment<'a>(state: &'a WalletState, txid: &Hash32) -> Option<&'a PartialTx> {
    state
        .vaults
        .iter()
        .flat_map(|v| &v.open)
        .find(|p| p.txid() == *txid)
}

/// Stop keeping a payment open, so its coins can be proposed again. Returns whether it was
/// there.
pub fn forget(state: &mut WalletState, txid: &Hash32) -> bool {
    let mut found = false;
    for v in &mut state.vaults {
        let before = v.open.len();
        v.open.retain(|p| p.txid() != *txid);
        found |= v.open.len() != before;
    }
    found
}

/// Drop open payments whose coins have been spent, by them or by anything else.
pub fn prune(state: &mut WalletState) {
    for v in 0..state.vaults.len() {
        let spent: HashSet<OutPoint> = state
            .coins_in(Account::Vault(v))
            .into_iter()
            .filter(|c| c.spent != Spent::No)
            .filter_map(|c| c.outpoint)
            .collect();
        state.vaults[v]
            .open
            .retain(|p| !p.inputs.iter().any(|i| spent.contains(&i.outpoint)));
    }
}

/// Build the finished transaction and check it as a node would before it's submitted.
pub fn finish(state: &WalletState, p: &PartialTx) -> Result<Transaction, Error> {
    let tx = p.finalize().map_err(Error::new)?;
    let coins: Vec<SpentCoin> = p
        .inputs
        .iter()
        .map(|i| SpentCoin {
            spent: i.spent.clone(),
            coinbase: i.coinbase,
            height: i.outpoint.height,
        })
        .collect();
    let next = state.tip_height().map_or(0, |h| h + 1);
    check_spend(&tx, &coins, next, state.network()?.coinbase_maturity()).map_err(Error::new)?;
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_core::SeedableRng;

    #[test]
    fn only_the_reviewed_vault_is_signed() {
        use electuary_xsl::partial::{MultisigDescriptor, PartialInput};
        use electuary_xsl::types::{Output, SpentOutput};
        use electuary_xsl::vault::{Cosigner, CosignerRole};

        let me = MasterSeed::from_bytes([1; 64]);
        let other = MasterSeed::from_bytes([2; 64]);
        let mut state = WalletState::new(Network::Devnet);
        for account in [1, 2] {
            let cosigners = [&me, &other]
                .iter()
                .map(|seed| Cosigner {
                    role: CosignerRole::Desktop,
                    label: "x".into(),
                    pool: seed.vault_pool(account, 2, &|_| {}),
                    reserve: Vec::new(),
                })
                .collect();
            let vault = Vault::new(format!("v{account}"), 2, account, cosigners).unwrap();
            crate::vault::add_vault(&mut state, vault, &me).unwrap();
        }
        // Two coins from the first vault, and one from the second slipped in with them.
        let spends = [(0, 0), (0, 1), (1, 0)];
        let hash = |(v, i): (usize, u32)| state.vaults[v].vault.addr_hash_at(i);
        let output = |addr_hash, amount| Output {
            addr_version: ADDR_VERSION_V2,
            addr_hash,
            amount,
        };
        let inputs = (1u64..)
            .zip(spends)
            .map(|(height, at)| PartialInput {
                outpoint: OutPoint {
                    height,
                    tx_index: 1,
                    out_index: 0,
                },
                spent: SpentOutput {
                    txid: [height as u8; 32],
                    output: output(hash(at), 1_000_000),
                },
                coinbase: false,
            })
            .collect();
        let descriptors = spends
            .iter()
            .map(|&(v, i)| MultisigDescriptor::new(2, state.vaults[v].vault.pubkeys_at(i)).unwrap())
            .collect();
        let outputs = vec![output([9; 32], 2_900_000)];
        let mut p = PartialTx::new(inputs, outputs, descriptors).unwrap();

        let mut rng = rand_chacha::ChaCha20Rng::from_seed([3; 32]);
        assert_eq!(sign(&state, &me, &mut p, &mut rng).unwrap(), 2);
        assert!(p.signatures.iter().all(|s| s.addr_hash != hash((1, 0))));
    }

    #[test]
    fn payment_files_refuse_junk_without_panicking() {
        let net = Network::Testnet;
        for junk in [
            "",
            "{}",
            "[]",
            "null",
            "xslms1:",
            "xslms1:p:",
            "XSLMS1:P:AAAA",
            "xslms1:v:AAAA",
            "{\"spent_inputs\":[],\"outputs\":[],\"multisig_descriptors\":[]}",
            "{\"spent_inputs\":[],\"outputs\":[],\"multisig_descriptors\":[],\"extra\":1}",
            "é",
        ] {
            assert!(parse_payment(junk, net).is_err(), "{junk:?}");
        }
    }
}
