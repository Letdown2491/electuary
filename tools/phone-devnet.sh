#!/usr/bin/env bash
# A private test chain for trying an Android wallet, with coins that are worth nothing.
# Needs what tools/devnet-e2e.sh needs.
#
#   tools/phone-devnet.sh                    run a node and a server until Ctrl+C
#   tools/phone-devnet.sh mine ADDRESS [N]   mine N blocks (1 if not given) that pay ADDRESS
#
# `adb reverse tcp:8750 tcp:8750` lets a phone connected by USB reach the server.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SCRUPLE_TAG=v0.1.1
BIN="$ROOT/target/devnet-bin"
DATA="$ROOT/target/phone-devnet"
# Not the usual port, which the node in your own Scruple wallet may be using.
RPC=127.0.0.1:38332

if [ "${1:-}" = mine ]; then
    threads=$(( $(nproc) > 64 ? 64 : $(nproc) ))
    curl -s -X POST -H "Content-Type: application/json" -H "X-Scruple-Cookie: $(cat "$DATA/node/.cookie")" \
        -d "{\"method\":\"mine\",\"params\":{\"address\":\"${2:?give an address}\",\"blocks\":${3:-1},\"threads\":$threads}}" \
        "http://$RPC/" | jq -e 'if .ok then "mined" else .error end'
    exit
fi

if [ ! -x "$BIN/bin/scruple" ]; then
    cargo install --locked --git https://github.com/scruple-money/scruple --tag "$SCRUPLE_TAG" --root "$BIN" scruple
fi
cargo build --release --locked -p electuary-server
# Always a new chain: difficulty climbs as blocks are mined, so an old one gets slow.
rm -rf "$DATA"
mkdir -p "$DATA"
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
"$BIN/bin/scruple" node --network devnet --data-dir "$DATA/node" --no-listen --rpc "$RPC" >"$DATA/node.log" 2>&1 &
for _ in $(seq 60); do [ -s "$DATA/node/.cookie" ] && break; sleep 0.5; done
"$ROOT/target/release/electuary" --network devnet --rpc "http://$RPC" --rpc-cookie "$DATA/node/.cookie" \
    --data-dir "$DATA/server" --listen 127.0.0.1:8750 --metrics-listen 127.0.0.1:9750 &
wait
