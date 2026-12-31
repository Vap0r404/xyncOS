#!/usr/bin/env python3
"""Check the signature of a package index, as `xps sync` does.

Usage: published_index.py DIR

DIR has repo.toml and repo.toml.sig. Other scripts import this one, to use the index of a
release. Needs OpenSSL and the Python standard library.
"""

import hashlib
import re
import subprocess
import sys
import tempfile
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

KEYS = Path(__file__).resolve().parent.parent / "xps/keys/xyncos-rolling.pub"
# The last index from before indexes were signed. Only this one is accepted without a
# signature, so deleting repo.toml.sig from the release does not get around the check.
UNSIGNED = "0699bc946793a4b7661f512374cb1b81bca67dd476265896fa8166a4f41480f3"
# An Ed25519 public key in DER is this and the 32 bytes of the key.
DER = bytes.fromhex("302a300506032b6570032100")


class Untrusted(Exception):
    """The index is not signed with the key of xyncOS."""


def is_signed(data, signature, key):
    with tempfile.TemporaryDirectory() as temporary:
        files = {"data": data, "signature": signature, "key": DER + key}
        for name, content in files.items():
            Path(temporary, name).write_bytes(content)
        result = subprocess.run(
            ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER"]
            + ["-inkey", "key", "-sigfile", "signature", "-in", "data"],
            cwd=temporary,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    return result.returncode == 0


def check(data, signatures):
    """Check the bytes of an index. `signatures` is the text of repo.toml.sig, or None."""
    if signatures is None:
        if hashlib.sha256(data).hexdigest() != UNSIGNED:
            raise Untrusted("repo.toml has no signature")
        return
    keys = re.findall(r"^xps-public:([0-9a-f]{64})$", KEYS.read_text(encoding="utf-8"), re.M)
    found = re.findall(r"^xps-signature:([0-9a-f]{128})$", signatures, re.M)
    if not any(is_signed(data, bytes.fromhex(s), bytes.fromhex(k)) for s in found for k in keys):
        raise Untrusted("the signature of repo.toml does not match")


def download(url):
    request = urllib.request.Request(url, headers={"User-Agent": "xyncos-scripts/1.0"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def load(release):
    """Download the index of a release, check it, and return its packages."""
    data = download(f"{release}/repo.toml")
    try:
        signatures = download(f"{release}/repo.toml.sig").decode()
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
        signatures = None
    try:
        check(data, signatures)
    except Untrusted as error:
        sys.exit(f"error: {release}: {error}")
    return tomllib.loads(data.decode())["packages"]


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: published_index.py DIR")
    signature = Path(sys.argv[1], "repo.toml.sig")
    try:
        check(
            Path(sys.argv[1], "repo.toml").read_bytes(),
            signature.read_text(encoding="utf-8") if signature.exists() else None,
        )
    except Untrusted as error:
        sys.exit(f"error: {error}")


if __name__ == "__main__":
    main()
