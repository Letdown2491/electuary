# Running a public server

An Electuary server lets any wallet follow the Scruple chain, the way an Electrum server does for Bitcoin. Unlike an Electrum server, it never learns which addresses a wallet owns, so you can serve strangers without holding a record of their coins. Wallets check each server against the others, so every extra server run by someone new makes the whole network harder to fool.

This guide sets up a server on a Linux machine with a domain name, using Caddy for HTTPS. Ready-made files for each step are in [`deploy/`](../deploy/).

## What you need

- **A machine.** 2 vCPUs, 2 GB of RAM and 20 to 40 GB of SSD is plenty today: the node needs about 256 MB to validate blocks, and the server and Caddy need far less. Linux on x86-64 or ARM64 both work. On a smaller machine, use the release binaries or the container image rather than compiling.
- **A Scruple node,** fully synced and running on the same machine, without `--prune`: wallets download old blocks through the server, so the node must keep them. Before you update the node past Scruple 0.1.1, update the server to Electuary 0.5.2 or newer: later nodes list unconfirmed payments in pages, and older servers read only the first.
- **A domain or subdomain** pointing at the machine, such as `electuary.example.com`.
- **Ports 80 and 443** open, for Caddy to get a certificate and serve wallets.

## 1. Give the node a fixed RPC token

The server talks to the node over its RPC port. The node's own `.cookie` file won't do for that: only the node's user can read it, and it changes every time the node restarts. Instead, give the node a fixed token. These commands assume the node runs as a user called `scruple` with its data in `/var/lib/scruple`; adjust the paths to match yours:

```bash
sudo -u scruple sh -c 'umask 077; openssl rand -hex 32 > /var/lib/scruple/rpc-token'
```

Then add `--rpc-token /var/lib/scruple/rpc-token` to the command that starts the node, for example in its systemd unit, and restart it. The file stays readable only by the node's user.

## 2. Install the server

Download the release for your machine from the [releases page](https://github.com/Letdown2491/electuary/releases), check it, and install it. On ARM64, use `aarch64-unknown-linux-gnu` instead:

```bash
V=v0.5.2 A=x86_64-unknown-linux-gnu
curl -fLO https://github.com/Letdown2491/electuary/releases/download/$V/electuary-$V-$A.tar.gz &&
curl -fLO https://github.com/Letdown2491/electuary/releases/download/$V/SHA256SUMS &&
sha256sum --ignore-missing -c SHA256SUMS &&
tar xzf electuary-$V-$A.tar.gz &&
sudo install -m 755 electuary-$V-$A/electuary /usr/local/bin/
```

To build it yourself instead, run `cargo install electuary-server`, then install it with `sudo install -m 755 ~/.cargo/bin/electuary /usr/local/bin/`. To use Docker, skip to [Docker Compose](#docker-compose-instead).

## 3. Run it with systemd

Create a user for the server, then install [`deploy/electuary.service`](../deploy/electuary.service):

```bash
sudo useradd --system --no-create-home --shell /usr/sbin/nologin electuary
sudo curl -L -o /etc/systemd/system/electuary.service https://raw.githubusercontent.com/Letdown2491/electuary/v0.5.2/deploy/electuary.service
```

If your node's token isn't at `/var/lib/scruple/rpc-token`, change the `LoadCredential=` line to point at it. systemd reads the token as root when the server starts and hands the server a private copy, so the `electuary` user never needs access to the node's files. Then start it:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now electuary
```

Give it a few seconds to start listening, then check it with `electuary status`. The first start reads the whole chain from the node, which takes a few minutes; until then, `electuary status` says it's starting. If it stays that way, `journalctl -u electuary` shows why, such as a wrong token. The server saves its chain in `/var/lib/electuary`, so restarts only fetch what's new. It runs sandboxed: it can reach only the network and that folder.

The unit sets the server's options with environment variables, which `electuary --help` lists. Two of them matter here:

- It listens on `127.0.0.1:8750` only, so wallets reach it only through Caddy.
- `ELECTUARY_TRUST_PROXY=true` tells it to read each wallet's address from the header Caddy adds; without it, every wallet would look like Caddy and share one set of limits. Never turn this on when the server is reachable directly, because then wallets could pick their own address and slip past the limits.

## 4. Put Caddy in front

Install [Caddy](https://caddyserver.com/docs/install) and give it this `/etc/caddy/Caddyfile`:

```text
{
	servers {
		timeouts {
			read_header 10s
			idle 2m
		}
	}
}

electuary.example.com {
	encode zstd gzip
	reverse_proxy 127.0.0.1:8750
}
```

Then run `sudo systemctl reload caddy`. Caddy gets a certificate on its own, passes the live stream's WebSocket through, and keeps no access log unless you add one. Don't add one: wallet addresses never reach the server, but IP addresses and request times still say a lot about who uses it.

The timeouts matter. Electuary's own HTTP server doesn't time out clients that send their headers slowly, so it relies on the proxy in front to drop them. That's another reason never to expose it directly.

Check it from another machine:

```bash
curl -s https://electuary.example.com/health
electuary-wallet restore --server https://electuary.example.com
```

If you prefer nginx, proxy to the same port, pass `Upgrade` and `Connection` headers for `/v1/stream`, set `X-Forwarded-For` to `$remote_addr`, keep `client_header_timeout` short (10 seconds is plenty), and turn off its access log.

## Docker Compose instead

[`deploy/compose.yml`](../deploy/compose.yml) runs the server and Caddy together, next to a node on the same machine, in place of steps 2 to 4. Give the node a token as in step 1, get the files with `git clone --branch v0.5.2 https://github.com/Letdown2491/electuary && cd electuary`, then put a `.env` file in `deploy/`, beside `compose.yml`, and keep it private (`chmod 600 deploy/.env`):

```bash
ELECTUARY_DOMAIN=electuary.example.com
SCRUPLE_RPC_TOKEN=<the contents of the node's rpc-token file>
```

Then start it with `docker compose -f deploy/compose.yml up -d`, and check it with `docker compose -f deploy/compose.yml exec electuary electuary status`.

## Logs

The server logs only startup, new tips, reorgs and errors. It never logs addresses, IP addresses or requests.

## Monitoring

- **`/health`** answers `200` with a small JSON summary while the server is following its node, and `503` when it isn't, for uptime checks and container health checks. It's public, the status page at [electuary.xyz](https://electuary.xyz/status.html) reads it, and the metrics address serves it too.
- **`/metrics`** serves Prometheus metrics: the tip height, mempool size, fee estimates, open streams and the stream limit, requests served and refused, node errors and the start time. It's off unless you pass `--metrics-listen 127.0.0.1:9750`, as the systemd unit and Compose file do, and it runs on its own address so it can't reach the internet through Caddy by accident. Every metric is a total; none says anything about a particular wallet.

For a quick look, `electuary status` prints the server's health and counters:

```text
$ electuary status --metrics-listen 127.0.0.1:9750
electuary 0.5.2, mainnet: healthy
  tip:         block 2113, node last answered 1 s ago
  up:          2 h 14 min
  mempool:     3 transactions in 2 batches
  fees:        1 / 1 / 1 grains per byte (minimum / normal / priority)
  streams:     12 open of 2,000 allowed
  requests:    48,210 served (chain data 47,902, blocks 301, submissions 7), 0 refused for limits
  node errors: 0

Request and error counts are totals since the server started.
```

It reads the same `--listen` and `--metrics-listen` options and environment variables as the server, so in a container `docker compose -f deploy/compose.yml exec electuary electuary status` needs nothing more. Without the metrics address it shows only health and the tip. On a systemd host your shell doesn't have the unit's environment, so pass `--metrics-listen 127.0.0.1:9750` as above. It exits with `1` when the server isn't healthy or can't be reached, so scripts and cron jobs can use it too.

For graphs and alerts, [`deploy/monitoring/`](../deploy/monitoring/) has a Prometheus scrape config, alert rules and a Grafana dashboard:

- **`prometheus.yml`** scrapes the server every 15 seconds. Merge it into your own config, or use it as is.
- **`electuary-alerts.yml`** warns when the server stops answering, loses its node, sees no new block for an hour, keeps failing to reach its node, nears its stream limit, or keeps refusing requests.
- **`grafana-dashboard.json`** shows the server's health, load, limits, node, mempool and fees. Import it in Grafana under Dashboards, New, Import, and pick your Prometheus data source. It handles several servers at once.

## Limits

Each wallet is counted by its IP address, or by its /64 for IPv6. Addresses are held in memory only while a wallet is near a limit, and are never written anywhere.

| What | Limit per wallet | Option |
| --- | --- | --- |
| Status, headers, filters, pages and mempool | Bursts of 300, then 50 a second | `--requests-per-sec` |
| Block downloads | Bursts of 500, then 50 a second | `--blocks-per-sec` |
| Transactions and fee bumps | Bursts of 10, then one every 5 seconds | `--seconds-per-submission` |
| Live streams | 4 at once | `--max-streams-per-ip` |

The server also protects its node, whoever is asking:

- Live streams are capped in total (`--max-streams`, 2,000 by default), and a wallet that stops reading its stream for 30 seconds is disconnected.
- At most 16 block downloads reach the node at once. The last 32 MB of blocks served are kept in memory, so a new block that every wallet fetches costs the node one request.
- Before passing a transaction or fee bump to the node, the server checks it the way the node will, signatures included, so junk never reaches the node. At most 4 of the coin lookups this needs run at once, and signature checks use one core each.
- At most 500 new mempool transactions are fetched per second, so a flood can't delay new blocks.

A wallet that goes over its own limit gets `429 Too Many Requests` with a `Retry-After` time. When the server itself is busy, a request that waits more than 20 seconds for its turn gets `503 Service Unavailable` with a `Retry-After` time. If the node stops answering, wallets get `502 Bad Gateway`, and the details go only to the server's log. `electuary-wallet` waits and retries on its own. A normal wallet, even restoring from scratch, stays well inside these limits.

## Being a good operator

- Run your own node, and don't point the server at anyone else's.
- Keep the server up to date. Wallets compare servers, so a server with old bugs mostly hurts its own reputation, but it also wastes wallets' time.
- Get listed. Wallets double-check servers against others run by different people, and a server nobody knows about doesn't help with that. Once yours is up, open a pull request adding it to [`site/servers.json`](../site/servers.json) as `{ "url": "https://electuary.example.com", "operator": "your name or handle" }`. The URL must use `https://`. You can also add your Nostr key as `"npub"` and a [NIP-05](https://github.com/nostr-protocol/nips/blob/master/05.md) address as `"nip05"`; a check on the pull request confirms that the address points to that key, and the site then shows the address in place of your name. If another company decrypts the traffic on its way to you, as Cloudflare's proxy and tunnels do, name it as `"via"`, because it sees wallets' IP addresses, the blocks they fetch and the payments they send. Turn off its bot checks for the server too, since wallets can't answer them. Your server then appears on [electuary.xyz](https://electuary.xyz/) and the [network status page](https://electuary.xyz/status.html), which compares it with the others.
