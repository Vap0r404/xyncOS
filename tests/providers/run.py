#!/usr/bin/env python3
"""Boot a disk image in QEMU, install the other sources of programs in it, and use them.

Usage: run.py [--logs DIR] DIRECTORY

DIRECTORY has disk.img from `secure-boot/build-disk.sh --providers`. Secure Boot is enforced with
Microsoft's keys. The tests check that:
  - every user has a range of IDs, and `xps install xync-providers` makes a snapshot and gives
    Nix to the only user. No program has more rights than it needs
  - a normal user can start a sandbox with bubblewrap
  - Flathub is there for each user, comes back only if the user wants it, and its signature
    is checked. A program of Flatpak runs in its sandbox
  - Podman and Distrobox work without root, with files and a network for their containers
  - Nix works for its user, builds something in its sandbox, and installs a program
  - all of that still works after a restart, and `xps rollback` does not touch what users have

Needs internet access, QEMU and OVMF. Uses only the Python standard library.
"""

import argparse
import functools
import http.server
import shutil
import subprocess
import sys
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
    check_libraries,
    check_secure_boot,
)

# The host's address in the VM.
HOST = "10.0.2.2"
# GNU Hello from nixpkgs. The name has the hash of everything it was built from.
NIX_HELLO = "/nix/store/x52lzqsw0akbghagjdk7w9q89ydjdy3j-hello-2.12.3"
# All programs that run with the rights of root, or of a group, for a normal user.
PRIVILEGED = {
    "/usr/bin/doas",
    "/usr/bin/fusermount3",
    "/usr/bin/newgidmap",
    "/usr/bin/newuidmap",
    "/usr/bin/passwd",
}


def check(condition, message):
    if not condition:
        raise Failure(message)


def passed(message):
    print(f"PASS: {message}", flush=True)


def as_user(vm, command, timeout=60, user="tester"):
    """Run a command in a login shell of a normal user. It must not have single quotes."""
    return vm.run(f"busybox su -l {user} -s /bin/sh -c '. /etc/shrc; {command}'", timeout)


class Files(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *arguments):
        pass


def test_installation(vm):
    vm.run("install -d -m 700 -o tester -g tester /home/tester && mkdir -p /.snapshots")
    vm.run("! test -e /nix")
    output = vm.run("xps sync && xps install xync-providers 2>&1", 1500)
    print(output, flush=True)
    check("warning" not in output.lower(), "xps or a hook printed a warning")
    check(len(vm.run("ls /.snapshots").split()) == 1, "there is no snapshot")

    for name in ("subuid", "subgid"):
        ranges = vm.run(f"cat /etc/{name}")
        check(ranges == "tester:100000:65536", f"/etc/{name} has {ranges!r}")
    vm.run("useradd --create-home second && grep -qx second:165536:65536 /etc/subuid")
    vm.run("grep -qx second:165536:65536 /etc/subgid")
    # Running it again changes nothing.
    vm.run("md5sum /etc/sub?id > /run/sums && /usr/lib/xps/hooks/subordinate-ids")
    vm.run("md5sum -c /run/sums")
    passed("every user has a range of IDs, and a new user gets the next one")

    check(vm.run("stat -c %U:%a /nix /home/.nix") == "tester:755\ntester:755", "wrong /nix")
    vm.run("! nix-setup second 2>&1 && ! nix-setup root 2>&1 && ! nix-setup ../x 2>&1")
    passed("the only user got Nix, and nobody else can")

    found = set(vm.run("find / -xdev -type f -perm /6000 ! -path '/.snapshots/*'").split())
    check(found == PRIVILEGED, f"programs with more rights: {sorted(found)}")
    vm.run("! find / -xdev -type f -perm /6000 ! -user 0 | grep .")
    vm.run("! getcap -r /usr 2> /dev/null | grep .")
    vm.run("! find / -xdev -perm -2 ! -type l ! -perm -1000 | grep .")
    passed("no other program has the rights of root")


def test_sandbox(vm):
    as_user(vm, "bwrap --ro-bind / / /bin/true")
    output = as_user(vm, "bwrap --unshare-all --uid 0 --gid 0 --ro-bind / / id -u")
    check(output == "0", f"the sandbox has the user {output!r}")
    # Being root in there gives no rights out here.
    as_user(vm, "! bwrap --unshare-user --uid 0 --gid 0 --bind / / touch /etc/broken 2>&1")
    as_user(vm, "! bwrap --unshare-user --uid 0 --gid 0 --bind / / cat /etc/shadow 2>&1")
    passed("a normal user can start a sandbox, and gets no rights with it")


def make_system(vm):
    """Put a tiny system for containers into /home/tester/tiny: BusyBox, which needs no libraries."""
    as_user(
        vm,
        "mkdir -p tiny/usr/bin tiny/etc tiny/tmp && cp /usr/bin/busybox tiny/usr/bin/"
        " && for name in sh id cat echo touch wget ls stat sleep hostname; do"
        " ln -s busybox tiny/usr/bin/$name; done"
        " && ln -s usr/bin tiny/bin && echo root:x:0:0::/:/bin/sh > tiny/etc/passwd",
    )


def test_flatpak(vm):
    # On a terminal, Flatpak adds a line with the names of the columns.
    remotes = as_user(vm, "flatpak remotes --columns=name,options | cat")
    check(remotes.split() == ["flathub", "user"], f"the remotes are {remotes!r}")
    url = as_user(vm, "flatpak remotes --columns=url | cat")
    check(url == "https://dl.flathub.org/repo/", f"Flathub is at {url!r}")
    remotes = as_user(vm, "flatpak remotes --columns=name | cat", user="second")
    check(remotes == "flathub", f"the other user has {remotes!r}")
    as_user(vm, "flatpak remote-delete --user flathub", user="second")
    check(as_user(vm, "flatpak remotes | cat", user="second") == "", "Flathub came back")
    passed("each user has Flathub, and can remove it")

    # The list of programs, which Flathub signs.
    output = as_user(vm, "flatpak remote-info --user flathub org.mozilla.firefox", 300)
    check("org.mozilla.firefox" in output, f"no Firefox in Flathub: {output}")
    as_user(
        vm,
        "gpg --batch --quiet --passphrase \"\" --quick-gen-key wrong default default never"
        " && gpg --export wrong > wrong.gpg"
        " && ! flatpak remote-add --user --gpg-import=/home/tester/wrong.gpg other"
        " https://dl.flathub.org/repo/ 2> other.log"
        " && grep \"public key not found\" other.log"
        " && { flatpak remote-delete --user --force other 2>&1 || true; }",
        300,
    )
    passed("the list of Flathub is downloaded, and refused with another key")

    # A program of our own, because those of Flathub are large.
    as_user(
        vm,
        "mkdir -p platform hello/files/bin && cp -r tiny/usr platform/files"
        " && printf \"[Runtime]\\nname=org.xyncos.Platform\\n\" > platform/metadata"
        " && printf \"[Application]\\nname=org.xyncos.Hello\\nruntime=org.xyncos.Platform/x86_64/1"
        "\\ncommand=hello\\n\" > hello/metadata"
        " && printf \"#!/bin/sh\\necho hello from \\$FLATPAK_ID\\nls /home/tester/secret\\n\""
        " > hello/files/bin/hello && chmod +x hello/files/bin/hello && echo x > secret"
        " && flatpak build-export --runtime --files=files repository platform 1"
        " && flatpak build-finish --command=hello hello"
        " && flatpak build-export repository hello 1"
        " && flatpak remote-add --user --no-gpg-verify local repository"
        " && flatpak install --user -y --noninteractive local org.xyncos.Hello",
        300,
    )
    output = as_user(vm, "dbus-run-session flatpak run org.xyncos.Hello 2>&1; true", 120)
    check("hello from org.xyncos.Hello" in output, f"the program printed {output!r}")
    check("No such file" in output, f"the program sees the home directory: {output!r}")
    passed("a program of Flatpak runs in its sandbox")


def test_podman(vm, port):
    info = as_user(
        vm,
        "podman info --format \"{{.Host.Security.Rootless}} {{.Store.GraphDriverName}}"
        " {{.Host.OCIRuntime.Name}} {{.Host.RootlessNetworkCmd}} {{.Host.NetworkBackend}}\" 2>&1",
        120,
    )
    check(info == "true overlay crun pasta netavark", f"podman info says {info!r}")
    version = as_user(vm, "distrobox --version 2>&1")
    check(version == "distrobox version 2.0.1", f"distrobox --version says {version!r}")
    passed("podman info and distrobox --version work without root")

    as_user(vm, "tar -cC tiny . | podman import --quiet - localhost/tiny", 120)
    run = "podman run --rm --quiet"
    output = as_user(vm, f"{run} localhost/tiny sh -c \"id -u; cat /proc/self/uid_map\"", 180)
    check(output.split() == "0 0 1000 1 1 100000 65536".split(), f"the IDs are {output!r}")
    as_user(vm, f"mkdir shared && chmod 777 shared && {run} --user 1234 --volume ./shared:/shared"
            " localhost/tiny touch /shared/file", 120)
    check(vm.run("stat -c %u /home/tester/shared/file") == "101233", "wrong owner outside")
    as_user(vm, f"! {run} --volume /etc:/host localhost/tiny touch /host/broken 2>&1", 120)
    passed("a container runs without root, with the IDs of its user")

    url = f"http://{HOST}:{port}/hello.txt"
    output = as_user(vm, f"{run} localhost/tiny wget -q -O - {url}", 120)
    check(output == "hello from the host", f"the container got {output!r}")
    # A network of containers, where they find each other by name.
    as_user(
        vm,
        "podman network create --ipv6 together && podman run --detach --init --name server"
        " --network together localhost/tiny sleep 1000 && "
        f"{run} --network together localhost/tiny wget -q -O - {url}",
        180,
    )
    output = as_user(vm, "podman exec server cat /proc/1/comm", 120)
    check(output == "podman-init", f"the first process is {output!r}")
    as_user(vm, f"{run} --network together localhost/tiny busybox nslookup server", 120)
    as_user(vm, "podman rm --force --time 0 server && podman network rm together", 120)
    passed("containers have a network, and find each other by name")

    # With a driver for Btrfs, root would get subvolumes, which `xps rollback` cannot move.
    driver = vm.run("podman info --format '{{.Store.GraphDriverName}}' 2>&1", 120)
    check(driver == "overlay", f"root gets the driver {driver!r}")


def test_nix(vm):
    version = as_user(vm, "nix --version", 600).splitlines()
    check(version[-1] == "nix (Nix) 2.36.1", f"nix --version says {version}")
    check(as_user(vm, "nix --version 2>&1") == "nix (Nix) 2.36.1", "it was prepared twice")
    as_user(vm, "nix-store --verify --check-contents 2>&1", 300)
    vm.run("! nix --version 2>&1")
    output = as_user(vm, "! nix --version 2>&1", user="second")
    check("belongs to tester" in output, f"the other user sees {output!r}")
    passed("nix --version works for its user, and for nobody else")

    # /bin/sh is the one in the sandbox, where the home directory does not exist.
    as_user(
        vm,
        "nix build --impure --print-out-paths --option sandbox-fallback false --expr"
        " \"derivation { name = \\\"probe\\\"; system = \\\"x86_64-linux\\\";"
        " builder = \\\"/bin/sh\\\"; args = [ \\\"-c\\\""
        " \\\"test ! -e /home/tester && echo built > \\$out\\\" ]; }\" && grep -qx built result",
        300,
    )
    passed("nix builds in its sandbox")

    as_user(vm, f"nix profile install {NIX_HELLO} 2>&1", 600)
    check(as_user(vm, "hello") == "Hello, world!", "hello printed something else")
    path = as_user(vm, "command -v hello")
    check(path == "/home/tester/.nix-profile/bin/hello", f"hello is at {path}")
    passed("nix profile install works, and the shell finds the program")


def test_restart(vm):
    vm.reboot()
    vm.login()
    for path, options in {"/nix": "nosuid,nodev", "/sys/fs/cgroup": "nosuid,nodev,noexec"}.items():
        found = vm.run(f"findmnt -no OPTIONS {path}").split(",")
        check(set(options.split(",")) <= set(found), f"{path} is mounted with {found}")
    check(as_user(vm, "hello") == "Hello, world!", "hello is gone")
    as_user(vm, "podman run --rm localhost/tiny true", 120)
    passed("everything still works after a restart")

    name = vm.run("ls /.snapshots")
    vm.run(f"xps rollback {name}", 120)
    vm.reboot()
    vm.login()
    vm.run("! test -e /usr/bin/nix && ! test -e /usr/bin/podman && ! test -e /nix")
    vm.run("test -d /home/.nix/store && test -d /home/tester/.local/share/containers/storage")
    passed("xps rollback removes the packages, and leaves the files of the users alone")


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
        (shared / "hello.txt").write_text("hello from the host\n")
        handler = functools.partial(Files, directory=str(shared))
        try:
            with (
                http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as web,
                Machine("providers", disk, variables, logs, network=True, memory=4096) as vm,
            ):
                threading.Thread(target=web.serve_forever, daemon=True).start()
                approve_certificate(vm)
                vm.login()
                check_secure_boot(vm)
                test_installation(vm)
                make_system(vm)
                test_sandbox(vm)
                test_flatpak(vm)
                test_podman(vm, web.server_port)
                test_nix(vm)
                count = check_libraries(vm)
                passed(f"no library is missing for {count} programs and libraries")
                test_restart(vm)
        except Failure as error:
            sys.exit(f"FAIL: {error}")


if __name__ == "__main__":
    main()
