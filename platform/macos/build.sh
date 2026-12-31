#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
arch=${1:-$(uname -m)}
case "$arch" in
    arm64) rust_target=aarch64-apple-darwin ;;
    x86_64) rust_target=x86_64-apple-darwin ;;
    *) echo "Unsupported macOS architecture: $arch" >&2; exit 1 ;;
esac
export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --release --locked --target "$rust_target" -p sc-ffi-ui -p scd -p sc-worker -p sc-server
out_root=$(cd "${CARGO_TARGET_DIR:-target}" && pwd)
out="$out_root/$rust_target/release"
cd platform/macos
scratch="$out_root/swift-$arch"
swift build -c release --arch "$arch" --scratch-path "$scratch" -Xlinker "$out/libsc_ffi_ui.a"
bin=$(swift build --show-bin-path -c release --arch "$arch" --scratch-path "$scratch")
bundle="$out_root/macos-$arch/SyncClipboard.app"
rm -rf "$bundle"
app="$bundle/Contents"
mkdir -p "$app/MacOS" "$app/Helpers"
cp Info.plist "$app"
cp "$bin/SyncClipboard" "$app/MacOS/"
cp "$out/scd" "$out/sc-worker" "$out/sc-server" "$app/Helpers/"
plutil -lint "$app/Info.plist"
