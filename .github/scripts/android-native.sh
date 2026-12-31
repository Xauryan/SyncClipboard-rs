#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
ndk=${ANDROID_NDK_HOME:-"$ANDROID_HOME/ndk/28.2.13676358"}
bin="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$bin/aarch64-linux-android28-clang"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
cargo build --locked --target aarch64-linux-android -p sc-ffi-android --release
lib="${CARGO_TARGET_DIR:-target}/aarch64-linux-android/release/libsc_ffi_android.so"
"$bin/llvm-readelf" -lW "$lib" | awk '/ LOAD /{seen++; if ($NF!="0x4000" && $NF!="0x10000") bad=1} END{exit (!seen || bad)}'
install -Dm755 "$lib" platform/android/rust-bridge/src/main/jniLibs/arm64-v8a/libsc_ffi_android.so
