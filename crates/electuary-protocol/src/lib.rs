//! Message formats of the Electuary protocol v1 (`docs/protocol-v1.md`).
//!
//! Every structure encodes to Scruple's canonical binary form and decodes strictly: no
//! non-canonical varints, no truncation, no trailing bytes.

use electuary_xsl::codec::{write_varint, DecodeError, Reader};
use electuary_xsl::filter::{BUNDLE_SIZE, FILTER_TYPE_V1, FINALITY_DEPTH};
use electuary_xsl::types::{BlockHeader, OutPoint};
use electuary_xsl::Hash32;

/// Blocks per page.
pub const PAGE_SIZE: u64 = 100;
/// Largest mempool batch, in transaction bytes, sent in full rather than as a filter.
pub const FULL_BATCH_LIMIT: usize = 16 * 1024;
/// Largest transaction or fee bump a server accepts.
pub const MAX_SUBMISSION: usize = 100_000;
/// Stream message version.
pub const STREAM_VERSION: u8 = 1;
/// Most items in any list a decoder accepts, to bound allocation.
const MAX_LIST: u64 = 1_000_000;

fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn read_bytes(r: &mut Reader<'_>) -> Result<Vec<u8>, DecodeError> {
    let len = r.varint_max(r.remaining() as u64)? as usize;
    Ok(r.bytes(len)?.to_vec())
}

fn read_list<T>(
    r: &mut Reader<'_>,
    mut item: impl FnMut(&mut Reader<'_>) -> Result<T, DecodeError>,
) -> Result<Vec<T>, DecodeError> {
    let n = r.varint_max(MAX_LIST.min(r.remaining() as u64))?;
    (0..n).map(|_| item(r)).collect()
}

/// Decode a whole buffer with `f`, rejecting trailing bytes.
fn decode_all<T>(
    bytes: &[u8],
    f: impl FnOnce(&mut Reader<'_>) -> Result<T, DecodeError>,
) -> Result<T, DecodeError> {
    let mut r = Reader::new(bytes);
    let v = f(&mut r)?;
    r.finish()?;
    Ok(v)
}

/// Number of filter bundles a server may publish at tip height `tip`.
pub fn published_bundles(tip: u64) -> u64 {
    let first_ready = BUNDLE_SIZE - 1 + FINALITY_DEPTH;
    if tip < first_ready {
        0
    } else {
        (tip - first_ready) / BUNDLE_SIZE + 1
    }
}

/// A chain tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tip {
    /// Height.
    pub height: u64,
    /// Block hash.
    pub block_hash: Hash32,
    /// Filter header of the tip block.
    pub filter_header: Hash32,
}

impl Tip {
    fn encode(&self, out: &mut Vec<u8>) {
        write_varint(out, self.height);
        out.extend_from_slice(&self.block_hash);
        out.extend_from_slice(&self.filter_header);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            height: r.varint()?,
            block_hash: r.array()?,
            filter_header: r.array()?,
        })
    }
}

/// Fee-rate estimates in grains per byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fees {
    /// Lowest rate the node relays.
    pub minimum: u64,
    /// Rate expected to confirm within a few blocks.
    pub normal: u64,
    /// Rate expected to make the next block.
    pub priority: u64,
}

impl Fees {
    fn encode(&self, out: &mut Vec<u8>) {
        write_varint(out, self.minimum);
        write_varint(out, self.normal);
        write_varint(out, self.priority);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            minimum: r.varint()?,
            normal: r.varint()?,
            priority: r.varint()?,
        })
    }

    /// Encode on its own.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode(&mut out);
        out
    }
}

/// `GET /v1/status`, and the `welcome` message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The network's genesis block hash.
    pub genesis_hash: Hash32,
    /// The server's tip.
    pub tip: Tip,
    /// Fee estimates.
    pub fees: Fees,
}

impl Status {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.genesis_hash);
        self.tip.encode(out);
        self.fees.encode(out);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            genesis_hash: r.array()?,
            tip: Tip::decode(r)?,
            fees: Fees::decode(r)?,
        })
    }

    /// Encode on its own.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode(&mut out);
        out
    }

    /// Decode a whole `/v1/status` body.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        decode_all(bytes, Self::decode)
    }
}

/// A block's header and filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEntry {
    /// The header.
    pub header: BlockHeader,
    /// The serialized v1 filter.
    pub filter: Vec<u8>,
}

impl BlockEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.header.to_bytes());
        write_bytes(out, &self.filter);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            header: BlockHeader::from_bytes(r.bytes(BlockHeader::LEN)?)?,
            filter: read_bytes(r)?,
        })
    }
}

/// `GET /v1/page/{p}`: up to 100 consecutive blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Page number; the first entry is at height `index * 100`.
    pub index: u64,
    /// The page's blocks up to the tip.
    pub entries: Vec<BlockEntry>,
}

impl Page {
    /// Encode.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write_varint(&mut out, self.index);
        write_varint(&mut out, self.entries.len() as u64);
        for e in &self.entries {
            e.encode(&mut out);
        }
        out
    }

    /// Decode, rejecting a page with more than 100 entries.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        decode_all(bytes, |r| {
            let index = r.varint()?;
            let n = r.varint_max(PAGE_SIZE)?;
            let entries = (0..n)
                .map(|_| BlockEntry::decode(r))
                .collect::<Result<_, _>>()?;
            Ok(Self { index, entries })
        })
    }
}

/// Encode filter bundle `index` (filters v1, section 6).
pub fn encode_filter_bundle(index: u64, filters: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![FILTER_TYPE_V1];
    write_varint(&mut out, index);
    for f in filters {
        write_bytes(&mut out, f);
    }
    out
}

/// Decode filter bundle `index`, which must hold exactly 1,000 filters.
pub fn decode_filter_bundle(index: u64, bytes: &[u8]) -> Result<Vec<Vec<u8>>, DecodeError> {
    decode_all(bytes, |r| {
        if r.u8()? != FILTER_TYPE_V1 {
            return Err(DecodeError::Invalid("not a v1 filter bundle".into()));
        }
        if r.varint()? != index {
            return Err(DecodeError::Invalid("bundle has the wrong index".into()));
        }
        (0..BUNDLE_SIZE).map(|_| read_bytes(r)).collect()
    })
}

/// Decode a header bundle: exactly 1,000 headers.
pub fn decode_header_bundle(bytes: &[u8]) -> Result<Vec<BlockHeader>, DecodeError> {
    if bytes.len() != BUNDLE_SIZE as usize * BlockHeader::LEN {
        return Err(DecodeError::Invalid(
            "a header bundle is 85,000 bytes".into(),
        ));
    }
    bytes
        .chunks(BlockHeader::LEN)
        .map(BlockHeader::from_bytes)
        .collect()
}

/// Encode `GET /v1/checkpoints`.
pub fn encode_checkpoints(headers: &[Hash32]) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint(&mut out, headers.len() as u64);
    for h in headers {
        out.extend_from_slice(h);
    }
    out
}

/// Decode `GET /v1/checkpoints`.
pub fn decode_checkpoints(bytes: &[u8]) -> Result<Vec<Hash32>, DecodeError> {
    decode_all(bytes, |r| read_list(r, |r| r.array()))
}

/// Encode `GET /v1/filter-header/{height}`.
pub fn encode_filter_header(block_hash: &Hash32, filter_header: &Hash32) -> Vec<u8> {
    [block_hash.as_slice(), filter_header.as_slice()].concat()
}

/// Decode `GET /v1/filter-header/{height}` into `(block_hash, filter_header)`.
pub fn decode_filter_header(bytes: &[u8]) -> Result<(Hash32, Hash32), DecodeError> {
    decode_all(bytes, |r| Ok((r.array()?, r.array()?)))
}

/// Encode a list of raw transactions (`GET /v1/mempool/{batch_id}`).
pub fn encode_tx_list(txs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint(&mut out, txs.len() as u64);
    for tx in txs {
        write_bytes(&mut out, tx);
    }
    out
}

/// Decode a list of raw transactions.
pub fn decode_tx_list(bytes: &[u8]) -> Result<Vec<Vec<u8>>, DecodeError> {
    decode_all(bytes, |r| read_list(r, read_bytes))
}

/// A batch of unconfirmed transactions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MempoolBatch {
    /// When the batch closed, in Unix milliseconds.
    pub batch_id: u64,
    /// The transactions, or a filter over them.
    pub body: BatchBody,
}

/// The two forms of a mempool batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchBody {
    /// Form 0: the raw transactions.
    Full(Vec<Vec<u8>>),
    /// Form 1: a filter over the transactions, keyed by `mempool_filter_key(batch_id)`.
    Filter {
        /// Transactions in the batch.
        tx_count: u64,
        /// The serialized filter.
        filter: Vec<u8>,
    },
}

impl MempoolBatch {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.batch_id.to_le_bytes());
        match &self.body {
            BatchBody::Full(txs) => {
                out.push(0);
                out.extend_from_slice(&encode_tx_list(txs));
            }
            BatchBody::Filter { tx_count, filter } => {
                out.push(1);
                write_varint(out, *tx_count);
                write_bytes(out, filter);
            }
        }
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let batch_id = r.u64_le()?;
        let body = match r.u8()? {
            0 => BatchBody::Full(read_list(r, read_bytes)?),
            1 => BatchBody::Filter {
                tx_count: r.varint()?,
                filter: read_bytes(r)?,
            },
            form => return Err(DecodeError::Invalid(format!("unknown batch form {form}"))),
        };
        Ok(Self { batch_id, body })
    }
}

/// Encode `GET /v1/mempool`.
pub fn encode_mempool(batches: &[MempoolBatch]) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint(&mut out, batches.len() as u64);
    for b in batches {
        b.encode(&mut out);
    }
    out
}

/// Decode `GET /v1/mempool`.
pub fn decode_mempool(bytes: &[u8]) -> Result<Vec<MempoolBatch>, DecodeError> {
    decode_all(bytes, |r| read_list(r, MempoolBatch::decode))
}

/// The node saw a transaction spend a coin that an unconfirmed transaction already spends: a
/// double-spend attempt. It's the node's summary of a `DoubleSpendProof`, which wallets can't
/// verify, so they treat it as a warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsProofAlert {
    /// The coin spent twice.
    pub outpoint: OutPoint,
    /// The transaction the node saw first.
    pub original_txid: Hash32,
    /// The transaction that tried to spend the same coin.
    pub conflicting_txid: Hash32,
}

impl DsProofAlert {
    fn encode(&self, out: &mut Vec<u8>) {
        write_varint(out, self.outpoint.height);
        write_varint(out, u64::from(self.outpoint.tx_index));
        write_varint(out, u64::from(self.outpoint.out_index));
        out.extend_from_slice(&self.original_txid);
        out.extend_from_slice(&self.conflicting_txid);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let height = r.varint()?;
        let tx_index = r.varint_max(u64::from(u32::MAX))? as u32;
        let out_index = r.varint_max(u64::from(u32::MAX))? as u32;
        Ok(Self {
            outpoint: OutPoint {
                height,
                tx_index,
                out_index,
            },
            original_txid: r.array()?,
            conflicting_txid: r.array()?,
        })
    }
}

/// Encode `GET /v1/dsproofs`.
pub fn encode_alerts(alerts: &[DsProofAlert]) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint(&mut out, alerts.len() as u64);
    for a in alerts {
        a.encode(&mut out);
    }
    out
}

/// Decode `GET /v1/dsproofs`.
pub fn decode_alerts(bytes: &[u8]) -> Result<Vec<DsProofAlert>, DecodeError> {
    decode_all(bytes, |r| read_list(r, DsProofAlert::decode))
}

/// A message on the live stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamMessage {
    /// `0x01`: first message on a connection.
    Welcome(Status),
    /// `0x02`: a new block.
    Block {
        /// Its height.
        height: u64,
        /// Header and filter.
        entry: BlockEntry,
        /// Its filter header.
        filter_header: Hash32,
    },
    /// `0x03`: blocks from `fork_height` up are being replaced.
    Reorg {
        /// First replaced height.
        fork_height: u64,
    },
    /// `0x04`: a mempool batch.
    Mempool(MempoolBatch),
    /// `0x05`: transactions that left the mempool without confirming.
    Evict(Vec<Hash32>),
    /// `0x06`: a raw `DoubleSpendProof`.
    DsProof(Vec<u8>),
    /// `0x07`: a raw `TxBump`.
    Bump(Vec<u8>),
    /// `0x08`: new fee estimates.
    Fees(Fees),
    /// `0x09`: the node's summary of a double-spend attempt.
    DsProofAlert(DsProofAlert),
    /// A message this implementation doesn't know, which wallets ignore.
    Unknown {
        /// Its version byte.
        version: u8,
        /// Its kind byte.
        kind: u8,
    },
}

impl StreamMessage {
    /// Encode with the message envelope.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![STREAM_VERSION, 0];
        match self {
            Self::Welcome(s) => {
                out[1] = 0x01;
                s.encode(&mut out);
            }
            Self::Block {
                height,
                entry,
                filter_header,
            } => {
                out[1] = 0x02;
                write_varint(&mut out, *height);
                entry.encode(&mut out);
                out.extend_from_slice(filter_header);
            }
            Self::Reorg { fork_height } => {
                out[1] = 0x03;
                write_varint(&mut out, *fork_height);
            }
            Self::Mempool(b) => {
                out[1] = 0x04;
                b.encode(&mut out);
            }
            Self::Evict(txids) => {
                out[1] = 0x05;
                write_varint(&mut out, txids.len() as u64);
                for t in txids {
                    out.extend_from_slice(t);
                }
            }
            Self::DsProof(raw) => {
                out[1] = 0x06;
                out.extend_from_slice(raw);
            }
            Self::Bump(raw) => {
                out[1] = 0x07;
                out.extend_from_slice(raw);
            }
            Self::Fees(f) => {
                out[1] = 0x08;
                f.encode(&mut out);
            }
            Self::DsProofAlert(a) => {
                out[1] = 0x09;
                a.encode(&mut out);
            }
            Self::Unknown { version, kind } => {
                out[0] = *version;
                out[1] = *kind;
            }
        }
        out
    }

    /// Decode one message. Unknown versions and kinds decode as [`StreamMessage::Unknown`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let version = r.u8()?;
        let kind = r.u8()?;
        if version != STREAM_VERSION {
            return Ok(Self::Unknown { version, kind });
        }
        let rest = &bytes[2..];
        match kind {
            0x01 => decode_all(rest, Status::decode).map(Self::Welcome),
            0x02 => decode_all(rest, |r| {
                Ok(Self::Block {
                    height: r.varint()?,
                    entry: BlockEntry::decode(r)?,
                    filter_header: r.array()?,
                })
            }),
            0x03 => decode_all(rest, |r| {
                Ok(Self::Reorg {
                    fork_height: r.varint()?,
                })
            }),
            0x04 => decode_all(rest, MempoolBatch::decode).map(Self::Mempool),
            0x05 => decode_all(rest, |r| read_list(r, |r| r.array())).map(Self::Evict),
            0x06 => Ok(Self::DsProof(rest.to_vec())),
            0x07 => Ok(Self::Bump(rest.to_vec())),
            0x08 => decode_all(rest, Fees::decode).map(Self::Fees),
            0x09 => decode_all(rest, DsProofAlert::decode).map(Self::DsProofAlert),
            _ => Ok(Self::Unknown { version, kind }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use electuary_xsl::params::Network;

    fn entry() -> BlockEntry {
        BlockEntry {
            header: Network::Devnet.genesis_block().header,
            filter: vec![1, 2, 3],
        }
    }

    #[test]
    fn messages_round_trip() {
        let status = Status {
            genesis_hash: [1; 32],
            tip: Tip {
                height: 1926,
                block_hash: [2; 32],
                filter_header: [3; 32],
            },
            fees: Fees {
                minimum: 1,
                normal: 2,
                priority: 5,
            },
        };
        let messages = vec![
            StreamMessage::Welcome(status.clone()),
            StreamMessage::Block {
                height: 7,
                entry: entry(),
                filter_header: [4; 32],
            },
            StreamMessage::Reorg { fork_height: 1000 },
            StreamMessage::Mempool(MempoolBatch {
                batch_id: 1_796_421_600_000,
                body: BatchBody::Full(vec![vec![9; 10], vec![8; 300]]),
            }),
            StreamMessage::Mempool(MempoolBatch {
                batch_id: 2,
                body: BatchBody::Filter {
                    tx_count: 40,
                    filter: vec![0x05, 0xff],
                },
            }),
            StreamMessage::Evict(vec![[5; 32], [6; 32]]),
            StreamMessage::DsProof(vec![1, 2]),
            StreamMessage::Bump(vec![3]),
            StreamMessage::Fees(status.fees),
            StreamMessage::DsProofAlert(DsProofAlert {
                outpoint: OutPoint {
                    height: 1_500,
                    tx_index: 3,
                    out_index: 1,
                },
                original_txid: [7; 32],
                conflicting_txid: [8; 32],
            }),
        ];
        for m in messages {
            let bytes = m.to_bytes();
            assert_eq!(StreamMessage::from_bytes(&bytes).unwrap(), m);
            if !matches!(m, StreamMessage::DsProof(_) | StreamMessage::Bump(_)) {
                let mut long = bytes.clone();
                long.push(0);
                assert!(StreamMessage::from_bytes(&long).is_err(), "{m:?}");
                assert!(StreamMessage::from_bytes(&bytes[..bytes.len() - 1]).is_err());
            }
        }
        assert_eq!(Status::from_bytes(&status.to_bytes()).unwrap(), status);
        assert_eq!(
            StreamMessage::from_bytes(&[1, 0x99, 7]).unwrap(),
            StreamMessage::Unknown {
                version: 1,
                kind: 0x99
            }
        );
        assert_eq!(
            StreamMessage::from_bytes(&[2, 0x01]).unwrap(),
            StreamMessage::Unknown {
                version: 2,
                kind: 1
            }
        );
    }

    #[test]
    fn pages_bundles_and_lists() {
        let page = Page {
            index: 19,
            entries: vec![entry(), entry()],
        };
        assert_eq!(Page::from_bytes(&page.to_bytes()).unwrap(), page);

        let filters: Vec<Vec<u8>> = (0..1000u32).map(|i| vec![(i % 7) as u8; 3]).collect();
        let bundle = encode_filter_bundle(4, &filters);
        assert_eq!(decode_filter_bundle(4, &bundle).unwrap(), filters);
        assert!(decode_filter_bundle(5, &bundle).is_err());
        assert!(decode_filter_bundle(4, &encode_filter_bundle(4, &filters[1..])).is_err());

        let cps = vec![[7u8; 32], [8u8; 32]];
        assert_eq!(decode_checkpoints(&encode_checkpoints(&cps)).unwrap(), cps);
        let txs = vec![vec![1u8, 2], vec![3u8]];
        assert_eq!(decode_tx_list(&encode_tx_list(&txs)).unwrap(), txs);
        let alerts = vec![DsProofAlert {
            outpoint: OutPoint {
                height: 9,
                tx_index: 0,
                out_index: 2,
            },
            original_txid: [1; 32],
            conflicting_txid: [2; 32],
        }];
        assert_eq!(decode_alerts(&encode_alerts(&alerts)).unwrap(), alerts);
        // A count larger than the input can hold is rejected before allocating.
        assert!(decode_checkpoints(&[0xff, 0xff, 0xff, 0x7f]).is_err());
    }

    #[test]
    fn bundles_publish_after_finality() {
        assert_eq!(published_bundles(0), 0);
        assert_eq!(published_bundles(1_098), 0);
        assert_eq!(published_bundles(1_099), 1);
        assert_eq!(published_bundles(2_098), 1);
        assert_eq!(published_bundles(2_099), 2);
    }
}
