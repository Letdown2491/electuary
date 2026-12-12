# Compact block filters, version 1

Status: implemented since Electuary 0.1.0 · Filter type `0x00`

This document specifies the block filters Electuary servers publish and wallets match against. A filter is a small, probabilistic summary of the addresses a block pays to or spends from. A wallet tests its own addresses against each filter on the device and downloads a whole block only when one matches, so the server never learns which addresses the wallet owns.

The design follows BIP158's Golomb-coded sets, with BLAKE3 in place of SipHash and an element set suited to Scruple's transactions. Wallets now depend on this format, so it can't change: anything new gets a new filter type and new domain strings, and v1 stays as written.

The key words MUST, MUST NOT, SHOULD and MAY are used as in RFC 2119.

## 1. Notation

- `||` is byte concatenation.
- `BLAKE3(x)` is the 32-byte BLAKE3 hash of `x`.
- `BLAKE3_keyed(k, x)` is BLAKE3 in keyed-hash mode with the 32-byte key `k`, 32-byte output.
- `varint(n)` is Scruple's canonical varint: unsigned LEB128, with no redundant trailing zero group. `0x80 0x00` is not a valid encoding of 0.
- `u64_le(n)` is `n` as 8 little-endian bytes.
- `block_hash` is Scruple's block identifier, `BLAKE3("scruple-header-v1" || header)` over the 85-byte header.
- Heights count from 0, the genesis block.

## 2. Parameters

| Name | Value | Meaning |
| --- | --- | --- |
| `P` | 19 | Golomb-Rice parameter: low bits written verbatim per value |
| `M` | 784,931 | Inverse false-positive rate per query |
| Bundle size | 1,000 blocks | Blocks per bundle, and the spacing of checkpoints |
| Finality depth | 100 blocks | How deep a bundle's last block must be before the bundle is published |

`P` and `M` are BIP158's values. With them, each address a wallet checks that is not in the block matches by chance with probability about 1/784,931.

## 3. The filter set

For a block `B`, the set `S` holds these 32-byte values, with duplicates removed:

1. The `addr_hash` of every output of every transaction in `B`, the coinbase included.
2. The address hash of every `TxAuth` entry of every non-coinbase transaction in `B`:
   - for a single-sig entry (tag 1), `BLAKE3("scruple-addr-v1" || pubkey)` over the 83-byte public key;
   - for a multisig entry (tag 2), `BLAKE3("scruple-addr-v2" || threshold || n || pubkey_1 || ... || pubkey_n)`, with `threshold` and `n` as single bytes and the public keys in the order they appear in the entry.

Nothing else goes in: no address versions, txids, outpoints or amounts. The two kinds of address can't collide because their hashes use different domain strings, so the version byte adds nothing.

Scruple requires one `TxAuth` entry for every distinct address a transaction spends from, so item 2 is exactly the set of addresses the block spends from. A wallet therefore sees both its incoming payments (through item 1) and its outgoing ones (through item 2), without the server needing a UTXO lookup. Coinbase outputs are included so miners and pools can use these wallets too.

Because `S` is a set, its order doesn't matter, and an address that appears many times in a block counts once. Let `N` be the number of elements in `S`. Every valid block has a coinbase with at least one output, so `N ≥ 1` for real blocks, but the encoding below also defines `N = 0`.

## 4. Building a filter

A filter is built from a set of 32-byte elements and a 32-byte key `k`. For a block filter, `k` is the block's `block_hash`.

**Hashing to a range.** Let `F = N × M`. Map each element `e` to a value in `[0, F)`:

```text
h        = first 8 bytes of BLAKE3_keyed(k, e), read as a little-endian u64
value(e) = (h × F) >> 64        (a 64 × 64 → 128-bit multiply, keeping the high 64 bits)
```

**Sorting.** Sort the `N` values in ascending order. Two different elements can map to the same value; keep both, so there are always `N` values.

**Golomb-Rice coding.** Walk the sorted values, keeping `last`, which starts at 0. For each value `v`, let `d = v − last`, then set `last = v`, and write:

1. the quotient `q = d >> P` in unary: `q` one-bits followed by a single zero-bit;
2. the remainder, the low `P` bits of `d`, most significant bit first.

**Bit order.** Bits fill each byte from the most significant bit down. After the last value, the final byte is padded with zero bits. An empty set writes no bits at all.

**Serialized filter.**

```text
filter = varint(N) || bit stream
```

The empty set serializes as the single byte `0x00`.

### 4.1 Decoding and matching

A decoder reads `varint(N)` and then `N` Golomb-Rice values, adding each delta to a running total to recover the sorted values. A decoder MUST reject a filter when:

- `N` isn't a canonical varint;
- the bit stream ends before `N` values are read;
- any recovered value is `F` or more;
- any bytes follow the byte holding the last value's final bit, or that byte's padding bits aren't all zero.

These rules mean every set has exactly one valid encoding, so two servers that agree on a set agree on its bytes and its hash. Each value takes at least `P + 1` bits, so a decoder can reject an `N` larger than `8 × len(bit stream) / (P + 1)` before allocating anything.

To check whether any of a wallet's addresses `A` might be in the block, hash each address with the same key and `F`, sort the results, and walk them alongside the decoded values. Any equal pair is a match. A match means the address is in the set, or a false positive. Wallets MUST treat a match as "download this block and look", never as proof of a payment.

## 5. Filter hashes and filter headers

```text
filter_hash(h)   = BLAKE3("scruple-cfilter-v1" || filter(h))
filter_header(h) = BLAKE3("scruple-cfheader-v1" || filter_hash(h) || filter_header(h − 1))
```

`filter(h)` is the serialized filter of the block at height `h` on the chain being described, and `filter_header(−1)` is 32 zero bytes, so the genesis block's filter header is `BLAKE3("scruple-cfheader-v1" || filter_hash(0) || 0x00 × 32)`.

A filter header commits to every filter from genesis up to its height. Two servers that report the same filter header at a height agree on every filter below it. A wallet that receives filters one at a time recomputes the chain itself and compares the result with the headers other servers report.

## 6. Checkpoints and bundles

**Checkpoints.** The filter headers at heights `999, 1999, 2999, ...` (each height `h` with `h mod 1000 = 999`) are checkpoints. Wallets compare checkpoints, plus the filter header at the tip, across servers. When two servers disagree, the wallet finds the first height where their filter headers differ, downloads that block, computes its filter itself and stops using the server whose filter is wrong.

**Bundles.** Bundle `i` covers the 1,000 blocks at heights `1000·i` through `1000·i + 999`, so bundle `i` ends at checkpoint `i`. A server MUST NOT publish a bundle until the tip is at least `1000·i + 999 + 100`, so that its last block is at least 100 blocks deep. After that its contents never change, and it can be cached anywhere.

A bundle serializes as:

```text
bundle(i) = filter_type || varint(i) || for each height h in the bundle, in order: varint(len(filter(h))) || filter(h)
```

with `filter_type = 0x00`. The bundle doesn't repeat the checkpoint: a wallet recomputes it from the previous checkpoint and the bundle's filters, and compares it with the checkpoint servers report. Compression is left to the transport.

The finality depth of 100 blocks is a starting value. It should follow whatever reorg policy Scruple settles on for release checkpoints, and changing it doesn't change this format.

## 7. Mempool batch filters

The live stream can summarize a batch of unconfirmed transactions as a filter instead of sending them in full. A mempool batch filter has the same encoding as a block filter, over the same kind of set (section 3, applied to the batch's transactions), with the key:

```text
k = BLAKE3("scruple-mfilter-v1" || u64_le(batch_id))
```

`batch_id` is the 64-bit identifier of the batch, which [protocol v1](./protocol-v1.md) defines.

## 8. Security notes

- **Omitted elements.** A server that leaves a wallet's address out of a filter hides a payment. Comparing filter headers across servers catches this as long as one server is honest. Wallets SHOULD also recompute the filter of every block they download, decoys included, and compare it with the one they were served.
- **Miners choose the key.** Keying with the block hash means a miner chooses the key when it chooses a block. That lets a miner aim for false positives on known addresses, which only costs the victim an extra download. It can't hide a real element: an element in the set always matches.
- **Privacy.** A filter says nothing about any one wallet: every wallet downloads the same filters. Privacy depends on which blocks a wallet then downloads, which the privacy rules in [protocol v1](./protocol-v1.md) cover.

## 9. Test vectors

[`vectors/filters-v1.json`](./vectors/filters-v1.json) holds:

- **`blocks`**: five consecutive blocks starting with Scruple's real mainnet genesis block, with each block's raw bytes, block hash, sorted element set, hashed values, filter, filter hash and filter-header chain, plus addresses that must not match. They cover coinbase outputs, single-sig spends whose change goes back to the spending address, a 2-of-3 multisig address being paid and then spent, a coinbase paying a multisig address, and a block with 309 elements.
- **`gcs`**: filters over plain element lists, including the empty set, one element, a list with duplicates, and 1,000 elements.
- **`mempool_keys`**: mempool filter keys for three batch ids.

The blocks after genesis are built with the real `scruple` crate (v0.0.6): real HD keys, real SQIsign signatures and Scruple's own encodings, Merkle roots and block hashes. They don't form a valid chain, since they carry no proof of work and spend coinbase outputs before maturity, but filters depend on neither.

Two independent implementations produce and check the values:

- `tools/scruple-compat`, a Rust program that builds the blocks with the `scruple` crate, takes each set from Scruple's own types and builds filters with `electuary-xsl`;
- `tools/check_filter_vectors.py`, a standard-library Python script with its own BLAKE3, block decoder and Golomb-coded sets, which recomputes every value from the raw block bytes.

To regenerate the vectors (this builds RandomX, so it needs cmake and a C++ compiler):

```bash
cargo run --release --manifest-path tools/scruple-compat/Cargo.toml --bin filter-vectors > docs/vectors/filters-v1.json
python3 tools/check_filter_vectors.py
```

## 10. Differences from BIP158

| | BIP158 basic filter | Filters v1 |
| --- | --- | --- |
| Elements | Output scripts and spent output scripts | Output address hashes and spending address hashes (from `TxAuth`) |
| Needs the UTXO set to build | Yes, for spent scripts | No |
| Element hash | SipHash-2-4, key = first 16 bytes of the block hash | BLAKE3 keyed hash, key = the full block hash |
| Count prefix | Bitcoin CompactSize | Scruple's canonical varint |
| Filter hash and header | Double SHA-256 | BLAKE3 with domain strings |
| Canonical encoding required | No | Yes (section 4.1) |
| `P`, `M` | 19, 784,931 | 19, 784,931 |
