# Running a public server

An Electuary server lets anyone's light wallet follow the Scruple chain, the way an Electrum server does for Bitcoin. Unlike an Electrum server, it never learns which addresses a wallet owns, so you can serve strangers without holding a record of their coins. Wallets check each server against the others, so every extra server run by someone new makes the whole network harder to fool.

This guide sets up a server on a Linux machine with a domain name, using Caddy for HTTPS. Ready-made files for each step are in [`deploy/`](../deploy/).

## What you need

- **A machine.** 2 vCPUs, 2 GB of RAM and 20 to 40 GB of SSD is plenty today: the node needs about 256 MB to validate blocks, and the server and Caddy need far less. Linux on x86-64 or ARM64 both work. On a smaller machine, use the release binaries or the container image rather than compiling.
- **A Scruple node,** fully synced and running on the same machine, without `--prune`: wallets download old blocks through the server, so the node must keep them.
- **A domain or subdomain** pointing at the machine, such as `electuary.example.com`.
- **Ports 80 and 443** open, for Caddy to get a certificate and serve wallets.

## 1. Get the server

Pick one:

- Download `electuary` from the [releases page](https://github.com/Letdown2491/electuary/releases), and check it against `SHA256SUMS`.
- Pull the container image: `docker pull ghcr.io/letdown2491/electuary:latest`.
- Build it with `cargo build --release -p electuary-server`.

## 2. Run it

```bash
electuary --network mainnet \
    --rpc 127.0.0.1:18332 \
    --rpc-cookie /path/to/node/data/.cookie \
    --listen 127.0.0.1:8750 \
    --trust-proxy
```

Keep `--listen` on `127.0.0.1`, so wallets only reach the server through Caddy. `--trust-proxy` tells it to read each wallet's address from the header Caddy adds; without it, every wallet would look like Caddy and share one set of limits. Never use `--trust-proxy` when the server is reachable directly, because then wallets could pick their own address and slip past the limits.

Every option can also be set with an environment variable, such as `ELECTUARY_RPC_COOKIE` or `ELECTUARY_TRUST_PROXY=true`; `electuary --help` lists them all.

The first start reads the whole chain from the node, which takes a few minutes. After that, the server saves its chain to `~/.local/share/electuary/server/` (or `--data-dir`), and restarts only fetch what's new.

## 3. Put Caddy in front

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

Caddy gets a certificate on its own, passes the live stream's WebSocket through, and keeps no access log unless you add one. Don't add one: wallet addresses never reach the server, but IP addresses and request times still say a lot about who uses it.

The timeouts matter. Electuary's own HTTP server doesn't time out clients that send their headers slowly, so it relies on the proxy in front to drop them. That's another reason never to expose it directly.

Check it from another machine:

```bash
curl -s https://electuary.example.com/health
electuary-wallet restore --server https://electuary.example.com
```

If you prefer nginx, proxy to the same port, pass `Upgrade` and `Connection` headers for `/v1/stream`, set `X-Forwarded-For` to `$remote_addr`, keep `client_header_timeout` short (10 seconds is plenty), and turn off its access log.

## 4. Keep it running

Either:

- **systemd:** copy [`deploy/electuary.service`](../deploy/electuary.service) to `/etc/systemd/system/`, adjust the cookie path, and run `systemctl enable --now electuary`. It runs as a user called `electuary`, who must be able to read the node's `.cookie`, and it's sandboxed so it can reach only the network and its own folder.
- **Docker Compose:** [`deploy/compose.yml`](../deploy/compose.yml) runs the server and Caddy together next to a node on the host. Set `ELECTUARY_DOMAIN` and `NODE_DATA_DIR` in a `.env` file beside it, then `docker compose -f deploy/compose.yml up -d`.

The server logs only startup, new tips, reorgs and errors. It never logs addresses, IP addresses or requests.

## Monitoring

- **`/health`** answers `200` with a small JSON summary while the server is following its node, and `503` when it isn't, for uptime checks and container health checks.
- **`/metrics`** serves Prometheus metrics: the tip height, mempool size, fee estimates, open streams and the stream limit, requests served and refused, node errors and the start time. It's off unless you pass `--metrics-listen 127.0.0.1:9750`, as the systemd unit and Compose file do, and it runs on its own address so it can't reach the internet through Caddy by accident. Every metric is a total; none says anything about a particular wallet.

For a quick look, `electuary status` prints the server's health and counters:

```text
$ electuary status --metrics-listen 127.0.0.1:9750
electuary 0.1.0, mainnet: healthy
  tip:         block 2113, node last answered 1 s ago
  up:          2 h 14 min
  mempool:     3 transactions in 2 batches
  fees:        1 / 1 / 1 grains per byte (minimum / normal / priority)
  streams:     12 open of 2,000 allowed
  requests:    48,210 served (chain data 47,902, blocks 301, submissions 7), 0 refused for limits
  node errors: 0
```

It reads the same `--listen` and `--metrics-listen` options and environment variables as the server, so in a container `docker compose exec electuary electuary status` needs nothing more. Without the metrics address it shows only the health line. It exits with `1` when the server isn't healthy or can't be reached, so scripts and cron jobs can use it too.

For graphs and alerts, [`deploy/monitoring/`](../deploy/monitoring/) has a Prometheus scrape config, alert rules and a Grafana dashboard:

- **`prometheus.yml`** scrapes the server every 15 seconds. Merge it into your own config, or use it as is.
- **`electuary-alerts.yml`** warns when the server stops answering, loses its node, sees no new block for an hour, keeps failing to reach its node, nears its stream limit, or keeps refusing requests.
- **`grafana-dashboard.json`** shows the server's health, load, limits, node, mempool and fees. Import it in Grafana under Dashboards, New, Import, and pick your Prometheus data source. It handles several servers at once.

## Limits

Each wallet is counted by its IP address, or by its /64 for IPv6. Addresses are held in memory only while a wallet is near a limit, and are never written anywhere.

| What | Limit per wallet | Option |
| --- | --- | --- |
| Status, headers, filters, pages and mempool | Bursts of 300, then 50 a second | `--requests-per-sec` |
| Block downloads | Bursts of 100, then 10 a second | `--blocks-per-sec` |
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
- Tell people the URL. Wallets need servers from several independent operators to catch one that lies, and a server nobody knows about doesn't help with that.
