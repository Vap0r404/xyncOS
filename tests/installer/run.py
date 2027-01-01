#!/usr/bin/env python3
"""Install xyncOS from the live ISO in QEMU, and test the installed system.

Usage: run.py [--logs DIR] [--only NAME] --repository DIR ISO

DIR is a package repository from get-packages.py. Secure Boot is enforced, and the
firmware has Microsoft's keys and the approved key of the ISO. There are these installations:
  erase-disk  on an empty NVMe disk, with Polish language, time zone and keyboard
  encrypted   on an empty NVMe disk, with LUKS2, a German keyboard and no zram
  dual-boot   on one partition of a disk with a made-up Windows, whose EFI system partition
              is shared. Answers the questions of the wizard too, in a dry run.
  desktop     with Hyprland, on an empty disk. Runs only if --only names it, and needs the
              packages of all desktops. See desktop.py for its tests.
In erase-disk and dual-boot, the tests check that:
  - the live system gets an address from the network
  - xcellent installs without questions, and queues the new key
  - the key can be approved with the code, and the system then starts with Secure Boot on
  - it runs from the Btrfs subvolume @, and can reach the package repository over HTTPS
  - the drivers are loaded before the login prompt appears
  - the accounts work, and the user can become root with doas
  - the user can restart the computer without a password
  - snapshots and `xps rollback` work with the separate subvolume @snapshots
  - the system has the full GNU tools and their manuals, not those of BusyBox
  - the language, the time zone and the keyboard are the chosen ones, or the defaults
  - chronyd, metalog, nftables and zram run, and the firewall refuses connections
  - nothing of Windows was changed, and the boot menu can start it
In encrypted, they check that only the right passphrase, typed on that keyboard, starts the
system, also after a new kernel image was made, and that the disk has no readable files.

Needs internet access, mtools, QEMU, OVMF, sfdisk, squashfs-tools, virt-fw-vars and xorriso.
"""

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import socket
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
# On a German keyboard, y and z have changed places. These are the keys to press.
PASSPHRASE = "zy secret"
PASSPHRASE_KEYS = ["y", "z", "spc", "s", "e", "c", "r", "e", "t", "ret"]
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


def answer(port):
    """Connect to a port of this computer, and return the first 7 bytes, or none after 10 s."""
    with socket.create_connection(("127.0.0.1", port), timeout=10) as connection:
        try:
            return connection.recv(7)
        except OSError:
            return b""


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
        # One of the packages is called grep.
        lines = [line for line in output.splitlines()
                 if not line.startswith(("Fetching ", "Installing "))]
        messages = [line for line in lines if "grep" in line or "warning" in line]
        check(not messages, "warnings:\n" + "\n".join(messages))
        self.passed(f"xcellent installed xyncOS in {time.monotonic() - started:.0f} s")
        check(not vm.run("grep ' /mnt' /proc/mounts || true"), "/mnt is still mounted")
        vm.power_off()

    def wizard(self, vm):
        vm.send("xcellent --dry-run")
        for question, answer in (
            (r"Keyboard layout.*\[us\]:", "nothing"),
            (r"no keyboard layout(?s:.*)Keyboard layout.*\[us\]:", "pl"),
            (r"Language.*\[en_US.UTF-8\]:", "de_DE.UTF-8"),
            (r"Time zone.*\[UTC\]:", "Europe/Nowhere"),
            (r"no time zone(?s:.*)Time zone.*\[UTC\]:", "Europe/Berlin"),
            (r"Choice \[1-2\]:", "2"),
            (r"1\) /dev/vda4 (?s:.*)Partition \[1-1\]:", "1"),
            (r"1\) /dev/vda1 (?s:.*)partition \[1-1\]:", "1"),
            (r"encrypt xyncOS\?", "y"),
            ("Passphrase, 8", "hidden words"),
            ("again:", "hidden words"),
            ("Name of this computer", ""),
            ("Your user name:", "ada"),
            ("Password for ada:", "hidden words"),
            ("again:", "hidden words"),
            (r"Should ada be a superuser\?", "y"),
            ("Password for root", "hidden words"),
            ("again:", "hidden words"),
            (r"4\) None(?s:.*)Desktop \[1-4\]:", "4"),
            (r"use zram\?", "y"),
            (r"it is on\.(?s:.*)use Secure Boot\?", "y"),
            (r"DELETED:\s+/dev/vda4(?s:.*)ERASE", "ERASE"),
        ):
            vm.expect(question, never="hidden words|error:")
            vm.send(answer)
        # One pattern for output that arrives together: a match skips all that is there.
        vm.expect(
            "(?s)luksFormat[^\n]* /dev/vda4.*mkfs.btrfs[^\n]* /dev/mapper/xyncos.*type this code:   [0-9]{8}.*dry run.*# ",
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
        self.suggestion(vm)
        # On its own: a match skips all output that is there, also the next login prompt.
        vm.send("exit")
        self.passed("zsh starts with its settings, completion, suggestions and colours")

    def suggestion(self, vm):
        """Accept a suggestion and delete the end of it, which must not come back."""
        vm.send("true first-word")
        vm.expect(r"(?s)first-word.*ada@box:~\$ ")
        vm.serial.sendall(b"true f")
        vm.expect("irst-word")
        vm.serial.sendall(b"\x1b[C")
        time.sleep(3)
        vm.mark = len(vm.raw)
        vm.serial.sendall(b"\x7f" * 4)
        time.sleep(3)
        rest = vm.text()
        # The rest of the line can be written again, to colour it.
        check("\b" in rest and not re.search("[word]", rest.replace("true", "").replace("first-", "")),
              f"deleted text comes back: {rest!r}")
        vm.send("")
        vm.expect(r"ada@box:~\$ ")

    def installed(self, vm):
        self.shell(vm)
        vm.login("box", "ada", USER_PASSWORD)
        check(vm.run("grep -E '^(root|ada):' /etc/passwd | cut -d: -f7").split()
              == ["/usr/bin/zsh"] * 2, "zsh is not the default shell")
        # Shells that are not login shells need the alias too, for example after su.
        check("doas reboot" in vm.run("sh -ic 'alias reboot'"), "no alias for reboot")
        check(vm.run("id -u; pwd").split() == ["1000", "/home/ada"], "the user is wrong")
        vm.run("touch ~/file")
        check(vm.run("cat /etc/subuid /etc/subgid").split() == ["ada:100000:65536"] * 2,
              "the user has no range of IDs for containers")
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

    def region(self, vm):
        polish = self.name == "erase-disk"
        expected = ["pl_PL.UTF-8", "Europe/Warsaw", "pl"] if polish else ["en_US.UTF-8", "UTC", "us"]
        found = vm.run(". /etc/vconsole.conf; echo $LANG; readlink /etc/localtime; echo $KEYMAP")
        check(found.replace("../usr/share/zoneinfo/", "").split() == expected, f"wrong: {found}")
        # In July, so that it does not depend on the day of the test.
        time_ = vm.run("date -d '2026-07-01 12:00 UTC' '+%H:%M %Z %B'")
        check(time_ == ("14:00 CEST lipca" if polish else "12:00 UTC July"), f"wrong: {time_}")
        # What the key of A gives, alone, with Shift, with AltGr and so on.
        key = vm.run("dumpkeys | grep -E '^keycode +30 '")
        check((re.search(r"aogonek|U\+0105", key) is not None) == polish, f"wrong keyboard: {key}")
        vm.run("dinitctl status console-setup | grep -q 'State: STARTED'")
        self.passed(f"language, time zone and keyboard are {' '.join(expected)}")

    def tools(self, vm):
        """Check for the full tools instead of the small ones of BusyBox."""
        vm.run("! find /usr/bin -type l -lname '*busybox' | grep . && busybox true")
        for command, text in (
            ("ls", "GNU coreutils"), ("sh", "GNU bash"), ("bash", "GNU bash"), ("grep", "GNU grep"),
            ("sed", "GNU sed"), ("awk", "GNU Awk"), ("find", "GNU findutils"), ("tar", "GNU tar"),
            ("diff", "GNU diffutils"), ("gzip", "gzip 1"), ("less", "less "), ("ps", "procps-ng"),
            ("mount", "util-linux"), ("killall", "PSmisc"), ("git", "git version"),
            ("curl", "OpenSSL"), ("nvim", "NVIM"), ("nano", "GNU nano"), ("tmux -V", "tmux 3"),
            ("rsync", "rsync  version"), ("htop", "htop 3"), ("ssh -V", "OpenSSH"),
            ("fastfetch", "fastfetch 2"),
        ):
            argument = "" if " " in command else " --version"
            output = vm.run(f"{command}{argument} 2>&1 | head -n 3")
            check(text in output, f"{command} is not the expected one: {output}")
        vm.run("fastfetch --logo none --pipe --structure packages |"
               " grep -qF \"$(ls /var/lib/xps/local | wc -l) (xps)\"")
        vm.run("useradd -m eve && echo 'eve:other pass 3' | chpasswd && usermod -aG audio eve")
        check("audio" in vm.run("id -nG eve"), "usermod does not work")
        # It mentions that there was no mailbox.
        homes = vm.run("userdel -r eve && ls /home").splitlines()
        check(homes[-1] == "ada", f"userdel does not work: {homes}")
        for page in ("ls", "bash", "dinit", "git", "5 passwd", "2 open"):
            # Bold text as overstriking, which `col` removes, instead of escape codes.
            text = vm.run(f"GROFF_NO_SGR=1 MANWIDTH=80 LC_ALL=C man {page} | col -bx | head -n 12")
            check(re.search("(?m)^NAME", text), f"no manual for {page}: {text}")
        vm.run("mandb --quiet && whatis ls | grep -q 'list directory contents'", 180)
        # Not while an account uses it.
        output = vm.run("! xps remove zsh 2>&1")
        check("is the login shell of" in output or "depends on zsh" in output, output)
        self.passed("the full GNU tools and their manuals are there")

    def services(self, vm):
        for service in ("chronyd", "metalog", "nftables", "zram-swap"):
            vm.run(f"dinitctl status {service} | grep -q 'State: STARTED'")
        check(vm.run("ps -o user= -C chronyd").split() == ["chrony"], "chronyd runs as root")
        vm.run("chronyc -n sources | grep -qE '[0-9a-f.:]+ '")
        vm.run("logger -t xync-test 'it works' && for i in $(seq 40); do"
               " grep -rqs 'xync-test.*it works' /var/log && break; sleep 1; done;"
               " grep -rq 'xync-test.*it works' /var/log", 90)
        swap = vm.run("swapon --show=NAME,SIZE --bytes --noheadings").split()
        total = int(vm.run("awk '/MemTotal/ { print $2 }' /proc/meminfo")) * 1024
        check(swap[0] == "/dev/zram0" and 0.4 < int(swap[1]) / total < 0.6, f"wrong swap: {swap}")
        check("[zstd]" in vm.run("cat /sys/block/zram0/comp_algorithm"), "zram does not use zstd")
        self.passed("chronyd, metalog and zram run")
        self.firewall(vm)

    def firewall(self, vm):
        """Connect to the system over its network, as another computer does."""
        rules = vm.run("nft list chain inet xync input")
        check("policy drop" in rules, f"the firewall is off: {rules}")
        check("LOOPBACK,UP" in vm.run("ip link show lo"), "the loopback interface is off")
        vm.run("dinitctl start sshd", 90)
        # It makes its keys first.
        vm.run("until head -c 7 < /dev/tcp/127.0.0.1/22 | grep -q SSH-2.0; do sleep 1; done", 90)
        port = vm.forward(22)
        check(answer(port) == b"", "the SSH server is reachable")
        vm.run("ln -s ../nftables.available/ssh.nft /etc/nftables.d/ && dinitctl restart nftables")
        check(answer(port) == b"SSH-2.0", "the SSH server is not reachable")
        # Connections from here still work.
        vm.run(f"curl -fsSL -o /dev/null {RELEASE}/repo.toml.sig", 60)
        # With a mistake in one file, nothing is allowed, instead of everything.
        broken = "add rule inet xync allowed tcp dport nonsense accept"
        vm.run(f"echo '{broken}' > /etc/nftables.d/x.nft")
        vm.run("! dinitctl restart nftables")
        check(answer(port) == b"", "the SSH server is reachable with broken rules")
        vm.run("dmesg | grep -q 'firewall: mistake in the rules'")
        vm.run("rm /etc/nftables.d/x.nft && dinitctl start nftables")
        check(answer(port) == b"SSH-2.0", "the corrected rules are not used")
        vm.run("rm /etc/nftables.d/ssh.nft && dinitctl restart nftables && dinitctl stop sshd")
        self.passed("the firewall refuses connections, and SSH can be allowed")

    def unlock(self, vm, wrong=False):
        """Type the passphrase. It is asked for on the screen, not on the serial console."""
        # What is typed too early is typed with the wrong layout, and asked for again.
        time.sleep(30)
        if wrong:
            # The keys of the same letters on an American keyboard.
            vm.key(*"zy", "spc", *"secret", "ret")
            time.sleep(15)
            check("login:" not in vm.text(), "it starts with a wrong passphrase")
        start = vm.mark
        for _ in range(4):
            vm.key(*PASSPHRASE_KEYS)
            try:
                vm.expect("box login:", 45, never="Kernel panic|cannot start the system")
                vm.mark = start  # For `login`, which waits for the same.
                return
            except Failure as error:
                last = error
        raise last

    def encrypted(self, vm):
        vm.expect("BdsDxe: starting")
        self.unlock(vm, wrong=True)
        vm.login("box", "root", ROOT_PASSWORD)
        check_secure_boot(vm)
        source = vm.run("findmnt --noheadings --output SOURCE /")
        check(source == "/dev/mapper/xyncos[/@]", f"the root is not encrypted: {source}")
        check(not vm.run("swapon --show"), "zram is on")
        status = vm.run("cryptsetup status xyncos")
        check("LUKS2" in status and "aes-xts-plain64" in status, status)
        check(vm.run("stat -c %a /run/cryptsetup").strip() == "700", "wrong permissions")
        self.passed("the passphrase opens the encrypted disk, and a wrong one does not")
        # A changed command line makes a new image. The key of the user is not in it.
        vm.run("sed -i 's/$/ test/' /etc/kernel/cmdline")
        for hook in ("rebuild-uki", "sign-efi"):
            vm.run(f"XPS_ROOT=/ /usr/lib/xps/hooks/{hook}", 240)
        vm.run("! grep -q 'zy secret' -r /boot /etc")
        vm.reboot()
        self.unlock(vm)
        vm.login("box", "root", ROOT_PASSWORD)
        vm.run("grep -q ' test ' /proc/cmdline || grep -q ' test$' /proc/cmdline")
        self.passed("a new kernel image can open the disk too")
        vm.run("xps remove opendoas", 120)
        check("pre-xps-1-" in vm.run("ls /.snapshots"), "no snapshot was made")
        print(vm.run("xps rollback 1", 300), flush=True)
        vm.reboot()
        self.unlock(vm)
        vm.login("box", "root", ROOT_PASSWORD)
        vm.run("doas true")
        self.passed("rollback works on the encrypted disk")
        vm.power_off()

    def nothing_readable(self):
        """Look for the mark of a Btrfs file system in what follows the partition for boot files."""
        with open(self.disk, "rb") as disk:
            disk.seek(513 * MIB)
            check(disk.read(6) == b"LUKS\xba\xbe", "the partition does not start with LUKS")
            while block := disk.read(64 * MIB):
                check(b"_BHRfS_M" not in block, "there is a readable file system on the disk")
        self.passed("nothing on the encrypted disk is readable")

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
        desktop.providers(self, vm)
        desktop.icons(self, vm)
        desktop.make_app(self, vm, "/dev/vda")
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
            elif self.name == "encrypted":
                self.encrypted(vm)
            else:
                self.installed(vm)
                self.region(vm)
                self.tools(vm)
                self.services(vm)
                self.rollback(vm)
                if dual:
                    self.windows_starts(vm)
        if self.name == "encrypted":
            self.nothing_readable()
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
        'mode = "erase-disk"\ndisk = "/dev/nvme0n1"\ndesktop = "none"\n'
        f'timezone = "Europe/Warsaw"\nlocale = "pl_PL.UTF-8"\nkeymap = "pl"\n{CONFIG}'
    )
    (packages / "encrypted.toml").write_text(
        'mode = "erase-disk"\ndisk = "/dev/nvme0n1"\ndesktop = "none"\nzram = false\n'
        f'keymap = "de"\nencryption-passphrase = "{PASSPHRASE}"\n{CONFIG}'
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
    source = Path(__file__).resolve().parent / "ask-file.c"
    command("gcc", "-static", "-O2", "-D_GNU_SOURCE", "-o", packages / "ask-file", source)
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
    names = ["erase-disk", "dual-boot", "encrypted"]  # Without --only.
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
