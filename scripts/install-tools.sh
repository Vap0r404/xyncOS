#!/usr/bin/env bash
# Install Ubuntu packages on a runner of GitHub, for the workflows.
#
# Usage: scripts/install-tools.sh [--dry-run] [--build] PACKAGE...
#   --build   also install everything in build-dependencies.txt
#
# The server of GitHub's runners sometimes sends 100 KB/s. Downloads that take too long are
# continued from Ubuntu's own server. apt checks the signatures in both cases.
set -euo pipefail

dependencies=$(dirname "$0")/build-dependencies.txt
mirrors=/etc/apt/apt-mirrors.txt
[ -r "$dependencies" ] || { echo "error: cannot read $dependencies" >&2; exit 1; }
dry_run=false
packages=()
for argument; do
  case $argument in
    --dry-run) dry_run=true ;;
    --build) mapfile -t -O "${#packages[@]}" packages < <(grep -v '^#' "$dependencies" | xargs -n 1) ;;
    -*) echo "error: unknown option: $argument" >&2; exit 2 ;;
    *) packages+=("$argument") ;;
  esac
done
[ "${#packages[@]}" -gt 0 ] || { echo "error: no packages given" >&2; exit 2; }

run() {
  if $dry_run; then
    printf '%q ' "$@"
    echo
  else
    "$@"
  fi
}

# Nothing is installed yet, so this can be stopped at any time.
download() {
  run sudo timeout --kill-after=10 "$1" apt-get update &&
    run sudo timeout --kill-after=10 "$1" \
      apt-get install -y --no-install-recommends --download-only "${packages[@]}"
}

if ! download 240; then
  echo "The download failed or was too slow, trying Ubuntu's own server" >&2
  if [ -e "$mirrors" ]; then
    run sudo sed -i '/azure\.archive\.ubuntu\.com/d' "$mirrors"
  fi
  download 600
fi
run sudo apt-get install -y --no-install-recommends "${packages[@]}"
