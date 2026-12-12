# Electuary

Electuary is an independent, open-source wallet server for [Scruple](https://github.com/scruple-money/scruple) (XSL), with a client library and a reference command-line wallet. Any wallet, on a phone, in a browser or on a desktop, can use an Electuary server to follow the chain without running a full node, and without telling the server which addresses it owns.

> **Status:** an early release, for testing. The server and a command-line wallet work end to end, and protocol v1 is settled, but nobody outside the project has audited the code. Don't trust it with more XSL than you can afford to lose.

The website, [electuary.xyz](https://electuary.xyz/), has install steps, the list of public servers and a [live network status page](https://electuary.xyz/status.html).

## How it works

Electrum-style servers keep an index of every address and answer questions about yours, so the server learns your whole wallet. Electuary works the other way round:

- **Block filters.** For every block, the server publishes a small filter listing the addresses that block pays or spends from. Your wallet checks the filters on your device and downloads a whole block only when one matches, along with a few random blocks to hide which one it wanted.
- **One stream for everyone.** New blocks, unconfirmed transactions, double-spend alerts and fee bumps go out on a live stream, and every connected wallet gets the same messages. There are no per-wallet subscriptions to give you away.
- **Several servers, one honest one is enough.** Wallets compare filter checksums and chain tips across servers run by different people, so a server that lies gets caught.
- **No proof-of-work checks on phones.** Scruple's RandomX proof of work is too heavy for phones, so phone wallets rely on checkpoints, cheap header checks and agreement between servers, as Monero's do. Desktops can choose to check proof of work in full.

## Layout

| Crate | What it is |
| --- | --- |
| `crates/electuary-xsl` | Scruple's data formats, hashing and signing. It needs no node and no RandomX, so it builds for WebAssembly, which CI checks on every change. Checked byte for byte against the real `scruple` crate. |
| `crates/electuary-protocol` | The message formats of the Electuary protocol, shared by the server and wallets. |
| `crates/electuary-client` | The wallet library: header sync, filter matching, block download, server comparison and transaction building. |
| `crates/electuary-server` | The `electuary` server, which runs alongside a Scruple node. |
| `crates/electuary-wallet` | `electuary-wallet`, the reference command-line wallet, built on `electuary-client`. |
| `tools/scruple-compat` | Tests `electuary-xsl` against the `scruple` crate and generates the filter test vectors. |

All five crates are on [crates.io](https://crates.io/crates/electuary-client), with API documentation on [docs.rs](https://docs.rs/electuary-client). An app that wants to use Electuary servers needs only `electuary-client`; [Build on Electuary](https://electuary.xyz/build.html) covers what the library handles and what your app does.

Specifications live in `docs/`. The compact block filter format is in [`docs/filters-v1.md`](./docs/filters-v1.md), and the protocol between servers and wallets is in [`docs/protocol-v1.md`](./docs/protocol-v1.md). Both have test vectors in `docs/vectors/`, each checked by an independent Python implementation in `tools/`.

## Trying it out

Prebuilt binaries for Linux and Apple silicon Macs are on the [releases page](https://github.com/Letdown2491/electuary/releases), and [electuary.xyz](https://electuary.xyz/) has copy-paste install steps. On any other platform, install either program from crates.io with a recent stable Rust and a C compiler:

```bash
cargo install electuary-wallet
cargo install electuary-server
```

Or build both from a checkout of this repository:

```bash
cargo build --release -p electuary-server -p electuary-wallet
```

Run the server next to a Scruple node. It reads the chain and mempool over the node's RPC, saves headers and filters to `~/.local/share/electuary/server/` (change it with `--data-dir`) so restarts are quick, and serves wallets on port 8750:

```bash
target/release/electuary --network mainnet --rpc 127.0.0.1:18332 --rpc-cookie /path/to/node/data/.cookie
```

Then restore a wallet from your Scruple recovery phrase, or make a new one with `create`. A restored wallet finds the same addresses as the Scruple wallet:

```bash
target/release/electuary-wallet restore --server http://127.0.0.1:8750
target/release/electuary-wallet balance
target/release/electuary-wallet history
target/release/electuary-wallet receive
target/release/electuary-wallet send <address> 1.5
target/release/electuary-wallet watch
```

A new wallet records a birthday, shown with its recovery phrase. Restoring with `--birthday <block>` starts near it instead of at the first block, using checkpoints built into each release; without it, nothing is missed, but the restore takes longer.

Multisig vaults made in Scruple's wallet can be added with `electuary-wallet vault import <file>`, from the vault's `.scruple-vault.json` backup or a file holding its `xslms1:v:` message. `vault list`, `vault receive` and `vault history` then work like their single-key versions, `balance` shows each vault on its own line, and `vault export` prints a vault's backup again.

Spending from a vault takes signatures from several cosigners, and works with Scruple's own wallets on desktop and Android:

```bash
electuary-wallet vault send <vault> <address> 1.5   # propose a payment and sign your part
electuary-wallet vault sign <payment>               # check another cosigner's payment and sign it
electuary-wallet vault status <payment>             # who has signed so far
electuary-wallet vault submit <payment>             # finish it and send it once enough have signed
```

A payment travels as an `xslms1:p:` message, printed as text and shown as a QR code for a phone to scan, or as Scruple's `partial.json` with `--out`. Wherever a payment is expected, you can give the message, a file, or `-` for standard input. Before you sign, the wallet checks the payment against the chain it follows, confirms that change really goes back to the vault, and warns about anything unusual, such as a high fee. Coins in a payment that hasn't been sent are kept out of new ones; `vault cancel` releases them.

`watch` stays connected to the server's live stream and prints your balance whenever it changes, including payments that haven't confirmed yet.

The wallet file is encrypted with your password and lives in your data folder (`~/.local/share/electuary/` on Linux). Set `ELECTUARY_PASSWORD` to skip the prompt in scripts. One server is enough to start. Give `--server` a second time, for a server run by someone else, and the wallet double-checks one against the other; `electuary-wallet servers --set <url> --set <url>` changes the list later. Public servers are listed at [electuary.xyz](https://electuary.xyz/). Use `https://` for any server not on your own machine: the wallet warns about plain `http://`, which lets anyone on the network see which blocks it fetches.

If a payment you sent is stuck, `electuary-wallet bump <txid> --fee-rate 5` raises its fee. The payment itself stays exactly the same; the extra comes out of your change, or from your other coins when there isn't enough change.

The server listens on localhost only. To let other people's wallets use it, follow [`docs/running-a-server.md`](./docs/running-a-server.md), which covers release binaries, the container image, HTTPS, rate limits and monitoring: `electuary status` for a quick look, plus Prometheus alerts and a Grafana dashboard in `deploy/monitoring/`. The server checks every transaction and fee bump, signatures included, before passing it to the node.

### What this version leaves out

- **Raw double-spend proofs.** The node only reports which transactions conflict, so wallets get an alert rather than a proof they can check. Fee bumps reach the stream only when they're submitted through the same server.
- **Creating vaults.** The wallet can watch and spend from a vault made in Scruple's wallet, but setting one up still happens there.
- **Fee bumps on vault payments.** Raising a vault payment's fee would need the cosigners to sign again, so `bump` works only for single-key payments.
- **Animated QR codes.** A vault payment too big for one QR code goes out as text or a file instead.

## Testing

```bash
cargo test --workspace
python3 tools/check_filter_vectors.py
python3 tools/check_protocol_vectors.py
cargo deny check   # known vulnerabilities and licences of dependencies; needs cargo-deny
cargo test --release --manifest-path tools/scruple-compat/Cargo.toml   # needs cmake and a C++ compiler
tools/devnet-e2e.sh   # runs a devnet node, a server and wallets end to end; also needs curl and jq
promtool check config deploy/monitoring/prometheus.yml   # the alert rules; needs Prometheus's promtool
```

## Security

Please report vulnerabilities privately, as [`SECURITY.md`](./SECURITY.md) explains, not in a public issue.

## License

MIT. See [LICENSE](./LICENSE).
