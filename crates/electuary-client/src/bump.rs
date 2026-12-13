//! Fee bumps: replacing a stuck transaction with one that pays more, the way Scruple's wallet
//! does (Ownership-Proven First-Seen-Safe RBF). Every output that pays someone else stays
//! exactly as it was, so a bump never takes money back from a recipient.

use electuary_xsl::params::{
    DUST_FLOOR, MAX_STANDARD_TX_OUTPUTS, MAX_TX_SIZE, MIN_RELAY_FEE_PER_BYTE,
};
use electuary_xsl::tx::{signed_size, unsigned_spend, Coin};
use electuary_xsl::types::{
    rbf_shrink_sighash, Output, RbfShrinkProof, SpentOutput, Transaction, TxAuth, TxBump,
    ADDR_VERSION_V1, MAX_TX_IO,
};
use electuary_xsl::Hash32;
use rand_core::{CryptoRng, RngCore};

use crate::key_hash;
use crate::send::{sign_with_wallet, spendable_coins, usable_rate};
use crate::state::{Spent, WalletState};
use crate::Error;

/// A signed fee bump, ready to submit.
#[derive(Debug, Clone)]
pub struct FeeBump {
    /// The bump: the replacement and any shrink proof.
    pub bump: TxBump,
    /// The old transaction's fee, in grains.
    pub old_fee: u64,
    /// The replacement's fee, in grains.
    pub fee: u64,
    /// Coins added to pay for it, beyond the old transaction's.
    pub added_coins: usize,
}

/// The least fee a replacement of `new_size` bytes must pay, as Scruple's nodes require: at
/// least `fee_rate`, more than the old fee by the relay minimum for the new size, and a higher
/// rate than the old transaction by the relay minimum.
fn required_fee(fee_rate: u64, old_fee: u64, old_size: u64, new_size: u64) -> u64 {
    let min = MIN_RELAY_FEE_PER_BYTE;
    let by_rate = new_size * fee_rate.max(min);
    let by_abs = old_fee + new_size * min;
    let by_old_rate = (u128::from(old_fee) * u128::from(new_size)
        + u128::from(min) * u128::from(new_size) * u128::from(old_size))
    .div_ceil(u128::from(old_size)) as u64;
    by_rate.max(by_abs).max(by_old_rate)
}

/// Build and sign a bump of the wallet's pending transaction `txid` to `fee_rate` grains per
/// byte. Takes the extra fee from the wallet's own change when it can, otherwise adds coins.
pub fn build_bump(
    state: &WalletState,
    seed: &electuary_xsl::keys::MasterSeed,
    txid: &Hash32,
    fee_rate: u64,
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<FeeBump, Error> {
    let old = state
        .pending
        .iter()
        .filter_map(|p| Transaction::from_bytes(&p.raw).ok())
        .find(|t| t.txid() == *txid)
        .ok_or_else(|| Error::new("no pending transaction with that txid"))?;

    // The coins the old transaction spends, still confirmed and spent only by it.
    let coins = state.coins();
    let mut old_coins = Vec::new();
    for op in &old.inputs {
        let c = coins
            .iter()
            .find(|c| c.outpoint == Some(*op) && c.spent == Spent::Pending)
            .ok_or_else(|| {
                Error::new("that transaction's coins are no longer pending; it may have confirmed")
            })?;
        if c.output.addr_version != ADDR_VERSION_V1 {
            return Err(Error::new("only single-key spends can be bumped"));
        }
        old_coins.push(Coin {
            outpoint: *op,
            spent: SpentOutput {
                txid: c.txid,
                output: c.output.clone(),
            },
        });
    }
    let old_in: u64 = old_coins.iter().map(|c| c.spent.output.amount).sum();
    let old_out: u64 = old.outputs.iter().map(|o| o.amount).sum();
    let old_fee = old_in
        .checked_sub(old_out)
        .ok_or_else(|| Error::new("the pending transaction spends more than its coins"))?;
    let old_size = old.to_bytes().len() as u64;
    let old_txid = old.txid();
    let fee_rate = usable_rate(fee_rate);
    let need = |size: usize| required_fee(fee_rate, old_fee, old_size, size as u64);

    // Strategy 1: shrink or drop the wallet's own change, keeping every other output.
    let by_addr = state.address_index();
    let change = old
        .outputs
        .iter()
        .enumerate()
        .filter(|(_, o)| o.addr_version == ADDR_VERSION_V1)
        .filter_map(|(i, o)| by_addr.get(&o.addr_hash).map(|k| (i, o, *k)))
        .max_by_key(|(_, o, k)| (k % 2 == 1, o.amount));
    if let Some((ci, chg, key_index)) = change {
        let others: Vec<Output> = old
            .outputs
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != ci)
            .map(|(_, o)| o.clone())
            .collect();
        let others_sum = old_out - chg.amount;
        let mut plan: Option<(Vec<Output>, u64)> = None;
        // Keep a smaller change output. Sized with the old amount, an upper bound.
        let mut with_chg = others.clone();
        with_chg.push(chg.clone());
        let size = signed_size(&old_coins, &with_chg);
        if let Some(new_chg) = old_in.checked_sub(others_sum + need(size)) {
            if (DUST_FLOOR..chg.amount).contains(&new_chg) && size <= MAX_TX_SIZE {
                let mut outs = others.clone();
                outs.push(Output {
                    amount: new_chg,
                    ..chg.clone()
                });
                plan = Some((outs, old_in - others_sum - new_chg));
            }
        }
        // Or drop it, if something else is left to pay.
        if plan.is_none() && !others.is_empty() {
            let size = signed_size(&old_coins, &others);
            if size <= MAX_TX_SIZE && old_in >= others_sum + need(size) {
                plan = Some((others.clone(), old_in - others_sum));
            }
        }
        if let Some((outputs, fee)) = plan {
            let (mut tx, ordered) = unsigned_spend(old_coins.clone(), outputs);
            sign_with_wallet(state, seed, &mut tx, &ordered, rng)?;
            let key = seed.key_at(key_index);
            let sig = key
                .sign(&rbf_shrink_sighash(&old_txid, &tx.txid()), rng)
                .map_err(Error::new)?;
            let proof = RbfShrinkProof {
                old_txid,
                auth: TxAuth::SingleSig {
                    pubkey: key.pubkey,
                    sig,
                },
            };
            return Ok(FeeBump {
                bump: TxBump {
                    tx,
                    shrink_proofs: vec![proof],
                },
                old_fee,
                fee,
                added_coins: 0,
            });
        }
    }

    // Strategy 2: keep every output and add the wallet's own coins, with fresh change.
    let change_index = state.next_unused(1);
    let change_hash = key_hash(state, change_index)?;
    let mut extra: Vec<Coin> = spendable_coins(state)?
        .into_iter()
        .map(|(c, _)| c)
        .filter(|c| !old.inputs.contains(&c.outpoint))
        .collect();
    let room_for_change = old.outputs.len() < MAX_STANDARD_TX_OUTPUTS;
    if !room_for_change {
        // With no room for change, a small coin wastes less on the fee.
        extra.reverse();
    }
    let mut all = old_coins;
    let mut total_in = old_in;
    for (n, coin) in extra.into_iter().enumerate() {
        total_in += coin.spent.output.amount;
        all.push(coin);
        if all.len() as u64 > MAX_TX_IO {
            break;
        }
        let mut plan = None;
        if room_for_change {
            let mut outs = old.outputs.clone();
            outs.push(Output {
                addr_version: ADDR_VERSION_V1,
                addr_hash: change_hash,
                amount: total_in,
            });
            let size = signed_size(&all, &outs);
            if size <= MAX_TX_SIZE {
                let fee = need(size);
                if let Some(chg) = total_in.checked_sub(old_out + fee) {
                    if chg >= DUST_FLOOR {
                        outs.last_mut().expect("change").amount = chg;
                        plan = Some((outs, fee));
                    }
                }
            }
        }
        if plan.is_none() {
            let size = signed_size(&all, &old.outputs);
            if size <= MAX_TX_SIZE && total_in >= old_out + need(size) {
                let fee = total_in - old_out;
                // Burning a whole coin's worth on the fee is never what anyone wants.
                if fee - need(size) < DUST_FLOOR || room_for_change {
                    plan = Some((old.outputs.clone(), fee));
                }
            }
        }
        if let Some((outputs, fee)) = plan {
            let (mut tx, ordered) = unsigned_spend(all, outputs);
            sign_with_wallet(state, seed, &mut tx, &ordered, rng)?;
            return Ok(FeeBump {
                bump: TxBump {
                    tx,
                    shrink_proofs: Vec::new(),
                },
                old_fee,
                fee,
                added_coins: n + 1,
            });
        }
    }
    Err(Error::new(
        "not enough spendable funds to raise the fee that far",
    ))
}
