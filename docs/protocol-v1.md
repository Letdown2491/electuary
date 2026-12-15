# Electuary protocol, version 1

Status: implemented since Electuary 0.1.0. Changes from here on stay compatible, or come as `/v2`.

This document specifies how Electuary servers and wallets talk: the HTTPS requests for chain data, the live stream, and transaction submission. Block filters themselves are specified in [filters v1](./filters-v1.md).

The key words MUST, MUST NOT, SHOULD and MAY are used as in RFC 2119.

## 1. Design rules

Three rules shape everything below, and any change to this spec should keep them:

1. **No request names a wallet's addresses.** No message carries an address, a public key or anything derived from a seed. The only wallet-specific requests are block and mempool-batch downloads, which wallets mix with decoys, and transaction submission.
2. **Everyone gets the same data.** Chain data lives at URLs that are the same for every wallet and, once final, never change, so browsers, CDNs and caching proxies can serve it. The live stream sends every connected wallet the same messages. There are no per-wallet subscriptions.
3. **One honest server is enough.** Everything a wallet uses can be checked against headers, filter headers and other servers (section 8).

## 2. Transport

- **HTTPS** carries every request in section 5. Plain HTTP SHOULD be used only on loopback addresses and for onion services, and wallets SHOULD warn the user when a server elsewhere uses it, since anyone on the network path can then see which blocks the wallet fetches.
- **WebSocket** carries the live stream (section 6), at `wss://<server>/v1/stream`.
- Every path starts with `/v1`. A server can serve other versions alongside it.
- Responses SHOULD carry `Access-Control-Allow-Origin: *`, so browser wallets can use any server, and `Access-Control-Expose-Headers: retry-after`, so they can read how long to wait when it's busy. Nothing depends on cookies or credentials.

## 3. Encoding

All bodies and stream messages are binary, in Scruple's canonical encoding: `varint` is Scruple's canonical LEB128, `u8` and `u64_le` are fixed-width, `[n]` is `n` raw bytes, and blocks, transactions, `TxBump` and `DoubleSpendProof` use Scruple's own encodings. `list(T)` means `varint(count) || count × T`, and `bytes` means `varint(len) || len bytes`.

Decoders MUST reject non-canonical varints, truncated input and trailing bytes.

These structures are shared by several messages:

```text
Tip        = varint(height) || block_hash[32] || filter_header[32]
Fees       = varint(minimum) || varint(normal) || varint(priority)     grains per byte
Status     = genesis_hash[32] || Tip || Fees
BlockEntry = header[85] || bytes(filter)
DsProofAlert = varint(height) || varint(tx_index) || varint(out_index) || original_txid[32] || conflicting_txid[32]
```

`filter_header` is the tip's filter header (filters v1, section 5). In `Fees`, `minimum` is the lowest rate the server's node relays, `normal` is the rate expected to confirm within a few blocks, and `priority` the rate expected to make the next block. How a server estimates them is up to it; section 8.4 covers how wallets treat them.

## 4. Ranges of the chain

Wallets fetch the chain in fixed slices, so every wallet requests the same URLs.

- **Bundles** cover 1,000 blocks: bundle `i` holds heights `1000·i` to `1000·i + 999`. As in filters v1, a server publishes a bundle only once the tip is at least `1000·i + 1099`. Bundles never change after that.
- **Pages** cover 100 blocks: page `p` holds heights `100·p` to `100·p + 99`. Pages carry everything newer than the last published bundle. The page holding the tip is partial and grows as blocks arrive.

A wallet syncing from height `h` fetches the bundles from `h / 1000` up to the last published one, then the pages from there to the tip.

## 5. HTTPS requests

| Request | Response | Caching |
| --- | --- | --- |
| `GET /v1/status` | `Status` | `no-cache` |
| `GET /v1/headers/{i}` | The 1,000 headers of bundle `i`, back to back (85,000 bytes) | `immutable` |
| `GET /v1/filters/{i}` | Filter bundle `i`, as filters v1 section 6 defines it | `immutable` |
| `GET /v1/page/{p}` | `varint(p) || list(BlockEntry)` for the page's blocks up to the tip | `no-cache`, `ETag` |
| `GET /v1/checkpoints` | `list([32])`: the filter header at heights 999, 1999, ... up to the tip | `no-cache` |
| `GET /v1/filter-header/{height}` | `block_hash[32] || filter_header[32]` | `no-cache` |
| `GET /v1/block/{block_hash}` | The raw block (`block_hash` in lowercase hex) | `immutable` |
| `GET /v1/mempool` | `list(MempoolBatch)`: every batch with transactions still in the mempool, oldest first | `no-cache` |
| `GET /v1/dsproofs` | `list(DsProofAlert)`: double-spend attempts the server's node knows of | `no-cache` |
| `GET /v1/mempool/{batch_id}` | `list(bytes(transaction))`: the batch's transactions still in the mempool | `no-cache` |
| `POST /v1/tx` | `txid[32]` | n/a |
| `POST /v1/bump` | `txid[32]` | n/a |

Details:

- `{i}`, `{p}`, `{height}` and `{batch_id}` are decimal.
- A bundle that isn't published yet, a page past the tip, or an unknown block or batch gets **404**.
- Until a server has indexed its first block, `/v1/status` gets **503**.
- A page's `ETag` is the hash of its last block, so a cached copy goes stale on a new block or a reorg. A page whose last block is at least 100 deep never changes, and a server MAY mark it `immutable`.
- Blocks are fetched by hash, not height, so a cached block is always the right one. A server MUST check the block it returns hashes to `block_hash`.
- `POST /v1/tx` takes a raw transaction; `POST /v1/bump` takes a raw `TxBump`. The body MUST be at most 100,000 bytes. The server passes it to its node (`submit_tx` or `bump_tx`) and returns the txid, or **400** with the reason as `text/plain`. Servers SHOULD rate-limit submissions per client address, and SHOULD check a submission's coins and signatures before passing it on, so a node behind a public server never spends work on junk.
- A server that's too busy to answer in reasonable time answers **503**, and one whose node isn't answering answers **502**. A server MUST NOT pass on details of how it reaches its node. With **429** and **503**, a `Retry-After` header says how many seconds to wait, and wallets SHOULD wait that long before retrying.
- Errors are `text/plain`, for people to read. Wallets act on status codes, not on the text, and MUST NOT print the text to a terminal without removing control characters.

## 6. The live stream

A wallet opens a WebSocket to `/v1/stream` and receives binary messages. It sends nothing except WebSocket ping, pong and close frames; a server MUST ignore anything else. Each message is:

```text
message = version u8 (= 1) || kind u8 || payload
```

A wallet MUST ignore messages with a version or kind it doesn't know, so servers can add kinds without breaking older wallets.

| Kind | Name | Payload | When |
| --- | --- | --- | --- |
| `0x01` | `welcome` | `Status` | First message on every connection |
| `0x02` | `block` | `varint(height) || BlockEntry || filter_header[32]` | Each new block on the server's best chain |
| `0x03` | `reorg` | `varint(fork_height)` | Before the `block` messages of a new branch; blocks from `fork_height` up are replaced |
| `0x04` | `mempool` | `MempoolBatch` | Every 1 to 2 seconds while transactions arrive |
| `0x05` | `evict` | `list(txid[32])` | Transactions that left the mempool without confirming |
| `0x06` | `dsproof` | A raw `DoubleSpendProof` | When the node learns of a double-spend attempt |
| `0x07` | `bump` | A raw `TxBump` | When the node accepts a fee bump |
| `0x08` | `fees` | `Fees` | After each block |
| `0x09` | `dsproof_alert` | `DsProofAlert` | When the node learns of a double-spend attempt |

A `dsproof` message carries a proof that wallets can check themselves. Scruple nodes don't yet hand those out over RPC, so servers send `dsproof_alert` instead: the node's summary of the proof, naming the coin spent twice and both transactions. Wallets can't check an alert, so they show it as a warning and never act on it alone. The same alerts are listed at `GET /v1/dsproofs` for wallets that weren't connected when they went out.

Every connected wallet receives every message, in the same order. A server MUST NOT tailor the stream to a connection.

**Keeping up.** Messages carry no sequence numbers. A wallet that reconnects, or sees a `block` whose header doesn't link to its tip, fetches `/v1/status` and the pages it's missing. A server MAY close a connection that falls too far behind, or that stops reading, rather than buffer for it. No message is larger than 1 MB, and wallets MAY close a connection that sends one.

**Keepalive.** Servers SHOULD send a WebSocket ping every 30 seconds and close connections that don't answer. Wallets SHOULD reconnect after a random delay of a few seconds, so a server restart doesn't bring every wallet back at once.

### 6.1 Mempool batches

The server groups the transactions its node accepts into batches, one every 1 to 2 seconds while transactions arrive. Each batch is sent in one of two forms:

```text
MempoolBatch = batch_id u64_le || form u8 || body
  form 0 (full):   body = list(bytes(transaction))
  form 1 (filter): body = varint(tx_count) || bytes(filter)
```

`batch_id` is the time the batch closed, in Unix milliseconds on the server's clock, and MUST increase with each batch. A form-1 filter is built as filters v1 section 7 describes, over the batch's transactions, keyed by `BLAKE3("scruple-mfilter-v1" || u64_le(batch_id))`.

The server chooses the form per batch: form 0 while the batch is at most 16 KB of transactions, form 1 when it's larger. At today's volume nearly every batch is form 0, and wallets see unconfirmed payments with no further request. When a form-1 filter matches, the wallet fetches `/v1/mempool/{batch_id}`, mixing in decoy batches as it does for blocks.

A server keeps a batch while any of its transactions is still in the mempool. `/v1/mempool` returns all of them, so a wallet that connects late catches up on the whole mempool in one request that's the same for everyone.

Transactions leave the mempool by confirming, which wallets see in `block` messages, or by `evict`.

## 7. Sync, step by step

1. **Pick servers.** Use at least two servers run by different people. Fetch `/v1/status` from each and check `genesis_hash`.
2. **Headers and filters.** From genesis, or for a first sync with a birthday from a release checkpoint below it, fetch `/v1/headers/{i}` and `/v1/filters/{i}` for each published bundle, then `/v1/page/{p}` up to the tip. Check the headers (section 8.1) and recompute the filter-header chain.
3. **Compare.** Compare the tip, the latest checkpoint and the filter header at the tip with every other server (section 8.2).
4. **Match.** Test every filter against the wallet's addresses. For each match, download the block by hash from a randomly chosen server, along with decoys (section 9). Check each block against its header and filter. Extend the address window when the gap limit requires it, and test the filters already downloaded against the new addresses.
5. **Stay live.** Open `/v1/stream` on at least one server, fetch `/v1/mempool` once, and from then on match each `block` and `mempool` message as it arrives.

## 8. Checks

### 8.1 Headers

A wallet MUST ignore a server whose tip height is more than twice the number of target block times (5 minutes) since genesis, plus 10,000: no real chain can be that long, and without the cap a server could make a wallet download fake headers until it ran out of memory. A wallet MUST check that each header's `prev_hash` is the previous header's hash, that the chain starts at the expected genesis block and passes through the release's built-in checkpoints, that each timestamp is above the median of the previous 11 and at most 20 minutes ahead of the wallet's clock, and that `target_bits` follows Scruple's LWMA rule. It follows the chain with the most work, computed from `target_bits`. Phones don't verify RandomX proof of work, which needs too much memory; desktop wallets MAY verify it for some or all headers.

A release checkpoint is a height ending in 999, its block hash and its filter header, built into the wallet. A wallet with a birthday MAY start its first sync at the newest checkpoint below the birthday instead of at genesis. It then trusts that block and filter header and holds nothing below them, but it MUST still fetch the 61 headers before the checkpoint, check that they lead to it, and use them to check the difficulty of the blocks after it. To keep the starting point from revealing a birthday the user typed in, it SHOULD start zero to two checkpoints further back, chosen at random.

### 8.2 Comparing servers

A wallet compares, with each other server: the block hash and filter header at the highest height both have (`/v1/filter-header/{height}`), and every checkpoint (`/v1/checkpoints`). If two servers agree on the block hash but not the filter header, the wallet finds the first height where they differ by bisecting with `/v1/filter-header/{height}`, downloads that block, computes its filter, and stops using the server that's wrong. If they disagree on the block hash, they're on different chains, and the wallet follows the one with more work.

### 8.3 Blocks and mempool data

Every downloaded block MUST hash to the header the wallet holds, match its header's Merkle root, and produce the filter the wallet holds. This covers decoys too, so every download checks the server. Mempool transactions can't be checked against a header, so wallets show them as unconfirmed, and SHOULD watch more than one server's stream if they accept unconfirmed payments.

### 8.4 Fees

Wallets take the lowest `normal` rate among the servers they use, and MUST NOT go above a hard cap (100 grains per byte by default) or below `minimum`, without asking the user. A wallet SHOULD warn when a server's estimate is far above the others'.

## 9. Privacy rules for wallets

These are what keep a server from learning which addresses a wallet owns. Wallets SHOULD follow all of them:

- **Decoys.** For every block or mempool batch downloaded because of a real match, download at least one decoy chosen at random from the range being synced, and treat it exactly like a real one. That range is the blocks whose headers and filters this sync requested. Servers can see it, so a decoy from outside it gives the real match away.
- **Spread requests.** Fetch blocks from servers chosen at random, and preferably not from the server whose stream the wallet follows. Spread downloads over a random delay of a few seconds rather than fetching a match the moment it's found.
- **Same order as everyone.** Fetch bundles and pages in height order, so a wallet's sync looks like every other wallet's.
- **Submitting.** Submit each transaction to at least two servers, preferably not the ones used for downloads, and watch the stream for it.

A wallet's IP address and timing still reach the servers it talks to. Relays between servers and built-in Tor are planned for that, and this protocol leaves room for them: every request is a plain HTTPS request that a relay can carry.

## 10. Rules for servers

- **No logs by default.** A server MUST NOT log IP addresses or per-request data unless its operator turns that on. Aggregate counters are fine.
- **No per-client state.** Apart from rate limiting, a server keeps nothing about who asked for what.
- **Limits.** Servers SHOULD cap connections per IP address and rate-limit block downloads and submissions, answering **429** when a client goes over.
- **Its own node.** A server follows one trusted, unpruned Scruple node and serves its best chain. It does no consensus validation of its own, and it computes filters itself rather than trusting anyone else's.

## 11. Test vectors

[`vectors/protocol-v1.json`](./vectors/protocol-v1.json) holds an example of every structure and message in sections 3 to 6, with its fields and its encoding, and malformed encodings that decoders must reject. An independent Python implementation of this spec, [`tools/check_protocol_vectors.py`](../tools/check_protocol_vectors.py), checks every vector, and Electuary's own tests check them against its Rust code.
