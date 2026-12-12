#!/bin/sh
# Run the phone benchmark on an Android phone connected over USB, then remove it again.
#
#   tools/phone-benchmark/run.sh <phone-benchmark binary> <test> [cores]
#
# `cores` is a hex mask for taskset: f is the first four cores, the slow ones on most phones.
# Build the binary with Rust's aarch64-linux-android target and the Android NDK's clang:
#
#   bin=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
#   export CC_aarch64_linux_android=$bin/aarch64-linux-android26-clang AR_aarch64_linux_android=$bin/llvm-ar
#   export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$bin/aarch64-linux-android26-clang
#   cargo build --release --locked --target aarch64-linux-android --manifest-path tools/phone-benchmark/Cargo.toml
set -eu
adb=${ADB:-adb}
dir=/data/local/tmp/electuary-benchmark
trap '"$adb" shell rm -rf "$dir"' EXIT
"$adb" shell mkdir -p "$dir"
"$adb" push "$1" "$dir/phone-benchmark" >/dev/null
"$adb" shell chmod 755 "$dir/phone-benchmark"
"$adb" shell "${3:+taskset $3 }$dir/phone-benchmark $2"
