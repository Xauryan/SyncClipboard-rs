#!/usr/bin/env bash
set -euo pipefail
gradle -p platform/android :quick-entry:verifyNoCompose :push-fcm:verifyIsolation \
    :quick-entry:testDebugUnitTest :rust-bridge:testDebugUnitTest \
    :push-fcm:testDebugUnitTest :ui-main:testDebugUnitTest :app:assembleRelease
