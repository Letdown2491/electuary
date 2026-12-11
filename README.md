# Electuary

Electuary is a private light-wallet server and client library for [Scruple](https://github.com/scruple-money/scruple) (XSL). It lets wallets on phones, browsers and desktops follow the chain without running a full node, and without telling the server which addresses they own.

> **Status:** early design. Nothing here is ready to use yet.

## How it works

Electrum-style servers keep an index of every address and answer questions about yours, so the server learns your whole wallet. Electuary works the other way round:

- **Block filters.** For every block, the server publishes a small filter listing the addresses that block pays or spends from. Your wallet checks the filters on your device and downloads a whole block only when one matches, along with a few random blocks to hide which one it wanted.
- **One stream for everyone.** New blocks, unconfirmed transactions, double-spend proofs and fee bumps go out on a live stream, and every connected wallet gets the same messages. There are no per-wallet subscriptions to give you away.
- **Several servers, one honest one is enough.** Wallets compare filter checksums and chain tips across servers run by different people, so a server that lies gets caught.
- **No proof-of-work checks on phones.** Scruple's RandomX proof of work is too heavy for phones, so light wallets rely on checkpoints, cheap header checks and agreement between servers, much like Monero's light wallets. Desktops can choose to check proof of work in full.

## Layout

| Crate | What it is |
| --- | --- |
| `crates/xsl-core` | Scruple's data formats, hashing and signing, with no native dependencies, so it builds for Android, iOS and WASM. Checked byte for byte against the real `scruple` crate. |
| `crates/electuary-client` | The light-wallet library: header sync, filter matching, block download, server comparison and transaction building. |
| `crates/electuary-server` | The `electuary` server, which runs alongside a Scruple node. |

Specifications live in `docs/`. The compact block filter format is in [`docs/filters-v1.md`](./docs/filters-v1.md), with test vectors in `docs/vectors/`. The wire protocol spec comes next.

## Building

```bash
cargo build --workspace
cargo test --workspace
```

## License

MIT. See [LICENSE](./LICENSE).
