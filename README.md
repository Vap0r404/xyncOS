<p align="center">
  <img src=".github/assets/banner.svg" alt="xyncOS: an independent Linux distribution, built from scratch" width="100%">
</p>

<p align="center">
  <a href="https://github.com/Vap0r404/xyncOS/actions/workflows/build-iso.yml"><img src="https://github.com/Vap0r404/xyncOS/actions/workflows/build-iso.yml/badge.svg?branch=main" alt="Build ISO"></a>
  <a href="https://github.com/Vap0r404/xyncOS/actions/workflows/installer-test.yml"><img src="https://github.com/Vap0r404/xyncOS/actions/workflows/installer-test.yml/badge.svg?branch=main" alt="Installer Test"></a>
  <a href="https://github.com/Vap0r404/xyncOS/actions/workflows/secure-boot-test.yml"><img src="https://github.com/Vap0r404/xyncOS/actions/workflows/secure-boot-test.yml/badge.svg?branch=main" alt="Secure Boot Test"></a>
  <a href="https://github.com/Vap0r404/xyncOS/actions/workflows/btrfs-network-test.yml"><img src="https://github.com/Vap0r404/xyncOS/actions/workflows/btrfs-network-test.yml/badge.svg?branch=main" alt="Btrfs and Network Test"></a>
</p>

<p align="center">
  <a href="https://github.com/Vap0r404/xyncOS/releases/download/iso-rolling/xyncos-rolling-x86_64_v3.iso"><b>Download the ISO</b></a>
  · <a href="#try-it">Try it</a>
  · <a href="#one-xps-for-every-source">Software</a>
  · <a href="#how-it-boots">How it boots</a>
  · <a href="#build-it-yourself">Build it yourself</a>
</p>

**xyncOS**, or the "**x**86-64-v3 **y**ielding **n**ative **c**ontinuity **OS**", is a rolling x86 Linux distribution that is not based on another one. It has its own
package manager, its own installer, and a boot chain that works with Secure Boot turned on. Its
more than 280 packages are built from source, with a few exceptions such as firmware, and what
we do not package is one command away: from Flathub, Arch, Debian or Nix.

> [!WARNING]
> xyncOS is young. It is tested in virtual machines, not yet on physical PCs or real graphics
> cards. The installer erases disks, so start in a VM and back up what matters to you.

## What makes it different

- **Undo for updates.** Every install, upgrade and removal takes a Btrfs snapshot first.
  `xps rollback` brings the old system back.
- **One command for all software.** `xps` installs our own packages, and drives Flatpak, Nix, and
  Arch and Debian in containers. The same program can be there from more than one of them.
- **Secure Boot without the pain.** Each computer makes its own signing key. You approve it
  once, and every kernel update after that is signed for you.
- **Final mainline kernels.** New Linux releases are picked up automatically, never release
  candidates. The previous kernel stays in the boot menu.
- **A small core.** `glibc` and dinit instead of systemd, and packages built for `x86-64-v3`
  processors.
- **Signed packages.** The list of packages has an Ed25519 signature, and every download a
  checksum in that list.
- **Encryption if you want it.** *xcellent* can encrypt everything except for the boot files
  with LUKS2. Each start then asks for your passphrase.
- **Friendly to Windows.** To dual-boot, *xcellent* only formats the one partition that you
  choose. Windows partitions with data on them are always refused.

## Desktops

Choose one in the installer, or none for only the command line. All three are Wayland
desktops with the same look, and `Super+Return` opens a terminal, `Super+D` the launcher.

| Desktop | What it is like | Start it with |
| --- | --- | --- |
| [Hyprland](https://hypr.land) (default) | tiles windows, with animations | `xync-session Hyprland` |
| [Niri](https://github.com/niri-wm/niri) | windows in a row that scrolls sideways | `xync-session niri` |
| [SwayFX](https://github.com/WillPower3309/swayfx) | tiles windows like i3, with blur and shadows. Very slow without a 3D graphics card, for example in most VMs | `xync-session sway` |

Their settings are in `~/.config`. To add another one later, run for example
`xps install xync-desktop-niri`.

## In the terminal

The command line is complete without a desktop too: the full GNU tools and Bash, `git`, `curl`,
`ssh`, `rsync`, `tmux`, `htop`, `nvim`, `nano` and `fastfetch`, with the manual of each one in
`man`. These run in the background:

| Service | What it does |
| --- | --- |
| `nftables` | a firewall that lets nobody connect to your computer, until you allow it in `/etc/nftables.d/` |
| `chronyd` | sets the clock from the internet |
| `metalog` | writes logs to `/var/log`, and deletes old ones |
| `zram-swap` | compressed swap in memory |

To let others log in over SSH, start the service `sshd`. The file `/etc/dinit.d/sshd` says how.

| To change | Edit | Then run |
| --- | --- | --- |
| the time zone | | `doas ln -sf ../usr/share/zoneinfo/Europe/Warsaw /etc/localtime` |
| the language | `/etc/locale.gen` and `/etc/locale.conf` | `doas locale-gen`, and log in again |
| the keyboard | `/etc/vconsole.conf` | `doas dinitctl restart console-setup`, and start the desktop again |

## xcellent, the installer

<p align="center">
  <img src=".github/assets/xcellent.png" alt="The xcellent installer asking for a disk, a computer name, a user and Secure Boot, then for confirmation" width="640">
</p>

A few questions, and nothing is changed until you confirm at the end. It can use a whole disk
or one partition next to another system, and sets up the language, the time zone, the keyboard
and encryption. For unattended installs, it takes a
[config file](xcellent/install.example.toml).

## Try it

You need a PC or VM with **UEFI**, an **x86-64-v3** processor (most since about 2015), an
internet connection, and at least 10 GiB of disk space.

1. Download the [ISO](https://github.com/Vap0r404/xyncOS/releases/download/iso-rolling/xyncos-rolling-x86_64_v3.iso).
2. Turn Secure Boot off in the VM or firmware settings, and start the ISO.
3. Log in as `root`. There is no password.
4. Run `xcellent`. A network cable works by itself; for Wi-Fi, connect with `iwctl` first.

If you choose Secure Boot in the installer, it shows a code at the end. Restart, and type the
code on the blue screen to approve your computer's key. Then turn Secure Boot back on.

<details>
<summary><b>Start the ISO with Secure Boot already on</b></summary>

The ISO starts with a loader that Microsoft signed, so most firmware accepts it. You approve
the ISO's own key once. Each new ISO has a new key.

1. In Hyper-V, choose the **Microsoft UEFI Certificate Authority** template first.
2. Start the ISO. At "Verification failed", press Enter, then any key within 10 seconds.
3. Choose **Enroll key from disk**, **XYNCOS_ESP**, **xyncos-mok.cer**, **Continue**, **Yes**
   and **Reboot**.

</details>

<details>
<summary><b>Install next to Windows</b></summary>

`xcellent` does not shrink Windows, so make room first:

1. In Windows, open Disk Management, shrink a drive, and create a new partition in the free
   space. Choose **Do not format this volume**.
2. If you use BitLocker, have your recovery key ready.
3. Start the ISO, run `xcellent`, and choose to use one partition.

Windows stays in the boot menu.

</details>

## xps, the package manager

```bash
xps sync                # get the lists of packages
xps search wi-fi        # find one, in all sources
xps install iwd         # take a snapshot, then install
xps upgrade --all       # take a snapshot, then update everything, from all sources
xps rollback            # list the snapshots, or go back to one
xps prune --dry-run     # see which old snapshots would be deleted
```

The list of packages is signed, and `xps` refuses one that somebody else changed. Every
download is checked against the SHA-256 checksum in that list. `xps` keeps the newest 10
snapshots, which you can change in `/etc/xps/xps.conf`: `/usr/share/xps/xps.conf` shows all
settings. It also refuses to remove a shell that somebody logs in with.

Run it as yourself. If it needs to change the system, it asks for your password with `doas`.

### One xps for every source

`xps install NAME` installs our own package. If we have none, it shows who else does, and you
choose. Or name the source yourself:

| Source | For example | What is behind it |
| --- | --- | --- |
| xyncOS | `xps install neovim` | our own packages, with snapshots and rollback |
| [Flathub](https://flathub.org) | `xps install flathub:org.mozilla.firefox` | Flatpak, each app in a sandbox |
| [Arch](https://archlinux.org) and the AUR | `xps install arch:yay` | Arch in a container, with Distrobox and Podman |
| [Debian](https://www.debian.org) | `xps install debian:htop` | Debian stable in a container |
| [Nix](https://nixos.org) | `xps install nix:ripgrep` | the Nix profile of one user |

```text
$ xps list git
Sources of git:

[xyncOS]   git  Installed      2.98.0-1  <- starts by default
[Flathub]  -    Not available
[Arch]     git  Installed      2.98.0-1
[Debian]   git  Not installed  1:2.47.3-0+deb13u1
[Nix]      git  Not installed  2.98.0
```

```bash
xps run arch:git status     # start the one from Arch, just now
xps default git arch        # or whenever you type git
xps remove arch:git         # ours stays
```

- `xps` asks before it installs the same program a second time. In the launcher, the others then
  have a label, such as "Firefox (Arch)".
- Your choice is only for you. Root and the scripts of the system always use our programs.
- **Nobody checks the recipes in the AUR.** `xps` shows you each one, and only builds it if you
  say yes. Programs from Arch, Debian and Nix can use all of your files.
- Nothing from other sources runs as root. Snapshots do not cover it, because it is in `/home`.

If you choose a desktop in the installer, all of this is there from the start. Otherwise run
`xps install xync-providers`, and log in again. Nix is for one user, whom `doas nix-setup USER` chooses if there is more than one.

### Shell and root

The shell is `zsh`, with suggestions, colours and completion. Your own settings go to `~/.zshrc`.

To run commands as root, use `doas`.
It remembers your password for 5 minutes in the same shell, until you log out or run `doas -L`.

## Build software

`xps install base-devel` adds compilers for C and C++, CMake, Meson, Python and everything
else that is needed to build most programs. `rust` and `cargo` are in the package `rust`.

You can also make your own packages, as with `makepkg` on Arch. A recipe says where the source
is and which steps build it, and [`recipes/`](recipes) has many examples:

```bash
xps build my-program/xps.toml            # makes my-program-1.0-1-x86_64_v3.xps
xps install ./my-program-1.0-1-x86_64_v3.xps
```

The steps never run as root, and a package from a file is also installed with a snapshot. Only
build and install what you trust: its programs run with your rights.

## How it boots

```mermaid
flowchart LR
    A[UEFI firmware] -->|trusts Microsoft| B[shim]
    B -->|trusts your key| C[Limine, with SBAT]
    C --> D[Signed kernel image]
    D --> E[dinit]
    E --> F[xyncOS]
```

`shim` is the loader from Fedora, unchanged. Limine and the kernel image are signed with the
key that was made on your computer. The key never leaves it. The loader in front of the kernel
is our own, small, and tested with broken images. The package `xync-boot` keeps all of this up
to date.

## What is in this repository

| Path | What it is |
| --- | --- |
| [`xps/`](xps) | the package manager, in Rust |
| [`xcellent/`](xcellent) | the installer, in Rust |
| [`recipes/`](recipes) | how each package is built |
| [`iso-builder/`](iso-builder) | builds the live ISO |
| [`tests/`](tests) | installs, updates, breaks and restores the system in QEMU |
| [`CLAUDE.md`](CLAUDE.md) | the rules and checks for working on xyncOS |

## Build it yourself

To build one package into `dist/`:

```bash
python3 scripts/build-recipe.py recipes/core/dinit/xps.toml
```

To build the live ISO from the published packages:

```bash
iso-builder/build-iso.sh
```

Both have a `--dry-run`. The tools they need are listed in the
[package list](scripts/build-dependencies.txt) and the [ISO workflow](.github/workflows/build-iso.yml).

## License

xyncOS's own code is under the [Eclipse Public License 2.0](LICENSE). Each package keeps the
license of its upstream project.
