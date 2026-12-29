#!/usr/bin/env python3
"""Boot a disk image from build-disk.sh in QEMU and test Secure Boot on it.

Usage: run.py [--logs DIR] DIRECTORY

DIRECTORY has disk.img and mok.cer. The firmware enforces Secure Boot with Microsoft's
keys only, as most PCs do. The tests check that:
  - the image does not start before its certificate is approved in MokManager
  - it starts after that
  - `xps upgrade` installs a new kernel that starts, and the previous one still does
  - unsigned or changed boot files are refused

Needs QEMU, OVMF, mtools and sbsigntool. Uses only the Python standard library.
"""

import argparse
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

CODE = "/usr/share/OVMF/OVMF_CODE_4M.secboot.fd"
VARS = "/usr/share/OVMF/OVMF_VARS_4M.ms.fd"
ESP_OFFSET = "1M"
UKI = "EFI/xyncOS/xyncos-mainline.efi"
LIMINE = "EFI/xyncOS/grubx64.efi"
MENU = "EFI/xyncOS/limine.conf"
# Appears as soon as any kernel starts.
KERNEL_STARTED = r"Linux version|EFI stub:|initramfs:"
ESCAPES = re.compile(r"\x1b(\[[0-9;?=]*[A-Za-z]|[()][A-Z0-9])")


class Failure(Exception):
    pass


class Machine:
    """A running VM with its serial console."""

    def __init__(self, name, disk, variables, logs):
        self.name = name
        self.raw = b""
        self.mark = 0
        self.directory = tempfile.TemporaryDirectory()
        serial = Path(self.directory.name, "serial")
        monitor = Path(self.directory.name, "monitor")
        self.log = open(logs / f"{name}.log", "wb")
        # The same machine as in iso-builder/test-iso.sh, which explains the options.
        self.qemu = subprocess.Popen(
            ["qemu-system-x86_64", "-machine", "q35,smm=on"]
            + ["-accel", "tcg,thread=multi", "-cpu", "max", "-smp", "2", "-m", "2048"]
            + ["-global", "driver=cfi.pflash01,property=secure,value=on"]
            + ["-drive", f"if=pflash,format=raw,unit=0,readonly=on,file={CODE}"]
            + ["-drive", f"if=pflash,format=raw,unit=1,file={variables}"]
            + ["-drive", f"if=virtio,format=raw,file={disk}"]
            + ["-nic", "none", "-display", "none"]
            + ["-monitor", f"unix:{monitor},server,nowait"]
            + ["-serial", f"unix:{serial},server,nowait"]
        )
        self.serial = self.connect(serial)
        self.monitor = self.connect(monitor)
        threading.Thread(target=self.read, daemon=True).start()

    def connect(self, path):
        for _ in range(100):
            connection = socket.socket(socket.AF_UNIX)
            try:
                connection.connect(str(path))
                return connection
            except OSError:
                connection.close()
                time.sleep(0.1)
        raise Failure(f"{self.name}: QEMU did not start")

    def read(self):
        while True:
            try:
                data = self.serial.recv(65536)
            except OSError:
                return
            if not data:
                return
            self.raw += data
            self.log.write(data)
            self.log.flush()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.qemu.kill()
        self.qemu.wait()
        self.serial.close()
        self.monitor.close()
        self.log.close()
        self.directory.cleanup()

    def text(self):
        """Return the console output since the last match, without escape codes."""
        return ESCAPES.sub("", self.raw[self.mark :].decode(errors="replace"))

    def expect(self, pattern, timeout=120, never=None):
        """Wait for output that matches, and return the match."""
        deadline = time.monotonic() + timeout
        while True:
            size = len(self.raw)
            text = self.text()
            if never and (match := re.search(never, text)):
                raise Failure(f"{self.name}: unexpected output: {match[0]!r}")
            if match := re.search(pattern, text):
                self.mark = size
                return match
            if time.monotonic() > deadline:
                tail = "\n".join(text.splitlines()[-30:])
                raise Failure(f"{self.name}: no {pattern!r} in {timeout} s, only:\n{tail}")
            time.sleep(0.2)

    def key(self, *names):
        for name in names:
            self.monitor.sendall(f"sendkey {name}\n".encode())
            time.sleep(0.5)

    def login(self):
        self.expect("xyncos login:", 180, never="Kernel panic|cannot start the system")
        self.serial.sendall(b"root\n")
        self.expect("# ")
        # Keep the shell from wrapping long commands, which would mix with the output.
        self.serial.sendall(b"stty cols 1000\n")
        self.expect("# ")

    def reboot(self):
        self.serial.sendall(b"reboot\n")
        self.expect("BdsDxe: starting")

    def run(self, command, timeout=60):
        """Run a shell command in the VM and return its output."""
        # The quotes keep the echoed command from matching.
        self.serial.sendall(f"{command}; echo 'exit'=$?=\n".encode())
        match = self.expect(r"(?s)(.*)exit=(\d+)=", timeout)
        output = match[1].partition("\n")[2].replace("\r", "").strip()
        if match[2] != "0":
            raise Failure(f"{self.name}: {command!r} failed:\n{output}")
        return output


def approve_certificate(vm):
    """Enroll mok.cer from the top directory of the ESP in MokManager."""
    vm.expect(LIMINE_REFUSED, never=KERNEL_STARTED)
    print("PASS: refused before its certificate is approved", flush=True)
    vm.key("ret")
    vm.expect("Press any key to perform MOK management")
    vm.key("ret")
    # Each step is a choice in a menu that starts at its first line.
    for menu, keys in (
        ("Continue boot.*Enroll key from disk", ["down", "ret"]),
        ("XYNC-ESP", ["ret"]),
        (r"EFI/.*mok\.cer", ["down", "ret"]),
        ("View key 0.*Continue", ["down", "ret"]),
        (r"Enroll the key\(s\)\?.*Yes", ["down", "ret"]),
        ("Reboot.*Enroll key from disk", ["ret"]),
    ):
        vm.expect(f"(?s){menu}")
        time.sleep(1)
        vm.key(*keys)


def check_secure_boot(vm):
    variable = "/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"
    # The last byte is 1 if it is on.
    if vm.run(f"tail -c 1 {variable} | tr '\\001' y") != "y":
        raise Failure(f"{vm.name}: Secure Boot is off")


def running_image(vm):
    return vm.run("uname -r"), vm.run(r"sed 's/.*xync\.image=//' /proc/cmdline")


def test_updates(disk, variables, logs):
    """Approve the certificate, upgrade the kernel, and start both kernels."""
    with Machine("updates", disk, variables, logs) as vm:
        approve_certificate(vm)
        vm.login()
        check_secure_boot(vm)
        old = running_image(vm)
        print(f"PASS: started after approving the certificate: Linux {old[0]}", flush=True)

        print(vm.run("xps sync && xps upgrade", 240), flush=True)
        vm.reboot()
        vm.login()
        check_secure_boot(vm)
        new = running_image(vm)
        if new[0] == old[0] or new[1] == old[1]:
            raise Failure(f"still running the old kernel: {new}")
        print(f"PASS: started the new kernel: Linux {new[0]}", flush=True)

        vm.reboot()
        vm.expect(r"xyncOS \(previous kernel\)")
        vm.key("down", "ret")
        vm.login()
        check_secure_boot(vm)
        if running_image(vm) != old:
            raise Failure("the previous entry did not start the old kernel")
        print(f"PASS: started the previous kernel: Linux {old[0]}", flush=True)

        # Nothing shows that the new image works, so an update must not drop this one.
        vm.run("sed -i 's/$/ test/' /etc/kernel/cmdline")
        vm.run("sha256sum /boot/EFI/xyncOS/xyncos-mainline-prev.efi > /root/previous")
        for hook in ("rebuild-uki", "sign-efi"):
            vm.run(f"XPS_ROOT=/ /usr/lib/xps/hooks/{hook}", 240)
        vm.run("sha256sum -c /root/previous")
        print("PASS: an update from the previous kernel keeps its image", flush=True)
        vm.run("sync; umount /boot; mount -o remount,ro / || sync")


def replace_in_esp(disk, path, change):
    """Pass a file on the ESP through `change`, which gets and returns a path."""
    with tempfile.TemporaryDirectory() as directory:
        local = Path(directory, "file")
        esp = f"{disk}@@{ESP_OFFSET}"
        subprocess.run(["mcopy", "-n", "-i", esp, f"::{path}", local], check=True)
        subprocess.run(["mcopy", "-o", "-i", esp, change(local), f"::{path}"], check=True)


def flip_byte(path):
    data = bytearray(path.read_bytes())
    data[len(data) // 2] ^= 1
    path.write_bytes(data)
    return path


def remove_signature(path):
    subprocess.run(["sbattach", "--remove", path], check=True)
    return path


def sign_with_other_key(path):
    key, certificate = path.with_suffix(".key"), path.with_suffix(".crt")
    subprocess.run(
        ["openssl", "req", "-new", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1"]
        + ["-subj", "/CN=unrelated", "-keyout", key, "-out", certificate],
        check=True,
        stderr=subprocess.DEVNULL,
    )
    remove_signature(path)
    signed = path.with_suffix(".signed")
    command = ["sbsign", "--key", key, "--cert", certificate, "--output", signed, path]
    subprocess.run(command, check=True, stderr=subprocess.DEVNULL)
    return signed


def edit_menu(path):
    path.write_text(path.read_text().replace("timeout: 5", "timeout: 6"))
    return path


# 0x1a is EFI_SECURITY_VIOLATION. shim checks what the firmware starts and, since
# version 16, also what Limine starts.
LIMINE_REFUSED = r"Verification failed: \(0x1A\) Security Violation"
UKI_REFUSED = r"(?s)Security Policy Violation.*LoadImage failure \(0x800000000000001a\)"
MENU_REFUSED = "CHECKSUM MISMATCH FOR CONFIG FILE"
CASES = {
    "unchanged": (UKI, lambda path: path, None),
    "unsigned-uki": (UKI, remove_signature, UKI_REFUSED),
    "changed-uki": (UKI, flip_byte, UKI_REFUSED),
    "other-key-uki": (UKI, sign_with_other_key, UKI_REFUSED),
    "unsigned-limine": (LIMINE, remove_signature, LIMINE_REFUSED),
    "changed-limine": (LIMINE, flip_byte, LIMINE_REFUSED),
    "changed-menu": (MENU, edit_menu, MENU_REFUSED),
}


def test_case(name, disk, variables, logs, directory):
    """Change one file and check that the system refuses to start."""
    path, change, refusal = CASES[name]
    own_disk, own_variables = directory / f"{name}.img", directory / f"{name}.fd"
    subprocess.run(["cp", "--sparse=always", disk, own_disk], check=True)
    shutil.copy(variables, own_variables)
    replace_in_esp(own_disk, path, change)
    with Machine(name, own_disk, own_variables, logs) as vm:
        if refusal is None:
            vm.login()
        else:
            vm.expect(refusal, 180, never=KERNEL_STARTED)
            # The refusal must be final, not a message before it starts anyway.
            time.sleep(15)
            if re.search(KERNEL_STARTED, vm.text()):
                raise Failure(f"{name}: the kernel started")
    own_disk.unlink()
    return "started" if refusal is None else "refused"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--logs", type=Path)
    arguments = parser.parse_args()
    for tool in ("mcopy", "openssl", "qemu-system-x86_64", "sbattach", "sbsign"):
        if not shutil.which(tool):
            sys.exit(f"error: missing tool: {tool}")

    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary)
        logs = arguments.logs or directory
        logs.mkdir(parents=True, exist_ok=True)
        disk, variables = directory / "disk.img", directory / "vars.fd"
        source = arguments.directory / "disk.img"
        subprocess.run(["cp", "--sparse=always", source, disk], check=True)
        shutil.copy(VARS, variables)
        failed = False
        try:
            test_updates(disk, variables, logs)
        except Failure as error:
            sys.exit(f"FAIL: {error}")
        with ThreadPoolExecutor(2) as pool:
            results = {
                name: pool.submit(test_case, name, disk, variables, logs, directory)
                for name in CASES
            }
            for name, result in results.items():
                try:
                    print(f"PASS: {name}: {result.result()}", flush=True)
                except (Failure, OSError, subprocess.CalledProcessError) as error:
                    failed = True
                    print(f"FAIL: {error}", flush=True)
        if failed:
            sys.exit(1)


if __name__ == "__main__":
    main()
