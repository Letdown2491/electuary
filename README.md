# Electuary

Electuary is a private light-wallet server and client library for [Scruple](https://github.com/scruple-money/scruple) (XSL). It lets wallets on phones, browsers and desktops follow the chain without running a full node, and without telling the server which addresses they own.

> **Status:** a first working version for testing. The server and a command-line wallet work end to end, but the protocol will change and nothing has been audited. Don't trust it with more XSL than you can afford to lose.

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
| `crates/electuary-wallet` | `electuary-wallet`, a command-line light wallet built on `electuary-client`. |
| `tools/scruple-compat` | Tests `xsl-core` against the `scruple` crate and generates the filter test vectors. |

Specifications live in `docs/`. The compact block filter format is in [`docs/filters-v1.md`](./docs/filters-v1.md), with test vectors in `docs/vectors/`. The server's current HTTP API is in [`docs/light-api-v0.md`](./docs/light-api-v0.md); the full protocol spec comes next.

## Trying it out

Build both programs with a recent stable Rust and a C compiler:

```bash
cargo build --release -p electuary-server -p electuary-wallet
```

Run the server next to a Scruple node. It reads the chain over the node's RPC, keeps filters in memory, and serves wallets on port 8750:

```bash
target/release/electuary --network mainnet --rpc 127.0.0.1:18332 --rpc-cookie /path/to/node/data/.cookie
```

Then restore a wallet from your Scruple recovery phrase. It finds the same addresses as the Scruple wallet:

```bash
target/release/electuary-wallet restore --server http://127.0.0.1:8750
target/release/electuary-wallet balance
target/release/electuary-wallet history
target/release/electuary-wallet receive
target/release/electuary-wallet send <address> 1.5
```

The wallet file is encrypted with your password and lives in your data folder (`~/.local/share/electuary/` on Linux). Set `ELECTUARY_PASSWORD` to skip the prompt in scripts. Give `--server` more than once to compare servers run by different people; with one server, the wallet can't tell whether it lies.

The server listens on localhost only. To reach it from another machine, put a TLS reverse proxy in front.

### What this version leaves out

- **Live updates.** Wallets sync when you run a command; the push stream comes with the protocol spec.
- **Unconfirmed incoming payments.** They show up once they're in a block. Your own sends show as pending straight away.
- **The LWMA difficulty check.** Wallets check that headers link, start at the right genesis block and have sane timestamps, and compare servers, but don't yet recompute each header's difficulty.
- **Persistence on the server.** It reads the whole chain from the node each time it starts.
- **Multisig vaults and fee bumps.** Only single-key addresses can be spent.
- **Wallet birthdays.** Restores scan from the genesis block, which is quick while the chain is young.

## Testing

```bash
cargo test --workspace
python3 tools/check_filter_vectors.py
cargo test --release --manifest-path tools/scruple-compat/Cargo.toml   # needs cmake and a C++ compiler
tools/devnet-e2e.sh   # runs a devnet node, a server and wallets end to end; also needs curl and jq
```

## License

MIT. See [LICENSE](./LICENSE).
