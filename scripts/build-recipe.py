#!/usr/bin/env python3
"""Build an .xps package from a recipe.

Usage: build-recipe.py [--dry-run] [--output DIR] [--packages DIR]
                       [--sources DIR] path/to/xps.toml

An .xps file is a zstd-compressed tar holding METADATA.toml and FILES/, the tree
to install at /. Needs only the Python standard library, bash, GNU tar and zstd, and
bsdtar if the source is an RPM package or a zip file.

Compilers and libraries come from the build host. With --packages, those in `build.depends`
that are recipes outside of recipes/core/ and recipes/devel/ come from the .xps files in DIR
instead, together with what they depend on. They are unpacked into a temporary directory, not installed.
scripts/build-packages.py builds everything in the right order.

A source can be an archive, a single .txt or .ttf file, or a Git repository
(https://….git) with a full `commit`. The latter is for projects that only publish
archives which their server makes on demand, and whose checksum changes. Its sha256 is
the one of the tar that `git archive` makes.

Manual pages in /usr/share/man are compressed with gzip, so recipes just keep them.

With --sources, a source with the right checksum in DIR is used instead of a download.
"""

import argparse
import gzip
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

ARCHITECTURE = "x86_64_v3"
RECIPES = Path(__file__).resolve().parent.parent / "recipes"
# What is in these comes from the build host: the base system, and the tools to build with.
HOST_CATEGORIES = ("core", "devel")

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
PACKAGE_OPTIONAL = {"depends": list, "source": str, "sha256": str, "commit": str}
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
    if package.get("source", "").endswith(".git") != ("commit" in package):
        raise RecipeError("package.commit and a package.source ending in .git need each other")
    if "commit" in package and not re.fullmatch(r"[0-9a-f]{40}", package["commit"]):
        raise RecipeError(f"package.commit is not a full commit ID: {package['commit']!r}")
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


def download(package, tarball):
    """Download the source to the path tarball."""
    if "commit" in package:
        repository = tarball.parent / "repository.git"
        # The settings of the user could change the files.
        environment = os.environ | dict.fromkeys(
            ("GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"), "/dev/null"
        )
        git = ["git", "-C", str(repository)]
        prefix = f"--prefix={tarball.stem}/"
        for command in (
            ["git", "init", "--quiet", "--bare", str(repository)],
            [*git, "fetch", "--quiet", "--depth=1", package["source"], package["commit"]],
            [*git, "archive", "--format=tar", prefix, f"--output={tarball}", package["commit"]],
        ):
            subprocess.run(command, check=True, env=environment)
        return
    request = urllib.request.Request(
        package["source"], headers={"User-Agent": "build-recipe/1.0"}
    )
    with urllib.request.urlopen(request, timeout=60) as response, open(tarball, "wb") as out:
        while chunk := response.read(1 << 20):
            out.write(chunk)


# The server of GNU is not always reachable. This one redirects to a mirror nearby. What it
# sends has to match the checksum in the recipe too.
GNU_SERVER, GNU_MIRRORS = "https://ftp.gnu.org/gnu/", "https://ftpmirror.gnu.org/gnu/"


def download_with_retries(package, tarball):
    """Download the source, and try again if the network or the server fails for a moment."""
    source = package["source"]
    for attempt, delay in enumerate((5, 20, 60, None)):
        mirror = attempt % 2 == 1 and source.startswith(GNU_SERVER)
        if mirror:
            package = package | {"source": source.replace(GNU_SERVER, GNU_MIRRORS, 1)}
        else:
            package = package | {"source": source}
        try:
            return download(package, tarball)
        except (OSError, subprocess.CalledProcessError) as error:
            missing = isinstance(error, urllib.error.HTTPError) and error.code in (403, 404, 410)
            if delay is None or (missing and not mirror):
                raise
            print(f"    {error}: trying again in {delay} s", file=sys.stderr, flush=True)
            time.sleep(delay)


def fetch_source(package, directory, sources):
    """Download the source tarball into directory and verify its checksum."""
    name = package["source"].rsplit("/", 1)[-1]
    if "commit" in package:
        name = f"{package['name']}-{package['version']}.tar"
    tarball = directory / name
    if sources and (local := sources / tarball.name).is_file():
        shutil.copyfile(local, tarball)
        if file_sha256(tarball) == package["sha256"]:
            print(f"    found {local}", flush=True)
            return tarball
    download_with_retries(package, tarball)
    actual = file_sha256(tarball)
    if actual != package["sha256"]:
        raise RecipeError(
            f"checksum mismatch for {package['source']}\n"
            f"  expected {package['sha256']}\n  actual   {actual}"
        )
    return tarball


# 1980-01-01, the first date that a zip file can have.
OLDEST_DATE = 315532800


def extract(tarball, directory):
    """Unpack the tarball and return the source tree's top directory."""
    directory.mkdir()
    if tarball.suffix in (".txt", ".ttf"):
        # A single file. It has no timestamp of its own, so use a fixed one.
        tarball.rename(directory / tarball.name)
        os.utime(directory, (0, 0))
        return directory
    # GNU tar does not read these.
    tar = "bsdtar" if tarball.suffix in (".rpm", ".zip") else "tar"
    subprocess.run(
        [tar, "-xf", str(tarball), "-C", str(directory), "--no-same-owner"], check=True
    )
    entries = list(directory.iterdir())
    if len(entries) == 1 and entries[0].is_dir():
        return entries[0]
    return directory


def find_recipe(name):
    """Return the path of a recipe, or None if there is none with this name."""
    return next(RECIPES.glob(f"*/{name}/xps.toml"), None)


def needed_packages(recipe):
    """Return the recipes that a build needs from --packages, not from the build host."""
    needed, queue = {}, list(recipe["build"].get("depends", []))
    while queue:
        name = queue.pop()
        path = find_recipe(name)
        if name in needed or path is None or path.parent.parent.name in HOST_CATEGORIES:
            continue
        needed[name] = load_recipe(path)
        queue += needed[name]["package"].get("depends", [])
    return dict(sorted(needed.items()))


def package_filename(package):
    return f"{package['name']}-{package['version']}-{package['release']}-{ARCHITECTURE}.xps"


def unpack_packages(needed, packages, sysroot):
    """Unpack the packages into sysroot, and make their files find each other there."""
    sysroot.mkdir()
    for name, recipe in needed.items():
        archive = packages / package_filename(recipe["package"])
        if not archive.is_file():
            raise RecipeError(f"the build needs {name}, but there is no {archive}")
        subprocess.run(
            ["tar", "--zstd", "-xf", str(archive), "-C", str(sysroot), "--strip-components=1"]
            + ["--no-same-owner", "FILES"],
            check=True,
        )
    for file in sysroot.glob("usr/*/pkgconfig/*.pc"):
        text = file.read_text(encoding="utf-8")
        file.write_text(re.sub(r"(?<![\w}/.])/usr(?![\w-])", f"{sysroot}/usr", text))


def sysroot_variables(sysroot):
    """Return variables that make compilers and build tools look into sysroot first."""
    usr = sysroot / "usr"
    paths = {
        "PATH": [usr / "bin"],
        "PKG_CONFIG_PATH": [usr / "lib/pkgconfig", usr / "share/pkgconfig"],
        "CMAKE_PREFIX_PATH": [usr],
        "ACLOCAL_PATH": [usr / "share/aclocal"],
        "C_INCLUDE_PATH": [usr / "include"],
        "CPLUS_INCLUDE_PATH": [usr / "include"],
        "LIBRARY_PATH": [usr / "lib"],
        # Also for the linker, which looks here for the libraries of libraries.
        "LD_LIBRARY_PATH": [usr / "lib"],
        "XDG_DATA_DIRS": [usr / "share", "/usr/local/share", "/usr/share"],
    }
    return {
        name: os.pathsep.join([*map(str, value), *filter(None, [os.environ.get(name)])])
        for name, value in paths.items()
    }


# What a build sees of the environment: where the tools are, and how to reach the network.
# Makefiles use variables such as RELEASE or CC, so others could change the package. xps build
# does the same.
KEPT_VARIABLES = {
    *("PATH", "HOME", "TMPDIR", "TERM", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"),
    *("ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"),
    *("all_proxy", "https_proxy", "http_proxy", "no_proxy"),
    *("SSL_CERT_FILE", "GIT_SSL_CAINFO", "CARGO_HTTP_CAINFO"),
}


def clean_environment():
    kept = {name: value for name, value in os.environ.items() if name in KEPT_VARIABLES}
    return kept | {"LC_ALL": "C.UTF-8", "TZ": "UTC"}


def check_paths(files_dir, directory):
    """Fail if a packaged file refers to the temporary build directory."""
    for path in sorted(files_dir.rglob("*")):
        if path.is_symlink():
            found = str(directory) in os.readlink(path)
        else:
            found = path.is_file() and os.fsencode(directory) in path.read_bytes()
        if found:
            raise RecipeError(f"{path.relative_to(files_dir)} has a path in the build directory")


def compress_manuals(files_dir):
    """Compress the manual pages with gzip, and keep the links between them."""
    manuals = files_dir / "usr/share/man"
    compressed = {}  # By inode, because some pages are hard links to each other.
    for path in sorted(manuals.rglob("*")):
        if path.is_dir() or path.suffix == ".gz":
            continue
        new = path.with_name(path.name + ".gz")
        if path.is_symlink():
            target = os.readlink(path)
            new.symlink_to(target if target.endswith(".gz") else target + ".gz")
        elif first := compressed.get(path.stat().st_ino):
            os.link(first, new)
        else:
            # No timestamp, so that equal pages pack equally.
            new.write_bytes(gzip.compress(path.read_bytes(), mtime=0))
            new.chmod(0o644)
            if path.stat().st_nlink > 1:
                compressed[path.stat().st_ino] = new
        path.unlink()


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


def build(recipe, recipe_dir, output, packages, sources):
    os.umask(0o022)
    with tempfile.TemporaryDirectory(prefix="xps-build-") as tmp:
        work = Path(tmp)
        staging = work / "staging"
        files_dir = staging / "FILES"
        files_dir.mkdir(parents=True)

        if "source" in recipe["package"]:
            print(f"==> Fetching {recipe['package']['source']}", flush=True)
            source = extract(fetch_source(recipe["package"], work, sources), work / "source")
            # The top directory's timestamp comes from the tarball, so it is stable.
            # gzip and zip cannot store 1970, the date of sources without one.
            mtime = max(int(source.stat().st_mtime), OLDEST_DATE)
        else:
            source = work / "source"
            source.mkdir()
            mtime = int(os.environ.get("SOURCE_DATE_EPOCH") or source.stat().st_mtime)

        print("==> Building", flush=True)
        variables = build_variables(recipe, recipe_dir, files_dir)
        if packages:
            sysroot = work / "sysroot"
            unpack_packages(needed_packages(recipe), packages, sysroot)
            variables |= sysroot_variables(sysroot)
            # Headers can put their own path into a program, for messages.
            for name in ("CFLAGS", "CXXFLAGS"):
                variables[name] += f" -ffile-prefix-map={sysroot}="
        subprocess.run(
            ["bash", "-x", "-c", build_script(recipe)],
            cwd=source,
            env=clean_environment() | {"SOURCE_DATE_EPOCH": str(mtime)} | variables,
            stdin=subprocess.DEVNULL,
            check=True,
        )

        if packages:
            check_paths(files_dir, sysroot)
        compress_manuals(files_dir)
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
    parser.add_argument("--packages", type=Path, metavar="DIR",
                        help="build against the packages in this directory")
    parser.add_argument("--sources", type=Path, metavar="DIR",
                        help="look for downloaded sources here first")
    parser.add_argument("--dry-run", action="store_true",
                        help="validate the recipe and print the build without running it")
    args = parser.parse_args()

    try:
        recipe = load_recipe(args.recipe)
        package = recipe["package"]
        output = args.output.resolve() / package_filename(package)
        packages = args.packages and args.packages.resolve()
        needed = list(needed_packages(recipe))
        if needed and not packages and not args.dry_run:
            raise RecipeError(f"needs --packages with: {', '.join(needed)}")
        recipe_dir = args.recipe.resolve().parent
        if args.dry_run:
            script = build_script(recipe)
            subprocess.run(["bash", "-n", "-c", script], check=True)
            print(f"# source: {package.get('source')} {package.get('commit', '')}")
            print(f"# sha256: {package.get('sha256')}")
            for key, value in build_variables(recipe, recipe_dir, "/tmp/PKGDIR").items():
                print(f"export {key}={shlex.quote(value)}")
            print(f"# packages: {' '.join(needed)}")
            print(f"{script}# output: {output}")
        else:
            build(recipe, recipe_dir, output, packages, args.sources)
    except (RecipeError, tomllib.TOMLDecodeError, OSError) as error:
        sys.exit(f"error: {args.recipe}: {error}")
    except subprocess.CalledProcessError as error:
        sys.exit(f"error: {args.recipe}: {error.cmd[0]} exited with status {error.returncode}")


if __name__ == "__main__":
    main()
