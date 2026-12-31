#!/usr/bin/env python3
"""Check that packages declare every library they need as a dependency.

Usage: check-packages.py DIR [NAME...]

DIR has .xps packages, and must include what they depend on. All packages are checked if
no NAME is given. A library must be in the package itself or in one that it depends on,
also indirectly: the build host may have others, which are missing on xyncOS.
"""

import argparse
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path


def read_package(archive, directory):
    """Return the metadata, the libraries by name, and what each ELF file needs."""
    subprocess.run(
        ["tar", "--zstd", "-xf", archive, "-C", directory, "--no-same-owner"], check=True
    )
    text = (directory / "METADATA.toml").read_text(encoding="utf-8")
    metadata = tomllib.loads(text)["package"]
    libraries, needs = set(), {}
    files = directory / "FILES"
    for path in files.rglob("*"):
        if path.is_symlink() or not path.is_file():
            if path.is_symlink():
                libraries.add(path.name)
            continue
        with open(path, "rb") as file:
            if file.read(4) != b"\x7fELF":
                continue
        dynamic = subprocess.run(
            ["readelf", "-dW", path], capture_output=True, text=True, check=True
        ).stdout
        libraries.add(path.name)
        libraries.update(re.findall(r"\(SONAME\).*\[(.+)\]", dynamic))
        needs[str(path.relative_to(files))] = re.findall(r"\(NEEDED\).*\[(.+)\]", dynamic)
    return metadata, libraries, needs


def main():
    parser = argparse.ArgumentParser(description="Check the libraries that packages need.")
    parser.add_argument("directory", type=Path, metavar="DIR")
    parser.add_argument("names", nargs="*", metavar="NAME")
    args = parser.parse_args()

    packages = {}
    for archive in sorted(args.directory.glob("*.xps")):
        with tempfile.TemporaryDirectory(prefix="check-packages-") as directory:
            metadata, libraries, needs = read_package(archive, Path(directory))
        packages[metadata["name"]] = (metadata.get("depends", []), libraries, needs)

    errors = [f"no package for {name}" for name in args.names if name not in packages]
    for name in args.names or packages:
        if name not in packages:
            continue
        closure, queue = set(), [name]
        while queue:
            current = queue.pop()
            if current in closure:
                continue
            closure.add(current)
            if current in packages:
                queue += packages[current][0]
            else:
                errors.append(f"{name}: no package for its dependency {current}")
        available = set().union(*(packages[n][1] for n in closure if n in packages))
        for path, needed in packages[name][2].items():
            for library in needed:
                if library not in available:
                    owners = [n for n, package in packages.items() if library in package[1]]
                    hint = f" (it is in {', '.join(owners)})" if owners else ""
                    errors.append(f"{name}: {path} needs {library}{hint}")
    for error in errors:
        print(f"error: {error}")
    print(f"checked {len(args.names or packages)} packages, {len(errors)} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
