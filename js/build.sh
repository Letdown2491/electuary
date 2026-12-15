#!/bin/sh
# Build the WebAssembly library and write its JavaScript side into js/pkg. Run it before the
# tests or packing, and again whenever the Rust code changes.
#
#   js/build.sh
#   js/build.sh --wasm-bindgen-version   # just print the wasm-bindgen-cli version it needs
#
# Needs Rust with the wasm32-unknown-unknown target, and wasm-bindgen-cli at the same version
# as the wasm-bindgen crate in Cargo.lock:
#
#   cargo install wasm-bindgen-cli --locked --version <that version>
set -eu
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
want=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
if [ "${1:-}" = --wasm-bindgen-version ]; then
    echo "$want"
    exit
fi
have=$(wasm-bindgen --version 2>/dev/null | cut -d' ' -f2 || true)
if [ "$have" != "$want" ]; then
    echo "js/build.sh needs wasm-bindgen-cli $want, and found ${have:-none}:" >&2
    echo "  cargo install wasm-bindgen-cli --locked --version $want" >&2
    exit 1
fi

cargo build --profile wasm --locked --target wasm32-unknown-unknown -p electuary-wasm
rm -rf js/pkg
wasm-bindgen --target web --out-dir js/pkg --out-name electuary \
    "$target/wasm32-unknown-unknown/wasm/electuary_wasm.wasm"
