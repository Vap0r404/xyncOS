#!/usr/bin/env bash
# Test the EFI stub of xync-boot on the build host, with GCC's address and undefined
# behavior sanitizers. Needs only gcc.
set -euo pipefail

here="$(dirname "${BASH_SOURCE[0]}")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
gcc -std=gnu11 -g -O1 -Wall -Wextra -fshort-wchar -fsanitize=address,undefined \
  -fno-sanitize-recover=all -DSTUB_VERSION='"test"' -o "$work/test" "$here/test.c"
"$work/test" "$@"
