#!/usr/bin/env python3
"""Collect the packages for a test image in a directory with a repo.toml and xps.

Usage: get-packages.py [--dry-run] [--with-depends] --release URL --output DIR NAME...

Each NAME is a recipe in recipes/, or xcellent, which is always packaged from the
binary in its target directory, so compile that first. Of the others, a package whose
version and release match the recipe is downloaded from the release, and any other one is
built from its recipe. So increase the recipe's `release` with every change, or the change
is not tested. A package that is already in DIR is kept.

With --with-depends, also collects the packages that they depend on.
"""

import argparse
import hashlib
import importlib.util
import subprocess
import sys
import tomllib
import urllib.request
from pathlib import Path

REPOSITORY = Path(__file__).resolve().parent.parent
SCRIPT = REPOSITORY / "scripts/build-recipe.py"
specification = importlib.util.spec_from_file_location("build_recipe", SCRIPT)
recipes = importlib.util.module_from_spec(specification)
specification.loader.exec_module(recipes)


def download(url):
    request = urllib.request.Request(url, headers={"User-Agent": "get-packages/1.0"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def with_depends(names):
    """Return the names, and those of all packages they depend on."""
    found, queue = [], list(names)
    while queue:
        name = queue.pop(0)
        path = recipes.find_recipe(name)
        if name in found or name == "xps":
            continue
        if path is None:
            sys.exit(f"error: no recipe for {name}")
        found.append(name)
        queue += recipes.load_recipe(path)["package"].get("depends", [])
    return found


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("names", nargs="+", metavar="NAME")
    parser.add_argument("--release", required=True, metavar="URL")
    parser.add_argument("--output", required=True, type=Path, metavar="DIR")
    parser.add_argument("--with-depends", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    arguments = parser.parse_args()

    index = download(f"{arguments.release}/repo.toml")
    published = tomllib.loads(index.decode())["packages"]
    wanted, builds, desktop = [], [], []
    names = with_depends(arguments.names) if arguments.with_depends else arguments.names
    for name in names:
        if name == "xcellent":
            builds.append(REPOSITORY / name / "xps.toml")
            print(f"package {name}")
            continue
        recipe = recipes.find_recipe(name)
        if recipe is None:
            sys.exit(f"error: no recipe for {name}")
        package = tomllib.loads(recipe.read_text(encoding="utf-8"))["package"]
        if (arguments.output / recipes.package_filename(package)).is_file():
            print(f"have {name}")
            continue
        entry = published.get(name)
        version = (package["version"], package["release"])
        if entry and (entry["version"], entry["release"]) == version:
            wanted.append(entry)
            print(f"download {entry['filename']}")
        else:
            if recipe.parent.parent.name == "core":
                builds.append(recipe)
            else:
                desktop.append(name)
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
    build = [sys.executable, SCRIPT, "--output", arguments.output]
    for recipe in builds:
        subprocess.run([*build, recipe], check=True)
    if desktop:
        subprocess.run(
            [sys.executable, REPOSITORY / "scripts/build-packages.py"]
            + ["--release", arguments.release, "--output", arguments.output, *desktop],
            check=True,
        )
    # Not the published index, which has packages that are not in this directory.
    subprocess.run(
        [sys.executable, REPOSITORY / "scripts/update-repo-index.py"]
        + [arguments.output / "repo.toml", *sorted(arguments.output.glob("*.xps"))],
        check=True,
    )


if __name__ == "__main__":
    main()
