#!/usr/bin/env bash
# Print release checkpoints for crates/electuary-client/src/checkpoints.rs from a fully synced
# Electuary server: every block at a height ending in 999 that is at least 100 blocks deep.
#
#   tools/make-checkpoints.sh http://127.0.0.1:9750
#
# Check the output against a second server run by someone else before putting it in a release.
set -euo pipefail
url=${1:?usage: $0 <server url>}
hexof() { od -An -v -tx1 | tr -d ' \n'; }
h=999
while curl -sf -o /dev/null "$url/v1/filter-header/$((h + 100))"; do
    raw=$(curl -sf "$url/v1/filter-header/$h" | hexof)
    [ ${#raw} -eq 128 ] || { echo "bad answer for block $h" >&2; exit 1; }
    printf '    (\n        %d,\n        "%s",\n        "%s",\n    ),\n' "$h" "${raw:0:64}" "${raw:64:64}"
    h=$((h + 1000))
done
