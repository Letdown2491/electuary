//! Building and signing single-sig spends in Scruple's canonical form.

use rand_core::{CryptoRng, RngCore};

use crate::keys::KeyPair;
use crate::types::{OutPoint, Output, SpentOutput, Transaction, TxAuth, PK_LEN, SIG_LEN};
use crate::Hash32;

/// A coin to spend: where it is and what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coin {
    /// Its position on the chain.
    pub outpoint: OutPoint,
    /// The creating transaction's txid and the output.
    pub spent: SpentOutput,
}

/// Put inputs and outputs in Scruple's canonical order and return the unsigned transaction,
/// with the coins reordered to match its inputs.
pub fn unsigned_spend(mut coins: Vec<Coin>, mut outputs: Vec<Output>) -> (Transaction, Vec<Coin>) {
    coins.sort_by_key(|c| c.outpoint);
    outputs.sort();
    let tx = Transaction {
        coinbase_height: None,
        inputs: coins.iter().map(|c| c.outpoint).collect(),
        outputs,
        auth: Vec::new(),
    };
    (tx, coins)
}

/// The distinct v1 addresses `coins` spend from, in auth-entry order.
fn spending_addresses(coins: &[Coin]) -> Vec<Hash32> {
    let mut addrs: Vec<Hash32> = coins.iter().map(|c| c.spent.output.addr_hash).collect();
    addrs.sort_unstable();
    addrs.dedup();
    addrs
}

/// The exact size of the signed transaction. Single-sig auth entries have a fixed size, so this
/// is known before signing.
pub fn signed_size(coins: &[Coin], outputs: &[Output]) -> usize {
    let (mut tx, coins) = unsigned_spend(coins.to_vec(), outputs.to_vec());
    tx.auth = spending_addresses(&coins)
        .iter()
        .map(|_| TxAuth::SingleSig {
            pubkey: [0u8; PK_LEN],
            sig: [0u8; SIG_LEN],
        })
        .collect();
    tx.to_bytes().len()
}

/// Sign `tx`, whose inputs spend `coins` in order. `key_for` returns the key of a v1 address.
pub fn sign_spend<'k>(
    tx: &mut Transaction,
    coins: &[Coin],
    key_for: impl Fn(&Hash32) -> Option<&'k KeyPair>,
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<(), String> {
    if coins
        .iter()
        .map(|c| c.outpoint)
        .ne(tx.inputs.iter().copied())
    {
        return Err("coins don't match the transaction's inputs".into());
    }
    if coins.iter().any(|c| c.spent.output.addr_version != 1) {
        return Err("only single-key addresses can be spent".into());
    }
    let spent: Vec<SpentOutput> = coins.iter().map(|c| c.spent.clone()).collect();
    let sighash = tx.sighash(&spent);
    let mut auth = Vec::new();
    for addr in spending_addresses(coins) {
        let key = key_for(&addr).ok_or("no key for a spent address")?;
        if key.address_hash() != addr {
            return Err("key doesn't match the spent address".into());
        }
        auth.push(TxAuth::SingleSig {
            pubkey: key.pubkey,
            sig: key.sign(&sighash, rng)?,
        });
    }
    tx.auth = auth;
    Ok(())
}
