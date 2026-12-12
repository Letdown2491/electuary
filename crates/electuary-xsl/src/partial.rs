//! Vault payments on their way between cosigners, matching Scruple's `PartialTx`.
//!
//! One cosigner proposes a payment from a vault and signs their part. The others check it, add
//! their signatures, and pass it back, until enough have signed for anyone to finish it into a
//! transaction. Scruple's wallets carry it as `partial.json` or as an `xslms1:p:` message. This
//! module holds the payment, its checks and the message; the JSON is left to the caller, as in
//! [`crate::vault`].
//!
//! The sighash commits to every coin spent, so a proposer who lies about a coin's amount or
//! origin only produces a transaction the chain rejects.

use std::collections::{BTreeMap, BTreeSet};

use rand_core::{CryptoRng, RngCore};

use crate::check::verify_signature;
use crate::codec::{write_varint, DecodeError, Reader};
use crate::keys::KeyPair;
use crate::params::{Network, DUST_FLOOR, MAX_STANDARD_TX_OUTPUTS, MAX_TX_SIZE};
use crate::types::{
    address_hash_v1, address_hash_v2, OutPoint, Output, SpentOutput, Transaction, TxAuth,
    ADDR_VERSION_V1, ADDR_VERSION_V2, MAX_MULTISIG_KEYS, MAX_TX_IO, PK_LEN, SIG_LEN,
};
use crate::vault::{network_from_wire, network_to_wire, unwrap, wrap};
use crate::Hash32;

const XSLMS_VERSION: u8 = 1;
const SINGLE_SIG_AUTH_LEN: usize = 1 + PK_LEN + SIG_LEN;
/// Most signatures a payment may carry, as in Scruple's wallet.
pub const MAX_PARTIAL_TX_SIGNATURES: usize = 512;

/// Valid signatures by address, then by the signer's position: `(key, signature)`.
type Found = BTreeMap<(u8, Hash32), BTreeMap<u8, ([u8; PK_LEN], [u8; SIG_LEN])>>;

/// The keys and threshold behind a multisig address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultisigDescriptor {
    /// Signatures needed.
    pub threshold: u8,
    /// Every key, strictly ascending.
    pub pubkeys: Vec<[u8; PK_LEN]>,
}

impl MultisigDescriptor {
    /// Sort `pubkeys` and check the result.
    pub fn new(threshold: u8, mut pubkeys: Vec<[u8; PK_LEN]>) -> Result<Self, String> {
        pubkeys.sort();
        let d = Self { threshold, pubkeys };
        d.validate()?;
        Ok(d)
    }

    /// Check the key count, the threshold and the key order, as the address hash requires.
    pub fn validate(&self) -> Result<(), String> {
        let n = self.pubkeys.len();
        if n == 0 || n > MAX_MULTISIG_KEYS {
            return Err(format!(
                "a multisig address has 1 to {MAX_MULTISIG_KEYS} keys, not {n}"
            ));
        }
        if self.threshold == 0 || usize::from(self.threshold) > n {
            return Err(format!(
                "a {n}-key multisig address can't need {} signatures",
                self.threshold
            ));
        }
        if self.pubkeys.windows(2).any(|w| w[0] >= w[1]) {
            return Err("multisig keys must be sorted, with no repeats".into());
        }
        Ok(())
    }

    /// The address hash (version 2).
    pub fn addr_hash(&self) -> Hash32 {
        address_hash_v2(self.threshold, &self.pubkeys)
    }

    /// Length of the finished authorization entry for this address.
    pub fn auth_len(&self) -> usize {
        3 + self.pubkeys.len() * PK_LEN + 1 + usize::from(self.threshold) * (1 + SIG_LEN)
    }
}

/// A coin the payment spends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialInput {
    /// Where it is.
    pub outpoint: OutPoint,
    /// The transaction that created it, and the output.
    pub spent: SpentOutput,
    /// Whether it's a coinbase output.
    pub coinbase: bool,
}

/// One cosigner's signature for one address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialSig {
    /// The address it authorizes.
    pub addr_hash: Hash32,
    /// The signer's key.
    pub pubkey: [u8; PK_LEN],
    /// The signature over the sighash.
    pub sig: [u8; SIG_LEN],
}

/// How far one address of a payment is from being signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// Address version.
    pub addr_version: u8,
    /// Address hash.
    pub addr_hash: Hash32,
    /// The keys with a valid signature, in key order.
    pub signed: Vec<[u8; PK_LEN]>,
    /// Signatures needed, or 0 for a multisig address with no descriptor.
    pub need: usize,
}

impl Progress {
    /// Whether this address has enough signatures.
    pub fn done(&self) -> bool {
        self.need > 0 && self.signed.len() >= self.need
    }
}

/// A payment cosigners pass between them until it's signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialTx {
    /// The coins spent, strictly ascending by outpoint.
    pub inputs: Vec<PartialInput>,
    /// The outputs, in canonical order.
    pub outputs: Vec<Output>,
    /// The descriptor of every multisig address spent from.
    pub descriptors: Vec<MultisigDescriptor>,
    /// Signatures collected so far.
    pub signatures: Vec<PartialSig>,
}

impl PartialTx {
    /// Build an unsigned payment: drop repeated coins, put inputs and outputs in canonical order,
    /// keep one descriptor per address, and check the result.
    pub fn new(
        inputs: Vec<PartialInput>,
        mut outputs: Vec<Output>,
        descriptors: Vec<MultisigDescriptor>,
    ) -> Result<Self, String> {
        let mut seen = BTreeSet::new();
        let mut inputs: Vec<PartialInput> = inputs
            .into_iter()
            .filter(|i| seen.insert(i.outpoint))
            .collect();
        inputs.sort_by_key(|i| i.outpoint);
        outputs.sort();
        let mut by_hash: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
        for d in descriptors {
            d.validate()?;
            let h = d.addr_hash();
            match by_hash.get(&h) {
                Some(prev) if *prev != d => {
                    return Err("two different descriptors for one address".into())
                }
                Some(_) => {}
                None => {
                    by_hash.insert(h, d);
                }
            }
        }
        let p = Self {
            inputs,
            outputs,
            descriptors: by_hash.into_values().collect(),
            signatures: Vec::new(),
        };
        p.validate()?;
        Ok(p)
    }

    /// Every rule Scruple checks on a partial payment: counts, canonical order, the dust floor,
    /// that the inputs cover the outputs, a descriptor for every multisig address, and that the
    /// signed transaction will fit.
    pub fn validate(&self) -> Result<(), String> {
        if self.inputs.is_empty() || self.inputs.len() > MAX_TX_IO as usize {
            return Err(format!(
                "{} inputs is outside 1 to {MAX_TX_IO}",
                self.inputs.len()
            ));
        }
        if self.outputs.is_empty() || self.outputs.len() > MAX_STANDARD_TX_OUTPUTS {
            return Err(format!(
                "{} outputs is outside 1 to {MAX_STANDARD_TX_OUTPUTS}",
                self.outputs.len()
            ));
        }
        if self
            .inputs
            .windows(2)
            .any(|w| w[0].outpoint >= w[1].outpoint)
        {
            return Err("the inputs aren't in canonical order".into());
        }
        if self.outputs.windows(2).any(|w| w[0] > w[1]) {
            return Err("the outputs aren't in canonical order".into());
        }
        let supported = |v: u8| v == ADDR_VERSION_V1 || v == ADDR_VERSION_V2;
        let mut total_out: u64 = 0;
        for o in &self.outputs {
            if !supported(o.addr_version) {
                return Err(format!("unknown output address version {}", o.addr_version));
            }
            if o.amount < DUST_FLOOR {
                return Err(format!(
                    "an output of {} grains is below the {DUST_FLOOR}-grain dust floor",
                    o.amount
                ));
            }
            total_out = total_out
                .checked_add(o.amount)
                .ok_or("the outputs add up to too much")?;
        }
        let mut total_in: u64 = 0;
        for i in &self.inputs {
            if !supported(i.spent.output.addr_version) {
                return Err(format!(
                    "spends unknown address version {}",
                    i.spent.output.addr_version
                ));
            }
            total_in = total_in
                .checked_add(i.spent.output.amount)
                .ok_or("the inputs add up to too much")?;
        }
        if total_in < total_out {
            return Err(format!(
                "spends {total_out} grains but the coins only hold {total_in}"
            ));
        }
        let mut by_hash: BTreeMap<Hash32, &MultisigDescriptor> = BTreeMap::new();
        for d in &self.descriptors {
            d.validate()?;
            if let Some(prev) = by_hash.insert(d.addr_hash(), d) {
                if prev != d {
                    return Err("two different descriptors for one address".into());
                }
            }
        }
        // As Scruple: no more signatures than there are signers, at most 512, and one per key
        // and address, so a crafted payment can't make every check verify thousands of copies.
        let slots: usize = self
            .required()
            .iter()
            .map(|(v, h)| match (*v, by_hash.get(h)) {
                (ADDR_VERSION_V1, _) => 1,
                (_, Some(d)) => d.pubkeys.len(),
                (_, None) => 0,
            })
            .sum();
        let max = slots.min(MAX_PARTIAL_TX_SIGNATURES);
        if self.signatures.len() > max {
            return Err(format!(
                "{} signatures, more than the {max} this payment can use",
                self.signatures.len()
            ));
        }
        let mut seen = BTreeSet::new();
        if !self
            .signatures
            .iter()
            .all(|s| seen.insert((s.addr_hash, s.pubkey)))
        {
            return Err("the payment repeats a signature".into());
        }
        let size = self.signed_size_with(&by_hash)?;
        if size > MAX_TX_SIZE {
            return Err(format!(
                "the signed transaction would be {size} bytes, over the {MAX_TX_SIZE}-byte limit"
            ));
        }
        Ok(())
    }

    fn signed_size_with(
        &self,
        by_hash: &BTreeMap<Hash32, &MultisigDescriptor>,
    ) -> Result<usize, String> {
        let required = self.required();
        let mut auth = 0usize;
        for (v, h) in &required {
            auth += if *v == ADDR_VERSION_V1 {
                SINGLE_SIG_AUTH_LEN
            } else {
                by_hash
                    .get(h)
                    .ok_or_else(|| {
                        format!(
                            "no descriptor for multisig address {}",
                            hex::encode(&h[..8])
                        )
                    })?
                    .auth_len()
            };
        }
        let mut body = Vec::with_capacity(256);
        self.unsigned_tx().encode_body(&mut body);
        write_varint(&mut body, required.len() as u64);
        Ok(body.len() + auth)
    }

    /// The exact size of the finished transaction, which sets its fee.
    pub fn signed_size(&self) -> Result<usize, String> {
        let by_hash = self
            .descriptors
            .iter()
            .map(|d| (d.addr_hash(), d))
            .collect();
        self.signed_size_with(&by_hash)
    }

    /// The addresses that must sign, in authorization order.
    pub fn required(&self) -> BTreeSet<(u8, Hash32)> {
        self.inputs
            .iter()
            .map(|i| (i.spent.output.addr_version, i.spent.output.addr_hash))
            .collect()
    }

    /// The descriptor of a multisig address in this payment.
    pub fn descriptor(&self, addr_hash: &Hash32) -> Option<&MultisigDescriptor> {
        self.descriptors
            .iter()
            .find(|d| d.addr_hash() == *addr_hash)
    }

    /// The fee: what the coins hold minus what the outputs pay. Zero if the outputs pay more.
    pub fn fee(&self) -> u64 {
        let sum = |it: &mut dyn Iterator<Item = u64>| it.fold(0u64, u64::saturating_add);
        let total_in = sum(&mut self.inputs.iter().map(|i| i.spent.output.amount));
        let total_out = sum(&mut self.outputs.iter().map(|o| o.amount));
        total_in.saturating_sub(total_out)
    }

    /// The transaction with no signatures yet.
    pub fn unsigned_tx(&self) -> Transaction {
        Transaction {
            coinbase_height: None,
            inputs: self.inputs.iter().map(|i| i.outpoint).collect(),
            outputs: self.outputs.clone(),
            auth: Vec::new(),
        }
    }

    /// The txid, which signatures don't change.
    pub fn txid(&self) -> Hash32 {
        self.unsigned_tx().txid()
    }

    /// What every signature signs. Checks the payment first.
    pub fn sighash(&self) -> Result<Hash32, String> {
        self.validate()?;
        let spent: Vec<SpentOutput> = self.inputs.iter().map(|i| i.spent.clone()).collect();
        Ok(self.unsigned_tx().sighash(&spent))
    }

    fn has_valid(&self, addr_hash: &Hash32, pubkey: &[u8; PK_LEN], sighash: &Hash32) -> bool {
        self.signatures.iter().any(|s| {
            s.addr_hash == *addr_hash
                && s.pubkey == *pubkey
                && verify_signature(&s.pubkey, sighash, &s.sig)
        })
    }

    /// Add `sig`, replacing any earlier one from the same key for the same address.
    fn put(&mut self, sig: PartialSig) {
        self.signatures
            .retain(|s| !(s.addr_hash == sig.addr_hash && s.pubkey == sig.pubkey));
        self.signatures.push(sig);
    }

    /// Sign every address this wallet holds a key for. `key_for` gets each address's version
    /// and hash, and for a multisig address one of its keys at a time; it returns the signing
    /// key, or `None`. A key that already has a valid signature isn't asked for again. Returns
    /// how many signatures were added.
    pub fn sign(
        &mut self,
        mut key_for: impl FnMut(u8, &Hash32, Option<&[u8; PK_LEN]>) -> Option<KeyPair>,
        rng: &mut (impl RngCore + CryptoRng),
    ) -> Result<usize, String> {
        let sighash = self.sighash()?;
        let mut added = 0;
        for (version, addr_hash) in self.required() {
            let candidates: Vec<Option<[u8; PK_LEN]>> = if version == ADDR_VERSION_V1 {
                vec![None]
            } else {
                match self.descriptor(&addr_hash) {
                    Some(d) => d.pubkeys.iter().copied().map(Some).collect(),
                    None => continue,
                }
            };
            for pk in candidates {
                if let Some(pk) = &pk {
                    if self.has_valid(&addr_hash, pk, &sighash) {
                        continue;
                    }
                }
                let Some(key) = key_for(version, &addr_hash, pk.as_ref()) else {
                    continue;
                };
                let matches = match &pk {
                    Some(pk) => key.pubkey == *pk,
                    None => key.address_hash() == addr_hash,
                };
                if !matches {
                    return Err("the key given doesn't belong to the address".into());
                }
                if pk.is_none() && self.has_valid(&addr_hash, &key.pubkey, &sighash) {
                    continue;
                }
                let sig = key.sign(&sighash, rng)?;
                self.put(PartialSig {
                    addr_hash,
                    pubkey: key.pubkey,
                    sig,
                });
                added += 1;
            }
        }
        Ok(added)
    }

    /// Take the valid signatures from another copy of the same payment. Returns how many were
    /// new.
    pub fn merge(&mut self, other: &PartialTx) -> Result<usize, String> {
        let sighash = self.sighash()?;
        if other.sighash()? != sighash || other.txid() != self.txid() {
            return Err(
                "these are different payments, so their signatures can't be combined".into(),
            );
        }
        let required = self.required();
        let descriptors = self.descriptors.clone();
        let signer = |s: &PartialSig| {
            (required.contains(&(ADDR_VERSION_V1, s.addr_hash))
                && address_hash_v1(&s.pubkey) == s.addr_hash)
                || (required.contains(&(ADDR_VERSION_V2, s.addr_hash))
                    && descriptors.iter().any(|d| {
                        d.addr_hash() == s.addr_hash && d.pubkeys.binary_search(&s.pubkey).is_ok()
                    }))
        };
        let mut added = 0;
        for s in &other.signatures {
            // Only signatures by the payment's own signers, as Scruple keeps.
            if !signer(s)
                || self.has_valid(&s.addr_hash, &s.pubkey, &sighash)
                || !verify_signature(&s.pubkey, &sighash, &s.sig)
            {
                continue;
            }
            self.put(s.clone());
            added += 1;
        }
        Ok(added)
    }

    /// The valid signatures for each address that must sign: for a multisig address keyed by
    /// the signer's position in the descriptor, for a single-key address under position 0.
    fn valid_signatures(&self, sighash: &Hash32) -> Found {
        let mut out = BTreeMap::new();
        for (version, addr_hash) in self.required() {
            let mut found: BTreeMap<u8, ([u8; PK_LEN], [u8; SIG_LEN])> = BTreeMap::new();
            let desc = self.descriptor(&addr_hash);
            for s in self.signatures.iter().filter(|s| s.addr_hash == addr_hash) {
                let pos = if version == ADDR_VERSION_V1 {
                    if address_hash_v1(&s.pubkey) != addr_hash || !found.is_empty() {
                        continue;
                    }
                    0
                } else {
                    match desc.and_then(|d| d.pubkeys.binary_search(&s.pubkey).ok()) {
                        Some(p) if !found.contains_key(&(p as u8)) => p as u8,
                        _ => continue,
                    }
                };
                if verify_signature(&s.pubkey, sighash, &s.sig) {
                    found.insert(pos, (s.pubkey, s.sig));
                }
            }
            out.insert((version, addr_hash), found);
        }
        out
    }

    /// For each address that must sign, who has signed and how many are needed.
    pub fn progress(&self) -> Result<Vec<Progress>, String> {
        let sighash = self.sighash()?;
        Ok(self
            .valid_signatures(&sighash)
            .into_iter()
            .map(|((addr_version, addr_hash), found)| Progress {
                addr_version,
                addr_hash,
                signed: found.values().map(|(pk, _)| *pk).collect(),
                need: if addr_version == ADDR_VERSION_V1 {
                    1
                } else {
                    self.descriptor(&addr_hash)
                        .map_or(0, |d| usize::from(d.threshold))
                },
            })
            .collect())
    }

    /// Build the finished transaction from the valid signatures, or say what's missing.
    pub fn finalize(&self) -> Result<Transaction, String> {
        let sighash = self.sighash()?;
        let mut auth = Vec::new();
        for ((version, addr_hash), found) in self.valid_signatures(&sighash) {
            let short = hex::encode(&addr_hash[..8]);
            if version == ADDR_VERSION_V1 {
                let (pubkey, sig) = *found
                    .values()
                    .next()
                    .ok_or_else(|| format!("address {short}… hasn't signed"))?;
                auth.push(TxAuth::SingleSig { pubkey, sig });
            } else {
                let d = self
                    .descriptor(&addr_hash)
                    .ok_or_else(|| format!("no descriptor for multisig address {short}…"))?;
                let need = usize::from(d.threshold);
                if found.len() < need {
                    return Err(format!(
                        "vault address {short}… has {} of the {need} signatures it needs",
                        found.len()
                    ));
                }
                auth.push(TxAuth::Multisig {
                    threshold: d.threshold,
                    pubkeys: d.pubkeys.clone(),
                    sigs: found
                        .into_iter()
                        .take(need)
                        .map(|(i, (_, s))| (i, s))
                        .collect(),
                });
            }
        }
        let tx = Transaction {
            auth,
            ..self.unsigned_tx()
        };
        let size = tx.to_bytes().len();
        if size > MAX_TX_SIZE {
            return Err(format!(
                "the transaction is {size} bytes, over the {MAX_TX_SIZE}-byte limit"
            ));
        }
        Ok(tx)
    }

    /// Encode as an `xslms1:p:` message, byte for byte as Scruple does.
    pub fn to_xslms(&self, network: Network) -> Result<String, String> {
        self.validate()?;
        let hashes: Vec<Hash32> = self.descriptors.iter().map(|d| d.addr_hash()).collect();
        let desc_index = |version: u8, hash: &Hash32| -> Option<u8> {
            if version != ADDR_VERSION_V2 {
                return None;
            }
            hashes
                .iter()
                .position(|h| h == hash)
                .filter(|&i| i < 256)
                .map(|i| i as u8)
        };
        let mut b = vec![XSLMS_VERSION, network_to_wire(network)];
        write_varint(&mut b, self.descriptors.len() as u64);
        for d in &self.descriptors {
            b.push(d.threshold);
            b.push(d.pubkeys.len() as u8);
            for pk in &d.pubkeys {
                b.extend_from_slice(pk);
            }
        }
        write_varint(&mut b, self.inputs.len() as u64);
        for i in &self.inputs {
            i.outpoint.encode(&mut b);
            b.extend_from_slice(&i.spent.txid);
            let coinbase = if i.coinbase { 0x80 } else { 0 };
            let o = &i.spent.output;
            match desc_index(o.addr_version, &o.addr_hash) {
                Some(idx) => b.extend_from_slice(&[coinbase | 0x40, idx]),
                None => {
                    b.extend_from_slice(&[coinbase, o.addr_version]);
                    b.extend_from_slice(&o.addr_hash);
                }
            }
            write_varint(&mut b, o.amount);
        }
        write_varint(&mut b, self.outputs.len() as u64);
        for o in &self.outputs {
            match desc_index(o.addr_version, &o.addr_hash) {
                Some(idx) => b.extend_from_slice(&[1, idx]),
                None => {
                    b.extend_from_slice(&[0, o.addr_version]);
                    b.extend_from_slice(&o.addr_hash);
                }
            }
            write_varint(&mut b, o.amount);
        }
        write_varint(&mut b, self.signatures.len() as u64);
        for s in &self.signatures {
            let indexed = hashes.iter().enumerate().find_map(|(d, h)| {
                if d >= 256 || *h != s.addr_hash {
                    return None;
                }
                self.descriptors[d]
                    .pubkeys
                    .iter()
                    .position(|pk| *pk == s.pubkey)
                    .map(|k| (d as u8, k as u8))
            });
            match indexed {
                Some((d, k)) => b.extend_from_slice(&[1, d, k]),
                None => {
                    b.push(0);
                    b.extend_from_slice(&s.addr_hash);
                    b.extend_from_slice(&s.pubkey);
                }
            }
            b.extend_from_slice(&s.sig);
        }
        Ok(wrap(b'p', b))
    }

    /// Decode an `xslms1:p:` message and check the payment. Refuses anything Scruple refuses.
    pub fn from_xslms(message: &str) -> Result<(Network, Self), String> {
        let body = unwrap(message.trim(), b'p')?;
        Self::decode_body(&body).map_err(|e| match e {
            DecodeError::Invalid(m) => m,
            e => format!("the payment message is malformed: {e}"),
        })
    }

    fn decode_body(body: &[u8]) -> Result<(Network, Self), DecodeError> {
        let bad = |m: String| DecodeError::Invalid(m);
        let mut r = Reader::new(body);
        let version = r.u8()?;
        if version != XSLMS_VERSION {
            return Err(bad(format!(
                "unsupported payment message version {version}"
            )));
        }
        let network = network_from_wire(r.u8()?).map_err(bad)?;

        let count = r.varint_max(MAX_TX_IO)? as usize;
        let mut descriptors: Vec<MultisigDescriptor> =
            Vec::with_capacity(count.min(r.remaining() / (2 + PK_LEN)));
        let mut hashes = Vec::with_capacity(descriptors.capacity());
        for _ in 0..count {
            let threshold = r.u8()?;
            let n = usize::from(r.u8()?);
            if n == 0 || n > MAX_MULTISIG_KEYS {
                return Err(bad(format!("a multisig address can't have {n} keys")));
            }
            let pubkeys = (0..n).map(|_| r.array()).collect::<Result<Vec<_>, _>>()?;
            let d = MultisigDescriptor { threshold, pubkeys };
            d.validate().map_err(bad)?;
            hashes.push(d.addr_hash());
            descriptors.push(d);
        }

        let by_index = |idx: u8| -> Result<Hash32, DecodeError> {
            hashes
                .get(usize::from(idx))
                .copied()
                .ok_or_else(|| bad(format!("refers to descriptor {idx}, which isn't there")))
        };
        let count = r.varint_max(MAX_TX_IO)? as usize;
        let mut inputs = Vec::with_capacity(count.min(r.remaining() / 37));
        for _ in 0..count {
            let outpoint = OutPoint::decode(&mut r)?;
            let txid = r.array()?;
            let flags = r.u8()?;
            if flags & 0x3f != 0 {
                return Err(bad(format!("reserved input flags 0x{flags:02x} are set")));
            }
            let (addr_version, addr_hash) = if flags & 0x40 != 0 {
                (ADDR_VERSION_V2, by_index(r.u8()?)?)
            } else {
                (r.u8()?, r.array()?)
            };
            inputs.push(PartialInput {
                outpoint,
                spent: SpentOutput {
                    txid,
                    output: Output {
                        addr_version,
                        addr_hash,
                        amount: r.varint()?,
                    },
                },
                coinbase: flags & 0x80 != 0,
            });
        }

        let count = r.varint_max(MAX_STANDARD_TX_OUTPUTS as u64)? as usize;
        let mut outputs = Vec::with_capacity(count);
        for _ in 0..count {
            let (addr_version, addr_hash) = match r.u8()? {
                0 => (r.u8()?, r.array()?),
                1 => (ADDR_VERSION_V2, by_index(r.u8()?)?),
                m => return Err(bad(format!("unknown output mode 0x{m:02x}"))),
            };
            outputs.push(Output {
                addr_version,
                addr_hash,
                amount: r.varint()?,
            });
        }

        let count = r.varint_max(MAX_TX_IO * MAX_MULTISIG_KEYS as u64)? as usize;
        let mut signatures = Vec::with_capacity(count.min(r.remaining() / (3 + SIG_LEN)));
        for _ in 0..count {
            let (addr_hash, pubkey) = match r.u8()? {
                0 => (r.array()?, r.array()?),
                1 => {
                    let d = r.u8()?;
                    let k = r.u8()?;
                    let h = by_index(d)?;
                    let pk = *descriptors[usize::from(d)]
                        .pubkeys
                        .get(usize::from(k))
                        .ok_or_else(|| bad(format!("refers to key {k}, which isn't there")))?;
                    (h, pk)
                }
                m => return Err(bad(format!("unknown signature mode 0x{m:02x}"))),
            };
            signatures.push(PartialSig {
                addr_hash,
                pubkey,
                sig: r.array()?,
            });
        }
        r.finish()?;

        let p = Self {
            inputs,
            outputs,
            descriptors,
            signatures,
        };
        p.validate().map_err(bad)?;
        Ok((network, p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::MasterSeed;
    use rand_chacha::ChaCha20Rng;
    use rand_core::SeedableRng;

    fn seed(b: u8) -> MasterSeed {
        MasterSeed::from_bytes([b; 64])
    }

    /// A 2-of-3 vault at one address, a coin in it, and a payment out with change.
    fn payment() -> PartialTx {
        let keys: Vec<KeyPair> = (1..=3).map(|b| seed(b).vault_key_at(1, 4)).collect();
        let desc = MultisigDescriptor::new(2, keys.iter().map(|k| k.pubkey).collect()).unwrap();
        let vault = desc.addr_hash();
        let coin = |height, amount| PartialInput {
            outpoint: OutPoint {
                height,
                tx_index: 1,
                out_index: 0,
            },
            spent: SpentOutput {
                txid: [height as u8; 32],
                output: Output {
                    addr_version: ADDR_VERSION_V2,
                    addr_hash: vault,
                    amount,
                },
            },
            coinbase: false,
        };
        let outputs = vec![
            Output {
                addr_version: ADDR_VERSION_V1,
                addr_hash: [7; 32],
                amount: 60_000,
            },
            Output {
                addr_version: ADDR_VERSION_V2,
                addr_hash: vault,
                amount: 30_000,
            },
        ];
        PartialTx::new(vec![coin(9, 50_000), coin(4, 50_000)], outputs, vec![desc]).unwrap()
    }

    #[test]
    fn cosigning_round_trip() {
        let mut p = payment();
        let mut rng = ChaCha20Rng::from_seed([3; 32]);
        assert_eq!(p.inputs[0].outpoint.height, 4, "inputs sorted");
        assert_eq!(p.fee(), 10_000);
        assert!(p.finalize().is_err());

        // The first cosigner signs. Signing again adds nothing.
        let key_of = |b: u8| {
            move |_: u8, _: &Hash32, want: Option<&[u8; PK_LEN]>| {
                let k = seed(b).vault_key_at(1, 4);
                (want == Some(&k.pubkey)).then_some(k)
            }
        };
        assert_eq!(p.sign(key_of(1), &mut rng).unwrap(), 1);
        assert_eq!(p.sign(key_of(1), &mut rng).unwrap(), 0);
        let progress = p.progress().unwrap();
        assert_eq!((progress[0].signed.len(), progress[0].need), (1, 2));
        assert!(!progress[0].done());

        // The third signs a copy in parallel; merging completes it.
        let mut other = p.clone();
        other.signatures.clear();
        assert_eq!(other.sign(key_of(3), &mut rng).unwrap(), 1);
        assert_eq!(p.merge(&other).unwrap(), 1);
        assert_eq!(p.merge(&other).unwrap(), 0);
        assert!(p.progress().unwrap()[0].done());

        let tx = p.finalize().unwrap();
        assert_eq!(tx.to_bytes().len(), p.signed_size().unwrap());
        let coins: Vec<_> = p
            .inputs
            .iter()
            .map(|i| crate::check::SpentCoin {
                spent: i.spent.clone(),
                coinbase: false,
                height: i.outpoint.height,
            })
            .collect();
        assert_eq!(crate::check::check_spend(&tx, &coins, 100, 24), Ok(10_000));

        // A different payment can't donate its signatures.
        let mut changed = other.clone();
        changed.outputs[0].amount -= 1;
        assert!(p.merge(&changed).is_err());
    }

    #[test]
    fn messages_round_trip_and_catch_damage() {
        let mut p = payment();
        let mut rng = ChaCha20Rng::from_seed([4; 32]);
        p.sign(
            |_, _, want| {
                let k = seed(2).vault_key_at(1, 4);
                (want == Some(&k.pubkey)).then_some(k)
            },
            &mut rng,
        )
        .unwrap();
        let msg = p.to_xslms(Network::Testnet).unwrap();
        assert!(msg.starts_with("xslms1:p:"));
        assert_eq!(
            PartialTx::from_xslms(&msg).unwrap(),
            (Network::Testnet, p.clone())
        );
        let upper = format!("XSLMS1:P:{}", &msg[9..]);
        assert!(PartialTx::from_xslms(&upper).is_ok());

        let mut bad = msg.clone().into_bytes();
        let i = bad.len() - 20;
        bad[i] = if bad[i] == b'A' { b'B' } else { b'A' };
        assert!(PartialTx::from_xslms(std::str::from_utf8(&bad).unwrap()).is_err());
        assert!(PartialTx::from_xslms("xslms1:c:abcd:1/3:AAAA")
            .unwrap_err()
            .contains("animated"));
    }

    #[test]
    fn refuses_broken_payments() {
        let p = payment();
        let mut dust = p.clone();
        dust.outputs[0].amount = DUST_FLOOR - 1;
        dust.outputs.sort();
        assert!(dust.validate().is_err());
        let mut overspend = p.clone();
        overspend.outputs[1].amount = 100_000;
        assert!(overspend.validate().is_err());
        let mut no_desc = p.clone();
        no_desc.descriptors.clear();
        assert!(no_desc.validate().is_err());
        let mut unsorted = p.clone();
        unsorted.inputs.swap(0, 1);
        assert!(unsorted.validate().is_err());

        // Repeated signatures, or more than there are signers, are refused.
        let sig = PartialSig {
            addr_hash: p.descriptors[0].addr_hash(),
            pubkey: p.descriptors[0].pubkeys[0],
            sig: [1; SIG_LEN],
        };
        let mut twice = p.clone();
        twice.signatures = vec![sig.clone(), sig.clone()];
        assert!(twice.validate().unwrap_err().contains("repeats"));
        let mut many = p.clone();
        many.signatures = (0..4)
            .map(|i| PartialSig {
                pubkey: [i; PK_LEN],
                ..sig.clone()
            })
            .collect();
        assert!(many.validate().unwrap_err().contains("more than"));
    }
}
