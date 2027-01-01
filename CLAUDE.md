# xyncOS

Independent x86 rolling Linux distribution built from scratch: glibc + dinit,
final mainline kernels, UEFI-only Secure Boot, and built-in rollback.

## Current state
Look at the tree before relying on a tool.

| Path | Purpose | Status |
| --- | --- | --- |
| `xps/` | the `xps` package manager, in Rust | working |
| `xcellent/` | `xcellent`, the installer, in Rust | working |
| `recipes/<category>/<name>/xps.toml` | package recipes (`core`, `desktop`, `devel`, `extra`, `providers`, `wayland`) | `core` has the base system, `devel` the compilers and build tools, `extra` the everyday tools, the firewall and encryption, `providers` Flatpak, Podman, Distrobox and Nix, `wayland` the graphics, sound and desktops, `desktop` is empty |
| `scripts/build-dependencies.txt` | the Ubuntu packages that building all recipes needs | working |
| `scripts/install-tools.sh` | installs Ubuntu packages in the workflows, and avoids slow servers | working |
| `scripts/build-recipe.py` | builds an `.xps` package from a recipe | working |
| `scripts/build-packages.py` | builds packages that depend on each other, in order | working |
| `scripts/check-packages.py` | checks that packages declare the libraries and services they need | working |
| `scripts/update-repo-index.py` | adds packages to the `repo.toml` index | working |
| `scripts/published_index.py` | checks the signature of the published index, for the other scripts | working |
| `scripts/publish-packages.sh` | uploads packages and the index to the release, and deletes old versions | CI only |
| `scripts/old-packages.py` | names the old versions to delete, for the script above | working |
| `scripts/release-notes/` | the descriptions of the two releases | working |
| `tests/secure-boot/` | tests Secure Boot and kernel updates on an installed system | working |
| `tests/btrfs-network/` | tests the network, snapshots and rollback on Btrfs | working |
| `tests/graphics/` | starts a Wayland desktop from the packages in QEMU | working |
| `tests/installer/` | installs from the live ISO: alone, next to Windows, and with each desktop | working |
| `tests/self-hosting/` | builds and installs packages with `xps build` on an installed system | working |
| `tests/providers/` | uses Flatpak, Podman, Distrobox and Nix as a normal user on an installed system | working |
| `tests/sources/` | uses `xps` for programs from all sources on an installed system | working |
| `tests/xync-stub/` | runs the EFI stub on the build host with broken images | working |
| `iso-builder/` | builds the signed live ISO and boots it in QEMU | working |

- The recipe format is what `scripts/build-recipe.py` accepts, and it rejects
  unknown fields. The xps commands are what `xps --help` lists. Never invent a
  command, flag or recipe field, or report one as run. If a task depends on an
  undefined part, ask, or propose a definition in the PR description.
- `recipes/core/xync-boot` has the `rebuild-uki` and `sign-efi` hooks, and `glibc` the hook
  `locale-gen`, `shadow` the hooks `password-dates` and `subordinate-ids`, and `nix` the hook
  `nix-directory`. xps skips other hooks with a warning.
- Boot services are in `recipes/core/xync-filesystem/files/etc/dinit.d/`. A
  package's own services go to `/etc/dinit.d/` from its recipe. Users enable a
  service with a link in `/etc/dinit.d/boot.d/`.
- The official OS installer is called `xcellent`. Use that name for it everywhere.
- The live ISO has glibc, the network and `xcellent`, but none of the hooks and boot tools
  of an installed system: `xcellent` runs those inside the new system.
- When you add a real build or validation command, update this file in the same
  change.

## Future direction

This is a direction only: do not package, install or configure any of it until a task asks
for it. The order of the steps:

| Step | What |
| --- | --- |
| 10 | done: signed package index, and automatic deletion of old snapshots |
| 11 | terminal system. Part A, done: the full GNU tools, manual pages, everyday tools, time zones, languages, keyboard layouts, firewall and encryption. Part B, done: the tools to build software, and `xps build` |
| 12A | done: the other sources as packages: user namespaces and FUSE in the kernel, Flatpak, Podman, Distrobox and Nix |
| 12B | done: one `xps` for every source of software, and a new `README.md` |
| 13 | `xps craft`, which makes a package out of source code without a recipe |
| 14 and later | our own graphical environment, everywhere |

**Step 13:** `xps craft SOURCE [--save-recipe] [--ai]` builds and installs software that has no
recipe. SOURCE is the URL of a Git repository or of an archive, or a directory.

- It finds out how to build it from the files that are there, always in the same way:
  `Cargo.toml`, `meson.build`, `CMakeLists.txt`, `configure` or `configure.ac`, `go.mod`,
  `pyproject.toml`, `Makefile`. From that it makes an `xps.toml` with
  `-O3 -march=x86-64-v3 -flto=auto`, which `--save-recipe` keeps.
- If the build misses a library, it looks up which package has it, and tries again, up to three
  times. `provides.toml` lists the `.pc` files, CMake files and headers of every package. CI
  makes and signs it, like `repo.toml`.
- The result goes through `xps build --install`: with a snapshot first, and `xps remove` removes
  it completely.
- `--ai` is for projects that none of this works for. The user sets up which language model it
  asks. Every command needs the user's approval, and runs in a sandbox of `bwrap`.

**Step 14 and later**, in this order:

1. Qt 6 and Quickshell, and one shell of our own that is the same on Hyprland, Niri and SwayFX.
   It needs a simple mode for computers without 3D, and the keys must work without it.
2. A graphical live ISO: Niri with our own settings, a graphical `xcellent`, and a text mode
   to fall back to.
3. A login screen with `greetd` that starts the chosen desktop. If it fails, the text login
   comes back.
4. `xync-desktop`, a command and an app that install, remove and switch desktops and login
   screens through `xps`.

In the end only the minimal installation is without graphics.

### Layers of software

Software is planned to come in four layers:

1. **Native packages with `xps`:** a lean repository of about 400 to 800 core and desktop
   packages, built with `-O3 -march=x86-64-v3 -flto=auto` where upstream supports it, and
   protected by Btrfs snapshots and rollback.
2. **Flatpak with Flathub:** graphical desktop applications.
3. **Single-user Nix, Homebrew or `mise`:** the large number of command line and developer
   tools. They need our `glibc`.
4. **Distrobox with Podman:** containers for packages of the Arch AUR, Fedora and Debian.

A GitHub release holds at most 2,000 files. Once there are more than about 500 native
packages, split the repository into one release per category: `core-rolling`,
`wayland-rolling` and `extra-rolling`.

## Before you finish

A task is not done until, for everything you changed:

1. The syntax checks below pass.
2. The dry run for each affected component passes.
3. Your summary lists each command you ran and its result. If a check could not
   run (missing tool, blocked host, no dry-run mode yet), say which and why.
   Never describe a skipped check as passed.

Before you call a pull request or a batch of changes ready, audit all of it for security
problems and bugs, including the parts that tests do not reach: permissions, set-user-ID
files, services, what runs as root, untrusted input, downloads, workflow permissions, and
what happens if a step fails halfway. Fix what you find, or name it in the pull request.

When a numbered step of the project is merged, published and checked, give the user a
report of it in the chat, as plain text in one code block. Cover what was asked for and
its result, extras, what went wrong, changes from the request, known limits, published
packages and the status. Do not add suggestions or next steps.

Do not silence a check to make it pass. A `# shellcheck disable=SCxxxx` needs a
comment giving the reason.

## Shell scripts

Applies to every shell file, including shell-based recipes and service helpers.

```bash
bash -n path/to/script.sh        # sh -n for #!/bin/sh scripts
shellcheck -x path/to/script.sh  # add -s bash if the file has no shebang
```

- Bash scripts start with `set -euo pipefail`; quote expansions.
- Every script that builds, installs or writes images must support `--dry-run`:
  it validates inputs and prints the commands it would run, without root, and
  without writing outside a temporary directory. Add it with the script.

## xps packages

- Pin an exact upstream version and a SHA-256 for every source. Never use
  `SKIP`, a placeholder checksum, or a moving target such as `latest` or a branch.
- Compute the checksum from the file you downloaded, and verify upstream's
  signature or published checksum when there is one.
- Do not pin an archive that a GitLab server makes on demand (`/-/archive/`): its checksum
  changes. Use an uploaded release, or the Git repository with `commit` in the recipe. The
  SHA-256 is then the one of the `git archive` tar, as described in `build-recipe.py`.
- Steps run in order in one `bash` shell, from the unpacked source tree, with
  `CFLAGS`, `CXXFLAGS`, `LDFLAGS`, `PKGDIR`, `RECIPE_DIR` and `VERSION` set.
  Of the environment, they only see where the tools are and how to reach the network.
- Install into `$PKGDIR` only, never the build host's `/`.
- Declare runtime dependencies in `package.depends` and build dependencies in
  `build.depends`. Target glibc and dinit: do
  not add a systemd dependency or ship systemd units.
- Depend on `xync-filesystem` if the package installs into `/usr/sbin`, `/bin`,
  `/sbin` or `/lib*`: these are links, which must exist first.
- Packages are linked to the build host's libraries. Its glibc must not be newer than the
  one in `recipes/core/glibc`, and each library must have the same soname in both.
- Recipes outside of `recipes/core/` build against our own packages, not the build host's:
  `--packages DIR` unpacks what `build.depends` names into a temporary directory. List all
  needed recipes there. glibc and everything else in `recipes/core/` is the build host's, and so
  are the compilers and tools in `recipes/devel/`.
- `recipes/devel/` has the tools to build with, and `base-devel` pulls in most of them. Put
  libraries into `recipes/extra/`, so that packages use ours.
- A package of a library has its headers, its `.so` link and its `pkg-config` file. There are no
  `-devel` packages: in `build.depends`, `NAME-devel` means the library of the build host.
- `gcc` and `gcc-libs` are built from the same source, so update them together. The same goes for
  `elfutils` and `libelf`. Increase the `release` of `meson` if `python` gets a new minor version.
- A package must not contain the path of that directory. The build fails if one does: set
  the path with an option of the package, as `libxkbcommon` does.
- glibc does not support `-O3` or LTO. Do not use them for it or for `gcc-libs`.
- `busybox` installs only `/usr/bin/busybox`, for rescue. Installed systems get the full tools
  through `xync-base`, on which `xync-boot` depends. The live ISO has `busybox-applets`: links to
  BusyBox for everything in its file `applets`. That and `xync-base` cannot be installed
  together. Take a name out of `applets` if `util-linux`, `kbd` or `ncurses` installs it.
- Scripts of the packages in `recipes/core/` run with both sets of tools. Use only options that
  BusyBox and GNU have, or call `busybox NAME`.
- `xync-cli-tools` has the everyday tools. `xcellent` installs it by default.
- Keep manual pages: `build-recipe.py` compresses those in `/usr/share/man`.
- Only `doas`, `passwd`, `newuidmap`, `newgidmap` and `fusermount3` are set-user-ID, and
  `tests/providers/` fails if there is another one. Packages cannot have file capabilities, because
  `.xps` files do not keep them. `doas` replaces `su` and `sudo` for users.
- Settings of interactive shells go to `/etc/profile.d/NAME.sh`, which `/etc/shrc` and
  `/etc/zsh/zshrc` read. Write them for `sh`.
- zsh is the shell of every user, with its settings in `recipes/core/zsh/files/etc/zsh/`. The
  package `xync-filesystem` keeps `sh` for root, because it can be installed without zsh:
  `xcellent` and `build-iso.sh` change it. Scripts use `sh` or `bash`, never zsh.
- Service users are in `xync-filesystem`, in `passwd`, `group` and `shadow`.
- Increase `release` when the package changes but `version` does not.
- Validate with the dry run, then a real build as a normal user, as CI does: root hides
  permission errors. The build writes to `dist/` and
  nothing else outside a temporary directory. For `linux-mainline`, the kernel
  dry run below can replace the real build.

```bash
python3 scripts/build-recipe.py --dry-run recipes/core/dinit/xps.toml
python3 scripts/build-recipe.py recipes/core/dinit/xps.toml
```

- For recipes outside of `recipes/core/`, use `build-packages.py`. DIR gets the packages, and
  keeps those that have the version and release of their recipe:

```bash
python3 scripts/build-packages.py --dry-run --output DIR NAME...
python3 scripts/build-packages.py --release URL --output DIR NAME...
scripts/check-packages.py DIR
```

- `.github/workflows/build-packages.yml` builds changed recipes on PRs, and on
  `main` publishes them to the `x86_64_v3-rolling` release. New build
  dependencies must be added to `scripts/build-dependencies.txt`. To run it on a branch, start it
  with the recipe `changed`: only runs on `main` publish.
- The release `x86_64_v3-rolling` has the packages, and `iso-rolling` the live ISO. Of each
  package, the release keeps the version in the index and the one before it. Older ones are
  deleted after the new index is there, never before. To see what would go, without deleting it:

```bash
gh release view x86_64_v3-rolling --json assets | scripts/old-packages.py repo.toml
```

## xps package manager

Run in `xps/`:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo build --release --target x86_64-unknown-linux-musl
```

- The release build must be static. It needs `musl-tools` and the musl target
  (`rustup target add x86_64-unknown-linux-musl`). LTO is set in `Cargo.toml`.
- **Never run `xps` without `--root` on the build host.** The default root is `/`.
- `xps build` accepts the same recipes as `scripts/build-recipe.py`, and has to make the same
  packages: change both together. A test in `tests/cli.rs` compares them.
- The steps of a recipe never run as root. If root starts `xps build`, everything up to the
  finished package runs as the user `xps-build`. Never give that user, or the environment of a
  build, anything secret.
- `xps install ./FILE.xps` needs no repository. If there is a `FILE.xps.sig`, it has to be valid.
- Run `cargo test` as a normal user: as root, it cannot test builds.
- Map every path in the target root with `Root::resolve`. Joining paths by hand
  follows symlinks out of the root.
- Check everything that can fail before the snapshot and the first file change.
- Pruning must never delete a mounted snapshot, or the one the running system was restored from.
- Test changes to `src/btrfs.rs` on a loop-mounted Btrfs image, in a separate
  mount namespace. `cargo test` does not cover snapshots and rollback.
- Set the same version in `Cargo.toml` and `xps/xps.toml`, and increase it for
  every change users should get: `xps upgrade` compares versions only.
- `xps sync` only accepts a `repo.toml` with a valid `repo.toml.sig`, from a key in
  `/etc/xps/keys/*.pub` or the one in `xps/keys/xyncos-rolling.pub`, which is compiled in.
  Never add a way around this check, not even for tests: they sign with a throwaway key, which
  `get-packages.py` makes (`test.key` and `test.pub`).
- The secret key is only in the GitHub secret `XYNC_REPO_SIGNING_KEY`. Give it only to the step
  that runs `publish-packages.sh`, with an `xps` that was compiled in the same workflow. That
  script checks the published index before it signs a new one.
- To change the key: `xps keygen`, add the new public key to the file as a second line, publish
  xps, and change the secret after users had time to upgrade. Then remove the old line.
- `xps/xps.conf` shows all settings and their defaults. Keep it the same as `Config`.
- A hook `NAME` is the executable `/usr/lib/xps/hooks/NAME`, which gets the root
  to act on in `XPS_ROOT`. Hooks run on the live root only.
- `.github/workflows/build-xps.yml` checks PRs, and on `main` publishes `xps` and
  `xps.xps` to the rolling release.

### Programs from other sources

`xps/src/sources/` has `flathub:`, `arch:`, `debian:` and `nix:`. Without a prefix, `xps` installs
our own packages, and shows where else a program exists.

- It drives the real tools (Flatpak, Distrobox with Podman, Nix), and does not convert packages.
  The boxes are called `arch` and `debian`.
- Nothing of this may ever run as root. If root was called through `doas`, `Invoker::run` starts
  xps again as that user. If a user changes our own packages, `become_root` does only that part with `doas`.
- Start tools through `User::command`, which finds only those of the system. Scripts of ours that
  users run set `PATH=/usr/bin` for the same reason, because `xps default` puts scripts into
  `~/.local/bin`, which `xps/profile.sh` puts first. Root always gets our programs.
- Check names with `is_valid_id` before a tool gets them, and put `--` before them. Show text from
  the internet only through `printable`.
- Recipes of the AUR are shown completely, and built only if the user agrees to each one.
  Never add an option that skips this, or the question about a second copy of a program.
  Signing keys are fetched only by the full fingerprint in an approved recipe.
- `apt-get` takes unknown names as patterns: only give it a name that `apt-cache show` printed.
- `names.toml` lists programs whose names differ between the sources.
- Snapshots do not cover what these tools keep in home directories.
- After a change to this, or to a package in `recipes/providers/`, run this as a normal user. It
  needs internet access, and makes an Arch and a Debian box. It is a part of
  `.github/workflows/build-packages.yml`:

```bash
shellcheck -x tests/secure-boot/build-disk.sh
shellcheck -s sh xps/profile.sh
python3 -m py_compile tests/vm.py tests/get-packages.py tests/sources/run.py
tests/get-packages.py --with-depends --release URL --output DIR NAME...
tests/secure-boot/build-disk.sh --providers --repository DIR --output DISK
tests/sources/run.py DISK
```

- After a change to `xps build`, `recipes/devel/` or a package it builds with, run this as a
  normal user. It needs internet access. It is a part of `.github/workflows/build-packages.yml`:

```bash
shellcheck -x tests/secure-boot/build-disk.sh
python3 -m py_compile tests/vm.py tests/get-packages.py tests/self-hosting/run.py
tests/get-packages.py --with-depends --release URL --output DIR NAME...
tests/secure-boot/build-disk.sh --devel --repository DIR --output DISK
tests/self-hosting/run.py DISK
```

## xcellent installer

Run in `xcellent/`:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo build --release --target x86_64-unknown-linux-musl
target/x86_64-unknown-linux-musl/release/xcellent --dry-run --disks tests/disks.json \
  --config install.example.toml
```

- **Never run `xcellent` without `--dry-run` on the build host.** It erases disks.
- `install.example.toml` shows all fields of the config file. `xcellent` rejects others.
- Send every change through `System`, so that `--dry-run` stays complete. Check everything
  that can fail before the first change to the disk, including the package repository.
- Never format a Windows partition that has data, even with `overwrite`. An empty one is
  fine: Windows gives the partitions that users make for xyncOS the same type.
- Never format an existing EFI system partition, and change nothing on it outside
  `EFI/xyncOS`. `sign-efi` fills `EFI/BOOT` only if no other system uses it.
- Mount Btrfs subvolumes with `subvol=`, never `subvolid=`: `xps rollback` needs the names.
- With `encryption-passphrase`, the root partition is LUKS2 and opened as `/dev/mapper/xyncos`.
  `rebuild-uki` copies `cryptsetup`, its libraries, the line of `/etc/crypttab` and the keyboard
  layout into the initramfs. Never put a passphrase or a key there: the boot files are readable.
- New fields of the config file need a default, so that older files keep working.
- `desktop` in the config file is `hyprland`, `niri`, `swayfx` or `none`. It installs the package
  `xync-desktop-NAME` and copies `/etc/skel/.config` to the user's home directory.
- It edits files that `xync-filesystem` ships. Its tests read those files, so run them after
  a change there.
- Set the same version in `Cargo.toml` and `xcellent/xps.toml`, and increase it for every
  change.
- After a change to `xcellent`, the live ISO or a package it installs, run this as a normal
  user. It needs internet access:

```bash
python3 -m py_compile tests/vm.py tests/get-packages.py tests/installer/run.py
tests/get-packages.py --release URL --output DIR NAME...
iso-builder/build-iso.sh --repository file://DIR --xps DIR/xps --trust DIR/test.pub
tests/installer/run.py --repository DIR dist/xyncos-rolling-x86_64_v3.iso
```

- The package names and the URL are in `.github/workflows/installer-test.yml`, which does the
  same on PRs and after new packages are published. `.github/workflows/build-xcellent.yml`
  checks PRs, and on `main` publishes `xcellent.xps` to the rolling release.

## dinit services

```bash
dinit-check -d path/to/services service-name
```

- Pass a `-d` for each directory holding services it depends on. Without `-d`
  the host's own service directories are searched.
- `dinit-check` exits 1 on warnings too. Off the target system,
  `could not stat command executable` is expected when the package that ships
  that path exists. Anything else, such as `unknown setting` or
  `service description not found`, must be fixed.
- Older dinit releases call the tool `dinitcheck`. If it is not packaged, build
  it from https://github.com/davmac314/dinit with `make`; the binary is
  `src/dinit-check`.
- For `type = process`, run the daemon in the foreground. Use `bgprocess` with
  `pid-file` only if it cannot stay in the foreground.
- Declare ordering with `depends-on`, `depends-ms` or `waits-for`, never `sleep`.

## linux-mainline kernel

- Package final releases only: no `-rc`, `-next` or git snapshots. Use mainline,
  or the newest stable release while mainline is an `-rc`.
- `.github/workflows/mainline-kernel-watch.yml` maintains `version`, `release`,
  `source` and `sha256` in the recipe through `.github/scripts/kernel_watch.py`. Do not
  bump them by hand.
- Verify the kernel.org PGP signature, and pin the SHA-256 of the tarball.
- Keep configuration as a fragment over `defconfig`, in
  `recipes/core/linux-mainline/config`, not a full `.config`. The recipe fails if
  the kernel drops one of its options.
- Everything needed to mount the live root must be built in (`=y`): the initramfs
  has no modules.
- Keep `CONFIG_EFI_STUB=y`. Do not disable module signing or lockdown support;
  Secure Boot relies on them.
- Installing a kernel must leave the previous one bootable, for rollback. On an
  upgrade, xps keeps the old version's `/usr/lib/modules` files until the next one.

Dry run, from the unpacked source, with an output directory outside the repo:

```bash
FRAGMENT=recipes/core/linux-mainline/config  # as an absolute path
make O="$OUT" defconfig
./scripts/kconfig/merge_config.sh -O "$OUT" "$OUT/.config" "$FRAGMENT"
# merge_config.sh exits 0 even when it drops an option, so check each one:
while IFS= read -r line; do
  case $line in
    CONFIG_*=* | '# CONFIG_'*' is not set')
      grep -qxF -- "$line" "$OUT/.config" || echo "DROPPED: $line" ;;
  esac
done < "$FRAGMENT"
make O="$OUT" -j"$(nproc)" prepare
```

Any `DROPPED` line is a failure. Do not use `make -n`: the kernel build does not
support it on an unbuilt tree and it fails. `prepare` needs flex, bison, bc, and
the libelf and OpenSSL headers. Run a full `bzImage modules` build when asked,
or when a change adds patches; otherwise say it was not run.

## iso-builder

- UEFI only: no BIOS/CSM boot images, isolinux or MBR boot code.
- Run the shell checks, then the script with `--dry-run`. Do a real build only
  when asked, or in a disposable environment. After a real build, run all
  boot tests:

```bash
shellcheck -x iso-builder/*.sh iso-builder/initramfs-init
iso-builder/build-iso.sh --dry-run
iso-builder/build-iso.sh
iso-builder/test-iso.sh dist/xyncos-rolling-x86_64_v3.iso
iso-builder/test-iso.sh --shim dist/xyncos-rolling-x86_64_v3.iso
iso-builder/test-iso.sh --untrusted dist/xyncos-rolling-x86_64_v3.iso
```

- Run the boot tests as a normal user, as CI does: root hides permission errors.
- It installs with the `xps` that was compiled in `xps/`, so compile that first.
- To test packages that are not published, get them with `tests/get-packages.py`, and pass
  `--repository file:///that/directory --trust that/directory/test.pub`.
- Needed host packages are listed in `.github/workflows/build-iso.yml`, which
  publishes the ISO only after the boot tests pass.
- The ISO starts with `shim`, so that it boots on PCs that only trust Microsoft. Its
  own key has to be approved in MokManager, or be enrolled in the firmware.
- Boot files that Secure Boot does not check itself must be covered by a hash in
  something it does check: `limine.conf` in Limine's program (`grubx64.efi`), and
  `rootfs.squashfs` in the initramfs.
- The ISO's `KEK` and `db` key files must keep Microsoft's certificates from
  `iso-builder/microsoft/`, or enrolling them breaks dual boot with Windows.
- Never write to a block device. Output goes to a regular file in a build
  directory. Use `trap` to clean up mounts and loop devices on every exit path.
- After a real build, every boot image listed must have platform `UEFI`:

```bash
xorriso -indev path/to/image.iso -report_el_torito plain
```

## Boot files of an installed system

- The chain is firmware, `shim` (signed by Microsoft), Limine (as `grubx64.efi`),
  then the unified kernel image (UKI). shim accepts the last two because they are
  signed with a key that `sign-efi` makes on each machine, in
  `/var/lib/xync-secureboot/`, and that the user approves once in MokManager.
- `rebuild-uki` does nothing without `/etc/kernel/cmdline`, so the live image has no
  such file. An installer must create it and mount the ESP at `/boot`.
- Ship Fedora's shim files unchanged. A newer shim needs new hashes in the recipe,
  for the package and for each file. Verify the signature of the RPM.
- Every EFI program that shim starts needs a `.sbat` section. Increase our stub's
  generation in `stub.c` after fixing a Secure Boot bypass in it.
- After a change to `stub.c`, run its own test, and add a case for each new check:

```bash
shellcheck tests/xync-stub/run.sh
tests/xync-stub/run.sh
```

- Both hooks have a `--dry-run`. Send every change to the ESP or to the state directory
  through `run`, `save` or `replace`, so that it stays complete.
- Treat the ESP as untrusted: only sign files whose hash `rebuild-uki` recorded, and
  never replace a kernel image that works with one that has not been started.
- Limine only accepts the exact `limine.conf` whose hash is in its signed binary. The
  possible menus are built from `recipes/core/xync-boot/menus/`.
- After a change to `shim`, `limine`, `binutils`, `sbctl`, `xync-boot` or the hooks
  in xps, run this as a normal user. It needs internet access. `get-packages.py` only
  builds a package whose version or release is not published, so increase `release` first.
  It packages `xps` and `xcellent` from the compiled binaries, so compile them first.

```bash
shellcheck -x tests/secure-boot/build-disk.sh recipes/core/xync-boot/files/usr/bin/* \
  recipes/core/xync-boot/files/usr/lib/xync/* recipes/core/xync-boot/files/usr/lib/xps/hooks/*
python3 -m py_compile tests/vm.py tests/get-packages.py tests/secure-boot/run.py
tests/get-packages.py --dry-run --release URL --output DIR NAME...
tests/get-packages.py --release URL --output DIR NAME...
tests/secure-boot/build-disk.sh --dry-run --repository DIR --old-kernel VMLINUZ --output DISK
tests/secure-boot/build-disk.sh --repository DIR --old-kernel VMLINUZ --output DISK
tests/secure-boot/run.py DISK
```

- The package names and the URL are in `.github/workflows/secure-boot-test.yml`, which does
  the same on PRs, with Ubuntu's kernel as the old one, and after new packages are published.

## Network, snapshots and rollback

- xps needs `btrfs-progs` for snapshots: without it, xps fails on a Btrfs root.
- xps trusts the certificates in `ca-certificates` and a list that is built into it. The
  built-in list keeps it working on a root without `ca-certificates`.
- `dhcpcd` and `iwd` are not started by default. The live ISO and `xcellent` link them
  into `/etc/dinit.d/boot.d/`. `xcellent` does the same with `chronyd`, `metalog`, `nftables` and
  `zram-swap`, but nothing enables `sshd`.
- `/etc/nftables.conf` refuses all incoming connections. Exceptions are files in
  `/etc/nftables.d/`, which packages must not install. Ready ones go to
  `/etc/nftables.available/`, for the user to link.
- Network drivers that load firmware must be modules. Their firmware is in
  `linux-firmware-network`: a new driver needs its files added there.
- To update `ca-certificates`, use the `certdata.txt` of a Firefox release by commit ID,
  and set the date in the recipe to the day of the update.
- After a change to a package in the test image, `src/btrfs.rs` or the network options of
  the kernel, run this as a normal user. It needs internet access:

```bash
shellcheck -x tests/secure-boot/build-disk.sh
python3 -m py_compile tests/vm.py tests/get-packages.py tests/btrfs-network/run.py
tests/get-packages.py --dry-run --release URL --output DIR NAME...
tests/get-packages.py --release URL --output DIR NAME...
tests/secure-boot/build-disk.sh --btrfs --repository DIR --output DISK
tests/btrfs-network/run.py DISK
```

- The package names and the URL are in `.github/workflows/btrfs-network-test.yml`, which
  does the same on PRs and after new packages are published.

## Graphics, sound and Wayland

- `xync-wayland-base` pulls in everything except for a compositor. `sway` is packaged for
  the tests. `xync-session COMPOSITOR` starts one with a session bus and the user's services,
  which are in `/usr/lib/dinit.d/user/`.
- `eudev` replaces mdev as soon as it is installed: the service `mdevd` starts either one.
  Rules for devices go to `/usr/lib/udev/rules.d/`, and to `/etc/mdev.conf` if the base system
  needs them too. New groups go to `/etc/group` in `xync-filesystem`.
- Drivers of graphics cards must be modules. Their firmware is in `linux-firmware-graphics`.
- Mesa's shader compiler for Intel is built with clang and LLVM of the build host. The drivers
  use our `llvm`, which has no clang.
- GTK 3 is built for Wayland only.
- `xdg-desktop-portal-gtk` has the file dialogs, the settings and the messages for programs in a
  sandbox. Which portal does what is in `portals.conf` in `xync-wayland-base`.
- The compiled list of GSettings schemas is in `gtk3`, because only one package can have it. Our
  defaults, such as dark mode, are in `recipes/wayland/gsettings-desktop-schemas/`. Increase the
  `release` of `gtk3` after a change there, or if another package gets schemas.
- `xync-desktop-hyprland`, `xync-desktop-niri` and `xync-desktop-swayfx` are complete desktops.
  Their settings are in `/etc/skel/.config/`: what they share, such as the colours, is in
  `xync-desktop-common`. `xync-session` copies them for users who do not have any.
- Hyprland is configured in Lua (`hyprland.lua`). It does not read `hyprland.conf` anymore.
- `sway` and `swayfx` install the same program, so only one of them can be installed.
- Each icon in Waybar's settings must be in `jetbrains-mono-nerd`. The test checks it.
- Build Rust programs with `--locked`, so that their `Cargo.lock` pins the checksum of each crate.
- After a change to a recipe in `recipes/wayland/`, the kernel options for graphics or sound,
  or the boot services, run this as a normal user:

```bash
shellcheck -x tests/secure-boot/build-disk.sh
python3 -m py_compile tests/vm.py tests/get-packages.py tests/graphics/run.py
tests/get-packages.py --with-depends --release URL --output DIR NAME...
scripts/check-packages.py DIR
tests/secure-boot/build-disk.sh --graphics --repository DIR --output DISK
tests/graphics/run.py DISK
```

- After a change to a desktop or to how `xcellent` installs one, also build the live ISO from the
  same packages, as described under "xcellent installer", and run this. It installs Hyprland,
  starts it, then adds and starts the other two. It needs a newer QEMU than 8.2, which draws
  SwayFX without its text. Look at the pictures in the logs too:

```bash
python3 -m py_compile tests/installer/run.py tests/installer/desktop.py
tests/installer/run.py --only desktop --repository DIR dist/xyncos-rolling-x86_64_v3.iso
```

- The package names are in `.github/workflows/build-packages.yml`, which does the same before
  it publishes anything.

## Flatpak, Podman, Distrobox and Nix

- They are in `recipes/providers/`, and their libraries in `recipes/extra/`. `xync-providers`
  pulls in all four. `xcellent` installs it together with a desktop.
- They work for normal users without a service of root. Do not add polkit, the system helper of
  Flatpak, the daemon of Nix, or the socket of Podman.
- The kernel option `CONFIG_USER_NS` is on for them. `user.max_user_namespaces = 0` turns user
  namespaces off.
- The hook `subordinate-ids` gives every user a range in `/etc/subuid` and `/etc/subgid`.
  `xcellent` calls it after it has made the account.
- Users add Flathub for themselves, by `/etc/profile.d/flatpak.sh` at their first login. Its key
  is in `flathub.flatpakrepo`, and expires on 2027-06-14: get the new file before that.
- Podman must use the storage driver `overlay`, for root too: its driver for Btrfs makes
  subvolumes in the root file system, with which `xps rollback` refuses to work.
- Podman 6 has no `slirp4netns` anymore. `pasta`, from the package `passt`, replaces it.
- Nix is upstream's own build, because its programs only work in `/nix/store`. It belongs to one
  user, which `nix-setup USER` chooses. `/home/.nix` is mounted at `/nix`, so that snapshots and
  `xps rollback` leave it alone.
- What Nix installs comes last in `PATH`: programs of xyncOS start if there are two.
- After a change to one of these, to the kernel's options for them, or to `early-init`, run this
  as a normal user. It needs internet access. It is a part of
  `.github/workflows/build-packages.yml`:

```bash
shellcheck -x tests/secure-boot/build-disk.sh
shellcheck recipes/providers/nix/files/usr/bin/* recipes/providers/nix/files/usr/lib/xps/hooks/*
shellcheck -s sh recipes/providers/*/files/etc/profile.d/*.sh
python3 -m py_compile tests/vm.py tests/get-packages.py tests/providers/run.py
tests/get-packages.py --with-depends --release URL --output DIR NAME...
tests/secure-boot/build-disk.sh --providers --repository DIR --output DISK
tests/providers/run.py DISK
```

## Safety

- Never commit private keys, including Secure Boot and module signing keys, or
  tokens. Read them from a path given at build time.
- Do not commit build output: ISOs, kernels, packages or source tarballs.
- Do not put links to Claude sessions into commits, pull requests or comments. This repository is
  public.
- Do not install to, mount over or change the boot configuration of the host.
