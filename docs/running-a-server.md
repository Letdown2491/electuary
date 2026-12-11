# Running a public server

An Electuary server lets anyone's light wallet follow the Scruple chain, the way an Electrum server does for Bitcoin. Unlike an Electrum server, it never learns which addresses a wallet owns, so you can serve strangers without holding a record of their coins. Wallets check each server against the others, so every extra server run by someone new makes the whole network harder to fool.

This guide sets up a server on a Linux machine with a domain name, using Caddy for HTTPS.

## What you need

- A Scruple node, fully synced and running on the same machine. The server reads the chain and mempool from it over RPC.
- A domain or subdomain pointing at the machine, such as `electuary.example.com`.
- Ports 80 and 443 open, for Caddy to get a certificate and serve wallets.
- A few megabytes of disk for the server's chain file today, growing with the chain, and a little memory per connected wallet.

## 1. Run the server

Build it with `cargo build --release -p electuary-server`, then start it next to your node:

```bash
electuary --network mainnet \
    --rpc 127.0.0.1:18332 \
    --rpc-cookie /path/to/node/data/.cookie \
    --listen 127.0.0.1:8750 \
    --trust-proxy
```

Keep `--listen` on `127.0.0.1`, so wallets only reach the server through Caddy. `--trust-proxy` tells it to read each wallet's address from the header Caddy adds; without it, every wallet would look like Caddy and share one set of limits. Never use `--trust-proxy` when the server is reachable directly, because then wallets could pick their own address and slip past the limits.

The first start reads the whole chain from the node, which takes a few minutes. After that, the server saves its chain to `~/.local/share/electuary/server/` (or `--data-dir`), and restarts only fetch what's new.

## 2. Put Caddy in front

Install [Caddy](https://caddyserver.com/docs/install) and give it this `/etc/caddy/Caddyfile`:

```text
electuary.example.com {
    reverse_proxy 127.0.0.1:8750
}
```

Caddy gets a certificate on its own, passes the live stream's WebSocket through, and keeps no access log unless you add one. Don't add one: wallet addresses never reach the server, but IP addresses and request times still say a lot about who uses it.

Check it from another machine:

```bash
curl -sf https://electuary.example.com/v1/status | wc -c   # about 100 bytes
electuary-wallet restore --server https://electuary.example.com
```

If you prefer nginx, proxy to the same port, pass `Upgrade` and `Connection` headers for `/v1/stream`, set `X-Forwarded-For` to `$remote_addr`, and turn off its access log.

## 3. Keep it running

A systemd unit, assuming the server runs as a user called `electuary` that can read the node's cookie:

```ini
[Unit]
Description=Electuary light wallet server
After=network-online.target

[Service]
User=electuary
ExecStart=/usr/local/bin/electuary --network mainnet --rpc-cookie /var/lib/scruple/.cookie --listen 127.0.0.1:8750 --trust-proxy
Restart=on-failure
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=/home/electuary/.local/share/electuary
PrivateTmp=true

[Install]
WantedBy=multi-user.target
```

The server logs only startup, new tips, reorgs and errors. It never logs addresses, IP addresses or requests.

## Limits

Each wallet is counted by its IP address, or by its /64 for IPv6. Addresses are held in memory only while a wallet is near a limit, and are never written anywhere.

| What | Limit per wallet |
| --- | --- |
| Status, headers, filters, pages and mempool | Bursts of 300, then 50 a second |
| Block downloads | Bursts of 100, then 10 a second |
| Transactions and fee bumps | Bursts of 10, then one every 5 seconds |
| Live streams | 4 at once (`--max-streams-per-ip`) |

The server also caps live streams in total (`--max-streams`, 2,000 by default) and sends at most 16 block requests to the node at once. A wallet that goes over a limit gets `429 Too Many Requests` with a `Retry-After` time, and `electuary-wallet` waits and retries on its own. A normal wallet, even restoring from scratch, stays well inside these limits.

## Being a good operator

- Run your own node, and don't point the server at anyone else's.
- Keep the server up to date. Wallets compare servers, so a server with old bugs mostly hurts its own reputation, but it also wastes wallets' time.
- Tell people the URL. Wallets need servers from several independent operators to catch one that lies, and a server nobody knows about doesn't help with that.
