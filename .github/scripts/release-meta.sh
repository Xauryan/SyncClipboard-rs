#!/usr/bin/env bash
set -euo pipefail
commit=$(git rev-parse HEAD)
commit=${commit%$'\r'}
if [[ $commit != "${GITHUB_SHA:?}" ]]; then
    echo "Checkout does not match the release commit" >&2
    exit 1
fi
cd target
asset=$1
target=${asset#syncclipboard-}
if [[ ${RUNNER_OS:-} == macOS ]]; then
    digest=$(shasum -a 256 "$asset" | awk '{print $1}')
else
    digest=$(sha256sum "$asset" | awk '{print $1}')
fi
printf '%s %s  %s\n' "$commit" "$digest" "$asset" > "${target%%.*}.meta"
