"""Run a disk image in QEMU, with Secure Boot enforced.

Used by the tests in the directories next to this file.
"""

import re
import socket
import subprocess
import tempfile
import threading
import time
from pathlib import Path

CODE = "/usr/share/OVMF/OVMF_CODE_4M.secboot.fd"
VARS = "/usr/share/OVMF/OVMF_VARS_4M.ms.fd"
# 0x1a is EFI_SECURITY_VIOLATION. shim checks what the firmware starts and, since
# version 16, also what Limine starts.
LIMINE_REFUSED = r"Verification failed: \(0x1A\) Security Violation"
# Appears as soon as any kernel starts.
KERNEL_STARTED = r"Linux version|EFI stub:|initramfs:"
ESCAPES = re.compile(r"\x1b(\[[0-9;?=]*[A-Za-z]|[()][A-Z0-9])")
# dinit reports the services that start after the login prompt on the same console, even in
# the middle of a command's output. Failures are not hidden.
STARTED = re.compile(r"\[  OK  \] [^\n]*\n")


class Failure(Exception):
    pass


class Machine:
    """A running VM with its serial console. `disk` is an image, or a list of QEMU options."""

    def __init__(self, name, disk, variables, logs, network=False, memory=2048):
        self.name = name
        self.raw = b""
        self.mark = 0
        self.directory = tempfile.TemporaryDirectory()
        serial = Path(self.directory.name, "serial")
        monitor = Path(self.directory.name, "monitor")
        if not isinstance(disk, list):
            disk = ["-drive", f"if=virtio,format=raw,file={disk}"]
        self.log = open(logs / f"{name}.log", "wb")
        # The same machine as in iso-builder/test-iso.sh, which explains the options.
        self.qemu = subprocess.Popen(
            ["qemu-system-x86_64", "-machine", "q35,smm=on"]
            + ["-accel", "tcg,thread=multi", "-cpu", "max", "-smp", "2", "-m", str(memory)]
            + ["-global", "driver=cfi.pflash01,property=secure,value=on"]
            + ["-drive", f"if=pflash,format=raw,unit=0,readonly=on,file={CODE}"]
            + ["-drive", f"if=pflash,format=raw,unit=1,file={variables}"]
            + disk
            # The driver of this network card is a module, so it also has to load by itself.
            + ["-nic", "user,model=igb" if network else "none", "-display", "none"]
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

    def __exit__(self, failure, *_):
        if failure:
            # What is on the screen, which often says more than the serial port.
            picture = Path(self.log.name).resolve().with_suffix(".png")
            self.monitor.sendall(f"screendump {picture} -f png\n".encode())
            time.sleep(2)
        self.qemu.kill()
        self.qemu.wait()
        self.serial.close()
        self.monitor.close()
        self.log.close()
        self.directory.cleanup()

    def text(self):
        """Return the console output since the last match, without escape codes and STARTED."""
        return STARTED.sub("", ESCAPES.sub("", self.raw[self.mark :].decode(errors="replace")))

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

    def key(self, *names, hold=100):
        """Press keys one after the other, each for `hold` milliseconds."""
        for name in names:
            self.monitor.sendall(f"sendkey {name} {hold}\n".encode())
            time.sleep(0.5)

    def forward(self, port):
        """Make a port of the VM reachable from this computer only, and return its port here."""
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            number = free.getsockname()[1]
        self.monitor.sendall(f"hostfwd_add tcp:127.0.0.1:{number}-:{port}\n".encode())
        time.sleep(1)
        return number

    def send(self, line):
        self.serial.sendall(f"{line}\n".encode())

    def login(self, host="xyncos", user="root", password=None):
        self.expect(f"{host} login:", 180, never="Kernel panic|cannot start the system")
        self.send(user)
        if password:
            self.expect("Password:")
            self.send(password)
        self.expect("[#$] ")
        # The line editor of zsh writes a command again and again while it colours it.
        self.send("exec sh")
        self.expect("[#$] ")
        # Keep the shell from wrapping long commands, which would mix with the output.
        self.send("stty cols 1000")
        self.expect("[#$] ")

    def reboot(self):
        self.serial.sendall(b"reboot\n")
        self.expect("BdsDxe: starting")

    def power_off(self):
        """Shut down, and wait until everything is on the disk."""
        self.send("poweroff")
        try:
            self.qemu.wait(120)
        except subprocess.TimeoutExpired:
            raise Failure(f"{self.name}: did not shut down") from None

    def run(self, command, timeout=60):
        """Run a shell command in the VM and return its output."""
        # The quotes keep the echoed command from matching.
        self.send(f"echo 'output'=; {command}; echo 'exit'=$?=")
        match = self.expect(r"(?s)output=\r?\n(.*)exit=(\d+)=", timeout)
        output = match[1].replace("\r", "").strip()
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


def sync_release(vm, release):
    """Run `xps sync` with the release on GitHub. Returns what that proves."""
    vm.run("xps sync", 120)
    vm.run("grep -q linux-mainline /var/lib/xps/sync/repo.toml")
    return "xps sync downloaded repo.toml over HTTPS and verified its signature"


def check_libraries(vm):
    """Check that no program misses a library, and return how many there are."""
    # The loader reports each library that it does not find. It cannot load static programs,
    # which do not contain its name.
    output = vm.run(
        "for f in $(find /usr/bin /usr/lib -type f \\( -perm -100 -o -name '*.so*' \\)"
        " ! -path '/usr/lib/modules/*' ! -path '/usr/lib/firmware/*'); do"
        " [ \"$(head -c 4 $f | tail -c 3)\" = ELF ] || continue;"
        " case $f in *.so*) ;; *) grep -q /ld-linux-x86-64.so.2 $f || continue ;; esac;"
        " /usr/lib/ld-linux-x86-64.so.2 --list $f 2>&1 | grep 'not found' | sed \"s#^#$f:#\";"
        " echo checked; done | sort | uniq -c",
        900,
    )
    lines = output.splitlines()
    if len(lines) != 1 or "checked" not in lines[0]:
        raise Failure(f"{vm.name}: missing libraries:\n{output}")
    return lines[0].split()[0]
