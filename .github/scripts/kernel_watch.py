#!/usr/bin/env python3
"""Bump the linux-mainline recipe to the newest final kernel release.

Usage: kernel_watch.py path/to/xps.toml

Picks the kernel.org mainline release, or the newest stable release while
mainline is a release candidate. The tarball's PGP signature is verified before
its SHA-256 is written to the recipe. Writes `changed` and `version` to
$GITHUB_OUTPUT when that is set.
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
import urllib.request
from pathlib import Path

RELEASES_URL = "https://www.kernel.org/releases.json"
TARBALL_URL = "https://cdn.kernel.org/pub/linux/kernel/v{major}.x/linux-{version}.tar"
FINAL_VERSION = re.compile(r"[0-9]+\.[0-9]+(\.[0-9]+)?")

# Release signing keys, listed at https://www.kernel.org/signature.html: primary
# key fingerprint to Web Key Directory URL. Only the fingerprint is trusted. The
# keys are fetched here because gpg's own lookup ignores HTTPS_PROXY.
WKD_URL = "https://kernel.org/.well-known/openpgpkey/hu"
SIGNING_KEYS = {
    "ABAF11C65A2970B130ABE3C479BE3E4300411886": f"{WKD_URL}/pf113mfnx1f3eb1yiwhsipa91xfc7o4x?l=torvalds",
    "647F28654894E3BD457199BE38DBBDC86092693E": f"{WKD_URL}/e3n9xnm94c5apezqnj1pmrfuaoyfm8cf?l=gregkh",
}


def version_key(version):
    """Return (X, Y, Z) for a final version; X.Y counts as X.Y.0."""
    if not FINAL_VERSION.fullmatch(version):
        raise ValueError(f"not a final kernel version: {version!r}")
    parts = [int(part) for part in version.split(".")]
    return tuple(parts + [0] * (3 - len(parts)))


def select_release(data):
    """Return the upstream version to package from releases.json data."""
    for moniker in ("mainline", "stable"):
        final = [
            release["version"]
            for release in data["releases"]
            if release["moniker"] == moniker
            and FINAL_VERSION.fullmatch(release["version"])
        ]
        if final:
            return max(final, key=version_key)
    raise ValueError("releases.json lists no final mainline or stable release")


def tarball_url(version):
    """Return the .tar URL of an upstream version, without .xz or .sign."""
    return TARBALL_URL.format(major=version.split(".")[0], version=version)


def update_recipe(text, version, source, sha256):
    """Return the recipe text with a new version and source, at release 1."""
    for key, value in (
        ("version", f'"{version}"'),
        ("release", "1"),
        ("source", f'"{source}"'),
        ("sha256", f'"{sha256}"'),
    ):
        text, count = re.subn(rf"(?m)^{key} = .*$", f"{key} = {value}", text)
        if count != 1:
            raise ValueError(f"expected one `{key}` line in the recipe, found {count}")
    package = tomllib.loads(text)["package"]
    expected = {"version": version, "release": 1, "source": source, "sha256": sha256}
    if any(package[key] != value for key, value in expected.items()):
        raise ValueError("the recipe did not take the new values")
    return text


def download(url, path):
    """Save url to path and return its SHA-256."""
    digest = hashlib.sha256()
    request = urllib.request.Request(url, headers={"User-Agent": "kernel-watch/1.0"})
    with urllib.request.urlopen(request, timeout=60) as response, open(path, "wb") as out:
        while chunk := response.read(1 << 20):
            digest.update(chunk)
            out.write(chunk)
    return digest.hexdigest()


def signed_by_release_key(status):
    """Check gpg --status-fd output for a valid signature by a pinned key."""
    for line in status.splitlines():
        fields = line.split()
        # The last VALIDSIG field is the primary key's fingerprint.
        if fields[:2] == ["[GNUPG:]", "VALIDSIG"] and fields[-1] in SIGNING_KEYS:
            return True
    return False


def verify_signature(tarball, signature, gnupg_home):
    """Raise unless a pinned key signed the uncompressed tarball."""
    gpg = ["gpg", "--homedir", str(gnupg_home), "--batch"]
    for fingerprint, url in SIGNING_KEYS.items():
        key = gnupg_home / f"{fingerprint}.key"
        download(url, key)
        subprocess.run([*gpg, "--import", str(key)], check=True)
    with subprocess.Popen(["xz", "-dc", str(tarball)], stdout=subprocess.PIPE) as xz:
        result = subprocess.run(
            [*gpg, "--status-fd", "1", "--verify", str(signature), "-"],
            stdin=xz.stdout,
            stdout=subprocess.PIPE,
            text=True,
            check=False,
        )
    if xz.returncode or result.returncode or not signed_by_release_key(result.stdout):
        raise RuntimeError(f"signature verification failed for {tarball.name}")


def fetch_checksum(version):
    """Download and verify a release tarball, and return its SHA-256."""
    url = tarball_url(version)
    with tempfile.TemporaryDirectory() as tmp:
        tarball = Path(tmp, f"linux-{version}.tar.xz")
        signature = Path(tmp, f"linux-{version}.tar.sign")
        gnupg_home = Path(tmp, "gnupg")
        gnupg_home.mkdir(mode=0o700)
        sha256 = download(f"{url}.xz", tarball)
        download(f"{url}.sign", signature)
        verify_signature(tarball, signature, gnupg_home)
    return sha256


def set_outputs(**outputs):
    lines = "".join(f"{key}={value}\n" for key, value in outputs.items())
    print(lines, end="")
    if path := os.environ.get("GITHUB_OUTPUT"):
        with open(path, "a", encoding="utf-8") as out:
            out.write(lines)


def main(recipe):
    text = recipe.read_text(encoding="utf-8")
    package = tomllib.loads(text)["package"]

    with tempfile.TemporaryDirectory() as tmp:
        releases = Path(tmp, "releases.json")
        download(RELEASES_URL, releases)
        upstream = select_release(json.loads(releases.read_text(encoding="utf-8")))

    new, current = version_key(upstream), version_key(package["version"])
    version = ".".join(map(str, new))
    # Never downgrade, for example if kernel.org serves a stale list.
    if new < current or (new == current and package["sha256"] != "pending"):
        print(f"Recipe is at {package['version']}, upstream is at {version}: nothing to do")
        set_outputs(changed="false", version=package["version"])
        return

    source = f"{tarball_url(upstream)}.xz"
    recipe.write_text(
        update_recipe(text, version, source, fetch_checksum(upstream)), encoding="utf-8"
    )
    set_outputs(changed="true", version=version)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: kernel_watch.py path/to/xps.toml")
    main(Path(sys.argv[1]))
