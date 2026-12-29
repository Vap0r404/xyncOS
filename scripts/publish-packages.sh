#!/usr/bin/env bash
# Upload packages to a rolling GitHub release and add them to its repo.toml.
#
# Usage: publish-packages.sh package.xps...
#
# Needs TAG, GITHUB_SHA and GH_TOKEN. Runs must not overlap, because each one
# rewrites repo.toml: call this only from jobs in the concurrency group
# publish-x86_64_v3-rolling.
set -euo pipefail

scripts="$(dirname "$0")"

if ! gh release view "$TAG" > /dev/null 2>&1; then
  gh release create "$TAG" --target "$GITHUB_SHA" --latest=false \
    --title "x86_64_v3 rolling packages" \
    --notes "Packages built from main. repo.toml lists the current version of each."
fi

# Check for the index before downloading it, so that a failed download stops the
# job and never replaces the index with an empty one.
assets="$(gh release view "$TAG" --json assets --jq '.assets[].name')"
if grep -qx 'repo\.toml' <<< "$assets"; then
  gh release download "$TAG" --pattern repo.toml --clobber
fi
python3 "$scripts/update-repo-index.py" repo.toml "$@"

# Packages go first, so the index never names a missing file.
gh release upload "$TAG" "$@" --clobber
gh release upload "$TAG" repo.toml --clobber
