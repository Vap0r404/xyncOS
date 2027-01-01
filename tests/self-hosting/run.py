#!/usr/bin/env python3
"""Boot a disk image in QEMU, and build and install packages in it.

Usage: run.py [--logs DIR] DIRECTORY

DIRECTORY has disk.img from `secure-boot/build-disk.sh --devel`. Secure Boot is enforced with
Microsoft's keys. The tests check that:
  - `xps build` names the packages that a build needs and that are not installed
  - a normal user can build GNU Hello from its source on the internet, and root can install the
    package from its file, after a snapshot
  - `xps build --install` by root builds as the user xps-build, who cannot read passwords,
    change the system or become root, and who has no processes left afterwards, also if xps is stopped
  - a recipe of xyncOS that uses Meson can be built
  - C, C++, Rust, Python, Perl, CMake, Meson, Autoconf and Libtool work, and so do the
    programs that they make
  - a package that was changed after the build is refused

Needs internet access, QEMU and OVMF. Uses only the Python standard library.
"""

import argparse
import functools
import http.server
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
from pathlib import Path

TESTS = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS.parent))
from vm import (  # noqa: E402
    VARS,
    Failure,
    Machine,
    approve_certificate,
    check_secure_boot,
)

RECIPES = TESTS.parent.parent / "recipes"
# The host's address in the VM.
HOST = "10.0.2.2"
WORK = "/home/tester/work"
AS_TESTER = (
    "setpriv --reuid=1000 --regid=1000 --init-groups"
    " env -i HOME=/home/tester PATH=/usr/bin SECRET=secret"
)


def check(condition, message):
    if not condition:
        raise Failure(message)


def passed(message):
    print(f"PASS: {message}", flush=True)


def as_tester(vm, command, timeout=60):
    """Run a command as a normal user. It must not have single quotes."""
    return vm.run(f"{AS_TESTER} sh -c '{command}'", timeout)


class Files(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *arguments):
        pass


def copy_recipes(vm, directory):
    with tarfile.open(directory / "recipes.tar", "w") as archive:
        archive.add(TESTS / "recipes", "recipes")
        archive.add(RECIPES / "wayland/inih", "recipes/inih")
    handler = functools.partial(Files, directory=str(directory))
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as web:
        threading.Thread(target=web.serve_forever, daemon=True).start()
        vm.run("for i in $(seq 60); do ip route | grep -q ^default && break; sleep 1; done", 90)
        vm.run(f"install -d -o tester -g tester /home/tester {WORK}")
        as_tester(vm, f"curl -fsS http://{HOST}:{web.server_port}/recipes.tar | tar -xC {WORK}")
        web.shutdown()


def test_missing_packages(vm):
    output = vm.run(f"cd {WORK}; ! xps build recipes/missing/xps.toml 2>&1")
    check("\n  gperf (not in the repository)" in output, f"unexpected error: {output}")
    check("Install them with" not in output and "gcc" not in output, f"unexpected: {output}")
    passed("xps build names the packages that are missing")


def test_hello(vm):
    as_tester(vm, f"cd {WORK} && xps build recipes/hello/xps.toml > hello.log 2>&1 || {{ tail -n 30 hello.log; false; }}", 1500)
    package = f"{WORK}/hello-2.12.3-1-x86_64_v3.xps"
    check(vm.run(f"stat -c %U:%a {package}") == "tester:644", "the package has another owner")
    vm.run("! ls -d /tmp/xps-build-* 2> /dev/null")
    passed("a normal user built GNU Hello")

    # Only the last bytes differ, and then the contents.
    vm.run(f"cp {package} /root/changed.xps && truncate -s -100 /root/changed.xps")
    vm.run("! xps install /root/changed.xps && test ! -e /usr/bin/hello")
    passed("xps refuses a damaged package")

    before = len(vm.run("ls /.snapshots").split())
    print(vm.run(f"cd {WORK} && xps install ./hello-2.12.3-1-x86_64_v3.xps", 120), flush=True)
    check(len(vm.run("ls /.snapshots").split()) == before + 1, "there is no new snapshot")
    check(as_tester(vm, "hello") == "Hello, world!", "hello printed something else")
    vm.run("test -s /usr/share/man/man1/hello.1.gz && gzip -t /usr/share/man/man1/hello.1.gz")
    vm.run("xps info hello 2>&1 | grep -q 'not in the repository'; test -e /var/lib/xps/local/hello.toml")
    vm.run("xps remove hello && test ! -e /usr/bin/hello", 60)
    passed("the package from a file was installed after a snapshot, works, and was removed")


def test_isolation(vm):
    output = vm.run(f"cd /root && SECRET=secret xps build {WORK}/recipes/probe/xps.toml --install 2>&1", 240)
    print(output, flush=True)
    result = vm.run("cat /usr/share/probe")
    expected = "user xps-build\ngroups xps-build\nsecret none\nhome temporary"
    check(result.split("\n") == expected.split("\n"), f"the build could do this: {result}")
    vm.run("! ps -u xps-build -o pid=,args= && ! pgrep -f 'sleep 4321'")
    vm.run("! ls -d /tmp/xps-build-* 2> /dev/null")
    passed("root builds as another user, who can change nothing and leaves nothing")

    # Like Ctrl+C in the middle of a build.
    recipe = f"{WORK}/recipes/toolchain/xps.toml"
    vm.run(f"cd /root && ! timeout -s INT 15 xps build {recipe} > stopped.log 2>&1", 60)
    vm.run("grep -q '^+ cmake' /root/stopped.log && sleep 1 && ! ps -u xps-build -o pid=,args=")
    vm.run("ls -d /tmp/xps-build-toolchain-* && rm -r /tmp/xps-build-toolchain-*")
    passed("a build ends when xps is stopped")


def test_build(vm, name, timeout):
    vm.run(
        f"cd /root && xps build {WORK}/recipes/{name}/xps.toml --install > {name}.log 2>&1"
        f" || {{ tail -n 40 {name}.log; false; }}",
        timeout,
    )


def test_recipes(vm):
    test_build(vm, "inih", 600)
    vm.run("pkgconf --modversion inih && test -e /usr/lib/libinih.so.0")
    passed("a recipe of xyncOS with Meson was built and installed")

    test_build(vm, "toolchain", 2400)
    for program, text in {
        "hello-c": "hello from C 42",
        "hello-cxx": "hello from C++ 5050 32",
        "hello-rust": "hello from Rust 5050",
        "hello-autotools": "hello from a library",
    }.items():
        output = as_tester(vm, program)
        check(output == text, f"{program} printed {output!r}")
    passed("C, C++, Rust, Python, Perl and their build tools work")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--logs", type=Path)
    arguments = parser.parse_args()
    if not shutil.which("qemu-system-x86_64"):
        sys.exit("error: missing tool: qemu-system-x86_64")

    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary)
        logs = arguments.logs or directory
        logs.mkdir(parents=True, exist_ok=True)
        disk, variables = directory / "disk.img", directory / "vars.fd"
        source = arguments.directory / "disk.img"
        subprocess.run(["cp", "--sparse=always", source, disk], check=True)
        shutil.copy(VARS, variables)
        shared = directory / "shared"
        shared.mkdir()
        try:
            with Machine("self-hosting", disk, variables, logs, network=True, memory=4096) as vm:
                approve_certificate(vm)
                vm.login()
                check_secure_boot(vm)
                copy_recipes(vm, shared)
                test_missing_packages(vm)
                test_isolation(vm)
                test_hello(vm)
                test_recipes(vm)
        except Failure as error:
            sys.exit(f"FAIL: {error}")


if __name__ == "__main__":
    main()
