#!/usr/bin/env python3
"""Name the packages in a release that nobody needs anymore. It deletes nothing.

Usage: gh release view TAG --json assets | old-packages.py path/to/repo.toml

Of each package, the release keeps the version in the index and the one before it, because xps
still asks for that one if the last `xps sync` was a while ago. Files that are not a version of
a package in the index, such as repo.toml, are never named.
"""

import json
import re
import sys
import tomllib
from pathlib import Path


def old_packages(packages, assets):
    """Return the names of the files to delete. `assets` is what GitHub says about the files."""
    current = {entry["filename"] for entry in packages.values()}
    versions = {}
    for asset in assets:
        # Neither a version nor a release has a "-", but names do.
        match = re.fullmatch(r"([A-Za-z0-9][\w.+-]*)-[\w.+~]+-[0-9]+-x86_64_v3\.xps", asset["name"])
        if match and match[1] in packages and asset["name"] not in current:
            versions.setdefault(match[1], []).append(asset)
    old = []
    for found in versions.values():
        found.sort(key=lambda asset: asset["createdAt"])
        old += [asset["name"] for asset in found[:-1]]
    return sorted(old)


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: old-packages.py path/to/repo.toml < assets.json")
    packages = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["packages"]
    for name in old_packages(packages, json.load(sys.stdin)["assets"]):
        print(name)


if __name__ == "__main__":
    main()
