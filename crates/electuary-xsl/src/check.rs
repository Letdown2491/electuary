//! Checking a spend the way a Scruple node does before it accepts it into its mempool:
//! consensus rules, relay policy and every signature. Servers run this before passing a
//! transaction to their node, so junk never costs the node any work.

use std::collections::BTreeSet;

use sqisign_rs::{CompressedSignature, Level1, PublicKey};

use crate::params::{DUST_FLOOR, MAX_STANDARD_TX_OUTPUTS, MAX_TX_SIZE, MIN_RELAY_FEE_PER_BYTE};
use crate::types::{
    SpentOutput, Transaction, TxAuth, ADDR_VERSION_V1, ADDR_VERSION_V2, MAX_MULTISIG_KEYS,
    MAX_TX_IO, PK_LEN, SIG_LEN,
};
use crate::Hash32;

/// A coin a transaction spends, as the spending node sees it.
#[derive(Debug, Clone)]
pub struct SpentCoin {
    /// Its creating transaction and output.
    pub spent: SpentOutput,
    /// Whether it's a coinbase output.
    pub coinbase: bool,
    /// Height of the block that created it.
    pub height: u64,
}

/// Check a SQIsign signature.
pub fn verify_signature(pubkey: &[u8; PK_LEN], msg: &[u8], sig: &[u8; SIG_LEN]) -> bool {
    let Ok(pk) = PublicKey::<Level1>::from_bytes(pubkey) else {
        return false;
    };
    let Ok(sig) = CompressedSignature::<Level1>::from_bytes(sig) else {
        return false;
    };
    pk.verify_compressed(msg, &sig).is_ok()
}

/// Whether `pubkey` is a genuine SQIsign Level 1 key: a supersingular curve with a canonical hint
/// and a full `2^f` torsion basis, as Scruple's `validate_public_key_curve` checks. Parsing alone
/// accepts almost any bytes, so a cosigner could otherwise slip junk into a vault's key pools.
pub fn valid_pubkey(pubkey: &[u8; PK_LEN]) -> bool {
    use sqisign_verify::ec::basis::{ec_curve_to_basis_2f_from_hint, ec_curve_to_basis_2f_to_hint};
    use sqisign_verify::ec::point::ec_dbl_iter;
    use sqisign_verify::ec::EcCurve;
    use sqisign_verify::precomp::EXTRA_TORSION;
    use sqisign_verify::sqisign::{level1, public_key_from_bytes};

    let params = level1();
    let Some(pk) = public_key_from_bytes::<Level1>(&params, pubkey) else {
        return false;
    };
    if !EcCurve::<Level1>::verify_a(&pk.curve.a) {
        return false;
    }
    let f = params.challenge_bits + EXTRA_TORSION;
    if bool::from(pk.curve.a.ct_is_zero()) {
        return pk.hint_pk == 0;
    }
    // Scruple refuses a zero point hint on A != 0, so crafted curves can't start a long search,
    // and checks the square bit against A.
    let hint_a = pk.hint_pk & 1 == 1;
    if pk.hint_pk >> 1 == 0 || hint_a != bool::from(pk.curve.a.is_square()) {
        return false;
    }
    let mut curve = pk.curve.clone();
    let Some(basis) = ec_curve_to_basis_2f_from_hint(&mut curve, f, pk.hint_pk) else {
        return false;
    };
    let steps = (f - 1) as usize;
    let p_half = ec_dbl_iter(&basis.p, steps, &mut curve);
    let q_half = ec_dbl_iter(&basis.q, steps, &mut curve);
    if !bool::from(p_half.is_two_torsion(&curve))
        || !bool::from(q_half.is_two_torsion(&curve))
        || bool::from(p_half.ct_equal(&q_half))
    {
        return false;
    }
    let mut canonical = pk.curve.clone();
    matches!(ec_curve_to_basis_2f_to_hint(&mut canonical, f, 0), Some((_, hint)) if hint == pk.hint_pk)
}

fn supported(version: u8) -> bool {
    version == ADDR_VERSION_V1 || version == ADDR_VERSION_V2
}

/// Everything about `tx` that can be checked without the coins it spends.
pub fn check_shape(tx: &Transaction) -> Result<(), String> {
    if tx.coinbase_height.is_some() {
        return Err("a coinbase can't be submitted".into());
    }
    let io = 1..=MAX_TX_IO as usize;
    if !io.contains(&tx.inputs.len()) || !io.contains(&tx.outputs.len()) {
        return Err("too few or too many inputs or outputs".into());
    }
    if tx.auth.is_empty() || tx.auth.len() > tx.inputs.len() {
        return Err("wrong number of signatures".into());
    }
    let size = tx.to_bytes().len();
    if size > MAX_TX_SIZE {
        return Err(format!("{size} bytes is over the {MAX_TX_SIZE}-byte limit"));
    }
    if tx.inputs.windows(2).any(|w| w[0] >= w[1]) {
        return Err("inputs aren't sorted".into());
    }
    if tx.outputs.windows(2).any(|w| w[0] > w[1]) {
        return Err("outputs aren't sorted".into());
    }
    if tx.outputs.len() > MAX_STANDARD_TX_OUTPUTS {
        return Err(format!(
            "more than {MAX_STANDARD_TX_OUTPUTS} outputs isn't standard"
        ));
    }
    for o in &tx.outputs {
        if !supported(o.addr_version) {
            return Err(format!("unknown address version {}", o.addr_version));
        }
        if o.amount < DUST_FLOOR {
            return Err(format!("an output below {DUST_FLOOR} grains is dust"));
        }
    }
    for a in &tx.auth {
        if let TxAuth::Multisig {
            threshold,
            pubkeys,
            sigs,
        } = a
        {
            let n = pubkeys.len();
            if n == 0 || n > MAX_MULTISIG_KEYS {
                return Err("multisig key count out of range".into());
            }
            if *threshold == 0
                || usize::from(*threshold) > n
                || sigs.len() != usize::from(*threshold)
            {
                return Err("multisig threshold or signature count is wrong".into());
            }
            if pubkeys.windows(2).any(|w| w[0] >= w[1]) {
                return Err("multisig keys aren't sorted".into());
            }
            if sigs.windows(2).any(|w| w[0].0 >= w[1].0)
                || sigs.iter().any(|s| usize::from(s.0) >= n)
            {
                return Err("multisig signer indices are wrong".into());
            }
        }
    }
    let addrs: Vec<(u8, Hash32)> = tx
        .auth
        .iter()
        .map(|a| (a.addr_version(), a.addr_hash()))
        .collect();
    if addrs.windows(2).any(|w| w[0] >= w[1]) {
        return Err("signatures aren't sorted by address".into());
    }
    Ok(())
}

/// Check `tx` against the coins it spends, one per input in order, for a block at
/// `spend_height`: maturity, amounts, the fee, that the signatures cover exactly the spent
/// addresses, and every signature. Returns the fee.
pub fn check_spend(
    tx: &Transaction,
    coins: &[SpentCoin],
    spend_height: u64,
    coinbase_maturity: u64,
) -> Result<u64, String> {
    check_shape(tx)?;
    if coins.len() != tx.inputs.len() {
        return Err("one spent coin is needed per input".into());
    }
    let mut total_in: u64 = 0;
    let mut required = BTreeSet::new();
    for c in coins {
        let out = &c.spent.output;
        if !supported(out.addr_version) {
            return Err(format!(
                "spends unknown address version {}",
                out.addr_version
            ));
        }
        if c.coinbase && spend_height < c.height.saturating_add(coinbase_maturity) {
            return Err(format!(
                "spends a coinbase from block {} before it matures",
                c.height
            ));
        }
        total_in = total_in
            .checked_add(out.amount)
            .ok_or("input total overflows")?;
        required.insert((out.addr_version, out.addr_hash));
    }
    let total_out = tx
        .outputs
        .iter()
        .try_fold(0u64, |sum, o| sum.checked_add(o.amount))
        .ok_or("output total overflows")?;
    let fee = total_in
        .checked_sub(total_out)
        .ok_or_else(|| format!("spends {total_out} grains but only has {total_in}"))?;
    let size = tx.to_bytes().len() as u64;
    if fee < size * MIN_RELAY_FEE_PER_BYTE {
        return Err(format!(
            "fee of {fee} grains is below {MIN_RELAY_FEE_PER_BYTE} grain a byte for {size} bytes"
        ));
    }
    let signed: Vec<(u8, Hash32)> = tx
        .auth
        .iter()
        .map(|a| (a.addr_version(), a.addr_hash()))
        .collect();
    if signed != required.into_iter().collect::<Vec<_>>() {
        return Err("signatures don't match the addresses being spent".into());
    }
    let spent: Vec<SpentOutput> = coins.iter().map(|c| c.spent.clone()).collect();
    let sighash = tx.sighash(&spent);
    for a in &tx.auth {
        let ok = match a {
            TxAuth::SingleSig { pubkey, sig } => verify_signature(pubkey, &sighash, sig),
            TxAuth::Multisig { pubkeys, sigs, .. } => sigs
                .iter()
                .all(|(i, sig)| verify_signature(&pubkeys[usize::from(*i)], &sighash, sig)),
        };
        if !ok {
            return Err("a signature doesn't verify".into());
        }
    }
    Ok(fee)
}
