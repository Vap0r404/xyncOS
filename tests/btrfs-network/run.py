#!/usr/bin/env python3
"""Boot a Btrfs disk image in QEMU and test the network, snapshots and rollback.

Usage: run.py [--logs DIR] DIRECTORY

DIRECTORY has disk.img from `secure-boot/build-disk.sh --btrfs`. Secure Boot is enforced
with Microsoft's keys. The tests check that:
  - dhcpcd gets an address and DNS servers
  - `xps sync` downloads repo.toml from GitHub over HTTPS, and checks its signature
  - `xps sync` refuses an index that was changed, and keeps the one it has
  - the CA certificates in the image are enough to verify GitHub
  - xps uses these certificates, in addition to the ones that are built into it
  - `xps install` first makes a read-only snapshot, without the new files
  - iwd connects two simulated radios with WPA2
  - `xps rollback` restores the snapshot, and the system still starts and can install
  - old snapshots are deleted, and the system can still be rolled back and started

Needs internet access, OpenSSL, QEMU and OVMF. Uses only the Python standard library.
"""

import argparse
import base64
import gzip
import http.server
import re
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from vm import (  # noqa: E402
    VARS,
    Failure,
    Machine,
    approve_certificate,
    check_secure_boot,
    sync_release,
)

CONFIG = "/etc/xps/xps.conf"
CERTIFICATES = "/etc/ssl/certs/ca-certificates.crt"
RELEASE = "https://github.com/Vap0r404/xyncOS/releases/download/x86_64_v3-rolling"
# The host's address in the VM.
HOST = "10.0.2.2"


def check(condition, message):
    if not condition:
        raise Failure(message)


def passed(message):
    print(f"PASS: {message}", flush=True)


def fails(vm, command, timeout=60):
    """Run a command that must fail, and return its output."""
    return vm.run(f"! {{ {command}; }} 2>&1", timeout)


def root_subvolume(vm):
    return vm.run("awk '$5 == \"/\" { print $4 }' /proc/self/mountinfo")


def snapshots(vm):
    return vm.run("ls /.snapshots").split()


def test_network(vm):
    vm.run(
        "for i in $(seq 60); do"
        " grep -q ^nameserver /etc/resolv.conf 2> /dev/null && ip route | grep -q ^default && break;"
        " sleep 1; done; grep ^nameserver /etc/resolv.conf && ip route | grep ^default",
        90,
    )
    vm.run("dinitctl status dhcpcd | grep -q STARTED")
    passed(f"dhcpcd configured the network: {vm.run('ip -4 -o addr show scope global')}")

    # Without a configuration, xps uses the rolling release on GitHub.
    vm.run(f"mv {CONFIG} /root/xps.conf && rm -rf /var/lib/xps/sync")
    passed(sync_release(vm, RELEASE))
    vm.run(f"mv /root/xps.conf {CONFIG}")


class Repository(http.server.BaseHTTPRequestHandler):
    files = {}

    def do_GET(self):
        data = self.files.get(self.path)
        if data is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *arguments):
        pass


def create_certificate(directory):
    """Make a self-signed certificate for a server on the host."""
    certificate, key = directory / "server.crt", directory / "server.key"
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2"]
        + ["-subj", "/CN=xyncOS test", "-addext", f"subjectAltName=IP:{HOST}"]
        + ["-addext", "basicConstraints=critical,CA:FALSE"]
        + ["-keyout", key, "-out", certificate],
        check=True,
        stderr=subprocess.DEVNULL,
    )
    return certificate, key


def test_certificates(vm, server):
    # xps also trusts a built-in list, so `xps sync` does not test the package's list.
    # Test that one here, without the certificates of the host.
    # Messages of the kernel go to the same console, and would end up inside of this output.
    vm.run("dmesg --console-off")
    encoded = vm.run(f"gzip -c {CERTIFICATES} | base64", 120)
    vm.run("dmesg --console-on")
    full_line = re.compile("[A-Za-z0-9+/]{76}")
    damaged = [line for line in encoded.split("\n")[:-1] if not full_line.fullmatch(line)]
    if damaged:
        raise Failure(f"the output was damaged: {damaged[:5]}")
    bundle = gzip.decompress(base64.b64decode(encoded))
    # Python only accepts ASCII. The other characters are in comments, in names.
    context = ssl.create_default_context(cadata=bundle.decode("ascii", "ignore"))
    with urllib.request.urlopen(f"{RELEASE}/repo.toml", timeout=60, context=context) as response:
        check(b"linux-mainline" in response.read(), "unexpected repo.toml")
    passed("the CA certificates in the image verify GitHub")

    # A repository with its own key, on a server that only the certificates in the VM can make
    # xps trust.
    index = b"[packages]\n"
    vm.run("xps keygen 2> /dev/null > /root/keys && head -n 1 /root/keys > /etc/xps/keys/web.pub")
    vm.run("tail -n 1 /root/keys > /root/secret && echo '[packages]' > /root/repo.toml")
    vm.run("xps sign /root/repo.toml --key-file /root/secret")
    signature = vm.run("cat /root/repo.toml.sig").encode()
    Repository.files = {"/repo.toml": index, "/repo.toml.sig": signature}
    certificate, key = server
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(certificate, key)
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Repository) as web:
        web.socket = context.wrap_socket(web.socket, server_side=True)
        threading.Thread(target=web.serve_forever, daemon=True).start()
        url = f"https://{HOST}:{web.server_port}"
        vm.run(f"cp {CONFIG} /root/xps.conf && cp {CERTIFICATES} /root/certificates")
        vm.run(f"echo 'repository = \"{url}\"' > {CONFIG}")
        output = fails(vm, "xps sync", 120)
        check("UnknownIssuer" in output, f"unexpected error: {output}")
        # The shell in the VM cuts off long lines.
        for line in certificate.read_text().splitlines():
            vm.run(f"echo '{line}' >> {CERTIFICATES}")
        vm.run("xps sync", 120)
        check(vm.run("cat /var/lib/xps/sync/repo.toml") == "[packages]", "the index was not saved")
        passed("xps trusts a server only after its certificate is added to the system")

        evil = b'[packages.busybox]\nversion = "999"\n'
        for name, files in {
            "changed": {"/repo.toml": evil, "/repo.toml.sig": signature},
            "unsigned": {"/repo.toml": evil},
            "badly signed": {"/repo.toml": evil, "/repo.toml.sig": b"junk"},
        }.items():
            Repository.files = files
            output = fails(vm, "xps sync", 120)
            check("SECURITY: cannot verify" in output, f"unexpected error: {output}")
            kept = vm.run("cat /var/lib/xps/sync/repo.toml")
            check(kept == "[packages]", f"the {name} index was saved")
        passed("xps refuses an index that is changed, unsigned or badly signed, and keeps the old one")
        web.shutdown()
    vm.run("rm /etc/xps/keys/web.pub")
    vm.run(f"mv /root/xps.conf {CONFIG} && mv /root/certificates {CERTIFICATES} && xps sync")


def test_snapshot(vm):
    check(vm.run("awk '$2 == \"/\" { print $3 }' /proc/mounts") == "btrfs", "the root filesystem is not Btrfs")
    vm.run("lsblk --json --output NAME,FSTYPE | grep -q btrfs")
    print(vm.run("xps install iwd wireless-regdb", 240), flush=True)
    names = snapshots(vm)
    check(len(names) == 1 and names[0].startswith("pre-xps-1-"), f"unexpected snapshots: {names}")
    snapshot = f"/.snapshots/{names[0]}"
    check(vm.run(f"btrfs property get {snapshot} ro") == "ro=true", "the snapshot is writable")
    output = fails(vm, f"touch {snapshot}/usr/new")
    check("Read-only file system" in output, f"unexpected error: {output}")
    vm.run(f"test -x /usr/bin/iwctl && test ! -e {snapshot}/usr/bin/iwctl")
    vm.run(f"test -x {snapshot}/usr/bin/busybox")
    passed(f"xps install made the read-only snapshot {names[0]}")


def test_wifi(vm):
    """One simulated radio is the access point, and the other connects to it."""
    vm.run("modprobe mac80211_hwsim radios=2")
    vm.run("dinitctl start iwd")
    vm.run("for i in $(seq 30); do iwctl device list | grep -q wlan1 && break; sleep 1; done")
    vm.run("iwctl device wlan1 set-property Mode ap && sleep 2")
    vm.run("iwctl ap wlan1 start xync-test 'test password'")
    vm.run(
        "for i in $(seq 10); do iwctl station wlan0 scan; sleep 3;"
        " iwctl station wlan0 get-networks | grep -q xync-test && break; done"
    )
    vm.run("iwctl --passphrase 'test password' station wlan0 connect xync-test")
    vm.run("iwctl station wlan0 show | grep -E 'State +connected'")
    passed("iwd connected with WPA2")


def test_rollback(vm):
    before = root_subvolume(vm)
    vm.run("echo changed > /etc/after-snapshot")
    print(vm.run("xps rollback 1", 240), flush=True)
    vm.reboot()
    vm.login()
    check_secure_boot(vm)
    check(root_subvolume(vm) == before, "the root is in another subvolume")
    vm.run("test ! -e /etc/after-snapshot && test ! -e /usr/bin/iwctl")
    vm.run("test ! -e /var/lib/xps/local/iwd.toml && test -e /var/lib/xps/local/busybox.toml")
    check(len(snapshots(vm)) == 1, "the snapshots were lost")
    passed("xps rollback restored the system, and it starts with Secure Boot on")

    vm.run("xps sync && xps install expat", 120)
    names = snapshots(vm)
    check(len(names) == 2 and names[1].startswith("pre-xps-2-"), f"unexpected snapshots: {names}")
    passed("the restored system can install packages")


def test_prune(vm):
    before = root_subvolume(vm)
    origin = snapshots(vm)[0]
    vm.run(f"echo 'keep_snapshots = 3' >> {CONFIG}")
    for _ in range(3):
        vm.run("xps remove expat && xps install expat", 120)
    # The first one is what this system was restored from.
    numbers = [int(name.split("-")[2]) for name in snapshots(vm)]
    check(sorted(numbers) == [1, 6, 7, 8], f"unexpected snapshots: {snapshots(vm)}")
    check(origin in snapshots(vm), "the snapshot that the system was restored from is gone")
    passed("old snapshots are deleted after each transaction")

    vm.run("xps prune --keep 1 --dry-run | grep 'Would delete pre-xps-6-'")
    check(len(snapshots(vm)) == 4, "a dry run deleted snapshots")
    vm.run("echo changed > /etc/after-snapshot")
    vm.run("xps rollback 8", 240)
    vm.reboot()
    vm.login()
    check_secure_boot(vm)
    check(root_subvolume(vm) == before, "the root is in another subvolume")
    vm.run("test ! -e /etc/after-snapshot && test ! -e /var/lib/xps/local/expat.toml")
    vm.run("xps prune --keep 1")
    names = snapshots(vm)
    check(len(names) == 1 and names[0].startswith("pre-xps-8-"), f"unexpected snapshots: {names}")
    vm.run("xps install expat", 120)
    passed("the system can still be rolled back, and it starts with Secure Boot on")
    vm.run("sync")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--logs", type=Path)
    arguments = parser.parse_args()
    for tool in ("openssl", "qemu-system-x86_64"):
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
        # Before the VM starts, so that it is valid even if the VM's clock is behind.
        server = create_certificate(directory)
        try:
            with Machine("btrfs-network", disk, variables, logs, network=True) as vm:
                approve_certificate(vm)
                vm.login()
                check_secure_boot(vm)
                test_network(vm)
                test_certificates(vm, server)
                test_snapshot(vm)
                test_wifi(vm)
                test_rollback(vm)
                test_prune(vm)
        except Failure as error:
            sys.exit(f"FAIL: {error}")


if __name__ == "__main__":
    main()
