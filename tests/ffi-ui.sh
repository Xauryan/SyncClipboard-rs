#!/usr/bin/env bash
set -euo pipefail
build=${1:-target/debug}
dir=$(mktemp -d)
export SC_SERVER_DIR="$dir/server" SC_HOME="$dir/client" SC_LISTEN=127.0.0.1:0
unset SC_ENDPOINT
cc -Wall -Wextra -Werror -Iapps/sc-ffi-ui/include tests/ffi_ui.c -L"$build" \
  -Wl,-rpath,"$(realpath "$build")" -lsc_ffi_ui -o "$dir/c-ui"
cc -Wall -Wextra -Werror -Iapps/sc-ffi-ui/include -x c - -L"$build" \
  -Wl,-rpath,"$(realpath "$build")" -lsc_ffi_ui -o "$dir/control" <<'C'
#include "sc_ffi_ui.h"
#include <stdlib.h>
#include <string.h>
static bool check(const char *home, const char *request, const char *part) {
    char *reply = sc_ui_control(home, request);
    bool ok = reply && strstr(reply, part);
    sc_ui_free(reply);
    return ok;
}
int main(void) {
    return check(NULL, "\"Ping\"", "{\"response\":\"Ok\",\"qr\":null}") &&
           check(getenv("SC_HOME"), "\"Runtime\"", "\"state\":\"PlainReady\"") &&
           check(NULL, "{\"IssueInvitation\":{\"endpoint\":\"\"}}", "\"qr\":{\"width\":") &&
           check(NULL, "{", "\"error\":") &&
           check(NULL, NULL, "\"error\":") &&
           check(NULL, "\"\xff\"", "\"error\":") &&
           check(NULL, "\"LockVault\"", "\"error\":") ? EXIT_SUCCESS : EXIT_FAILURE;
}
C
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
"$dir/control"
"$dir/c-ui" "$id"
test "$("$build/scd" pull)" = ffi-c-smoke
echo "C ABI control, QR, errors, search and activation passed"
