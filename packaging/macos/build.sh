#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
arch=${1:-$(uname -m)}
bash platform/macos/build.sh "$arch"
out_root=${CARGO_TARGET_DIR:-target}
app="$out_root/macos-$arch/SyncClipboard.app"
for binary in "$app"/Contents/{MacOS,Helpers}/*; do
    lipo "$binary" -verify_arch "$arch"
    if ! otool -l "$binary" | awk '$1 == "minos" { seen++; if ($2 != "13.0") bad=1 } END { exit (!seen || bad) }'; then
        echo "Expected macOS 13.0 deployment target in $binary" >&2
        exit 1
    fi
done
for binary in "$app"/Contents/Helpers/*; do
    codesign --force --sign - "$binary"
done
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
ditto -c -k --keepParent "$app" "$out_root/syncclipboard-macos-$arch.zip"
