#!/usr/bin/env bash
set -euo pipefail
export MACOSX_DEPLOYMENT_TARGET=13.0
swiftc -frontend -parse platform/macos/Sources/SyncClipboard/*.swift
cargo test --locked -p sc-model -p sc-protocol -p sc-storage -p sc-ipc -p sc-core -p sc-ui-core -p sc-worker
