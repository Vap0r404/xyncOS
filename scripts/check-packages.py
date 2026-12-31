#!/usr/bin/env python3
"""Check that packages declare every library and every service they need as a dependency.

Usage: check-packages.py DIR [NAME...]

DIR has .xps packages, and must include what they depend on. All packages are checked if
no NAME is given. A library must be in the package itself or in one that it depends on,
also indirectly: the build host may have others, which are missing on xyncOS. The same goes
for the services that a service of dinit needs. Without one of them, dinit does not start.
"""

import argparse
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path


SERVICES = ("etc/dinit.d", "usr/lib/dinit.d/user")
NEEDED_SERVICE = re.compile(r"^\s*(?:depends-on|depends-ms|waits-for)\s*[=:]\s*([^\s@]+)", re.M)


def read_services(files):
    """Return the services, and what each of them needs, all with their directory."""
    services, needs = set(), {}
    for directory in SERVICES:
        for path in (files / directory).glob("*"):
            if path.is_file() and not path.is_symlink():
                name = f"{directory}/{path.name}"
                services.add(name)
                names = NEEDED_SERVICE.findall(path.read_text(encoding="utf-8"))
                needs[name] = [f"{directory}/{needed}" for needed in names]
    return services, needs


def read_package(archive, directory):
    """Return the metadata, the libraries and services by name, and what each file needs."""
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
    services, needed_services = read_services(files)
    return metadata, libraries | services, needs | needed_services


def main():
    parser = argparse.ArgumentParser(description="Check the libraries and services that packages need.")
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
