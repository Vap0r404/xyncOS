#!/usr/bin/env bash
# Upload packages to a rolling GitHub release, and add them to its signed repo.toml. Then delete
# the versions that nobody needs anymore.
#
# Usage: publish-packages.sh XPS package.xps...
#
# XPS is the xps program to sign with. Build it from this repository: a downloaded one could
# steal the key.
#
# Needs TAG, GITHUB_SHA, GH_TOKEN, and the secret key in XYNC_REPO_SIGNING_KEY. Without the
# key, nothing is published, because xps refuses an index that is not signed.
#
# Runs must not overlap, because each one rewrites repo.toml: call this only from jobs in the
# concurrency group publish-x86_64_v3-rolling.
set -euo pipefail

scripts="$(dirname "$0")"
xps="$(realpath "$1")"
shift

if [ -z "${XYNC_REPO_SIGNING_KEY:-}" ]; then
  echo "::warning::Nothing was published: the secret XYNC_REPO_SIGNING_KEY is not set"
  exit 0
fi
# Keep the key from all other programs that run here.
export -n XYNC_REPO_SIGNING_KEY
sign() {
  XYNC_REPO_SIGNING_KEY="$XYNC_REPO_SIGNING_KEY" "$xps" sign "$1" --key-env XYNC_REPO_SIGNING_KEY
}

if ! gh release view "$TAG" > /dev/null 2>&1; then
  gh release create "$TAG" --target "$GITHUB_SHA" --latest=false \
    --title "Packages for xps" --notes "Packages of xyncOS."
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
index="$work/index"
mkdir "$index"

# Check for the index before downloading it, so that a failed download stops the
# job and never replaces the index with an empty one.
assets="$(gh release view "$TAG" --json assets --jq '.assets[].name')"
: > "$work/old.sig"
if grep -qx 'repo\.toml' <<< "$assets"; then
  gh release download "$TAG" --pattern repo.toml --dir "$index"
  if grep -qx 'repo\.toml\.sig' <<< "$assets"; then
    gh release download "$TAG" --pattern repo.toml.sig --dir "$index"
  fi
  # Never sign what somebody else may have put there.
  python3 "$scripts/published_index.py" "$index"
  sign "$index/repo.toml"
  mv "$index/repo.toml.sig" "$work/old.sig"
fi
python3 "$scripts/update-repo-index.py" "$index/repo.toml" "$@"
sign "$index/repo.toml"

# Try it like a user, with the key that is built into xps. This fails if the secret is
# another key.
mkdir -p "$work/root/etc/xps"
printf 'repository = "file://%s"\n' "$index" > "$work/root/etc/xps/xps.conf"
"$xps" --root "$work/root" sync

# The two files cannot be replaced at the same moment. So the new signature file also has the
# signature of the old index, which makes both valid until repo.toml is there.
cat "$work/old.sig" >> "$index/repo.toml.sig"

# Packages go first, so the index never names a missing file.
gh release upload "$TAG" "$@" --clobber
gh release upload "$TAG" "$index/repo.toml.sig" --clobber
gh release upload "$TAG" "$index/repo.toml" --clobber

# Everything is published now. If one of these fails, the next run does it.
tidy() {
  gh release edit "$TAG" --latest=false --title "Packages for xps" \
    --notes-file "$scripts/release-notes/packages.md"
  gh release view "$TAG" --json assets > "$work/assets.json"
  python3 "$scripts/old-packages.py" "$index/repo.toml" < "$work/assets.json" > "$work/old"
  while IFS= read -r name; do
    echo "Deleting $name"
    gh release delete-asset "$TAG" "$name" --yes < /dev/null
  done < "$work/old"
}
# In a shell of its own, because `set -e` does not work in a function after `if` or `||`.
set +e
(
  set -e
  tidy
)
tidied=$?
set -e
[ "$tidied" = 0 ] || echo "::warning::The release was not tidied up"
