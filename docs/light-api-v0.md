# Light wallet HTTP API, v0

Status: provisional. This is the minimal API the first server and wallet use, so they can be tested. The light protocol v1 spec will replace it, adding the live push stream, bundles and fee estimates. Expect breaking changes until then.

Every path is under `/v0`. Binary responses are `application/octet-stream`; errors are JSON objects with an `error` string. Responses carry `Access-Control-Allow-Origin: *` so browser wallets can use them.

No request names an address, a public key or anything derived from the wallet's seed. The only requests that depend on the wallet are block downloads, which wallets mix with decoys, and transaction submission.

## `GET /v0/info`

The server's tip.

```json
{
  "network": "mainnet",
  "genesis_hash": "<64 hex>",
  "height": 1234,
  "tip_hash": "<64 hex>",
  "filter_header": "<64 hex>"
}
```

`filter_header` is the filter header ([filters v1](./filters-v1.md), section 5) of the tip block. Returns 503 while the server is still reading the chain from its node.

## `GET /v0/headers?from=H&count=N`

Raw 85-byte block headers from height `H`, back to back. `count` defaults to and is capped at 2,000, and the response stops at the tip. 404 if `H` is past the tip.

## `GET /v0/filters?from=H&count=N`

Block filters from height `H`, each written as `varint(len) || filter`, with the same limits as `/v0/headers`.

## `GET /v0/filter-header/{height}`

```json
{ "height": 1000, "block_hash": "<64 hex>", "filter_header": "<64 hex>" }
```

Wallets use this to compare servers at a height they both have.

## `GET /v0/block/{height}`

The raw block at `height` on the server's chain, in Scruple's canonical encoding. The server fetches it from its node by hash and checks it before answering.

## `POST /v0/tx`

Submit a raw transaction (body: its canonical bytes, at most 100,000). The server passes it to its node's `submit_tx`, which relays it through Dandelion++.

```json
{ "txid": "<64 hex>", "fee": 343 }
```

On rejection: 400 with the node's reason in `error`.
