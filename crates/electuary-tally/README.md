# electuary-tally

The tally service counts donations for the [`scruple-donate`](../../widget/README.md) widget. When a widget has a goal, it asks a tally server how much its address has received, and shows progress toward the goal. Electuary runs one at `https://tally.electuary.xyz`, which widgets use unless told otherwise. This is the same program, for anyone who would rather count their own.

It follows the chain from Electuary servers as a wallet does, using [`electuary-client`](../electuary-client). It needs no Scruple node of its own and holds no keys. The first time it's asked about an address, it looks for that address in every block's filter, then keeps counting as new blocks arrive.

Electuary is independent of the Scruple developers. Nobody has independently audited this code yet. MIT license.

## What it counts

For each address it reports the grains received in confirmed transactions, how many transactions paid it, and when the newest was mined. Outputs of a transaction that also spends from the address are left out: they're the owner's change, or the owner moving their own coins, and counting them would let the same coins go round again and again. Payments from the owner's other addresses do count, like anyone's.

## Run it

Build it from a checkout of this repository:

```sh
cargo build --release -p electuary-tally
./target/release/electuary-tally --data-dir ~/tally
```

It answers on `127.0.0.1:8090`. On mainnet it follows the public servers `node1.electuary.xyz` and `electuary.ruxit.tech` unless given others with `--server`. Give at least two, run by different people, so each checks the others. If you run an Electuary server on the same machine, follow it directly, as in `--server http://127.0.0.1:8750,https://electuary.ruxit.tech`.

The first start downloads every block header and filter, which takes about a minute. It keeps them all, about 9 MB a year at today's traffic, so that a new address can be counted straight away.

Every option can also be set with an environment variable:

| Option | Variable | Default | What it does |
| --- | --- | --- | --- |
| `--network` | `TALLY_NETWORK` | `mainnet` | `mainnet`, `testnet` or `devnet`. |
| `--server` | `TALLY_SERVERS` | the public servers, on mainnet | Electuary servers to follow, separated by commas. |
| `--listen` | `TALLY_LISTEN` | `127.0.0.1:8090` | Address and port to answer on. |
| `--data-dir` | `TALLY_DATA_DIR` | your data folder | Where it keeps the chain's filters and what it has found. |
| `--behind-proxy` | `TALLY_BEHIND_PROXY` | off | Take each client's IP address from `X-Forwarded-For`. Only set this behind a proxy that sets the header, or clients could pick their own. |
| `--max-addresses` | `TALLY_MAX_ADDRESSES` | `10000` | The most addresses it counts at once. |
| `--new-per-hour` | `TALLY_NEW_PER_HOUR` | `200` | New addresses it takes on each hour, from everyone. |
| `--new-per-hour-per-client` | `TALLY_NEW_PER_HOUR_PER_CLIENT` | `10` | New addresses it takes on each hour from one client. |
| `--requests-per-minute` | `TALLY_REQUESTS_PER_MINUTE` | `60` | Requests each client can make a minute. |
| `--forget-after-days` | `TALLY_FORGET_AFTER_DAYS` | `90` | Days to keep counting an address after anyone last asked about it. |

Clients are told apart by IP address, and IPv6 clients by their /64 network, since one machine usually has a whole /64.

## Put it on the web

Widgets on HTTPS pages can only reach a tally server over HTTPS, so put it behind a reverse proxy. With [Caddy](https://caddyserver.com), which fetches the certificate itself:

```
tally.example.org {
	encode zstd gzip
	reverse_proxy 127.0.0.1:8090
}
```

Then start the tally service with `--behind-proxy`. [`deploy/electuary-tally.service`](../../deploy/electuary-tally.service) runs it under systemd as its own user, sandboxed, the way `tally.electuary.xyz` runs. Widgets use your server with `server="https://tally.example.org"`.

## Requests

| Request | Answer |
| --- | --- |
| `GET /v1/tally/<address>` | `{"address", "received", "gifts", "latest"}`, as the [widget's README](../../widget/README.md#tally-servers) describes. |
| `GET /v1/health` | The network, height, how many addresses it watches and counts, and when it last synced. `503` if it hasn't synced in 15 minutes. |

Every answer allows any origin. An address it hasn't seen before is usually counted within a few seconds, and the request waits for it. If counting takes longer than 8 seconds, it answers `503` with `Retry-After: 15`, and the widget asks again once.

## Limits

Anyone can make up valid addresses by the thousand, so the limits above stop a few clients from filling the service. When it's full, it stops counting the address that was asked about longest ago, as long as that address has never been paid and nobody asked about it in the last day. Paid addresses are never dropped this way, because making one costs real coins. When nothing can go, it answers `503` until something can.

## If something goes wrong

Everything it keeps can be found again on the chain. If its data file is damaged, it moves the file aside and starts again. If it stops following the chain, it exits, so that systemd or whatever runs it can start it again. Its log says what happened.
