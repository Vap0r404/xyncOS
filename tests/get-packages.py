#!/usr/bin/env python3
"""Collect the packages for a test image in a directory with a repo.toml and xps.

Usage: get-packages.py [--dry-run] --release URL --output DIR NAME...

Each NAME is a recipe in recipes/core/, or xcellent, which is always packaged from the
binary in its target directory, so compile that first. Of the others, a package whose
version and release match the recipe is downloaded from the release, and any other one is
built from its recipe. So increase the recipe's `release` with every change, or the change
is not tested.
"""

import argparse
import hashlib
import subprocess
import sys
import tomllib
import urllib.request
from pathlib import Path

REPOSITORY = Path(__file__).resolve().parent.parent


def download(url):
    request = urllib.request.Request(url, headers={"User-Agent": "get-packages/1.0"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("names", nargs="+", metavar="NAME")
    parser.add_argument("--release", required=True, metavar="URL")
    parser.add_argument("--output", required=True, type=Path, metavar="DIR")
    parser.add_argument("--dry-run", action="store_true")
    arguments = parser.parse_args()

    index = download(f"{arguments.release}/repo.toml")
    published = tomllib.loads(index.decode())["packages"]
    wanted, builds = [], []
    for name in arguments.names:
        if name == "xcellent":
            builds.append(REPOSITORY / name / "xps.toml")
            print(f"package {name}")
            continue
        recipe = REPOSITORY / "recipes/core" / name / "xps.toml"
        package = tomllib.loads(recipe.read_text(encoding="utf-8"))["package"]
        entry = published.get(name)
        version = (package["version"], package["release"])
        if entry and (entry["version"], entry["release"]) == version:
            wanted.append(entry)
            print(f"download {entry['filename']}")
        else:
            builds.append(recipe)
            print(f"build {name} {version[0]}-{version[1]}")
    # The package manager is always the published one. Its own workflow tests changes.
    wanted.append(published["xps"])
    if arguments.dry_run:
        return
    sys.stdout.flush()

    arguments.output.mkdir(parents=True, exist_ok=True)
    for entry in wanted:
        data = download(f"{arguments.release}/{entry['filename']}")
        if hashlib.sha256(data).hexdigest() != entry["sha256"]:
            sys.exit(f"error: checksum mismatch for {entry['filename']}")
        (arguments.output / entry["filename"]).write_bytes(data)
    xps = arguments.output / "xps"
    xps.write_bytes(download(f"{arguments.release}/xps"))
    xps.chmod(0o755)
    build = [sys.executable, REPOSITORY / "scripts/build-recipe.py", "--output", arguments.output]
    for recipe in builds:
        subprocess.run([*build, recipe], check=True)
    # Not the published index, which has packages that are not in this directory.
    subprocess.run(
        [sys.executable, REPOSITORY / "scripts/update-repo-index.py"]
        + [arguments.output / "repo.toml", *sorted(arguments.output.glob("*.xps"))],
        check=True,
    )


if __name__ == "__main__":
    main()
