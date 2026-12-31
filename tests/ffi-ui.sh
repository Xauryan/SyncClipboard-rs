#!/usr/bin/env bash
set -euo pipefail
build=${1:-target/debug}
dir=$(mktemp -d)
export SC_SERVER_DIR="$dir/server" SC_HOME="$dir/client" SC_LISTEN=127.0.0.1:0
unset SC_ENDPOINT
cc -Wall -Wextra -Werror -Iapps/sc-ffi-ui/include tests/ffi_ui.c -L"$build" \
  -Wl,-rpath,"$(realpath "$build")" -lsc_ffi_ui -o "$dir/c-ui"
"$build/sc-server" >"$dir/invite" &
server=$!
"$build/scd" daemon --mock &
daemon=$!
cleanup() {
  kill "$daemon" "$server" 2>/dev/null || true
  wait "$daemon" "$server" 2>/dev/null || true
  rm -rf "$dir"
}
trap cleanup EXIT
for _ in {1..100}; do
  if [[ -s "$dir/invite" ]] && "$build/scd" status &>/dev/null; then break; fi
  sleep .05
done
"$build/scd" pair "$(head -n 1 "$dir/invite")"
"$build/scd" push ffi-c-smoke
"$build/scd" push different-head
for _ in {1..100}; do
  if "$build/scd" status | grep -q 'event_seq=2 '; then break; fi
  sleep .05
done
id=$("$build/scd" search ffi-c-smoke | python3 -c 'import json,sys;print(json.load(sys.stdin)["rows"][0]["item_id"])')
"$dir/c-ui" "$id"
test "$("$build/scd" pull)" = ffi-c-smoke
echo "C ABI search and activation passed"
