#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
base=platform/android
if grep -REn 'androidx\.compose|androidx\.activity\.compose|@Composable' \
    "$base"/{app,quick-entry,system-integration,rust-bridge,push-fcm}/src/main/java; then
    echo 'Compose may only be used in ui-main' >&2
    exit 1
fi
if grep -En 'implementation.*compose|plugin\.compose|compose *= *true|project\(":ui-main"\)' "$base/quick-entry/build.gradle.kts"; then
    echo 'quick-entry cannot depend on Compose or ui-main' >&2
    exit 1
fi
bridge="$base/rust-bridge/src/main/java/dev/syncclip/Native.kt"
diff -u <(sed -nE 's/.*external fun ([a-zA-Z0-9]+)\(.*/\1/p' "$bridge" | sort) \
        <(grep -oE 'Java_dev_syncclip_Native_[a-zA-Z0-9]+' apps/sc-ffi-android/src/java.rs | sed 's/.*_//' | sort)
if [[ ${REQUIRE_SIGNED:-0} == 1 && $# == 0 ]]; then
    echo 'REQUIRE_SIGNED=1 requires an APK path' >&2
    exit 1
fi
if [[ $# -gt 0 ]]; then
    apk=$1
    so=$(mktemp)
    trap 'rm -f "$so"' EXIT
    unzip -p "$apk" lib/arm64-v8a/libsc_ffi_android.so > "$so"
    diff -u <(sed -nE 's/.*external fun ([a-zA-Z0-9]+)\(.*/\1/p' "$bridge" | sort) \
            <(readelf --dyn-syms -W "$so" | awk '/Java_dev_syncclip_Native_/{print $NF}' | sed 's/.*_//' | sort)
    readelf -lW "$so" | awk '/ LOAD /{seen++; if ($NF!="0x4000" && $NF!="0x10000") bad=1} END{exit (!seen || bad)}'
    tools="${ANDROID_HOME:?}/build-tools/36.0.0"
    "$tools/zipalign" -c -P 16 4 "$apk"
    if [[ ${REQUIRE_SIGNED:-0} == 1 || $apk != *-unsigned.apk ]]; then
        "$tools/apksigner" verify --verbose "$apk"
    fi
fi
