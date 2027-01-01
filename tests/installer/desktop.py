"""Tests the desktops of an installed system. Used by run.py next to this file."""

import re
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from vm import Failure, check_libraries  # noqa: E402

RUNTIME = "/run/user/1000"
# A graphics card without 3D, so Mesa draws on the CPU, and a sound card.
OTHERS = ["-device", "virtio-keyboard-pci"]
OTHERS += ["-audiodev", "none,id=audio", "-device", "virtio-sound-pci,audiodev=audio"]
# Like in many VMs, the screen does not tell its size.
DEVICES = ["-vga", "none", "-device", "virtio-gpu-pci,edid=off", *OTHERS]
# A graphics card that can only show pictures, like the one of Hyper-V.
SIMPLE_DEVICES = ["-vga", "std", *OTHERS]
# That one is also on a bus that libdrm does not know. QEMU has no such card, so this library
# makes the same functions fail in the same way.
UNKNOWN_CARD = """
int drmGetDevice(int fd, void **device) { return -22; }
int drmGetDevice2(int fd, unsigned flags, void **device) { return -22; }
int drmGetDeviceFromDevId(unsigned long id, unsigned flags, void **device) { return -22; }
int drmGetDevices(void **devices, int max) { return 0; }
int drmGetDevices2(unsigned flags, void **devices, int max) { return 0; }
"""
# The argument of xync-session, what it starts, and a command that checks the settings.
DESKTOPS = {
    "hyprland": (
        "hyprland",
        "Hyprland",
        "hyprctl -i 0 version | grep -q ^Hyprland && ! hyprctl -i 0 configerrors | grep ."
        " && hyprctl -i 0 monitors | grep -q \"scale: 1$\"",
    ),
    "niri": ("niri", "niri", "niri validate"),
    # It checks its renderer too, and does not have the environment of xync-session here.
    "swayfx": ("sway", "sway", "WLR_RENDERER_ALLOW_SOFTWARE=1 sway --validate"),
}


def check(condition, message):
    if not condition:
        raise Failure(message)


def wait(vm, command, message, timeout=120):
    """Wait until a shell command succeeds."""
    try:
        return vm.run(f"n=0; until {command}; do n=$((n + 1)); [ $n -lt {timeout} ] || break;"
                      f" sleep 1; done; {command}", timeout * 3)
    except Failure as failure:
        raise Failure(f"{message}\n{failure}") from None


def user(command, bus=False):
    """Return a command that runs as the user, with the session's bus if `bus` is set."""
    environment = f"HOME=/home/ada XDG_RUNTIME_DIR={RUNTIME} WAYLAND_DISPLAY=wayland-1"
    if bus:
        # It is private to the session, so take its address from a program there. mako is only
        # one process, but niri starts others that have its name for a moment.
        environment += (
            ' $(tr "\\0" "\\n" < /proc/$(pidof mako)/environ'
            " | grep ^DBUS_SESSION_BUS_ADDRESS=)"
        )
    # The shell of the user is zsh, which reads some of the arguments as patterns.
    return f"su -s /bin/sh ada -c 'export {environment}; {command}'"


def providers(test, vm):
    """Use the other sources of programs in the user's own shell. tests/providers/ has more."""
    def shell(command, timeout=120):
        return vm.run(f"su -l ada -c 'zsh -ic \"{command}\"' 2>&1", timeout)

    remotes = shell("flatpak remotes --columns=name | cat")
    check(remotes == "flathub", f"the remotes of Flatpak are {remotes!r}")
    info = shell("podman info --format {{.Host.Security.Rootless}},{{.Store.GraphDriverName}}")
    check(info == "true,overlay", f"podman info says {info!r}")
    version = shell("nix --version", 600)
    check(version.endswith("nix (Nix) 2.36.1"), f"nix --version says {version!r}")
    vm.run("mountpoint -q /nix && [ $(stat -c %U /nix) = ada ]")
    test.passed("Flatpak, Podman and Nix are ready for the user")


def make_app(test, vm, packages_disk):
    """Install a Flatpak app that asks for a file, see ask-file.c."""
    vm.run(f"mkdir -p /run/packages && mount -t squashfs -o ro {packages_disk} /run/packages")
    vm.run("install -m 755 /run/packages/ask-file /tmp/ask-file && umount /run/packages")
    vm.run("echo 'only for the chosen program' > /home/ada/note && chown ada: /home/ada/note")
    vm.run(
        user(
            "mkdir /tmp/app && cd /tmp/app && mkdir -p platform/files/bin app/files/bin"
            " && printf \"[Runtime]\\nname=org.xyncos.Platform\\n\" > platform/metadata"
            " && printf \"[Application]\\nname=org.xyncos.Ask\\nruntime=org.xyncos.Platform/x86_64/1"
            "\\n\" > app/metadata && cp /tmp/ask-file app/files/bin/"
            " && flatpak build-export --runtime --files=files repository platform 1"
            " && flatpak build-finish --command=ask-file app"
            " && flatpak build-export repository app 1"
            " && flatpak remote-add --user --no-gpg-verify local repository"
            " && flatpak install --user -y --noninteractive local org.xyncos.Ask"
        ),
        300,
    )
    test.passed("a Flatpak app is ready to ask for a file")


def file_dialog(test, vm, name, logs):
    """Open a file with a program in a sandbox, which only sees the file that the user chooses."""
    scheme = vm.run(
        user(
            "gdbus call --session --timeout 90 --dest org.freedesktop.portal.Desktop"
            " --object-path /org/freedesktop/portal/desktop"
            " --method org.freedesktop.portal.Settings.ReadOne"
            " org.freedesktop.appearance color-scheme",
            bus=True,
        ),
        180,
    )
    check("uint32 1" in scheme, f"programs do not get told to be dark: {scheme}")
    vm.run(user("flatpak run org.xyncos.Ask > /tmp/asked 2>&1 &", bus=True))
    wait(vm, "pidof ask-file > /dev/null", "the app does not start")
    time.sleep(30)
    screenshot(vm, logs / f"{name}-dialog.ppm")
    # A key can arrive twice, as above. So type the whole path again if nothing comes back.
    for _ in range(5):
        vm.key("ctrl-a", hold=1)
        vm.key("slash", *"home", "slash", *"ada", "slash", *"note", hold=1)
        time.sleep(5)
        screenshot(vm, logs / f"{name}-dialog-path.ppm")
        vm.key("ret", hold=1)
        time.sleep(10)
        answer = vm.run("cat /tmp/asked")
        if answer:
            break
    check(answer.endswith("/note: only for the chosen program") and "/doc/" in answer,
          f"the app did not get the file: {answer!r}")
    test.passed(f"{name}: a Flatpak app can open the file that the user chooses")


def screenshot(vm, path):
    """Return the width of the screen and its pixels, and save them as a PPM file."""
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
    return int(width), [tuple(pixels[i : i + 3]) for i in range(0, len(pixels), 3)]


def near(color, other, distance=24):
    return all(abs(a - b) <= distance for a, b in zip(color, other, strict=True))


def launcher_visible(width, pixels):
    """Look for the upper edge of the launcher, a long green line above the middle."""
    rows = (pixels[width * y : width * (y + 1)] for y in range(200, 350))
    return any(sum(near(p, (0x3E, 0xCF, 0x9A)) for p in row) > 300 for row in rows)


def installed(test, vm):
    """Check what xcellent set up. Runs as root."""
    check(b"type:  xync-session Hyprland" in vm.raw, "the login does not explain it")
    groups = vm.run("id -nG ada").split()
    check({"audio", "seat"} <= set(groups), f"the user is not in all groups: {groups}")
    vm.run("dinitctl status seatd | grep -q 'State: STARTED' && [ -L /etc/dinit.d/boot.d/seatd ]")
    foreign = vm.run("find /home/ada ! -user ada -o ! -group ada")
    check(not foreign, f"files in the home directory that are not the user's:\n{foreign}")
    vm.run("diff -r /etc/skel/.config /home/ada/.config")
    test.passed("the settings of the desktop belong to the user, and seatd runs")


def icons(test, vm):
    """Check that a font has each icon in the settings of the bar."""
    text = vm.run("cat /etc/skel/.config/waybar/*.jsonc")
    codes = sorted(set(re.findall(r"\\u([0-9a-f]{4})", text)))
    check(len(codes) > 10, f"the bar has too few icons: {codes}")
    for code in [*codes, "1f600"]:
        font = "emoji" if len(code) > 4 else "JetBrainsMono Nerd Font"
        found = vm.run(f"fc-match -f '%{{family}}' '{font}:charset={code}'; echo;"
                       f" fc-list ':charset={code}' family | head -n 5")
        expected = "Noto Color Emoji" if len(code) > 4 else "JetBrainsMono Nerd Font"
        check(expected in found.splitlines()[0], f"no icon {code}: {found}")
    test.passed(f"the fonts have all {len(codes)} icons of the bar, and emoji")


def session(test, vm, name, logs, unknown_card=False):
    argument, program, validate = DESKTOPS[name]
    logs.mkdir(exist_ok=True)
    vm.run(f"rm -f /tmp/{name}")
    # See tests/graphics/run.py for the variable.
    preload = "export LD_PRELOAD=/tmp/unknown-card.so;" if unknown_card else ""
    vm.run(
        f"su - ada -c 'export LP_NATIVE_VECTOR_WIDTH=128; {preload}"
        f" xync-session {argument} > /tmp/{name}.log 2>&1' & echo started"
    )
    try:
        wait(vm, f"[ -S {RUNTIME}/wayland-1 ] && pidof {program} > /dev/null", f"no {program}")
        for part in ("waybar", "swaybg", "mako"):
            wait(vm, f"pidof {part} > /dev/null", f"{part} does not run")
        # Hyprland does not answer yet while it starts.
        wait(vm, user(validate), "the settings have errors")
        test.passed(f"{name}: a normal user can start it, and its settings have no errors")

        # The window is at the bottom, so look for the bar at the top.
        for _ in range(60):
            width, pixels = screenshot(vm, logs / f"{name}-empty.ppm")
            bar = pixels[: width * 44]
            if sum(near(p, (0xF2, 0xF5, 0xF9)) for p in bar) > 150 and sum(
                near(p, (0x3E, 0xCF, 0x9A)) for p in bar
            ) > 100:
                break
            time.sleep(3)
        else:
            raise Failure("the bar is not on the screen")
        check(len(set(pixels[width * 60 :])) > 100, "the wallpaper is not on the screen")
        test.passed(f"{name}: the screen shows the wallpaper and the bar")

        vm.key("meta_l-ret")
        wait(vm, "pidof foot > /dev/null", "Super+Return does not open the terminal")
        time.sleep(15)
        # A desktop that draws on the CPU can take longer for a picture than it takes until a
        # key repeats. So let go of each key before the desktop sees it, and try again if it
        # still types one twice.
        for _ in range(5):
            vm.key(*"touch", "spc", "slash", *"tmp", "slash", *name, "ret", hold=1)
            time.sleep(10)
            if vm.run(f"[ -e /tmp/{name} ] && echo yes || true") == "yes":
                break
        else:
            raise Failure("no keys arrive in the terminal")
        # The command is in the first lines of the window, in the colour of normal text. In
        # SwayFX, the CPU that QEMU 8.2 emulates loses it. QEMU 10.2 draws everything.
        for _ in range(40):
            width, pixels = screenshot(vm, logs / f"{name}-terminal.ppm")
            lines = [pixels[width * y + 14 : width * y + 500] for y in range(60, 130)]
            # The mouse pointer alone has about 60 such pixels.
            if sum(near(p, (0xF2, 0xF5, 0xF9)) for line in lines for p in line) > 100:
                break
            time.sleep(3)
        else:
            raise Failure("the text in the terminal is not on the screen")
        vm.run(
            user(
                "gdbus call --session --dest org.freedesktop.Notifications"
                " --object-path /org/freedesktop/Notifications"
                " --method org.freedesktop.Notifications.Notify"
                ' test 0 "" "It works" "A notification of mako" [] {} 30000',
                bus=True,
            ),
            120,
        )
        vm.key("meta_l-d")
        wait(vm, "pidof fuzzel > /dev/null", "Super+D does not open the launcher")
        # SwayFX needs most of a minute for it without a 3D graphics card.
        for _ in range(60):
            if launcher_visible(*screenshot(vm, logs / f"{name}-programs.ppm")):
                break
            time.sleep(3)
        else:
            raise Failure("the launcher is not on the screen")
        vm.key("esc")
        test.passed(f"{name}: the keys open the terminal and the launcher, and mako takes messages")

        portal(vm)
        test.passed(f"{name}: the desktop portal offers to share the screen")
        if not unknown_card:
            file_dialog(test, vm, name, logs)

        vm.key("meta_l-shift-e")
        if name == "niri":
            # It asks first.
            time.sleep(5)
            vm.key("ret")
        names = f"{program} waybar swaybg mako foot pipewire xdg-desktop-portal Xwayland"
        names += " xdg-desktop-portal-gtk xdg-document-portal dconf-service"
        wait(vm, f"! pidof {names} > /dev/null", "a program of the session still runs")
        test.passed(f"{name}: everything stops with it")
    except Failure:
        screenshot(vm, logs / f"{name}-failed.ppm")
        vm.send(f"tail -n 80 /tmp/{name}.log; ps; dmesg | tail -n 20")
        time.sleep(5)
        raise


def portal(vm):
    reply = vm.run(
        user(
            "dbus-send --session --print-reply --reply-timeout=90000"
            " --dest=org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop"
            " org.freedesktop.DBus.Properties.Get string:org.freedesktop.portal.ScreenCast"
            " string:AvailableSourceTypes 2>&1",
            bus=True,
        ),
        180,
    )
    # 1 is a whole screen.
    check("uint32" in reply and "uint32 0" not in reply, f"no screen sharing:\n{reply}")


def install_others(test, vm, packages_disk):
    """Install the other desktops with xps, like someone who wants to try them later."""
    vm.run(f"mkdir -p /run/packages && mount -t squashfs -o ro {packages_disk} /run/packages")
    vm.run("cp /run/packages/test.pub /etc/xps/keys/")
    vm.run("echo 'repository = \"file:///run/packages\"' > /etc/xps/xps.conf && xps sync", 120)
    vm.run("xps install xync-desktop-niri xync-desktop-swayfx 2>&1 | tail -n 5", 900)
    test.passed("the other desktops can be installed next to it")
    count = check_libraries(vm)
    test.passed(f"{count} programs and libraries find all the libraries they need")
