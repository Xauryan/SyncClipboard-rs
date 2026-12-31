#!/usr/bin/env bash
set -euo pipefail
gradle -p platform/android :quick-entry:verifyNoCompose :quick-entry:testDebugUnitTest \
    :ui-main:testDebugUnitTest :app:assembleRelease
