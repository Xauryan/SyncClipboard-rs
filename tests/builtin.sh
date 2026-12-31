#!/usr/bin/env bash
# Run after building scd and sc-server together. No external clipboard.
set -euo pipefail
bin=${1:-target/debug}
tmp=$(mktemp -d)
export SC_HOME="$tmp/home" SC_LISTEN="127.0.0.1:0"
unset SC_ENDPOINT
"$bin/scd" daemon --mock --builtin-server > "$tmp/invite" &
pid=$!
cleanup() {
    "$bin/scd" stop >/dev/null 2>&1 || true
    wait "$pid" || true
    rm -rf "$tmp"
}
trap cleanup EXIT
wait_for() {
    for i in {1..200}; do
        if "$@"; then return; fi
        sleep .05
    done
    echo "Timeout waiting for $1" >&2
    exit 1
}
wait_for test -s "$tmp/invite"
child=$(pgrep -P "$pid" -x sc-server)
kill -KILL "$child"
restarted() { [[ $(wc -l < "$tmp/invite") == 2 ]]; }
wait_for restarted
child=$(pgrep -P "$pid" -x sc-server)
"$bin/scd" pair "$(tail -1 "$tmp/invite")"
online() { "$bin/scd" status | grep -q "online .*event_seq=$1 .*pending=0"; }
wait_for online 0
mkdir -p "$tmp/src/sub"
printf "immutable payload" > "$tmp/src/sub/data"
"$bin/scd" push-dir "$tmp/src"
wait_for online 1
"$bin/scd" pull-dir "$tmp/dst"
cmp "$tmp/src/sub/data" "$tmp/dst/sub/data"
src=$(find "$SC_HOME/client/cas/blobs" -type f -size 17c)
dst=$(find "$SC_HOME/server/cas/blobs" -type f -size 17c)
cmp "$src" "$dst"
if ! [[ "$src" -ef "$dst" ]]; then
    filefrag -v "$dst" | grep -q shared
fi
"$bin/scd" stop
wait "$pid"
! kill -0 "$child" 2>/dev/null
echo "server restart, directory sync, shared storage and reap passed"
