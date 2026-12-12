//! Scruple's transactions, blocks and their hashes, encoded exactly as the `scruple` crate does.

use crate::codec::{write_varint, DecodeError, Reader};
use crate::Hash32;

/// Length of an SQIsign Level 1 public key.
pub const PK_LEN: usize = 83;
/// Length of a compressed SQIsign Level 1 signature.
pub const SIG_LEN: usize = 176;
/// Address version of a single-key address.
pub const ADDR_VERSION_V1: u8 = 1;
/// Address version of an M-of-N multisig address.
pub const ADDR_VERSION_V2: u8 = 2;
/// Most keys a multisig address can have.
pub const MAX_MULTISIG_KEYS: usize = 15;
/// Most inputs, outputs or auth entries in a transaction.
pub const MAX_TX_IO: u64 = 1_024;
/// Most transactions a block decoder accepts.
pub const MAX_BLOCK_TXS: u64 = 10_000;

/// `BLAKE3(domain || data)`, Scruple's domain-separated hash.
pub fn blake3_domain(domain: &[u8], data: &[u8]) -> Hash32 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(data);
    *hasher.finalize().as_bytes()
}

/// The v1 address hash of a public key: `BLAKE3("scruple-addr-v1" || pubkey)`.
pub fn address_hash_v1(pubkey: &[u8; PK_LEN]) -> Hash32 {
    blake3_domain(b"scruple-addr-v1", pubkey)
}

/// The v2 address hash of a multisig key set:
/// `BLAKE3("scruple-addr-v2" || threshold || n || pubkeys...)`.
pub fn address_hash_v2(threshold: u8, pubkeys: &[[u8; PK_LEN]]) -> Hash32 {
    let mut data = Vec::with_capacity(2 + pubkeys.len() * PK_LEN);
    data.push(threshold);
    data.push(u8::try_from(pubkeys.len()).unwrap_or(u8::MAX));
    for pk in pubkeys {
        data.extend_from_slice(pk);
    }
    blake3_domain(b"scruple-addr-v2", &data)
}

/// Scruple's binary Merkle root over 32-byte leaves.
pub fn merkle_root(leaves: &[Hash32]) -> Hash32 {
    if leaves.is_empty() {
        return [0u8; 32];
    }
    let mut level: Vec<Hash32> = leaves
        .iter()
        .map(|leaf| blake3_domain(b"scruple-merkle-leaf", leaf))
        .collect();
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|pair| {
                let right = pair.get(1).unwrap_or(&pair[0]);
                let mut hasher = blake3::Hasher::new();
                hasher.update(b"scruple-merkle-node");
                hasher.update(&pair[0]);
                hasher.update(right);
                *hasher.finalize().as_bytes()
            })
            .collect();
    }
    level[0]
}

/// A pointer to an output: the height of its block, its transaction's index there, and its index
/// in that transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OutPoint {
    /// Block height.
    pub height: u64,
    /// Transaction index in the block.
    pub tx_index: u32,
    /// Output index in the transaction.
    pub out_index: u32,
}

impl OutPoint {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        write_varint(out, self.height);
        write_varint(out, u64::from(self.tx_index));
        write_varint(out, u64::from(self.out_index));
    }

    pub(crate) fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            height: r.varint()?,
            tx_index: r.varint_max(u64::from(u32::MAX))? as u32,
            out_index: r.varint_max(u64::from(u32::MAX))? as u32,
        })
    }
}

/// A transaction output. The derived order (version, hash, amount) is Scruple's canonical
/// output order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Output {
    /// Address version: 1 for single-key, 2 for multisig.
    pub addr_version: u8,
    /// The 32-byte address hash.
    pub addr_hash: Hash32,
    /// Amount in grains.
    pub amount: u64,
}

impl Output {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.addr_version);
        out.extend_from_slice(&self.addr_hash);
        write_varint(out, self.amount);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            addr_version: r.u8()?,
            addr_hash: r.array()?,
            amount: r.varint()?,
        })
    }
}

/// Proof of the right to spend from one address.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // single-sig is the common case; boxing it costs an allocation
pub enum TxAuth {
    /// One key and one signature (wire tag 1).
    SingleSig {
        /// The public key.
        pubkey: [u8; PK_LEN],
        /// The signature over the sighash.
        sig: [u8; SIG_LEN],
    },
    /// M-of-N multisig (wire tag 2).
    Multisig {
        /// Signatures required.
        threshold: u8,
        /// All keys, strictly ascending.
        pubkeys: Vec<[u8; PK_LEN]>,
        /// `(signer index, signature)` pairs, strictly ascending by index.
        sigs: Vec<(u8, [u8; SIG_LEN])>,
    },
}

impl TxAuth {
    /// The address version this entry spends from.
    pub fn addr_version(&self) -> u8 {
        match self {
            Self::SingleSig { .. } => ADDR_VERSION_V1,
            Self::Multisig { .. } => ADDR_VERSION_V2,
        }
    }

    /// The address hash this entry spends from.
    pub fn addr_hash(&self) -> Hash32 {
        match self {
            Self::SingleSig { pubkey, .. } => address_hash_v1(pubkey),
            Self::Multisig {
                threshold, pubkeys, ..
            } => address_hash_v2(*threshold, pubkeys),
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::SingleSig { pubkey, sig } => {
                out.push(ADDR_VERSION_V1);
                out.extend_from_slice(pubkey);
                out.extend_from_slice(sig);
            }
            Self::Multisig {
                threshold,
                pubkeys,
                sigs,
            } => {
                out.push(ADDR_VERSION_V2);
                out.push(*threshold);
                out.push(u8::try_from(pubkeys.len()).unwrap_or(u8::MAX));
                for pk in pubkeys {
                    out.extend_from_slice(pk);
                }
                out.push(u8::try_from(sigs.len()).unwrap_or(u8::MAX));
                for (idx, sig) in sigs {
                    out.push(*idx);
                    out.extend_from_slice(sig);
                }
            }
        }
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let invalid = |m: String| Err(DecodeError::Invalid(m));
        match r.u8()? {
            ADDR_VERSION_V1 => Ok(Self::SingleSig {
                pubkey: r.array()?,
                sig: r.array()?,
            }),
            ADDR_VERSION_V2 => {
                let threshold = r.u8()?;
                let n = r.u8()?;
                if threshold == 0 {
                    return invalid("multisig threshold cannot be 0".into());
                }
                if n == 0 || usize::from(n) > MAX_MULTISIG_KEYS {
                    return invalid(format!("multisig key count {n} out of range"));
                }
                if threshold > n {
                    return invalid(format!("multisig threshold {threshold} exceeds {n} keys"));
                }
                let mut pubkeys: Vec<[u8; PK_LEN]> = Vec::with_capacity(usize::from(n));
                for _ in 0..n {
                    let pk = r.array()?;
                    if pubkeys.last().is_some_and(|prev| *prev >= pk) {
                        return invalid("multisig pubkeys must be strictly ascending".into());
                    }
                    pubkeys.push(pk);
                }
                let m = r.u8()?;
                if m != threshold {
                    return invalid(format!("{m} multisig signatures, expected {threshold}"));
                }
                let mut sigs: Vec<(u8, [u8; SIG_LEN])> = Vec::with_capacity(usize::from(m));
                for _ in 0..m {
                    let idx = r.u8()?;
                    if idx >= n {
                        return invalid(format!("multisig signer index {idx} out of range"));
                    }
                    if sigs.last().is_some_and(|(prev, _)| *prev >= idx) {
                        return invalid(
                            "multisig signer indices must be strictly ascending".into(),
                        );
                    }
                    sigs.push((idx, r.array()?));
                }
                Ok(Self::Multisig {
                    threshold,
                    pubkeys,
                    sigs,
                })
            }
            tag => invalid(format!("unsupported TxAuth tag {tag}")),
        }
    }
}

/// The coin a spend consumes, as the sighash binds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpentOutput {
    /// Txid of the transaction that created it.
    pub txid: Hash32,
    /// The output itself.
    pub output: Output,
}

/// A transaction. A coinbase has a height and no inputs or auth entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// `Some(height)` for a coinbase.
    pub coinbase_height: Option<u64>,
    /// Inputs, strictly ascending.
    pub inputs: Vec<OutPoint>,
    /// Outputs, in non-decreasing order.
    pub outputs: Vec<Output>,
    /// One entry per address spent from, strictly ascending by (version, hash).
    pub auth: Vec<TxAuth>,
}

impl Transaction {
    /// True for a coinbase.
    pub fn is_coinbase(&self) -> bool {
        self.coinbase_height.is_some()
    }

    pub(crate) fn encode_body(&self, out: &mut Vec<u8>) {
        match self.coinbase_height {
            Some(h) => {
                out.push(1);
                write_varint(out, h);
            }
            None => {
                out.push(0);
                write_varint(out, self.inputs.len() as u64);
                for input in &self.inputs {
                    input.encode(out);
                }
            }
        }
        write_varint(out, self.outputs.len() as u64);
        for output in &self.outputs {
            output.encode(out);
        }
    }

    /// The full canonical encoding.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(320);
        self.encode_body(&mut out);
        if !self.is_coinbase() {
            write_varint(&mut out, self.auth.len() as u64);
            for auth in &self.auth {
                auth.encode(&mut out);
            }
        }
        out
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let (coinbase_height, inputs) = match r.u8()? {
            1 => (Some(r.varint()?), Vec::new()),
            0 => {
                let n = r.varint_max(MAX_TX_IO)?;
                let mut inputs = Vec::with_capacity((n as usize).min(r.remaining() / 3));
                for _ in 0..n {
                    inputs.push(OutPoint::decode(r)?);
                }
                (None, inputs)
            }
            flag => return Err(DecodeError::Invalid(format!("invalid tx type flag {flag}"))),
        };
        let n = r.varint_max(MAX_TX_IO)?;
        let mut outputs = Vec::with_capacity((n as usize).min(r.remaining() / 34));
        for _ in 0..n {
            outputs.push(Output::decode(r)?);
        }
        let mut auth = Vec::new();
        if coinbase_height.is_none() {
            let n = r.varint_max(MAX_TX_IO)?;
            for _ in 0..n {
                auth.push(TxAuth::decode(r)?);
            }
        }
        Ok(Self {
            coinbase_height,
            inputs,
            outputs,
            auth,
        })
    }

    /// Decode one transaction, rejecting trailing bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let tx = Self::decode(&mut r)?;
        r.finish()?;
        Ok(tx)
    }

    /// The txid, which covers everything but the signatures.
    pub fn txid(&self) -> Hash32 {
        let mut body = Vec::with_capacity(128);
        self.encode_body(&mut body);
        blake3_domain(b"scruple-txid-v1", &body)
    }

    /// The wtxid, which covers the whole transaction.
    pub fn wtxid(&self) -> Hash32 {
        blake3_domain(b"scruple-wtxid-v1", &self.to_bytes())
    }

    /// The hash every auth entry signs. `spent` lists the coins the inputs consume, in input
    /// order.
    pub fn sighash(&self, spent: &[SpentOutput]) -> Hash32 {
        assert_eq!(self.inputs.len(), spent.len(), "one spent output per input");
        let mut data = Vec::with_capacity(32 + spent.len() * 80);
        data.extend_from_slice(&self.txid());
        for s in spent {
            data.extend_from_slice(&s.txid);
            s.output.encode(&mut data);
        }
        blake3_domain(b"scruple-sighash-v1", &data)
    }
}

/// The fixed 85-byte block header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockHeader {
    /// Block version.
    pub version: u8,
    /// Hash of the previous block.
    pub prev_hash: Hash32,
    /// Commitment to the block's transactions.
    pub merkle_root: Hash32,
    /// Unix time in seconds.
    pub timestamp: u64,
    /// Compact proof-of-work target.
    pub target_bits: u32,
    /// Proof-of-work nonce.
    pub nonce: u64,
}

impl BlockHeader {
    /// Encoded length.
    pub const LEN: usize = 85;

    /// The 85-byte encoding.
    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[0] = self.version;
        out[1..33].copy_from_slice(&self.prev_hash);
        out[33..65].copy_from_slice(&self.merkle_root);
        out[65..73].copy_from_slice(&self.timestamp.to_le_bytes());
        out[73..77].copy_from_slice(&self.target_bits.to_le_bytes());
        out[77..85].copy_from_slice(&self.nonce.to_le_bytes());
        out
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            version: r.u8()?,
            prev_hash: r.array()?,
            merkle_root: r.array()?,
            timestamp: r.u64_le()?,
            target_bits: r.u32_le()?,
            nonce: r.u64_le()?,
        })
    }

    /// Decode an 85-byte header.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let header = Self::decode(&mut r)?;
        r.finish()?;
        Ok(header)
    }

    /// The block hash, `BLAKE3("scruple-header-v1" || header)`.
    pub fn block_hash(&self) -> Hash32 {
        blake3_domain(b"scruple-header-v1", &self.to_bytes())
    }
}

/// A block: header and transactions, coinbase first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// The header.
    pub header: BlockHeader,
    /// The transactions.
    pub transactions: Vec<Transaction>,
}

impl Block {
    /// The Merkle commitment the header must carry for `txs`.
    pub fn compute_merkle_root(txs: &[Transaction]) -> Hash32 {
        let txids: Vec<Hash32> = txs.iter().map(Transaction::txid).collect();
        let wtxids: Vec<Hash32> = txs.iter().map(Transaction::wtxid).collect();
        let mut combined = [0u8; 64];
        combined[..32].copy_from_slice(&merkle_root(&txids));
        combined[32..].copy_from_slice(&merkle_root(&wtxids));
        blake3_domain(b"scruple-block-root-v1", &combined)
    }

    /// The full encoding.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(512);
        out.extend_from_slice(&self.header.to_bytes());
        write_varint(&mut out, self.transactions.len() as u64);
        for tx in &self.transactions {
            out.extend_from_slice(&tx.to_bytes());
        }
        out
    }

    /// Decode a block, rejecting trailing bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let header = BlockHeader::decode(&mut r)?;
        let n = r.varint_max(MAX_BLOCK_TXS)?;
        let mut transactions = Vec::with_capacity((n as usize).min(r.remaining() / 3));
        for _ in 0..n {
            transactions.push(Transaction::decode(&mut r)?);
        }
        r.finish()?;
        Ok(Self {
            header,
            transactions,
        })
    }

    /// True if the header's Merkle root matches the transactions.
    pub fn merkle_root_matches(&self) -> bool {
        Self::compute_merkle_root(&self.transactions) == self.header.merkle_root
    }
}

/// Most shrink proofs one fee bump may carry.
pub const MAX_RBF_SHRINK_PROOFS: u64 = 4;

/// What a shrink proof signs: that the owner of an output in `old_txid` agrees to it being
/// reduced or removed in `new_txid`.
pub fn rbf_shrink_sighash(old_txid: &Hash32, new_txid: &Hash32) -> Hash32 {
    let mut data = [0u8; 64];
    data[..32].copy_from_slice(old_txid);
    data[32..].copy_from_slice(new_txid);
    blake3_domain(b"scruple-rbf-shrink-v1", &data)
}

/// Proof that the owner of an output agrees to a fee bump shrinking it. Never stored on chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RbfShrinkProof {
    /// The transaction being replaced.
    pub old_txid: Hash32,
    /// The output owner's signature over [`rbf_shrink_sighash`].
    pub auth: TxAuth,
}

/// A fee bump: the replacement transaction and any shrink proofs it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxBump {
    /// The replacement.
    pub tx: Transaction,
    /// One proof per output of the old transaction that the replacement shrinks or drops.
    pub shrink_proofs: Vec<RbfShrinkProof>,
}

impl TxBump {
    /// Scruple's encoding: `tx || varint(count) || (old_txid || auth)*`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.tx.to_bytes();
        write_varint(&mut out, self.shrink_proofs.len() as u64);
        for p in &self.shrink_proofs {
            out.extend_from_slice(&p.old_txid);
            p.auth.encode(&mut out);
        }
        out
    }

    /// Decode strictly.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let tx = Transaction::decode(&mut r)?;
        let n = r.varint_max(MAX_RBF_SHRINK_PROOFS)?;
        let shrink_proofs = (0..n)
            .map(|_| {
                Ok(RbfShrinkProof {
                    old_txid: r.array()?,
                    auth: TxAuth::decode(&mut r)?,
                })
            })
            .collect::<Result<_, DecodeError>>()?;
        r.finish()?;
        Ok(Self { tx, shrink_proofs })
    }
}
