#!/usr/bin/env python3
"""Start a Wayland desktop in QEMU and test the packages of xync-wayland-base.

Usage: run.py [--logs DIR] DIRECTORY

DIRECTORY has disk.img from `secure-boot/build-disk.sh --graphics`. Secure Boot is enforced
with Microsoft's keys. The VM has a VirtIO graphics card without 3D, so Mesa draws on the
CPU, and Intel HD audio and VirtIO sound cards. The tests check that:
  - all programs and libraries in the image find the libraries they need
  - seatd is started by dinit, and udevd recognizes the keyboard
  - the graphics and sound drivers are loaded, and those of AMD and Intel cards exist
  - Vulkan and OpenGL work
  - a normal user can start sway with xync-session, without root
  - foot, fuzzel, waybar, swaybg and Xwayland run, and the screen really shows a picture
  - keys arrive in foot through libinput
  - PipeWire and WirePlumber find the sound cards
  - the desktop portal offers screen sharing and file dialogs
  - everything of the session stops together with the compositor

Needs QEMU and OVMF. Uses only the Python standard library. Screenshots go to the logs.
"""

import argparse
import json
import shutil
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from vm import (  # noqa: E402
    VARS,
    Failure,
    Machine,
    approve_certificate,
    check_libraries,
    check_secure_boot,
)

CONFIG = Path(__file__).resolve().parent / "sway.conf"
BACKGROUND = (0x33, 0x66, 0x99)
RUNTIME = "/run/user/1000"
DEVICES = ["-vga", "none", "-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci"]
DEVICES += ["-audiodev", "none,id=audio", "-device", "intel-hda", "-device"]
DEVICES += ["hda-duplex,audiodev=audio", "-device", "virtio-sound-pci,audiodev=audio"]


def check(condition, message):
    if not condition:
        raise Failure(message)


def passed(message):
    print(f"PASS: {message}", flush=True)


def wait(vm, command, message, timeout=90):
    """Wait until a shell command succeeds, and return its output."""
    try:
        return vm.run(
            f"for i in $(seq {timeout}); do {command} && break; sleep 1; done 2> /dev/null;"
            f" {command}",
            timeout * 4,
        )
    except Failure as failure:
        raise Failure(f"{message}\n{failure}") from None


def user(command):
    """Return a command that runs as the user, with access to the session."""
    environment = f"XDG_RUNTIME_DIR={RUNTIME} WAYLAND_DISPLAY=wayland-1"
    return f"su tester -c '{environment} {command}'"


def sway(command):
    return user(f"swaymsg -s $(ls {RUNTIME}/sway-ipc.*) {command}")


def screenshot(vm, path):
    """Return the pixels of the screen, and save them as a PPM file."""
    path.unlink(missing_ok=True)
    vm.monitor.sendall(f"screendump {path}\n".encode())
    size = -1
    for _ in range(50):
        time.sleep(0.2)
        if path.exists() and path.stat().st_size == size > 0:
            break
        size = path.stat().st_size if path.exists() else -1
    data = path.read_bytes()
    magic, width, height, _ = data.split(maxsplit=4)[:4]
    check(magic == b"P6", "QEMU made no screenshot")
    pixels = data[-int(width) * int(height) * 3 :]
    return [tuple(pixels[i : i + 3]) for i in range(0, len(pixels), 3)]


def share(pixels, color):
    return pixels.count(color) / len(pixels)


def test_libraries(vm):
    count = check_libraries(vm)
    passed(f"{count} programs and libraries find all the libraries they need")


def test_devices(vm):
    vm.run("dinitctl status seatd | grep -q STARTED && ls -l /run/seatd.sock | grep -q ' seat '")
    passed("dinit started seatd")
    vm.run("pidof udevd && ! pidof mdev")
    properties = vm.run("for f in /dev/input/event*; do udevadm info $f; done | cat")
    check("ID_INPUT_KEYBOARD=1" in properties, f"no keyboard in udev:\n{properties}")
    passed("udevd recognizes the keyboard")
    vm.run("ls -l /dev/dri/card0 | grep -q ' seat '")
    cards = vm.run("cat /proc/asound/cards")
    check("HDA" in cards and "irtIO" in cards, f"missing sound cards:\n{cards}")
    passed("the graphics and sound drivers are loaded")
    for driver in ("amdgpu", "i915", "xe", "snd-usb-audio"):
        vm.run(f"modprobe -D {driver} | grep -q {driver}.ko")
    vm.run("ls /usr/lib/firmware/amdgpu/*.zst /usr/lib/firmware/i915/*.zst > /dev/null")
    passed("the drivers and the firmware of AMD and Intel cards are installed")


def test_login(vm):
    # Ctrl+D ends the login prompt, and dinit has to start it again each time.
    vm.key(*["ctrl-d"] * 8)
    wait(vm, "pidof agetty > /dev/null", "the login prompt is gone after a few times Ctrl+D", 10)
    vm.run("dinitctl status getty-tty1 | grep -q STARTED")
    passed("the login prompt always comes back")


def test_vulkan(vm):
    summary = vm.run(user("vulkaninfo --summary") + " 2>&1", 180)
    check("llvmpipe" in summary, f"no Vulkan driver works:\n{summary}")
    passed("Vulkan works, with lavapipe")
    drivers = vm.run("ls /usr/share/vulkan/icd.d")
    for driver in ("radeon", "intel"):
        check(driver in drivers, f"no {driver} Vulkan driver: {drivers}")


def windows(node):
    yield node
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        yield from windows(child)


def test_session(vm, logs):
    text = CONFIG.read_text(encoding="utf-8")
    vm.run(f"cat > /tmp/sway.conf << 'END'\n{text}END\ntrue")
    vm.run("chown tester /tmp/sway.conf; mkdir -p /home/tester; chown 1000:1000 /home/tester")
    # Mesa draws wrong pictures on the CPU that QEMU 8.2 emulates, mostly with vectors of 256
    # bits. With 128 bits, small patches can still be missing, so the checks below allow for
    # that. The same packages draw everything right on a real CPU.
    vm.run(
        "su tester -c 'cd; export LP_NATIVE_VECTOR_WIDTH=128; xync-session sway -d -c /tmp/sway.conf > /tmp/sway.log 2>&1' &"
        " echo started"
    )
    wait(vm, sway("-t get_version > /dev/null"), "sway did not start", 120)
    vm.run("ps -eo user,comm | grep -q '^tester *sway$'")
    vm.run(f"[ $(stat -c %U:%a {RUNTIME}) = tester:700 ]")
    passed("a normal user started sway with xync-session")
    renderer = vm.run("grep -m 1 -i 'GL renderer' /tmp/sway.log")
    check("llvmpipe" in renderer, f"unexpected OpenGL renderer: {renderer}")
    passed(f"OpenGL works: {renderer.split(']')[-1].strip()}")
    outputs = json.loads(vm.run(sway("-r -t get_outputs"), 60))
    check(outputs and outputs[0]["active"], f"no active screen: {outputs}")

    wait(vm, "pidof Xwayland > /dev/null", "Xwayland did not start")
    passed("Xwayland runs")
    wait(vm, "pidof swaybg > /dev/null && pidof waybar > /dev/null", "swaybg or waybar stopped")
    for _ in range(60):
        empty = screenshot(vm, logs / "desktop.ppm")
        # The bar covers a strip at the top, so its row is not only background.
        width = outputs[0]["current_mode"]["width"]
        if share(empty, BACKGROUND) > 0.8 and share(empty[: width * 10], BACKGROUND) < 0.5:
            break
        time.sleep(2)
    else:
        log = vm.run("tail -n 20 /tmp/waybar.log /tmp/swaybg.log")
        raise Failure(f"the wallpaper or the bar is not on the screen:\n{log}")
    passed("the screen shows the wallpaper of swaybg and the bar of waybar")

    vm.run(sway('exec "foot 2> /tmp/foot.log"'))
    wait(vm, sway("-t get_tree") + " | grep -q foot", "foot did not open a window")
    time.sleep(5)
    vm.key(*"touch", "spc", "slash", *"tmp", "slash", *"typed", "ret")
    wait(vm, "[ -e /tmp/typed ]", "no keys arrived in foot")
    check(vm.run("stat -c %U /tmp/typed") == "tester", "foot does not run as the user")
    passed("foot runs a shell, and gets keys through libinput")
    pixels = screenshot(vm, logs / "foot.ppm")
    check(share(pixels, BACKGROUND) < 0.2, "the window of foot is not on the screen")
    check(len(set(pixels)) > 20, "foot draws no text")
    passed("the window of foot is on the screen")

    vm.run(sway('exec "fuzzel 2> /tmp/fuzzel.log"'))
    wait(vm, "pidof fuzzel > /dev/null", "fuzzel did not start")
    for _ in range(30):
        with_fuzzel = screenshot(vm, logs / "fuzzel.ppm")
        changed = sum(a != b for a, b in zip(pixels, with_fuzzel)) / len(pixels)
        if changed > 0.05:
            break
        time.sleep(2)
    else:
        raise Failure(f"fuzzel is not on the screen: {vm.run('tail /tmp/fuzzel.log')}")
    vm.key("esc")
    wait(vm, "! pidof fuzzel > /dev/null", "fuzzel did not close")
    passed("fuzzel opened and closed")


def test_sound(vm):
    status = wait(vm, user("wpctl status") + " | grep -A 30 Sinks:", "no sound with PipeWire")
    check(status.count("[vol:") >= 2, f"WirePlumber found too few devices:\n{status}")
    vm.run("ps -eo user,comm | grep -q '^tester *pipewire-pulse'")
    passed("PipeWire and WirePlumber found the sound cards")


def test_portal(vm):
    # The bus is private to the session, so take its address from there.
    address = "$(tr \"\\\\0\" \"\\\\n\" < /proc/$(pidof sway)/environ | grep ^DBUS_SESSION)"
    call = (
        "dbus-send --session --print-reply --reply-timeout=90000"
        " --dest=org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop"
        " org.freedesktop.DBus.Properties.Get string:org.freedesktop.portal.ScreenCast"
        " string:AvailableSourceTypes"
    )
    reply = vm.run(user(f"env {address} {call}") + " 2>&1", 180)
    # 1 is a whole screen.
    check("uint32" in reply and "uint32 0" not in reply, f"no screen sharing:\n{reply}")
    passed("the desktop portal offers to share the screen")
    # The dialogs themselves are tested in tests/installer/desktop.py.
    call = call.replace("ScreenCast", "FileChooser").replace("AvailableSourceTypes", "version")
    reply = vm.run(user(f"env {address} {call}") + " 2>&1", 180)
    check("uint32" in reply, f"no file dialogs:\n{reply}")
    passed("the desktop portal offers file dialogs")


def test_end(vm):
    vm.run(sway("exit") + " > /dev/null 2>&1 || true")
    names = "sway waybar swaybg pipewire wireplumber Xwayland xdg-desktop-portal"
    wait(vm, f"! pidof {names} > /dev/null", "a program of the session still runs")
    vm.run("! ps -eo user,comm | grep '^tester'")
    passed("everything of the session stopped with sway")


def main():
    parser = argparse.ArgumentParser(description="Test the desktop packages.")
    parser.add_argument("directory", type=Path)
    parser.add_argument("--logs", type=Path, help="keep the console logs and screenshots here")
    arguments = parser.parse_args()

    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        logs = (arguments.logs or work).resolve()
        logs.mkdir(parents=True, exist_ok=True)
        variables = work / "vars.fd"
        shutil.copyfile(VARS, variables)
        drive = f"if=virtio,format=raw,snapshot=on,file={arguments.directory / 'disk.img'}"
        try:
            with Machine(
                "graphics", ["-drive", drive, *DEVICES], variables, logs, memory=4096
            ) as vm:
                approve_certificate(vm)
                vm.login()
                check_secure_boot(vm)
                try:
                    test_devices(vm)
                    test_libraries(vm)
                    test_login(vm)
                    test_vulkan(vm)
                    test_session(vm, logs)
                    test_sound(vm)
                    test_portal(vm)
                    test_end(vm)
                except Failure:
                    # Send what helps to find the cause to the console log.
                    vm.send("tail -n 60 /tmp/*.log; dinitctl list; ps; dmesg | tail -n 30")
                    time.sleep(5)
                    raise
        except Failure as failure:
            print(f"FAIL: {failure}", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
