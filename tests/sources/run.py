#!/usr/bin/env python3
"""Boot a disk image in QEMU, and use xps for programs from all sources.

Usage: run.py [--logs DIR] DIRECTORY

DIRECTORY has disk.img from `secure-boot/build-disk.sh --providers`, whose repository has the
package htop too. Secure Boot is enforced with Microsoft's keys. The tests check that:
  - `xps sync` gets the lists of all sources for a normal user, and `xps list` compares them
  - the same program can be installed from xyncOS, Arch, Debian and Flathub. xps asks first, and
    the launcher shows which one is from where
  - `xps default` and `xps run` start the one that the user wants, and root always gets ours
  - a recipe of the AUR is shown, and only built if the user agrees
  - `xps upgrade --all` upgrades our packages with a snapshot, and then the other sources
  - all of that still works after a restart, and `xps remove` leaves nothing behind

Needs internet access, QEMU and OVMF. Uses only the Python standard library.
"""

import argparse
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

TESTS = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS.parent))
from vm import VARS, Failure, Machine, approve_certificate, check_secure_boot  # noqa: E402

# Making a box takes long without hardware virtualization.
LONG = 3600
ENTRIES = "/home/tester/.local/share/applications"


def check(condition, message):
    if not condition:
        raise Failure(message)


def passed(message):
    print(f"PASS: {message}", flush=True)


def as_user(vm, command, timeout=120):
    """Run a command in a login shell of a normal user. It must not have single quotes."""
    return vm.run(f"busybox su -l tester -s /bin/sh -c '. /etc/shrc; {command}'", timeout)


def rows(vm, name):
    """What `xps list NAME` says about each source: the state, and whether it starts by default."""
    output = as_user(vm, f"xps list {name}")
    print(output, flush=True)
    found = re.findall(r"^\[(\w+)\] +\S+ +(Installed|Not \w+(?: \w+)?)(.*)$", output, re.MULTILINE)
    check(len(found) == 5, f"xps list does not show 5 sources:\n{output}")
    return {label: (state, "starts by default" in rest) for label, state, rest in found}


def check_rows(vm, name, installed, default):
    found = rows(vm, name)
    check({label for label in found if found[label][0] == "Installed"} == set(installed),
          f"{name} should be installed from {installed}: {found}")
    check([label for label in found if found[label][1]] == [default],
          f"{name} should start the one from {default}: {found}")


def check_names(vm, expected):
    """The names in the launcher, by file."""
    files = as_user(vm, f"grep -H ^Name= {ENTRIES}/*.desktop || true")
    found = dict(re.findall(r"([^/\s]+\.desktop):Name=([^\r\n]+)", files))
    check(found == expected, f"the launcher has {found}, not {expected}")


def test_lists(vm):
    vm.run("install -d -m 700 -o tester -g tester /home/tester && mkdir -p /.snapshots")
    vm.run("echo 'permit nopass tester' >> /etc/doas.conf")
    vm.run("test \"$(bash -c 'cat <(echo works)')\" = works && echo works > /dev/stderr")
    # It needs root for our own packages, and gets that from doas.
    vm.run("xps sync && xps install xync-providers htop 2>&1", 1500)
    output = as_user(vm, "xps sync 2>&1", LONG)
    print(output, flush=True)
    for name in ("Flathub", "Arch", "Arch AUR", "Debian", "Nix"):
        check(re.search(rf"^Synced \d{{4,}} packages of {name}\s*$", output, re.MULTILINE),
              f"no list of {name}")
    owners = vm.run("find /home/tester/.cache /home/tester/.local ! -user tester")
    check(not owners, f"not every file belongs to the user: {owners}")
    vm.run("! test -e /root/.cache/xps")

    check_rows(vm, "htop", ["xyncOS"], "xyncOS")
    output = as_user(vm, "xps search htop")
    for label in ("xyncOS", "Arch", "Debian", "Nix"):
        check(f"[{label}] htop" in output, f"xps search does not find the one of {label}")
    passed("a normal user gets the lists of all sources, and can compare them")


def test_nix(vm):
    # Both for a user, and for root with doas, which has to become the user again.
    as_user(vm, "xps install nix:hello 2>&1", LONG)
    check(as_user(vm, "hello") == "Hello, world!", "hello printed something else")
    as_user(vm, "doas xps remove nix:hello 2>&1 && ! command -v hello", 600)
    as_user(vm, "! xps remove nix:hello 2>&1")
    vm.run("! find /home/.nix -maxdepth 3 ! -user tester | grep .")
    passed("a program of Nix is installed and removed, with and without doas")


def test_duplicates(vm):
    for key, label in (("arch", "Arch"), ("debian", "Debian")):
        if key == "arch":
            output = as_user(vm, f"! echo n | xps install {key}:htop 2>&1", 300)
            check("was not installed" in output, f"xps did not accept the answer no: {output}")
            as_user(vm, "! podman container exists arch")
        output = as_user(vm, f"echo y | xps install {key}:htop 2>&1", LONG)
        # apt would take this as a pattern.
        as_user(vm, f"! xps install {key}:hto.$ 2>&1 && ! xps install {key}:ht.p 2>&1", 900)
        print("\n".join(output.splitlines()[-5:]), flush=True)
        check(f"Installed htop from {label}" in output, f"no htop from {label}")
    check_rows(vm, "htop", ["xyncOS", "Arch", "Debian"], "xyncOS")
    check_names(vm, {"arch-htop.desktop": "Htop (Arch)", "debian-htop.desktop": "Htop (Debian)"})
    output = as_user(vm, "xps list")
    for label in ("xyncOS", "Arch", "Debian"):
        check(re.search(rf"^\[{label}\] htop \S+\s*$", output, re.MULTILINE),
              f"xps list does not have the htop of {label}:\n{output}")
    # What came with the boxes is not what the user has installed.
    check("[Arch] glibc" not in output and "[Debian] bash" not in output, output)
    passed("htop is there from three sources, after a question, and the launcher has labels")


def test_flathub(vm):
    """A program of our own in the place of Flathub, because real ones are large."""
    as_user(
        vm,
        "mkdir -p platform/files/bin hello/files/bin hello/files/share/applications"
        " && cp /usr/bin/busybox platform/files/bin/ && ln -s busybox platform/files/bin/sh"
        " && ln -s busybox platform/files/bin/echo"
        " && printf \"[Runtime]\\nname=org.xyncos.Platform\\n\" > platform/metadata"
        " && printf \"[Application]\\nname=org.xyncos.Hello\\nruntime=org.xyncos.Platform/x86_64/1"
        "\\ncommand=hello\\n\" > hello/metadata"
        " && printf \"#!/bin/sh\\necho hello \\$1 from \\$FLATPAK_ID\\n\" > hello/files/bin/hello"
        " && chmod +x hello/files/bin/hello"
        " && printf \"[Desktop Entry]\\nType=Application\\nName=Htop\\nExec=hello\\n\""
        " > hello/files/share/applications/org.xyncos.Hello.desktop"
        " && flatpak build-export --runtime --files=files repository platform 1"
        " && flatpak build-finish --command=hello hello"
        " && flatpak build-export repository hello 1"
        " && flatpak remote-modify --user --no-gpg-verify --url=file:///home/tester/repository"
        " flathub",
        300,
    )
    output = as_user(vm, "xps install flathub:org.xyncos.Hello 2>&1", 300)
    check("Installed org.xyncos.Hello from Flathub" in output, output)
    output = as_user(vm, "dbus-run-session xps run flathub:hello world 2>&1", 120)
    check("hello world from org.xyncos.Hello" in output, f"the program printed {output!r}")
    check_names(vm, {
        "arch-htop.desktop": "Htop (Arch)",
        "debian-htop.desktop": "Htop (Debian)",
        "org.xyncos.Hello.desktop": "Htop (Flathub)",
    })
    passed("a program of Flatpak is installed, starts, and has a label")


def test_default(vm):
    ours = vm.run("htop --version").split()[-1]
    versions = {key: as_user(vm, f"xps run {key}:htop --version", 300).split()[1]
                for key in ("xyncos", "arch", "debian")}
    check(versions["xyncos"] == ours and versions["debian"] != versions["xyncos"],
          f"the versions are {versions}, and ours is {ours}")
    as_user(vm, "xps default htop debian")
    check(as_user(vm, "htop --version", 300).split()[1] == versions["debian"], "wrong default")
    check_rows(vm, "htop", ["xyncOS", "Arch", "Debian"], "Debian")
    # Root, and everything with the usual PATH, gets ours.
    check(vm.run("htop --version").split()[-1] == ours, "root gets another htop")
    check(as_user(vm, "doas htop --version").split()[-1] == ours, "doas gets another htop")
    check(as_user(vm, "PATH=/usr/bin; htop --version").split()[-1] == ours, "scripts get another")
    # Arguments and the exit status are passed on.
    output = as_user(vm, "xps run arch:bash -c \"echo \\\"<\\$1>\\\"; exit 7\" x \"a  b\"; echo $?",
                     300)
    check(output.split("\n")[-2:] == ["<a  b>", "7"], f"the program in the box got {output!r}")
    passed("the user chooses which htop starts, and the system still uses ours")


def test_aur(vm):
    output = as_user(vm, "! echo n | xps install arch:yay-bin 2>&1", LONG)
    for text in ("SECURITY WARNING", "----- PKGBUILD -----", 'pkgname="yay-bin"', "[y/N]"):
        check(text in output, f"{text!r} is missing: {output}")
    as_user(vm, "! xps run arch:yay-bin 2>&1 && ! command -v yay", 300)
    output = as_user(vm, "echo y | xps install arch:yay-bin 2>&1", LONG)
    check("Installed yay-bin from Arch" in output, output)
    check("yay v" in as_user(vm, "yay --version", 300), "yay does not start")
    passed("a recipe of the AUR is shown, and only built if the user agrees")


def test_upgrade(vm):
    # An older package of ours, so that there is something to upgrade.
    # xps itself too, because it has to go on with the other sources after that.
    for name in ("htop", "xps"):
        vm.run(
            "mkdir /root/old && cd /root/old"
            f" && tar --zstd -xf \"$(ls /root/repository/{name}[-.]*xps | head -n 1)\""
            " && sed -i 's/^\"version\" = .*/\"version\" = \"0.1\"/' METADATA.toml"
            " && tar --zstd -cf ../old.xps METADATA.toml FILES && cd"
            " && xps install ./old.xps && rm -r old old.xps",
            300,
        )
        vm.run(f"xps list | grep -F '[xyncOS] {name} 0.1'")
    before = vm.run("ls /.snapshots").split()
    output = as_user(vm, "xps upgrade --all 2>&1", LONG)
    print("\n".join(output.splitlines()[-15:]), flush=True)
    check(len(vm.run("ls /.snapshots").split()) == len(before) + 1, "there is no snapshot")
    vm.run("! xps list | grep -F ' 0.1-'")
    places = [output.find(text) for text in ["Created snapshot", *(
        f"Upgrading what is from {name}" for name in ("Flathub", "Arch", "Debian", "Nix"))]]
    check(-1 not in places and places == sorted(places), f"wrong order: {places}\n{output}")
    for text in ("did not work", "error:", "cannot update the programs"):
        check(text not in output, f"xps failed: {output}")
    passed("xps upgrade --all upgrades ours with a snapshot, and then the other sources")


def test_restart(vm):
    vm.reboot()
    vm.login()
    check_rows(vm, "htop", ["xyncOS", "Arch", "Debian"], "Debian")
    check("htop" in as_user(vm, "htop --version", 900), "htop of Debian does not start")

    as_user(vm, "xps remove debian:htop 2>&1", 600)
    check_rows(vm, "htop", ["xyncOS", "Arch"], "xyncOS")
    as_user(vm, "xps remove arch:htop arch:yay-bin flathub:hello 2>&1", 900)
    check_rows(vm, "htop", ["xyncOS"], "xyncOS")
    check_names(vm, {})
    left = as_user(vm, "ls .local/bin; grep id .local/share/xps/programs.toml || true")
    check(left == "", f"something is left: {left!r}")
    check(as_user(vm, "realpath $(command -v htop)") == "/usr/bin/htop", "another htop starts")
    passed("everything still works after a restart, and nothing is left of what is removed")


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
        try:
            with Machine("sources", disk, variables, logs, network=True, memory=4096) as vm:
                approve_certificate(vm)
                vm.login()
                check_secure_boot(vm)
                test_lists(vm)
                test_nix(vm)
                test_duplicates(vm)
                test_flathub(vm)
                test_default(vm)
                test_aur(vm)
                test_upgrade(vm)
                test_restart(vm)
        except Failure as error:
            sys.exit(f"FAIL: {error}")


if __name__ == "__main__":
    main()
