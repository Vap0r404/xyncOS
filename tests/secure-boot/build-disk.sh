#!/usr/bin/env bash
# Build a disk image of an installed xyncOS, for the tests in secure-boot/,
# btrfs-network/, graphics/, self-hosting/ and providers/.
#
# Usage: build-disk.sh [--dry-run] --repository DIR
#          (--old-kernel FILE | --btrfs | --graphics | --devel | --providers) --output DIR
#   --repository  directory from get-packages.py, with xps, all packages, and the key that
#                 their index is signed with
#   --old-kernel  another kernel, older than linux-mainline. It is installed first,
#                 and the image has linux-mainline in a repository to upgrade to.
#                 Needs built-in ext4, VFAT and virtio-blk.
#   --btrfs       install linux-mainline on Btrfs, in the subvolume @, with the network
#                 packages. The image has a repository with the other packages.
#   --graphics    like --btrfs, with xync-wayland-base, sway and a user named tester
#   --devel       like --btrfs, with base-devel, rust and a user named tester
#   --providers   like --btrfs, with a user named tester, and /home in the subvolume @home,
#                 as xcellent does, so that rollback leaves it alone. The repository in the image has
#                 everything in DIR, such as xync-providers to install.
#   --output      new directory for disk.img and mok.cer, the certificate to enroll
#
# Runs without root. The boot files are made by the hooks in the xync-boot package.
# Root has no password on this image: only use it for tests.
set -euo pipefail

dry_run=false
repository=
old_kernel=
btrfs=false
graphics=false
devel=false
providers=false
output=
esp_mib=256
root_mib=2048

die() {
  echo "error: $*" >&2
  exit 1
}
run() {
  if $dry_run; then
    printf '+'
    printf ' %q' "$@"
    echo
  else
    "$@"
  fi
}

while [ $# -gt 0 ]; do
  case $1 in
    --dry-run) dry_run=true ;;
    --btrfs) btrfs=true ;;
    --graphics) btrfs=true graphics=true ;;
    --devel) btrfs=true devel=true ;;
    --providers) btrfs=true providers=true ;;
    --repository | --old-kernel | --output)
      [ $# -ge 2 ] || die "$1 needs a value"
      name="${1#--}"
      declare "${name//-/_}=$2"
      shift
      ;;
    *) die "unknown argument: $1" ;;
  esac
  shift
done

for tool in fakeroot mcopy mke2fs mkfs.vfat python3 sfdisk zstd; do
  command -v "$tool" > /dev/null || die "missing tool: $tool"
done
[ -n "$output" ] || die "--output is missing"
[ ! -e "$output" ] || die "$output already exists"
if $btrfs; then
  [ -z "$old_kernel" ] || die "--old-kernel does not go together with the other kinds of images"
  kinds=0
  for kind in $graphics $devel $providers; do
    if $kind; then kinds=$((kinds + 1)); fi
  done
  [ "$kinds" -le 1 ] || die "--graphics, --devel and --providers do not go together"
else
  [ -r "$old_kernel" ] || die "cannot read the old kernel: ${old_kernel:-none given}"
fi
[ -d "$repository" ] || die "no such directory: ${repository:-none given}"
repository="$(realpath "$repository")"
[[ $repository != *[\"\\]* ]] || die "unsupported character in $repository"
[ -x "$repository/xps" ] || die "no xps binary in $repository"
for file in repo.toml repo.toml.sig test.key test.pub; do
  [ -f "$repository/$file" ] || die "no $file in $repository"
done
new_kernels=("$repository"/linux-mainline-*.xps)
if [ "${#new_kernels[@]}" -ne 1 ] || [ ! -f "${new_kernels[0]}" ]; then
  die "expected one linux-mainline package in $repository"
fi

scripts="$(realpath "$(dirname "${BASH_SOURCE[0]}")/../../scripts")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
rootfs="$work/rootfs"
esp="$work/esp"

mkdir "$work/packages"
cp "$repository"/repo.toml{,.sig} "$work/packages/"
for package in "$repository"/*.xps; do
  ln -s "$package" "$work/packages/"
done
packages=(xync-filesystem busybox dinit linux-mainline xync-boot xps)
services=(getty-ttyS0)
if $btrfs; then
  type=btrfs
  options="rootflags=subvol=@ "
  mount_options="subvol=@"
  packages+=(btrfs-progs ca-certificates dhcpcd util-linux)
  services+=(dhcpcd)
  if $graphics; then
    packages+=(sway vulkan-tools xync-wayland-base)
    repository_files=()
    root_mib=6144
  elif $devel; then
    packages+=(base-devel opendoas rust)
    repository_files=()
    root_mib=8192
  elif $providers; then
    packages+=(opendoas)
    repository_files=("$repository"/*.xps)
    root_mib=8192
  else
    # Something to install in the VM.
    repository_files=("$repository"/{dbus,expat,iwd,readline,wireless-regdb}-*.xps)
  fi
else
  type=ext4
  options=
  mount_options=defaults
  repository_files=("${new_kernels[0]}")

  echo "==> Packaging the old kernel"
  mkdir "$work/recipe"
  cp "$old_kernel" "$work/recipe/vmlinuz"
  cat > "$work/recipe/xps.toml" << 'END'
[package]
name = "linux-mainline"
version = "0.0.1"
release = 1
description = "An older kernel to upgrade from"
license = "GPL-2.0-only"

[build]
steps = ['install -Dm644 "$RECIPE_DIR/vmlinuz" "$PKGDIR/usr/lib/modules/$VERSION/vmlinuz"']

[hooks]
post_install = ["rebuild-uki", "sign-efi"]
END
  rm "$work/packages/$(basename "${new_kernels[0]}")"
  run python3 "$scripts/build-recipe.py" --output "$work/packages" "$work/recipe/xps.toml"
  run python3 "$scripts/update-repo-index.py" "$work/packages/repo.toml" \
    "$work/packages/linux-mainline-0.0.1-1-x86_64_v3.xps"
  run "$repository/xps" sign "$work/packages/repo.toml" --key-file "$repository/test.key"
fi

echo "==> Installing the system"
mkdir -p "$rootfs/etc/xps"
printf 'repository = "file://%s"\n' "$work/packages" > "$rootfs/etc/xps/xps.conf"
install -Dm644 "$repository/test.pub" "$rootfs/etc/xps/keys/test.pub"
run "$repository/xps" --root "$rootfs" sync
run "$repository/xps" --root "$rootfs" install "${packages[@]}"

echo "==> Configuring the system"
run sed -i 's/^root:!:/root::/' "$rootfs/etc/shadow"
for service in "${services[@]}"; do
  run ln -s "../$service" "$rootfs/etc/dinit.d/boot.d/$service"
done
if { $graphics || $devel || $providers; } && ! $dry_run; then
  # The same groups that xcellent adds a user to.
  echo "tester:x:1000:1000::/home/tester:/bin/sh" >> "$rootfs/etc/passwd"
  echo "tester:x:1000:" >> "$rootfs/etc/group"
  echo "tester::19000:0:99999:7:::" >> "$rootfs/etc/shadow"
  sed -i -E 's/^((audio|power|seat):.*:)$/\1tester/' "$rootfs/etc/group"
  # Like xcellent, after making the account.
  XPS_ROOT="$rootfs" "$rootfs/usr/lib/xps/hooks/subordinate-ids"
fi
if ! $dry_run; then
  mkdir -p "$rootfs/etc/kernel" "$rootfs/root/repository"
  echo "root=LABEL=xyncos-root rootfstype=$type ${options}console=tty0 console=ttyS0,115200 lockdown=integrity" \
    > "$rootfs/etc/kernel/cmdline"
  # The old kernel may have its character sets as modules, which are not installed.
  printf '%s\n' "LABEL=xyncos-root / $type $mount_options 0 1" \
    "LABEL=XYNC-ESP /boot vfat umask=0077,iocharset=default 0 2" >> "$rootfs/etc/fstab"
  if $providers; then
    echo "LABEL=xyncos-root /home btrfs subvol=@home 0 0" >> "$rootfs/etc/fstab"
  fi
  echo 'repository = "file:///root/repository"' > "$rootfs/etc/xps/xps.conf"
  cp "$repository"/repo.toml{,.sig} "${repository_files[@]}" "$rootfs/root/repository/"
fi

echo "==> Making the boot files with the hooks"
mkdir "$esp"
for hook in rebuild-uki sign-efi; do
  # The tools of this computer come first: the packaged ones may need newer libraries.
  run env XPS_ROOT="$rootfs" XYNC_ESP="$esp" \
    XYNC_STATE="$rootfs/var/lib/xync-secureboot" PATH="$PATH:$rootfs/usr/bin" \
    "$rootfs/usr/lib/xps/hooks/$hook"
done

echo "==> Writing the disk image"
image="$work/disk.img"
truncate -s "$((esp_mib + root_mib + 2))M" "$image"
run sfdisk --quiet "$image" << END
label: gpt
start=1MiB, size=${esp_mib}MiB, type=uefi, name=esp
size=${root_mib}MiB, type=linux, name=root
END
truncate -s "${esp_mib}M" "$work/esp.img"
run mkfs.vfat -F 32 -n XYNC-ESP "$work/esp.img"
run mcopy -s -i "$work/esp.img" "$esp/EFI" ::
# In the top directory too, where it is easy to find in MokManager. The name has to be
# in lower case: with some firmware, MokManager does not accept ".CER".
run mcopy -i "$work/esp.img" "$esp/EFI/xyncOS/xyncos-mok.cer" ::mok.cer
truncate -s "${root_mib}M" "$work/root.img"
# With fakeroot, the files belong to root in the image.
if $btrfs; then
  mkdir "$work/top"
  mv "$rootfs" "$work/top/@"
  subvolumes=(--subvol rw:@)
  if $providers; then
    mkdir "$work/top/@home"
    subvolumes+=(--subvol rw:@home)
  fi
  # A helper of D-Bus is not readable, not even for a normal user who owns the file.
  run chmod -R u+r "$work/top/@"
  # Use the packaged mkfs.btrfs with the packaged libraries. Older versions do not have
  # --subvol. The variables are for the shell that fakeroot starts, which sets
  # LD_LIBRARY_PATH for its own library.
  # mkfs.btrfs reads the owners in a way that fakeroot does not notice, unless it has to make
  # the same image every time. That is what the other two variables are for.
  # shellcheck disable=SC2016
  run env SOURCE_DATE_EPOCH="$(date +%s)" DETERMINISTIC_SEED=1 \
    fakeroot sh -c 'top=$1 lib=$1/@/usr/lib; shift; exec "$lib/ld-linux-x86-64.so.2" \
    --library-path "$lib:$LD_LIBRARY_PATH" "$top/@/usr/bin/mkfs.btrfs" -q -L xyncos-root \
    --rootdir "$top" "$@"' sh "$work/top" "${subvolumes[@]}" \
    --uuid "$(cat /proc/sys/kernel/random/uuid)" "$work/root.img"
else
  run fakeroot mke2fs -q -t ext4 -L xyncos-root -d "$rootfs" "$work/root.img"
fi
run dd if="$work/esp.img" of="$image" bs=1M seek=1 conv=notrunc,sparse status=none
run dd if="$work/root.img" of="$image" bs=1M seek="$((1 + esp_mib))" conv=notrunc,sparse \
  status=none
if ! $dry_run; then
  mkdir -p "$output"
  cp --sparse=always "$image" "$output/disk.img"
  cp "$esp/EFI/xyncOS/xyncos-mok.cer" "$output/mok.cer"
  echo "==> Built $output/disk.img"
fi
