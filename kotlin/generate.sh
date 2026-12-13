#!/bin/sh
# Build the native library and write its Kotlin side, both into kotlin/generated. Run it before
# Gradle, and again whenever the Rust code changes.
#
#   ANDROID_NDK_HOME=... kotlin/generate.sh         for Android and for tests on this computer
#   kotlin/generate.sh --tests-only                 without the Android build, so no NDK needed
#
# Needs Rust with the aarch64-linux-android target, and the NDK (r27 or newer) on Linux.
set -eu
cd "$(dirname "$0")/.."
out=kotlin/generated
target=${CARGO_TARGET_DIR:-target}
rm -rf "$out"
mkdir -p "$out/host" "$out/kotlin"

cargo build --release --locked -p electuary-mobile
cp "$target/release/libelectuary_mobile.so" "$out/host/"
cargo run --release --locked --quiet -p electuary-mobile --features bindgen --bin uniffi-bindgen -- \
    generate --language kotlin --no-format \
    --out-dir "$out/kotlin" "$out/host/libelectuary_mobile.so"

[ "${1:-}" = --tests-only ] && exit
bin=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android="$bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$bin/aarch64-linux-android26-clang"
# Phones with 16 KB memory pages can't load libraries laid out for 4 KB ones.
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
cargo build --release --locked --target aarch64-linux-android -p electuary-mobile
mkdir -p "$out/jniLibs/arm64-v8a"
"$bin/llvm-strip" --strip-unneeded -o "$out/jniLibs/arm64-v8a/libelectuary_mobile.so" \
    "$target/aarch64-linux-android/release/libelectuary_mobile.so"
