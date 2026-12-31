#!/usr/bin/env python3
"""Install xyncOS from the live ISO in QEMU, and test the installed system.

Usage: run.py [--logs DIR] [--only NAME] --repository DIR ISO

DIR is a package repository from get-packages.py. Secure Boot is enforced, and the
firmware has Microsoft's keys and the approved key of the ISO. There are these installations:
  erase-disk  on an empty NVMe disk
  dual-boot   on one partition of a disk with a made-up Windows, whose EFI system partition
              is shared. Answers the questions of the wizard too, in a dry run.
  desktop     with Hyprland, on an empty disk. Runs only if --only names it, and needs the
              packages of all desktops. See desktop.py for its tests.
In the first two, the tests check that:
  - the live system gets an address from the network
  - xcellent installs without questions, and queues the new key
  - the key can be approved with the code, and the system then starts with Secure Boot on
  - it runs from the Btrfs subvolume @, and can reach the package repository over HTTPS
  - the drivers are loaded before the login prompt appears
  - the accounts work, and the user can become root with doas
  - the user can restart the computer without a password
  - snapshots and `xps rollback` work with the separate subvolume @snapshots
  - nothing of Windows was changed, and the boot menu can start it

Needs internet access, mtools, QEMU, OVMF, sfdisk, squashfs-tools, virt-fw-vars and xorriso.
"""

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import desktop  # noqa: E402
from vm import VARS, Failure, Machine, check_secure_boot, sync_release  # noqa: E402

RELEASE = "https://github.com/Vap0r404/xyncOS/releases/download/x86_64_v3-rolling"
MIB = 1 << 20
CODE = "24681357"
ROOT_PASSWORD = "root pass 1"
USER_PASSWORD = "user pass 2"
CONFIG = f"""
hostname = "box"
root-password = "{ROOT_PASSWORD}"
secure-boot-code = "{CODE}"
kernel-options = "console=ttyS0,115200 console=tty0"
repository = "file:///run/packages"
[user]
name = "ada"
password = "{USER_PASSWORD}"
"""
GLOBAL = "8be4df61-93ca-11d2-aa0d-00e098032b8c"
VARIABLES = "/sys/firmware/efi/efivars"
WINDOWS = "EFI/Microsoft/Boot/bootmgfw.efi"
ESP_FILES = [WINDOWS, "EFI/Microsoft/Boot/BCD", "EFI/BOOT/BOOTX64.EFI"]


def command(*arguments, **options):
    result = subprocess.run(
        [str(a) for a in arguments], check=True, stdout=subprocess.PIPE, **options
    )
    return result.stdout


def check(condition, message):
    if not condition:
        raise Failure(message)


class Test:
    def __init__(self, name, work, logs, iso):
        self.name, self.work, self.logs, self.iso = name, work, logs, iso
        self.disk = work / f"{name}.img"
        self.variables = work / f"{name}.fd"
        shutil.copy(work / "variables.fd", self.variables)

    def passed(self, message):
        print(f"PASS: {self.name}: {message}", flush=True)

    def machine(self, part, drives, devices=desktop.DEVICES):
        memory = 2048
        if self.name == "desktop":
            drives, memory = [*drives, *devices], 4096
        return Machine(
            f"{self.name}-{part}", drives, self.variables, self.logs, network=True, memory=memory
        )

    def disk_options(self):
        drive = f"if=none,id=target,format=raw,file={self.disk}"
        device = "virtio-blk-pci" if self.name == "dual-boot" else "nvme,serial=target"
        return ["-drive", drive, "-device", f"{device},drive=target"]

    def package_options(self):
        packages = f"if=none,id=packages,format=raw,readonly=on,file={self.work}/packages.img"
        return ["-drive", packages, "-device", "virtio-blk-pci,drive=packages"]

    def live_options(self):
        return [
            *self.disk_options(),
            *self.package_options(),
            *("-cdrom", self.iso),
            # The disk of the dual-boot test can start too, but the ISO has to.
            *("-boot", "once=d"),
        ]

    def network(self, vm):
        vm.run("until ip route | grep -q '^default'; do sleep 1; done", 90)
        vm.run("until grep -q ^nameserver /etc/resolv.conf; do sleep 1; done")

    def install(self, vm, packages_disk):
        vm.login()
        self.network(vm)
        self.passed("the live system has a network connection")
        states = vm.run("dinitctl list")
        check(re.search(r"\{\+\}.* dhcpcd|\[.*\+.*\].* dhcpcd", states), f"no dhcpcd:\n{states}")
        vm.run(f"mkdir /run/packages && mount -t squashfs -o ro {packages_disk} /run/packages")
        # xcellent trusts the same keys as the live system.
        vm.run("cp /run/packages/test.pub /etc/xps/keys/")
        if self.name == "dual-boot":
            self.wizard(vm)
            self.add_windows_entry(vm)
        started = time.monotonic()
        output = vm.run(f"xcellent --config /run/packages/{self.name}.toml", 3000)
        check("xyncOS is installed." in output, f"no closing text:\n{output}")
        check(f"type this code:   {CODE}" in output, "the code is not in the closing text")
        check("grep" not in output and "warning" not in output, f"warnings:\n{output}")
        self.passed(f"xcellent installed xyncOS in {time.monotonic() - started:.0f} s")
        check(not vm.run("grep ' /mnt' /proc/mounts || true"), "/mnt is still mounted")
        vm.power_off()

    def wizard(self, vm):
        vm.send("xcellent --dry-run")
        for question, answer in (
            (r"Choice \[1-2\]:", "2"),
            (r"1\) /dev/vda4 (?s:.*)Partition \[1-1\]:", "1"),
            (r"1\) /dev/vda1 (?s:.*)partition \[1-1\]:", "1"),
            ("Name of this computer", ""),
            ("Your user name:", "ada"),
            ("Password for ada:", "hidden words"),
            ("again:", "hidden words"),
            (r"Should ada be a superuser\?", "y"),
            ("Password for root", "hidden words"),
            ("again:", "hidden words"),
            (r"4\) None(?s:.*)Desktop \[1-4\]:", "4"),
            (r"it is on\.(?s:.*)use Secure Boot\?", "y"),
            (r"DELETED:\s+/dev/vda4(?s:.*)ERASE", "ERASE"),
        ):
            vm.expect(question, never="hidden words|error:")
            vm.send(answer)
        # One pattern for output that arrives together: a match skips all that is there.
        vm.expect(
            "(?s)mkfs.btrfs[^\n]* /dev/vda4.*type this code:   [0-9]{8}.*dry run.*# ",
            never="hidden words|error:",
        )
        self.passed("the wizard asks for everything, and hides the passwords")

    def add_windows_entry(self, vm):
        """Add what Windows adds to the firmware: an entry that starts first."""
        esp = json.loads(command("sfdisk", "--json", self.disk))["partitiontable"]["partitions"][0]
        uuid = bytes.fromhex(esp["uuid"].replace("-", ""))
        uuid = uuid[3::-1] + uuid[5:3:-1] + uuid[7:5:-1] + uuid[8:]
        file = ("\\" + WINDOWS.replace("/", "\\") + "\0").encode("utf-16-le")
        path = b"\x04\x01\x2a\x00" + (1).to_bytes(4, "little")
        path += esp["start"].to_bytes(8, "little") + esp["size"].to_bytes(8, "little")
        path += uuid + b"\x02\x02"
        path += b"\x04\x04" + (len(file) + 4).to_bytes(2, "little") + file + b"\x7f\xff\x04\x00"
        option = (1).to_bytes(4, "little") + len(path).to_bytes(2, "little")
        option += "Windows Boot Manager\0".encode("utf-16-le") + path
        attributes = (7).to_bytes(4, "little")
        for name, data in (("Boot0099", option), ("BootOrder", b"\x99\x00")):
            text = base64.b64encode(attributes + data).decode()
            vm.run(f"echo {text} | base64 -d > /tmp/v")
            vm.run(f"cat /tmp/v > {VARIABLES}/{name}-{GLOBAL}")

    def approve(self, vm):
        """Follow the steps that xcellent shows."""
        vm.expect(
            r'(?s)starting Boot\w+ "xyncOS".*Press any key to perform MOK management',
            never="Windows Boot Manager",
        )
        vm.key("ret")
        for menu, keys in (
            ("Continue boot.*Enroll MOK", ["down", "ret"]),
            ("View key 0.*Continue", ["down", "ret"]),
            (r"Enroll the key\(s\)\?.*Yes", ["down", "ret"]),
            ("Password:", [*CODE, "ret"]),
            ("Reboot", ["ret"]),
        ):
            vm.expect(f"(?s){menu}")
            time.sleep(1)
            vm.key(*keys)

    def shell(self, vm):
        """Use zsh like a person does."""
        vm.expect("box login:", 180, never="Kernel panic|cannot start the system")
        vm.send("ada")
        vm.expect("Password:")
        vm.send(USER_PASSWORD)
        vm.expect(r"ada@box:~\$ ", never="zsh: |newuser|not found|insecure")
        # The start of a variable's name is completed by Tab.
        vm.serial.sendall(b"echo $ZSH_VERS\t; alias reboot; print -r -- $+functions[_zsh_highlight]"
                          b"$+functions[_zsh_autosuggest_start] $SHELL; false\n")
        vm.expect(r"(?s)\n5\.\d+\S*\r?\nreboot='?doas reboot.*\n11 /usr/bin/zsh\r?\n.*1 ada@box:~\$ ",
                  never="command not found")
        # What a program that starts sh gets.
        vm.send("sh -c 'echo prompt=$PS1='")
        vm.expect(r"(?s)\nprompt=[^%\n]*=\r?\n.*ada@box:~\$ ")
        # On its own: a match skips all output that is there, also the next login prompt.
        vm.send("exit")
        self.passed("zsh starts with its settings, completion, suggestions and colours")

    def installed(self, vm):
        self.shell(vm)
        vm.login("box", "ada", USER_PASSWORD)
        check(vm.run("grep -E '^(root|ada):' /etc/passwd | cut -d: -f7").split()
              == ["/usr/bin/zsh"] * 2, "zsh is not the default shell")
        # Shells that are not login shells need the alias too, for example after su.
        check("doas reboot" in vm.run("sh -ic 'alias reboot'"), "no alias for reboot")
        check(vm.run("id -u; pwd").split() == ["1000", "/home/ada"], "the user is wrong")
        vm.run("touch ~/file")
        vm.send("doas id -u")
        vm.expect("password: ")
        vm.send(USER_PASSWORD)
        vm.expect(r"\n0\r?\n.*\$ ")
        # The same shell does not ask again for 5 minutes. Others do, and so does this one after -L.
        check(vm.run("doas id -u").strip() == "0", "doas is not used")
        for command in ("sh -c 'doas id -u; true'", "doas -L; doas id -u"):
            vm.send(command)
            vm.expect("password: ")
            vm.send(USER_PASSWORD)
            vm.expect(r"\n0\r?\n.*\$ ")
        vm.send("exit")
        vm.login("box", "root", ROOT_PASSWORD)
        self.passed("the accounts work, and the user can become root")
        vm.send("su ada")
        vm.expect(r"ada@box:.*\$ ")
        vm.reboot()
        vm.login("box", "root", ROOT_PASSWORD)
        # The prompt waits for them. Otherwise they are reported on top of it.
        vm.run("dinitctl status load-drivers | grep -q 'State: STARTED'")
        self.passed("the user can restart the computer without a password")

        check_secure_boot(vm)
        mounts = vm.run("awk '{ print $5, $4 }' /proc/self/mountinfo").splitlines()
        for mount in ("/ /@", "/home /@home", "/.snapshots /@snapshots", "/boot /"):
            check(mount in mounts, f"{mount} is not mounted:\n{mounts}")
        check("compress=zstd" in vm.run("grep ' / ' /proc/mounts"), "/ is not compressed")
        check(vm.run("stat -c %a /.snapshots /root /etc/shadow").split() == ["750", "700", "600"],
              "wrong permissions")
        self.passed("the system runs from the subvolume @, with Secure Boot on")

        self.network(vm)
        vm.run("dinitctl status dhcpcd | grep -q 'State: STARTED'")
        check(vm.run("ls /etc/xps /etc/xps/keys").split()
              == ["/etc/xps:", "keys", "/etc/xps/keys:", "xyncos-rolling.pub"],
              "the settings for the installation are still there")
        self.passed(f"the network works: {sync_release(vm, RELEASE)}")

    def rollback(self, vm):
        vm.run("xps remove opendoas", 120)
        check("pre-xps-1-" in vm.run("ls /.snapshots"), "no snapshot was made")
        print(vm.run("xps rollback 1", 300), flush=True)
        vm.reboot()
        vm.login("box", "root", ROOT_PASSWORD)
        vm.run("doas true && ls /home/ada/file")
        check("/ /@" in vm.run("awk '{ print $5, $4 }' /proc/self/mountinfo").splitlines(),
              "the restored root is not @")
        vm.run("xps remove opendoas", 120)
        check("pre-xps-2-" in vm.run("ls /.snapshots"), "no snapshot after the rollback")
        self.passed("rollback restores the system, and snapshots still work")

    def desktops(self, vm):
        vm.login("box", "root", ROOT_PASSWORD)
        check_secure_boot(vm)
        desktop.installed(self, vm)
        desktop.icons(self, vm)
        desktop.session(self, vm, "hyprland", self.logs)
        desktop.install_others(self, vm, "/dev/vda")
        desktop.session(self, vm, "niri", self.logs)
        desktop.session(self, vm, "swayfx", self.logs)

    def windows_starts(self, vm):
        vm.send("reboot")
        vm.expect(r'(?s)starting Boot\w+ "xyncOS".*Windows')
        # The menu starts at its first line, and Windows is the last one.
        vm.key("up", "ret")
        vm.expect(r'starting Boot\w+ "Windows Boot Manager"')
        self.passed("the boot menu starts Windows")

    def make_windows_disk(self):
        with open(self.disk, "wb") as disk:
            disk.truncate(11 << 30)
        esp, basic = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"
        table = f"""label: gpt
            size=100MiB, type={esp}, name="EFI system partition"
            size=16MiB, type=E3C9E316-0B5C-4DB8-817D-F92DF00215AE
            size=512MiB, type={basic}, name="Basic data partition"
            type={basic}
            """
        command("sfdisk", "--quiet", self.disk, input=table.encode())
        offset = f"{self.disk}@@{MIB}"
        command("mformat", "-i", offset, "-F", "-T", 100 * 2048, "-v", "SYSTEM", "::")
        command("mmd", "-i", offset, "::EFI", "::EFI/BOOT", "::EFI/Microsoft", "::EFI/Microsoft/Boot")
        # Signed by Microsoft like the real one, so that the firmware starts it.
        shim = self.work / "shimx64.efi"
        other = self.work / "BCD"
        other.write_bytes(os.urandom(28672))
        for name, source in zip(ESP_FILES, (shim, other, shim), strict=True):
            command("mcopy", "-i", offset, source, f"::{name}")
        with open(self.disk, "r+b") as disk:
            disk.seek(117 * MIB)
            # An NTFS boot sector, for the check that finds file systems.
            disk.write(b"\xeb\x52\x90NTFS    " + os.urandom(8 * MIB))

    def windows(self):
        """Hash everything on the disk that belongs to Windows."""
        table = json.loads(command("sfdisk", "--json", self.disk))["partitiontable"]
        del table["partitions"][3]["type"]
        found = {"partition table": table}
        for name in ESP_FILES:
            data = command("mcopy", "-i", f"{self.disk}@@{MIB}", f"::{name}", "-")
            found[name] = hashlib.sha256(data).hexdigest()
        with open(self.disk, "rb") as disk:
            disk.seek(101 * MIB)
            found["partitions"] = hashlib.sha256(disk.read(528 * MIB)).hexdigest()
        return found

    def run(self):
        dual = self.name == "dual-boot"
        if dual:
            self.make_windows_disk()
            before = self.windows()
        else:
            with open(self.disk, "wb") as disk:
                disk.truncate(16 << 30 if self.name == "desktop" else 10 << 30)
        with self.machine("live", self.live_options()) as vm:
            self.install(vm, "/dev/vdb" if dual else "/dev/vda")
        if dual:
            after = self.windows()
            check(after == before, f"Windows was changed:\n{before}\n{after}")
            self.passed("nothing of Windows was changed")
        options = self.disk_options()
        if self.name == "desktop":
            options += self.package_options()
        with self.machine("installed", options) as vm:
            self.approve(vm)
            self.passed("the key was approved with the code")
            if self.name == "desktop":
                self.desktops(vm)
                vm.send("poweroff")
                vm.qemu.wait(120)
            else:
                self.installed(vm)
                self.rollback(vm)
                if dual:
                    self.windows_starts(vm)
        if self.name == "desktop":
            with self.machine("simple", options, desktop.SIMPLE_DEVICES) as vm:
                vm.login("box", "root", ROOT_PASSWORD)
                # Sway needs to be told to draw on the CPU here.
                vm.run("mkdir -p /run/packages")
                vm.run("mount -t squashfs -o ro /dev/vda /run/packages")
                vm.run("cp /run/packages/unknown-card.so /tmp/ && chmod 755 /tmp/unknown-card.so")
                desktop.session(self, vm, "swayfx", self.logs / "simple", unknown_card=True)
                self.passed("SwayFX works on a graphics card that can only show pictures too")


def prepare(repository, iso, work):
    """Make what both tests use: the packages as a disk, and the firmware's variables."""
    packages = work / "packages"
    shutil.copytree(repository, packages)
    (packages / "erase-disk.toml").write_text(
        f'mode = "erase-disk"\ndisk = "/dev/nvme0n1"\ndesktop = "none"\n{CONFIG}'
    )
    (packages / "desktop.toml").write_text(
        f'mode = "erase-disk"\ndisk = "/dev/nvme0n1"\ndesktop = "hyprland"\n{CONFIG}'
    )
    (packages / "dual-boot.toml").write_text(
        f'mode = "dual-boot"\nesp = "/dev/vda1"\nroot = "/dev/vda4"\ndesktop = "none"\n{CONFIG}'
    )
    # Without a C library, so that it does not need the one of this computer.
    source = work / "unknown-card.c"
    source.write_text(desktop.UNKNOWN_CARD)
    library = packages / "unknown-card.so"
    command("gcc", "-shared", "-fPIC", "-nostdlib", "-O2", "-o", library, source)
    options = ["-quiet", "-no-progress", "-no-compression"]
    command("mksquashfs", packages, work / "packages.img", *options)
    shim = next(packages.glob("shim-*.xps"))
    data = command("tar", "--zstd", "-xOf", shim, "FILES/usr/share/xync-shim/shimx64.efi")
    (work / "shimx64.efi").write_bytes(data)
    certificate = work / "db.crt"
    command("xorriso", "-osirrox", "on", "-indev", iso, "-extract", "/secureboot/db.crt",
            certificate, stderr=subprocess.DEVNULL)
    owner = "00000000-0000-0000-0000-000000000000"
    command("virt-fw-vars", "--input", VARS, "--output", work / "variables.fd",
            "--add-mok", owner, certificate)


def main():
    names = ["erase-disk", "dual-boot"]  # Without --only.
    parser = argparse.ArgumentParser()
    parser.add_argument("iso", type=Path, metavar="ISO")
    parser.add_argument("--repository", type=Path, required=True, metavar="DIR")
    parser.add_argument("--logs", type=Path, metavar="DIR")
    parser.add_argument("--only", action="append", choices=[*names, "desktop"])
    arguments = parser.parse_args()

    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        logs = arguments.logs or work / "logs"
        logs.mkdir(parents=True, exist_ok=True)
        prepare(arguments.repository, arguments.iso, work)

        def run(name):
            try:
                Test(name, work, logs, arguments.iso).run()
                return True
            except (Failure, OSError, subprocess.CalledProcessError) as error:
                print(f"FAIL: {name}: {error}", file=sys.stderr, flush=True)
            except Exception:
                traceback.print_exc()
            return False

        with ThreadPoolExecutor() as pool:
            results = list(pool.map(run, arguments.only or names))
    if not all(results):
        sys.exit(1)
    print("All installer tests passed.")


if __name__ == "__main__":
    main()
