#!/usr/bin/env python3
"""Build packages that depend on each other, in the right order.

Usage: build-packages.py [--dry-run] [--release URL] [--sources DIR] --output DIR NAME...

Each NAME is a recipe in recipes/. What a build needs from recipes outside of
recipes/core/ is built first. A package with the version and release of its recipe that is
already in DIR is kept, and one that is in the release at URL is downloaded. So increase
`release` in a recipe with every change. --sources is passed on to build-recipe.py. Everything ends up in DIR.
"""

import argparse
import hashlib
import importlib.util
import os
import subprocess
import sys
import time
import tomllib
import urllib.request
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "build-recipe.py"
specification = importlib.util.spec_from_file_location("build_recipe", SCRIPT)
recipes = importlib.util.module_from_spec(specification)
specification.loader.exec_module(recipes)


def download(url):
    request = urllib.request.Request(url, headers={"User-Agent": "build-packages/1.0"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def build_order(names):
    """Return the recipes to build by name, each one after what it needs."""
    order, active = {}, []

    def visit(name):
        if name in order:
            return
        if name in active:
            raise recipes.RecipeError(f"circular build: {' -> '.join([*active, name])}")
        path = recipes.find_recipe(name)
        if path is None:
            raise recipes.RecipeError(f"no recipe for {name}")
        recipe = recipes.load_recipe(path)
        active.append(name)
        for needed in recipes.needed_packages(recipe):
            visit(needed)
        active.pop()
        order[name] = (path, recipe["package"])

    for name in names:
        visit(name)
    return order


def main():
    parser = argparse.ArgumentParser(description="Build packages that depend on each other.")
    parser.add_argument("names", nargs="+", metavar="NAME")
    parser.add_argument("--output", required=True, type=Path, metavar="DIR")
    parser.add_argument("--release", metavar="URL", help="download what is published here")
    parser.add_argument("--sources", type=Path, metavar="DIR")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()

    try:
        order = build_order(args.names)
    except recipes.RecipeError as error:
        sys.exit(f"error: {error}")
    published = {}
    if args.release:
        published = tomllib.loads(download(f"{args.release}/repo.toml").decode())["packages"]

    for name, (path, package) in order.items():
        filename = recipes.package_filename(package)
        output = args.output / filename
        entry = published.get(name, {})
        if output.is_file():
            print(f"==> have {filename}", flush=True)
        elif (entry.get("version"), entry.get("release")) == (
            package["version"],
            package["release"],
        ):
            print(f"==> download {filename}", flush=True)
            if not args.dry_run:
                data = download(f"{args.release}/{entry['filename']}")
                if hashlib.sha256(data).hexdigest() != entry["sha256"]:
                    sys.exit(f"error: checksum mismatch for {filename}")
                args.output.mkdir(parents=True, exist_ok=True)
                output.write_bytes(data)
        else:
            print(f"==> build {filename}", flush=True)
            if not args.dry_run:
                started = time.monotonic()
                command = [sys.executable, SCRIPT, "--output", args.output]
                command += ["--packages", args.output, path]
                if args.sources:
                    command += ["--sources", args.sources]
                if log := os.environ.get("BUILD_LOGS"):
                    with open(Path(log, f"{name}.log"), "wb") as file:
                        result = subprocess.run(command, stdout=file, stderr=file)
                else:
                    result = subprocess.run(command)
                if result.returncode:
                    sys.exit(f"error: cannot build {name}")
                print(f"==> built {filename} in {time.monotonic() - started:.0f} s", flush=True)


if __name__ == "__main__":
    main()
