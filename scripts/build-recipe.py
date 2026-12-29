#!/usr/bin/env python3
"""Build an .xps package from a recipe.

Usage: build-recipe.py [--dry-run] [--output DIR] path/to/xps.toml

An .xps file is a zstd-compressed tar holding METADATA.toml and FILES/, the tree
to install at /. Needs only the Python standard library, bash, GNU tar and zstd, and
bsdtar if the source is an RPM package.
"""

import argparse
import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib
import urllib.request
from pathlib import Path

ARCHITECTURE = "x86_64_v3"

# Allowed keys and their types. Anything else is an error, so that a misspelled
# or unsupported field cannot be ignored silently.
PACKAGE_REQUIRED = {
    "name": str,
    "version": str,
    "release": int,
    "description": str,
    "license": str,
}
# Recipes without a source package files that are already in the repository or
# were built from it. Their steps start in an empty directory.
PACKAGE_OPTIONAL = {"depends": list, "source": str, "sha256": str}
BUILD_REQUIRED = {"steps": list}
BUILD_OPTIONAL = {"depends": list, "cflags": str, "cxxflags": str, "ldflags": str}


class RecipeError(Exception):
    """The recipe or its source is unusable."""


def check_table(recipe, name, required, optional):
    table = recipe.get(name)
    if not isinstance(table, dict):
        raise RecipeError(f"missing [{name}] table")
    if missing := required.keys() - table.keys():
        raise RecipeError(f"[{name}] is missing: {', '.join(sorted(missing))}")
    allowed = required | optional
    if unknown := table.keys() - allowed.keys():
        raise RecipeError(f"[{name}] has unknown keys: {', '.join(sorted(unknown))}")
    for key, value in table.items():
        if type(value) is not allowed[key]:
            raise RecipeError(f"{name}.{key} must be of type {allowed[key].__name__}")
        if isinstance(value, list):
            check_strings(f"{name}.{key}", value)


def check_strings(name, value):
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        raise RecipeError(f"{name} must be a list of strings")


def load_recipe(path):
    """Parse and validate a recipe."""
    with open(path, "rb") as file:
        recipe = tomllib.load(file)
    if unknown := recipe.keys() - {"package", "build", "hooks"}:
        raise RecipeError(f"unknown tables: {', '.join(sorted(unknown))}")
    check_table(recipe, "package", PACKAGE_REQUIRED, PACKAGE_OPTIONAL)
    check_table(recipe, "build", BUILD_REQUIRED, BUILD_OPTIONAL)
    for hook, commands in recipe.setdefault("hooks", {}).items():
        check_strings(f"hooks.{hook}", commands)

    package = recipe["package"]
    # These end up in file names and release asset names.
    for key in ("name", "version"):
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", package[key]):
            raise RecipeError(f"package.{key} has unsupported characters: {package[key]!r}")
    if package["release"] < 1:
        raise RecipeError("package.release must be at least 1")
    if ("source" in package) != ("sha256" in package):
        raise RecipeError("package.source and package.sha256 need each other")
    if "source" in package:
        if not package["source"].startswith("https://"):
            raise RecipeError("package.source must be an https:// URL")
        if not re.fullmatch(r"[0-9a-f]{64}", package["sha256"]):
            raise RecipeError(f"package.sha256 is not a SHA-256: {package['sha256']!r}")
    if not recipe["build"]["steps"]:
        raise RecipeError("build.steps is empty")
    return recipe


def build_script(recipe):
    """Return the bash script for the build steps, which share one shell."""
    return "\n".join(["set -euo pipefail", *recipe["build"]["steps"]]) + "\n"


def build_variables(recipe, recipe_dir, pkgdir):
    build = recipe["build"]
    return {
        "CFLAGS": build.get("cflags", ""),
        "CXXFLAGS": build.get("cxxflags", ""),
        "LDFLAGS": build.get("ldflags", ""),
        "PKGDIR": str(pkgdir),
        "RECIPE_DIR": str(recipe_dir),
        "VERSION": recipe["package"]["version"],
    }


def file_sha256(path):
    with open(path, "rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def fetch_source(package, directory):
    """Download the source tarball into directory and verify its checksum."""
    tarball = directory / package["source"].rsplit("/", 1)[-1]
    request = urllib.request.Request(
        package["source"], headers={"User-Agent": "build-recipe/1.0"}
    )
    with urllib.request.urlopen(request, timeout=60) as response, open(tarball, "wb") as out:
        while chunk := response.read(1 << 20):
            out.write(chunk)
    actual = file_sha256(tarball)
    if actual != package["sha256"]:
        raise RecipeError(
            f"checksum mismatch for {package['source']}\n"
            f"  expected {package['sha256']}\n  actual   {actual}"
        )
    return tarball


def extract(tarball, directory):
    """Unpack the tarball and return the source tree's top directory."""
    directory.mkdir()
    if tarball.suffix == ".txt":
        # A single file. It has no timestamp of its own, so use a fixed one.
        tarball.rename(directory / tarball.name)
        os.utime(directory, (0, 0))
        return directory
    # GNU tar does not read RPM packages.
    tar = "bsdtar" if tarball.suffix == ".rpm" else "tar"
    subprocess.run(
        [tar, "-xf", str(tarball), "-C", str(directory), "--no-same-owner"], check=True
    )
    entries = list(directory.iterdir())
    if len(entries) == 1 and entries[0].is_dir():
        return entries[0]
    return directory


def toml_value(value):
    # JSON strings, integers and arrays of strings are also valid TOML.
    return json.dumps(value, ensure_ascii=False)


def make_metadata(recipe, files_dir):
    """Return METADATA.toml text, with a manifest of everything in files_dir."""
    files, symlinks = {}, {}
    for path in sorted(files_dir.rglob("*")):
        name = path.relative_to(files_dir).as_posix()
        if path.is_symlink():
            symlinks[name] = os.readlink(path)
        elif path.is_file():
            files[name] = file_sha256(path)
        elif not path.is_dir():
            raise RecipeError(f"unsupported file type in package: {name}")
    if not files:
        raise RecipeError("the build steps installed no files into $PKGDIR")

    package = recipe["package"]
    tables = {
        "package": {
            "name": package["name"],
            "version": package["version"],
            "release": package["release"],
            "architecture": ARCHITECTURE,
            "description": package["description"],
            "license": package["license"],
            "depends": package.get("depends", []),
        },
        "hooks": recipe["hooks"],
        "files": files,
        "symlinks": symlinks,
    }
    lines = []
    for table, values in tables.items():
        lines.append(f"[{table}]")
        lines += [f"{toml_value(key)} = {toml_value(value)}" for key, value in values.items()]
        lines.append("")
    text = "\n".join(lines)
    if tomllib.loads(text) != tables:
        raise RecipeError("METADATA.toml does not survive a round trip")
    return text


def pack(staging, output, mtime):
    """Pack METADATA.toml and FILES/, normalized so equal input packs equally."""
    partial = output.with_name(output.name + ".part")
    subprocess.run(
        [
            "tar",
            "--sort=name",
            "--format=posix",
            "--pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime",
            f"--mtime=@{mtime}",
            "--owner=0",
            "--group=0",
            "--numeric-owner",
            "--use-compress-program=zstd -19 -T0",
            "-cf",
            str(partial),
            "-C",
            str(staging),
            "METADATA.toml",
            "FILES",
        ],
        check=True,
    )
    partial.replace(output)


def build(recipe, recipe_dir, output):
    os.umask(0o022)
    with tempfile.TemporaryDirectory(prefix="xps-build-") as tmp:
        work = Path(tmp)
        staging = work / "staging"
        files_dir = staging / "FILES"
        files_dir.mkdir(parents=True)

        if "source" in recipe["package"]:
            print(f"==> Fetching {recipe['package']['source']}", flush=True)
            source = extract(fetch_source(recipe["package"], work), work / "source")
            # The top directory's timestamp comes from the tarball, so it is stable.
            mtime = int(source.stat().st_mtime)
        else:
            source = work / "source"
            source.mkdir()
            mtime = int(os.environ.get("SOURCE_DATE_EPOCH") or source.stat().st_mtime)

        print("==> Building", flush=True)
        variables = build_variables(recipe, recipe_dir, files_dir)
        subprocess.run(
            ["bash", "-x", "-c", build_script(recipe)],
            cwd=source,
            env=os.environ | {"SOURCE_DATE_EPOCH": str(mtime)} | variables,
            stdin=subprocess.DEVNULL,
            check=True,
        )

        print("==> Packing", flush=True)
        (staging / "METADATA.toml").write_text(
            make_metadata(recipe, files_dir), encoding="utf-8"
        )
        output.parent.mkdir(parents=True, exist_ok=True)
        pack(staging, output, mtime)
    print(f"==> Built {output} ({file_sha256(output)})")


def main():
    parser = argparse.ArgumentParser(description="Build an .xps package from a recipe.")
    parser.add_argument("recipe", type=Path, help="path to an xps.toml")
    parser.add_argument("--output", type=Path, default=Path("dist"), metavar="DIR",
                        help="where to put the package (default: dist)")
    parser.add_argument("--dry-run", action="store_true",
                        help="validate the recipe and print the build without running it")
    args = parser.parse_args()

    try:
        recipe = load_recipe(args.recipe)
        package = recipe["package"]
        output = args.output.resolve() / (
            f"{package['name']}-{package['version']}-{package['release']}-{ARCHITECTURE}.xps"
        )
        recipe_dir = args.recipe.resolve().parent
        if args.dry_run:
            script = build_script(recipe)
            subprocess.run(["bash", "-n", "-c", script], check=True)
            print(f"# source: {package.get('source')}\n# sha256: {package.get('sha256')}")
            for key, value in build_variables(recipe, recipe_dir, "/tmp/PKGDIR").items():
                print(f"export {key}={shlex.quote(value)}")
            print(f"{script}# output: {output}")
        else:
            build(recipe, recipe_dir, output)
    except (RecipeError, tomllib.TOMLDecodeError, OSError) as error:
        sys.exit(f"error: {args.recipe}: {error}")
    except subprocess.CalledProcessError as error:
        sys.exit(f"error: {args.recipe}: {error.cmd[0]} exited with status {error.returncode}")


if __name__ == "__main__":
    main()
