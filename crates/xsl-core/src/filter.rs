//! Compact block filters, version 1 (`docs/filters-v1.md`).
//!
//! A filter is a Golomb-coded set of the 32-byte address hashes a block pays to or spends from.
//! Wallets match their own address hashes against it on the device, so they never have to tell a
//! server which addresses they own.

use crate::codec::{read_varint, write_varint, VarintError};
use crate::types::Block;
pub use crate::Hash32;

/// The filter type byte of v1 block filters.
pub const FILTER_TYPE_V1: u8 = 0x00;

/// Golomb-Rice parameter: the number of low bits written verbatim for each delta.
pub const P: u8 = 19;

/// Inverse false-positive rate: each queried item that is not in the set matches with
/// probability 1/M.
pub const M: u64 = 784_931;

/// Blocks per filter bundle, and the spacing of filter-header checkpoints.
pub const BUNDLE_SIZE: u64 = 1_000;

/// A bundle is published once its last block is at least this many blocks below the tip.
pub const FINALITY_DEPTH: u64 = 100;

/// Domain string for [`filter_hash`].
pub const FILTER_HASH_DOMAIN: &[u8] = b"scruple-cfilter-v1";

/// Domain string for [`filter_header`].
pub const FILTER_HEADER_DOMAIN: &[u8] = b"scruple-cfheader-v1";

/// Domain string for [`mempool_filter_key`].
pub const MEMPOOL_KEY_DOMAIN: &[u8] = b"scruple-mfilter-v1";

/// The filter header that comes before the genesis block's.
pub const GENESIS_PREV_FILTER_HEADER: Hash32 = [0u8; 32];

/// Errors from decoding a filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterError {
    /// The element count is not a canonical varint.
    Count(VarintError),
    /// The bit stream is too short for the element count it claims.
    Truncated,
    /// The bit stream holds more than its elements and their zero padding.
    TrailingData,
    /// A decoded value is not below `N * M`, which no encoder produces.
    OutOfRange,
}

impl core::fmt::Display for FilterError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Count(e) => write!(f, "bad element count: {e}"),
            Self::Truncated => f.write_str("filter bit stream is truncated"),
            Self::TrailingData => f.write_str("filter has trailing data or non-zero padding"),
            Self::OutOfRange => f.write_str("filter value is out of range"),
        }
    }
}

impl std::error::Error for FilterError {}

/// `BLAKE3(domain || data)`, Scruple's domain-separated hash.
fn blake3_domain(domain: &[u8], parts: &[&[u8]]) -> Hash32 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    for part in parts {
        hasher.update(part);
    }
    *hasher.finalize().as_bytes()
}

/// Map `element` to `[0, f)` with the filter's key.
fn hash_to_range(key: &Hash32, element: &Hash32, f: u64) -> u64 {
    let digest = blake3::keyed_hash(key, element);
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest.as_bytes()[..8]);
    let h = u64::from_le_bytes(first);
    ((u128::from(h) * u128::from(f)) >> 64) as u64
}

/// The sorted, hashed values of a set of distinct elements.
fn hashed_set(key: &Hash32, elements: &[Hash32]) -> Vec<u64> {
    let f = elements.len() as u64 * M;
    let mut values: Vec<u64> = elements.iter().map(|e| hash_to_range(key, e, f)).collect();
    values.sort_unstable();
    values
}

struct BitWriter {
    bytes: Vec<u8>,
    used: u8,
}

impl BitWriter {
    fn write_bit(&mut self, bit: bool) {
        if self.used == 0 {
            self.bytes.push(0);
        }
        if bit {
            *self.bytes.last_mut().expect("pushed above") |= 0x80 >> self.used;
        }
        self.used = (self.used + 1) % 8;
    }

    fn write_bits(&mut self, value: u64, count: u8) {
        for i in (0..count).rev() {
            self.write_bit((value >> i) & 1 == 1);
        }
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn read_bit(&mut self) -> Result<bool, FilterError> {
        let byte = self.bytes.get(self.pos / 8).ok_or(FilterError::Truncated)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1 == 1;
        self.pos += 1;
        Ok(bit)
    }

    fn read_bits(&mut self, count: u8) -> Result<u64, FilterError> {
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | u64::from(self.read_bit()?);
        }
        Ok(value)
    }
}

/// Build the serialized filter for a set of elements, keyed by `key` (the block hash for a block
/// filter). Duplicate elements are removed first; the order they come in does not matter.
pub fn build_filter(key: &Hash32, elements: &[Hash32]) -> Vec<u8> {
    let mut distinct = elements.to_vec();
    distinct.sort_unstable();
    distinct.dedup();

    let mut out = Vec::new();
    write_varint(&mut out, distinct.len() as u64);
    let mut bits = BitWriter {
        bytes: out,
        used: 0,
    };
    let mut last = 0;
    for value in hashed_set(key, &distinct) {
        let delta = value - last;
        last = value;
        for _ in 0..(delta >> P) {
            bits.write_bit(true);
        }
        bits.write_bit(false);
        bits.write_bits(delta, P);
    }
    bits.bytes
}

/// Decode a serialized filter into its element count and sorted values.
///
/// Rejects any encoding [`build_filter`] would not produce, so equal sets always have equal bytes.
pub fn decode_filter(filter: &[u8]) -> Result<(u64, Vec<u64>), FilterError> {
    let (n, used) = read_varint(filter).map_err(FilterError::Count)?;
    let stream = &filter[used..];
    // Every element takes at least P + 1 bits, which bounds N before anything is allocated.
    let max_n = (stream.len() as u64 * 8) / (u64::from(P) + 1);
    if n > max_n {
        return Err(FilterError::Truncated);
    }
    let f = n * M;
    let mut reader = BitReader {
        bytes: stream,
        pos: 0,
    };
    let mut values = Vec::with_capacity(n as usize);
    let mut last: u64 = 0;
    for _ in 0..n {
        let mut quotient: u64 = 0;
        while reader.read_bit()? {
            quotient += 1;
        }
        let delta = (quotient << P) | reader.read_bits(P)?;
        last = last.checked_add(delta).ok_or(FilterError::OutOfRange)?;
        if last >= f {
            return Err(FilterError::OutOfRange);
        }
        values.push(last);
    }
    if stream.len() != reader.pos.div_ceil(8) {
        return Err(FilterError::TrailingData);
    }
    while !reader.pos.is_multiple_of(8) {
        if reader.read_bit()? {
            return Err(FilterError::TrailingData);
        }
    }
    Ok((n, values))
}

/// True if any of `queries` matches the filter. A match means the element is in the set, or a
/// false positive with probability 1/M per query.
pub fn filter_matches_any(
    key: &Hash32,
    filter: &[u8],
    queries: &[Hash32],
) -> Result<bool, FilterError> {
    let (n, values) = decode_filter(filter)?;
    if n == 0 || queries.is_empty() {
        return Ok(false);
    }
    let f = n * M;
    let mut wanted: Vec<u64> = queries.iter().map(|q| hash_to_range(key, q, f)).collect();
    wanted.sort_unstable();
    let (mut i, mut j) = (0, 0);
    while i < values.len() && j < wanted.len() {
        match values[i].cmp(&wanted[j]) {
            core::cmp::Ordering::Equal => return Ok(true),
            core::cmp::Ordering::Less => i += 1,
            core::cmp::Ordering::Greater => j += 1,
        }
    }
    Ok(false)
}

/// The filter set of a block (spec section 3): every output's address hash and every auth
/// entry's address hash, sorted, without duplicates.
pub fn block_filter_elements(block: &Block) -> Vec<Hash32> {
    let mut set: Vec<Hash32> = block
        .transactions
        .iter()
        .flat_map(|tx| {
            tx.outputs
                .iter()
                .map(|o| o.addr_hash)
                .chain(tx.auth.iter().map(|a| a.addr_hash()))
        })
        .collect();
    set.sort_unstable();
    set.dedup();
    set
}

/// The serialized v1 filter of a block.
pub fn block_filter(block: &Block) -> Vec<u8> {
    build_filter(&block.header.block_hash(), &block_filter_elements(block))
}

/// `BLAKE3("scruple-cfilter-v1" || filter)`.
pub fn filter_hash(filter: &[u8]) -> Hash32 {
    blake3_domain(FILTER_HASH_DOMAIN, &[filter])
}

/// `BLAKE3("scruple-cfheader-v1" || filter_hash || prev_header)`. For the genesis block,
/// `prev_header` is [`GENESIS_PREV_FILTER_HEADER`].
pub fn filter_header(filter_hash: &Hash32, prev_header: &Hash32) -> Hash32 {
    blake3_domain(FILTER_HEADER_DOMAIN, &[filter_hash, prev_header])
}

/// The key for a mempool batch filter: `BLAKE3("scruple-mfilter-v1" || u64_le(batch_id))`.
pub fn mempool_filter_key(batch_id: u64) -> Hash32 {
    blake3_domain(MEMPOOL_KEY_DOMAIN, &[&batch_id.to_le_bytes()])
}

/// True if `height` ends a bundle, so its filter header is a checkpoint.
pub fn is_checkpoint_height(height: u64) -> bool {
    height % BUNDLE_SIZE == BUNDLE_SIZE - 1
}

/// True once bundle `index` (blocks `index * 1000 ..= index * 1000 + 999`) may be published,
/// given the current tip height.
pub fn bundle_is_final(index: u64, tip_height: u64) -> bool {
    let last = index * BUNDLE_SIZE + (BUNDLE_SIZE - 1);
    tip_height >= last + FINALITY_DEPTH
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(i: u32) -> Hash32 {
        *blake3::hash(&i.to_le_bytes()).as_bytes()
    }

    #[test]
    fn empty_filter_is_one_zero_byte() {
        let key = [7u8; 32];
        let filter = build_filter(&key, &[]);
        assert_eq!(filter, vec![0x00]);
        assert_eq!(decode_filter(&filter), Ok((0, Vec::new())));
        assert_eq!(filter_matches_any(&key, &filter, &[element(1)]), Ok(false));
    }

    #[test]
    fn every_member_matches_and_duplicates_collapse() {
        let key = [3u8; 32];
        let members: Vec<Hash32> = (0..500).map(element).collect();
        let mut with_dups = members.clone();
        with_dups.extend_from_slice(&members[..100]);
        with_dups.reverse();
        let filter = build_filter(&key, &with_dups);
        assert_eq!(filter, build_filter(&key, &members));
        assert_eq!(decode_filter(&filter).unwrap().0, 500);
        for m in &members {
            assert_eq!(filter_matches_any(&key, &filter, &[*m]), Ok(true));
        }
    }

    #[test]
    fn false_positive_rate_is_about_one_in_m() {
        let key = [9u8; 32];
        let members: Vec<Hash32> = (0..1_000).map(element).collect();
        let filter = build_filter(&key, &members);
        let (n, values) = decode_filter(&filter).unwrap();
        let hits = (1_000_000..1_200_000)
            .filter(|&i| {
                let value = hash_to_range(&key, &element(i), n * M);
                values.binary_search(&value).is_ok()
            })
            .count();
        // 200,000 queries at 1/784,931 each: about 0.25 expected.
        assert!(hits <= 3, "{hits} false positives");
    }

    #[test]
    fn rejects_non_canonical_encodings() {
        let key = [1u8; 32];
        let filter = build_filter(&key, &[element(1), element(2), element(3)]);

        let mut trailing = filter.clone();
        trailing.push(0);
        assert_eq!(decode_filter(&trailing), Err(FilterError::TrailingData));

        let truncated = &filter[..filter.len() - 1];
        assert_eq!(decode_filter(truncated), Err(FilterError::Truncated));

        // One element takes 20 or 21 bits, so the last of its 3 stream bytes ends in padding.
        let mut padded = build_filter(&key, &[element(1)]);
        assert_eq!(padded.len(), 4);
        *padded.last_mut().unwrap() |= 1;
        assert_eq!(decode_filter(&padded), Err(FilterError::TrailingData));

        assert_eq!(decode_filter(&[0x05]), Err(FilterError::Truncated));
        assert_eq!(
            decode_filter(&[0x80, 0x00]),
            Err(FilterError::Count(VarintError::NonCanonical))
        );
    }

    #[test]
    fn checkpoint_and_finality_heights() {
        assert!(!is_checkpoint_height(0));
        assert!(is_checkpoint_height(999));
        assert!(!is_checkpoint_height(1_000));
        assert!(is_checkpoint_height(1_999));
        assert!(!bundle_is_final(0, 1_098));
        assert!(bundle_is_final(0, 1_099));
        assert!(!bundle_is_final(1, 2_098));
        assert!(bundle_is_final(1, 2_099));
    }
}
