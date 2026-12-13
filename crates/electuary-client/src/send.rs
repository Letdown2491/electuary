//! Choosing coins and building a signed payment.

use electuary_xsl::address::Address;
use electuary_xsl::keys::{KeyPair, MasterSeed};
use electuary_xsl::params::{DUST_FLOOR, MAX_TX_SIZE, MIN_RELAY_FEE_PER_BYTE};
use electuary_xsl::tx::{sign_spend, signed_size, unsigned_spend, Coin};
use electuary_xsl::types::{Output, SpentOutput, Transaction, ADDR_VERSION_V1};
use rand_core::{CryptoRng, RngCore};

use crate::state::{Spent, WalletState};
use crate::Error;

/// How much to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Amount {
    /// This many grains; the fee comes on top.
    Exact(u64),
    /// Everything spendable, less the fee.
    All,
}

/// A signed payment, ready to submit.
#[derive(Debug, Clone)]
pub struct Payment {
    /// The signed transaction.
    pub tx: Transaction,
    /// Grains the recipient gets.
    pub amount: u64,
    /// Fee in grains.
    pub fee: u64,
    /// Change returned to the wallet, in grains.
    pub change: u64,
}

/// Confirmed, mature, unspent single-key coins, largest first, with their key indices.
pub(crate) fn spendable_coins(state: &WalletState) -> Result<Vec<(Coin, u32)>, Error> {
    let maturity = state.network()?.coinbase_maturity();
    let next_height = state.tip_height().map_or(0, |h| h + 1);
    let mut spendable: Vec<(Coin, u32)> = state
        .coins()
        .into_iter()
        .filter(|c| c.spent == Spent::No && c.output.addr_version == ADDR_VERSION_V1)
        .filter_map(|c| {
            let op = c.outpoint?;
            if c.coinbase && next_height < op.height + maturity {
                return None;
            }
            let coin = Coin {
                outpoint: op,
                spent: SpentOutput {
                    txid: c.txid,
                    output: c.output,
                },
            };
            Some((coin, c.key_index))
        })
        .collect();
    spendable.sort_by_key(|a| std::cmp::Reverse(a.0.spent.output.amount));
    Ok(spendable)
}

/// Sign `tx`, whose inputs spend `ordered`, with the wallet's keys.
pub(crate) fn sign_with_wallet(
    state: &WalletState,
    seed: &MasterSeed,
    tx: &mut Transaction,
    ordered: &[Coin],
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<(), Error> {
    let by_addr = state.address_index();
    let mut keys: Vec<KeyPair> = Vec::new();
    for coin in ordered {
        let addr = coin.spent.output.addr_hash;
        if !keys.iter().any(|k| k.address_hash() == addr) {
            let index = *by_addr
                .get(&addr)
                .ok_or_else(|| Error::new("a coin to spend isn't the wallet's"))?;
            keys.push(seed.key_at(index));
        }
    }
    sign_spend(
        tx,
        ordered,
        |addr| keys.iter().find(|k| k.address_hash() == *addr),
        rng,
    )
    .map_err(Error::new)
}

/// A fee rate that's safe to calculate with: at least what nodes relay, and no higher than one
/// that nobody could pay, so that sizes times rates always fit.
pub(crate) fn usable_rate(fee_rate: u64) -> u64 {
    fee_rate.clamp(MIN_RELAY_FEE_PER_BYTE, 1 << 40)
}

/// Build and sign a payment of `amount` to `to` at `fee_rate` grains per byte.
pub fn build_payment(
    state: &WalletState,
    seed: &MasterSeed,
    to: &Address,
    amount: Amount,
    fee_rate: u64,
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<Payment, Error> {
    let fee_rate = usable_rate(fee_rate);
    let spendable = spendable_coins(state)?;

    let recipient = |amount: u64| Output {
        addr_version: to.version,
        addr_hash: to.hash,
        amount,
    };
    let change_index = state.next_unused(1);
    let change_key = state
        .keys
        .iter()
        .find(|k| k.index == change_index)
        .ok_or_else(|| Error::new("no change address derived; sync first"))?;
    let change_output = |amount: u64| Output {
        addr_version: ADDR_VERSION_V1,
        addr_hash: change_key.addr_hash(),
        amount,
    };
    let fee_for = |coins: &[Coin], outputs: &[Output]| -> Result<u64, Error> {
        let size = signed_size(coins, outputs);
        if size > MAX_TX_SIZE {
            return Err(Error::new(
                "this payment needs too many coins for one transaction",
            ));
        }
        Ok(size as u64 * fee_rate)
    };

    let total: u64 = spendable.iter().map(|(c, _)| c.spent.output.amount).sum();
    let short = || {
        Error::new(format!(
            "not enough spendable funds: {total} grains available, plus the fee"
        ))
    };
    let (selected, outputs, amount, fee, change) = match amount {
        Amount::All => {
            let coins: Vec<Coin> = spendable.iter().map(|(c, _)| c.clone()).collect();
            if coins.is_empty() {
                return Err(Error::new("nothing is spendable yet"));
            }
            // Size with the largest possible amount, since amounts are varints.
            let fee = fee_for(&coins, &[recipient(total)])?;
            let amount = total.saturating_sub(fee);
            if amount < DUST_FLOOR {
                return Err(Error::new("the balance is too small to cover the fee"));
            }
            (coins, vec![recipient(amount)], amount, fee, 0)
        }
        Amount::Exact(amount) => {
            if amount < DUST_FLOOR {
                return Err(Error::new(format!(
                    "the smallest payment nodes relay is {DUST_FLOOR} grains"
                )));
            }
            if amount > total {
                return Err(short());
            }
            let mut coins: Vec<Coin> = Vec::new();
            let mut sum = 0u64;
            let mut chosen = None;
            for (coin, _) in &spendable {
                sum += coin.spent.output.amount;
                coins.push(coin.clone());
                // Size with the largest possible change, since amounts are varints.
                let with_change = fee_for(&coins, &[recipient(amount), change_output(sum)])?;
                if sum >= amount + with_change && sum - amount - with_change >= DUST_FLOOR {
                    let change = sum - amount - with_change;
                    chosen = Some((
                        vec![recipient(amount), change_output(change)],
                        with_change,
                        change,
                    ));
                    break;
                }
                let without = fee_for(&coins, &[recipient(amount)])?;
                if sum >= amount + without {
                    // Leftover below the dust floor goes to the fee rather than a tiny output.
                    chosen = Some((vec![recipient(amount)], sum - amount, 0));
                    break;
                }
            }
            let (outputs, fee, change) = chosen.ok_or_else(short)?;
            (coins, outputs, amount, fee, change)
        }
    };

    let (mut tx, ordered) = unsigned_spend(selected, outputs);
    sign_with_wallet(state, seed, &mut tx, &ordered, rng)?;
    Ok(Payment {
        tx,
        amount,
        fee,
        change,
    })
}
