#!/usr/bin/env bash
# End-to-end test on a throwaway devnet: a real Scruple node, an Electuary server, and
# wallets that mine, send, receive and restore. Balances are checked against the node's own UTXO
# set. Needs a Rust toolchain, cmake, a C++ compiler (for RandomX), curl and jq.
#
#   tools/devnet-e2e.sh
#
# With KOTLIN=1 it tests the Kotlin bindings instead of the command-line wallet, on a chain of their
# own. That needs a JDK, the Android SDK, and kotlin/generate.sh to have been run. With JS=1 it
# tests the JavaScript bindings the same way, which needs Node.js 20 or newer and js/build.sh.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SCRUPLE_TAG=v0.1.0
WORK=$(mktemp -d)
BIN="$ROOT/target/devnet-bin"
PIDS=()
# Devnet difficulty climbs when blocks come fast, so mine with every core.
THREADS=$(( $(nproc) > 64 ? 64 : $(nproc) ))
cleanup() {
    for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
    if [ "${KEEP:-0}" = 1 ]; then echo "logs kept in $WORK"; else rm -rf "$WORK"; fi
}
trap cleanup EXIT

step() { printf '\n== %s\n' "$*"; }
die() { echo "FAIL: $*" >&2; echo "--- server log"; tail -20 "$WORK/server.log"; echo "--- node log"; tail -20 "$WORK/node.log"; KEEP=1; exit 1; }

step "building scruple $SCRUPLE_TAG, the electuary server and the wallet"
if [ ! -x "$BIN/bin/scruple" ]; then
    cargo install --quiet --locked --git https://github.com/scruple-money/scruple --tag "$SCRUPLE_TAG" --root "$BIN" scruple
fi
cargo build --quiet --release --locked -p electuary-server -p electuary-wallet
E="$ROOT/target/release"

step "starting a devnet node and the electuary server"
"$BIN/bin/scruple" node --network devnet --data-dir "$WORK/node" --no-listen >"$WORK/node.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 60); do [ -s "$WORK/node/.cookie" ] && break; sleep 0.5; done
[ -s "$WORK/node/.cookie" ] || die "the node didn't start"
rpc() {
    curl -sf -X POST -H "Content-Type: application/json" -H "X-Scruple-Cookie: $(cat "$WORK/node/.cookie")" \
        -d "{\"method\":\"$1\",\"params\":$2}" http://127.0.0.1:18332/
}
start_server() {
    "$E/electuary" --network devnet --rpc-cookie "$WORK/node/.cookie" --data-dir "$WORK/server" \
        --listen 127.0.0.1:8750 --metrics-listen 127.0.0.1:9750 >>"$WORK/server.log" 2>&1 &
    SERVER=$!
    PIDS+=($SERVER)
}
start_server
for _ in $(seq 60); do curl -sf http://127.0.0.1:8750/v1/status >/dev/null && break; sleep 0.5; done
curl -sf http://127.0.0.1:8750/v1/status >/dev/null || die "the server didn't start"

if [ "${KOTLIN:-0}" = 1 ]; then
    step "the Kotlin bindings: receive, pay, raise a fee and share a vault"
    (cd "$ROOT/kotlin" && ELECTUARY_DEVNET=http://127.0.0.1:8750 ELECTUARY_DEVNET_RPC=http://127.0.0.1:18332/ \
        ELECTUARY_DEVNET_COOKIE="$WORK/node/.cookie" ELECTUARY_DEVNET_THREADS="$THREADS" \
        ./gradlew --no-daemon testDebugUnitTest --tests '*DevnetTest*') || die "the Kotlin bindings failed"
    echo "ok: the Kotlin bindings work against a real node"
    exit
fi

if [ "${JS:-0}" = 1 ]; then
    step "the JavaScript bindings: receive, pay, raise a fee and share a vault"
    (cd "$ROOT/js" && ELECTUARY_DEVNET=http://127.0.0.1:8750 ELECTUARY_DEVNET_RPC=http://127.0.0.1:18332/ \
        ELECTUARY_DEVNET_COOKIE="$WORK/node/.cookie" ELECTUARY_DEVNET_THREADS="$THREADS" \
        node --test test/devnet.test.mjs) || die "the JavaScript bindings failed"
    echo "ok: the JavaScript bindings work against a real node"
    exit
fi

export ELECTUARY_PASSWORD=devnet-test-password
W() { "$E/electuary-wallet" --network devnet --wallet "$WORK/$1.wallet" "${@:2}"; }
PHRASE_A="abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art"
PHRASE_B="legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title"
PHRASE_C="letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic bless"

mine() {
    rpc mine "{\"address\":\"$1\",\"blocks\":$2,\"threads\":$THREADS}" | jq -e '.ok' >/dev/null || die "mining failed"
    local want
    want=$(rpc info '{}' | jq '.result.height')
    for _ in $(seq 60); do
        # The server has a block at this height once it has caught up.
        curl -sf "http://127.0.0.1:8750/v1/filter-header/$want" >/dev/null && return
        sleep 0.5
    done
    die "the server didn't reach height $want"
}
spendable() { W "$1" balance 2>/dev/null | sed -n 's/^spendable: \(.*\) XSL$/\1/p'; }
# Sum of the wallet's mature unspent outputs according to the node itself, in XSL.
node_balance() {
    local hashes
    hashes=$(W "$1" addresses | awk '{print "\"" $3 "\""}' | paste -sd, -)
    rpc utxos "{\"addr_hashes\":[$hashes]}" | jq '[.result[] | select(.mature) | .utxo.output.amount] | add // 0 | . / 100000000'
}
expect() { [ "$1" = "$2" ] || die "$3: got $1, expected $2"; echo "ok: $3 = $2"; }
same_as_node() {
    local wallet node
    wallet=$(spendable "$1")
    node=$(node_balance "$1")
    [ "$(jq -n "$wallet == $node")" = true ] || die "$1's balance $wallet doesn't match the node's $node"
    echo "ok: wallet $1 matches the node ($node XSL)"
}

step "restoring three wallets"
for w in a b c; do
    var="PHRASE_${w^^}"
    echo "${!var}" | W "$w" restore --server http://127.0.0.1:8750 >/dev/null 2>&1 || die "restore $w failed"
done
A0=$(W a receive --offline)
A38=$(W a receive --offline --index 38)
C0=$(W c receive --offline)

step "mining to wallet A, including the last address of its first gap window"
mine "$A0" 4
mine "$A38" 2
W a sync >/dev/null 2>&1
A60=$(W a receive --offline --index 60) || die "the gap window didn't grow past index 38"
mine "$A60" 2
mine "$C0" 3
expect "$(spendable a)" 8 "A's spendable balance"
same_as_node a

step "A pays B 1.5 XSL"
B0=$(W b receive)
W a send "$B0" 1.5 --yes >/dev/null 2>&1 || die "A's send failed"
W a balance --offline | grep -q '^outgoing, unconfirmed:' || die "A doesn't show its pending send"
for _ in $(seq 20); do
    W b balance 2>/dev/null | grep -q '^incoming, unconfirmed: 1.5 XSL$' && break
    sleep 0.5
done
W b balance --offline | grep -q '^incoming, unconfirmed: 1.5 XSL$' || die "B doesn't see the unconfirmed payment"
echo "ok: B sees the payment before it confirms"
mine "$C0" 1
expect "$(spendable b)" 1.5 "B's balance"
same_as_node a
W a balance 2>/dev/null | grep -q 'unconfirmed:' && die "A's send is still pending after it confirmed"
W b balance --offline | grep -q 'unconfirmed:' && die "B still shows the payment as unconfirmed"

step "B pays 0.5 XSL back, then empties itself to C"
W b send "$(W a receive)" 0.5 --yes >/dev/null 2>&1 || die "B's send failed"
mine "$C0" 1
same_as_node a
same_as_node b
W b send "$C0" all --yes >/dev/null 2>&1 || die "B's send-all failed"
mine "$C0" 1
expect "$(spendable b)" 0 "B's balance after sending everything"
same_as_node c

step "A sends to C at the lowest fee, then bumps it"
OLD=$(W a send "$C0" 0.2 --yes 2>/dev/null | sed -n 's/^sent: txid \([0-9a-f]*\) .*/\1/p')
[ -n "$OLD" ] || die "A's send failed"
NEW=$(W a bump "$OLD" --fee-rate 5 --yes 2>/dev/null | sed -n 's/^bumped: new txid \([0-9a-f]*\) .*/\1/p')
[ -n "$NEW" ] || die "A's bump failed"
pool=$(rpc mempool '{}' | jq -r '.result.txs[].txid')
grep -q "$NEW" <<<"$pool" || die "the node doesn't have the bumped transaction"
grep -q "$OLD" <<<"$pool" && die "the node still has the transaction that was bumped"
echo "ok: the node replaced A's transaction with the bump"
mine "$C0" 1
same_as_node a
W a balance 2>/dev/null | grep -q 'unconfirmed:' && die "A's bump is still pending after it confirmed"

step "a 2-of-3 vault: A makes it and B and C join, then A proposes a payment, B cosigns, and C sends it"
INVITE=$(W a vault create --name Devnet --threshold 2 --cosigners 3 --label a --pool 10 2>/dev/null |
    grep '^xslms1:i:') || die "A couldn't start making the vault"
for w in b c; do
    W "$w" vault join "$INVITE" --label "$w" --out "$WORK/$w-reply.txt" --yes >/dev/null 2>&1 ||
        die "$w couldn't join the vault"
done
W a vault add "$WORK/b-reply.txt" 2>/dev/null | grep -q '2 of 3 cosigners are in' || die "A couldn't add B's reply"
W a vault add "$WORK/b-reply.txt" >/dev/null 2>&1 && die "A added B's reply twice"
W a vault add "$WORK/c-reply.txt" --out "$WORK/vault.txt" >/dev/null 2>&1 || die "A couldn't finish the vault"
for w in b c; do
    W "$w" vault import "$WORK/vault.txt" 2>/dev/null | grep -q 'matches the invite you joined' ||
        die "$w couldn't add the finished vault"
done
code() { W "$1" vault list --offline 2>/dev/null | sed -n 's/.*security code \([0-9-]*\)).*/\1/p'; }
[ -n "$(code a)" ] || die "A doesn't show the vault's security code"
for w in b c; do expect "$(code "$w")" "$(code a)" "the security code in $w"; done
for w in a b c; do
    W "$w" vault setups | grep -q '^none' || die "$w still has an unfinished setup"
done
echo "ok: three wallets made a vault together and agree on its security code"
V0=$(W a vault receive Devnet --offline)
[ "$(W b vault receive Devnet --offline)" = "$V0" ] || die "the cosigners disagree on the vault's address"
# Funded by an ordinary payment, which needs one block where mined coins would need three
# more to mature, and devnet difficulty climbs with every block.
W a send "$V0" 3 --yes >/dev/null 2>&1 || die "A's payment into the vault failed"
mine "$B0" 1
vault_spendable() { W "$1" vault list 2>/dev/null | sed -n 's/^   spendable: \(.*\) XSL$/\1/p'; }
expect "$(vault_spendable a)" 3 "the vault's balance"
before=$(spendable c)
sent=$(W a vault send Devnet "$C0" 1.25 --yes 2>/dev/null)
PAY=$(grep '^xslms1:p:' <<<"$sent") || die "A's vault payment failed"
FEE=$(sed -n 's/^Fee \([0-9.]*\) XSL .*/\1/p' <<<"$sent")
grep -q 'signed by 1 of the 2 needed: a$' <<<"$sent" || die "A didn't sign its proposal"
W a vault status | grep -q '^vault Devnet: payment' || die "A doesn't keep its proposal open"
W a vault send Devnet "$C0" 2 --yes >/dev/null 2>&1 && die "A proposed a second payment from coins the first one holds"
SIGNED=$(W b vault sign "$PAY" --yes 2>/dev/null | grep '^xslms1:p:') || die "B couldn't cosign"
W c vault status "$PAY" "$SIGNED" | grep -q 'It has every signature it needs' || die "C doesn't see enough signatures"
W c vault submit "$SIGNED" --yes 2>/dev/null | grep -q '^sent: txid' || die "C couldn't send the vault payment"
mine "$B0" 1
grains() { jq -n "($1) * 100000000 | round"; }
expect "$(grains "$(spendable c)")" "$(grains "$before + 1.25")" "C's balance in grains after the vault paid it"
expect "$(grains "$(vault_spendable a)")" "$(grains "3 - 1.25 - $FEE")" "the vault's balance in grains after paying"
for w in b c; do expect "$(vault_spendable "$w")" "$(vault_spendable a)" "the vault's balance in $w"; done
W a vault status | grep -q '^no open payments$' || die "A still holds the sent payment open"
echo "ok: the vault payment went through, and every cosigner sees the same balance"

step "restoring A from its phrase finds the same balance"
echo "$PHRASE_A" | W a2 restore --server http://127.0.0.1:8750 >/dev/null 2>&1 || die "second restore failed"
expect "$(spendable a2)" "$(spendable a)" "restored A's balance"
W a2 history --offline | grep -q 'pending' && die "restored wallet shows a pending tx"

step "watching C live while A pays it"
# Run directly, not through W, so $! is the wallet itself and `kill` stops it.
"$E/electuary-wallet" --network devnet --wallet "$WORK/c.wallet" watch >"$WORK/watch.log" 2>&1 &
WATCH=$!
PIDS+=($WATCH)
for _ in $(seq 60); do grep -q '^watching' "$WORK/watch.log" && break; sleep 0.5; done
W a send "$C0" 0.1 --yes >/dev/null 2>&1 || die "A's send to C failed"
for _ in $(seq 60); do grep -q '^incoming, unconfirmed: 0.1 XSL$' "$WORK/watch.log" && break; sleep 0.5; done
grep -q '^incoming, unconfirmed: 0.1 XSL$' "$WORK/watch.log" || die "watch didn't show the unconfirmed payment"
echo "ok: watch showed the payment within seconds"
lines=$(grep -c '^spendable:' "$WORK/watch.log")
mine "$B0" 1
for _ in $(seq 60); do [ "$(grep -c '^spendable:' "$WORK/watch.log")" -gt "$lines" ] && break; sleep 0.5; done
[ "$(grep -c '^spendable:' "$WORK/watch.log")" -gt "$lines" ] || die "watch didn't pick up the new block"
kill "$WATCH"
wait "$WATCH" 2>/dev/null || true
expect "$(grep '^spendable:' "$WORK/watch.log" | tail -1 | sed 's/^spendable: \(.*\) XSL$/\1/')" "$(spendable c)" "C's balance as watch saw it"

step "restarting the server: it reloads its chain and catches up"
kill "$SERVER"
wait "$SERVER" 2>/dev/null || true
rpc mine "{\"address\":\"$C0\",\"blocks\":2,\"threads\":$THREADS}" | jq -e '.ok' >/dev/null || die "mining failed"
start_server
for _ in $(seq 60); do curl -sf http://127.0.0.1:8750/v1/status >/dev/null && break; sleep 0.5; done
grep -q "^loaded $(($(rpc info '{}' | jq '.result.height') - 1)) blocks" "$WORK/server.log" || die "the server didn't reload its chain"
echo "ok: the server reloaded its chain from disk"
mine "$C0" 1
same_as_node c

step "checking the health check and metrics"
curl -sf http://127.0.0.1:8750/health | jq -e '.healthy' >/dev/null || die "the server doesn't report itself healthy"
curl -sf http://127.0.0.1:9750/metrics | grep -q "^electuary_tip_height $(rpc info '{}' | jq '.result.height')$" || die "metrics don't show the tip"
curl -sf http://127.0.0.1:9750/metrics | grep -q '^electuary_requests_total{kind="blocks"} [1-9]' || die "metrics don't count block downloads"
echo "ok: /health and /metrics report the tip and traffic"

step "checking the server never saw an address"
for addr in "$A0" "$A38" "$A60" "$B0" "$C0" "$V0"; do
    grep -q "$addr" "$WORK/server.log" && die "the server logged $addr"
done
echo "ok: no addresses in the server log"

printf '\nAll devnet checks passed.\n'
