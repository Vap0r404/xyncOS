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
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from vm import (  # noqa: E402
    KERNEL_STARTED,
    LIMINE_REFUSED,
    VARS,
    Failure,
    Machine,
    approve_certificate,
    check_secure_boot,
)

ESP_OFFSET = "1M"
UKI = "EFI/xyncOS/xyncos-mainline.efi"
LIMINE = "EFI/xyncOS/grubx64.efi"
MENU = "EFI/xyncOS/limine.conf"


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
