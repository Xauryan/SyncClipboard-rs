#!/usr/bin/env bash
set -euo pipefail
bin=$(realpath "${1:-target/debug}")
tmp=$(mktemp -d)
SC_SERVER_DIR="$tmp/server" SC_LISTEN=127.0.0.1:0 SC_PAIR_CODES=2 "$bin/sc-server" > "$tmp/pairs" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" || true; rm -rf "$tmp"' EXIT
cc -Wall -Wextra -Werror -Iapps/sc-ffi-android/include tests/ffi_android.c -L"$bin" -Wl,-rpath,"$bin" -lsc_ffi_android -o "$tmp/test"
javac -d "$tmp" tests/Native.java
"$tmp/test" "$tmp/c" "$(head -1 "$tmp/pairs")"
printf 'jni bytes' > "$tmp/file"
java -ea -Xcheck:jni -Djava.library.path="$bin" -cp "$tmp" dev.syncclip.Native "$tmp/java" "$(tail -1 "$tmp/pairs")" 7<"$tmp/file"
echo "Android C ABI and JVM JNI passed"
