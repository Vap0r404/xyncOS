#!/usr/bin/env bash
# Build the xyncOS live ISO, signed for UEFI Secure Boot.
#
# Usage: build-iso.sh [options]
#   --repository URL  package repository (default: the rolling release)
#   --xps FILE        xps binary to install with (default: the one compiled in xps/)
#   --trust FILE      public key that also may sign the repository, only for the build
#   --rootfs DIR      staging directory, must not exist (default: /tmp/xync-rootfs)
#   --output DIR      where to put the ISO (default: dist)
#   --keys DIR        sign with PK, KEK and db from here (.key and .crt, PEM)
#                     instead of new keys that are deleted after the build
#   --dry-run         check the inputs and print the commands without running them
#
# Needs no root privileges. The ISO starts with shim, which PCs trust through
# Microsoft's signature. On the first boot, the user approves the certificate that is
# on the EFI system partition as xyncos-mok.cer. Alternatively, the firmware's own keys
# can be replaced with the certificates in /secureboot on the ISO. Private keys never
# leave the temporary directory or --keys.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repository=https://github.com/Vap0r404/xyncOS/releases/download/x86_64_v3-rolling
xps="$here/../xps/target/x86_64-unknown-linux-musl/release/xps"
trust=
rootfs=/tmp/xync-rootfs
output=dist
keys=
dry_run=false

# xcellent and what it runs, and the network. xps adds what these depend on.
packages=(xync-filesystem busybox busybox-applets dinit linux-mainline limine sbctl shim xps
  glibc gcc-libs btrfs-progs util-linux ca-certificates dhcpcd iwd linux-firmware-network
  wireless-regdb xcellent zsh cryptsetup kbd tzdata)
stub=/usr/lib/systemd/boot/efi/linuxx64.efi.stub
# The last console is the main one. The serial console is for the boot test.
cmdline="console=ttyS0,115200 console=tty0 lockdown=integrity"

die() {
  echo "error: $*" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  case $1 in
    --dry-run) dry_run=true ;;
    --repository | --xps | --trust | --rootfs | --output | --keys)
      [ $# -ge 2 ] || die "$1 needs a value"
      declare "${1#--}=$2"
      shift
      ;;
    *) die "unknown option: $1" ;;
  esac
  shift
done

run() {
  if $dry_run; then
    printf '%q ' "$@"
    echo
  else
    "$@"
  fi
}

step() {
  echo "==> $*"
}

# --- Check the inputs -------------------------------------------------------

missing=()
for tool in b2sum cpio mcopy mformat mksquashfs mmd openssl sbsiglist sbsign \
  sbvarsign sbverify sha256sum ukify xorriso zstd; do
  command -v "$tool" > /dev/null || missing+=("$tool")
done
[ "${#missing[@]}" -eq 0 ] || die "missing tools: ${missing[*]}"
[ -f "$stub" ] || die "missing the UKI stub $stub"
[[ $repository =~ ^(https|file)://[^\"\\]+$ ]] || die "not an https:// or file:// URL: $repository"
$dry_run || [ -x "$xps" ] || die "not executable, compile it first: $xps"
[ -z "$trust" ] || [ -r "$trust" ] || die "cannot read $trust"
if [ -n "$keys" ]; then
  for name in PK KEK db; do
    for file in "$keys/$name.key" "$keys/$name.crt"; do
      [ -r "$file" ] || die "cannot read $file"
    done
  done
fi
[[ $rootfs == /* ]] || die "--rootfs must be an absolute path"
if [ -e "$rootfs" ] || [ -L "$rootfs" ]; then
  die "$rootfs already exists, remove it or use --rootfs"
fi

work="$(mktemp -d)"
made_rootfs=false
cleanup() {
  rm -rf "$work"
  if $made_rootfs; then rm -rf "$rootfs"; fi
}
trap cleanup EXIT

# --- Root filesystem --------------------------------------------------------

step "Installing packages into $rootfs"
# Not `mkdir -p`: never take over a directory that someone else made.
run mkdir -m 0755 "$rootfs"
if ! $dry_run; then made_rootfs=true; fi

# Point xps at the repository through the image's configuration, for the build only.
printf 'repository = "%s"\n' "$repository" > "$work/xps.conf"
run install -Dm644 "$work/xps.conf" "$rootfs/etc/xps/xps.conf"
[ -z "$trust" ] || run install -Dm644 "$trust" "$rootfs/etc/xps/keys/build.pub"
run "$xps" --root "$rootfs" sync
run "$xps" --root "$rootfs" install "${packages[@]}"
run rm -f "$rootfs/etc/xps/xps.conf" "$rootfs/etc/xps/keys/build.pub"

# Live image only: root logs in without a password, also on the serial console.
run sed -i 's/^root:!:/root::/' "$rootfs/etc/shadow"
run sed -i '/^root:/s|:/usr/bin/sh$|:/usr/bin/zsh|' "$rootfs/etc/passwd"
for service in getty-ttyS0 dhcpcd iwd; do
  run ln -s "../$service" "$rootfs/etc/dinit.d/boot.d/$service"
done
run install -m644 "$here/motd" "$rootfs/etc/motd"

if $dry_run; then
  kernel="$rootfs/usr/lib/modules/VERSION/vmlinuz"
else
  kernels=("$rootfs"/usr/lib/modules/*/vmlinuz)
  [ "${#kernels[@]}" -eq 1 ] || die "expected one kernel in $rootfs"
  kernel="${kernels[0]}"
  [ -f "$kernel" ] || die "no kernel in $rootfs"
fi
kernel_version="$(basename "$(dirname "$kernel")")"

step "Packing rootfs.squashfs"
iso="$work/iso"
mkdir -p "$iso/xyncos" "$iso/secureboot"
run mksquashfs "$rootfs" "$iso/xyncos/rootfs.squashfs" -comp zstd -Xcompression-level 19 \
  -all-root -no-progress -quiet

# --- Unified kernel image ---------------------------------------------------

step "Building the initramfs"
initramfs="$work/initramfs"
mkdir -p "$initramfs"/{bin,dev,proc,sys} "$initramfs"/live/{media,rootfs,rw,root}
install -m755 "$here/initramfs-init" "$initramfs/init"
run cp "$rootfs/usr/bin/busybox" "$initramfs/bin/busybox"
for applet in echo findfs mkdir mount sh sha256sum sleep switch_root; do
  ln -s busybox "$initramfs/bin/$applet"
done
# shellcheck disable=SC2016 # The inner shell expands these.
run bash -c 'cd "$1" && sha256sum rootfs.squashfs > "$2"' _ "$iso/xyncos" "$initramfs/rootfs.sha256"
# shellcheck disable=SC2016 # The inner shell expands these.
run bash -c 'set -o pipefail; cd "$1" && find . | sort | cpio -o -H newc -R 0:0 --quiet | zstd -q -19 -o "$2"' \
  _ "$initramfs" "$work/initrd.img"

step "Building xyncos-mainline.efi"
uki="$work/xyncos-mainline.efi"
run ukify build --linux="$kernel" --initrd="$work/initrd.img" --cmdline="$cmdline" \
  --os-release="@$rootfs/etc/os-release" --uname="$kernel_version" --stub="$stub" --output="$uki"

# --- Secure Boot ------------------------------------------------------------

if [ -z "$keys" ]; then
  step "Creating throwaway Secure Boot keys"
  keys="$work/keys"
  mkdir -m 0700 "$keys"
  for name in PK KEK db; do
    run openssl genpkey -quiet -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$keys/$name.key"
    run openssl req -new -x509 -key "$keys/$name.key" -sha256 -days 3650 \
      -subj "/CN=xyncOS test $name/" -out "$keys/$name.crt"
  done
fi

step "Signing the boot loader and the kernel image"
run cp "$rootfs/usr/share/limine/BOOTX64.EFI" "$work/BOOTX64.EFI"
config_hash="$(b2sum "$here/limine.conf" | cut -d ' ' -f 1)"
# Before signing, because this changes the executable.
run "$rootfs/usr/bin/limine" enroll-config "$work/BOOTX64.EFI" "$config_hash"
for image in "$work/BOOTX64.EFI" "$uki"; do
  run sbsign --key "$keys/db.key" --cert "$keys/db.crt" --output "$image.signed" "$image"
  run sbverify --cert "$keys/db.crt" "$image.signed"
done

# Certificates to enroll: .crt for tools, .der for firmware menus, and .auth for
# writing to the firmware variables. KEK and PK are signed by PK, and db by KEK.
# Writing a variable replaces it, so KEK and db also hold Microsoft's certificates:
# Windows and the firmware on graphics cards need them.
microsoft_owner=77fa9abd-0359-4d32-bd60-28f4e78f784b
# The signature covers the write mode, and sbvarsign assumes appending by default,
# which firmware rejects for a new PK.
attributes=NON_VOLATILE,BOOTSERVICE_ACCESS,RUNTIME_ACCESS,TIME_BASED_AUTHENTICATED_WRITE_ACCESS
owner="$(cat /proc/sys/kernel/random/uuid)"
for pair in PK:PK KEK:PK db:KEK; do
  name="${pair%:*}" signer="${pair#*:}"
  run openssl x509 -in "$keys/$name.crt" -outform DER -out "$iso/secureboot/$name.der"
  run install -m644 "$keys/$name.crt" "$iso/secureboot/$name.crt"
  run sbsiglist --owner "$owner" --type x509 --output "$work/$name.0.esl" "$iso/secureboot/$name.der"
  count=1
  if [ -d "$here/microsoft/$name" ]; then
    run install -Dm644 -t "$iso/secureboot/microsoft/$name" "$here/microsoft/$name"/*.der
    for certificate in "$here/microsoft/$name"/*.der; do
      run sbsiglist --owner "$microsoft_owner" --type x509 --output "$work/$name.$count.esl" "$certificate"
      count=$((count + 1))
    done
  fi
  # shellcheck disable=SC2016 # The inner shell expands these.
  run bash -c 'cat "$1".[0-9].esl > "$1.esl"' _ "$work/$name"
  run sbvarsign --attrs "$attributes" --key "$keys/$signer.key" --cert "$keys/$signer.crt" \
    --output "$iso/secureboot/$name.auth" "$name" "$work/$name.esl"
done

# --- ISO --------------------------------------------------------------------

step "Building the EFI system partition"
shim="$rootfs/usr/share/xync-shim"
esp="$work/esp.img"
if $dry_run; then
  esp_size=64M
else
  # The programs and 2 MiB for the filesystem itself, in KiB.
  programs=("$shim/shimx64.efi" "$shim/mmx64.efi" "$work/BOOTX64.EFI.signed" "$uki.signed")
  esp_size="$(($(du -kc "${programs[@]}" | tail -n 1 | cut -f 1) + 2048))K"
fi
run truncate -s "$esp_size" "$esp"
run mformat -i "$esp" -v XYNCOS_ESP ::
run mmd -i "$esp" ::/EFI ::/EFI/BOOT ::/EFI/Linux
# shim starts grubx64.efi from its own directory, or mmx64.efi (MokManager) if it does
# not trust that. Without fbx64.efi, it does not add boot entries to the firmware.
run mcopy -i "$esp" "$shim/shimx64.efi" ::/EFI/BOOT/BOOTX64.EFI
run mcopy -i "$esp" "$shim/mmx64.efi" ::/EFI/BOOT/mmx64.efi
run mcopy -i "$esp" "$work/BOOTX64.EFI.signed" ::/EFI/BOOT/grubx64.efi
# In lower case, because some firmware makes MokManager refuse ".CER".
run mcopy -i "$esp" "$iso/secureboot/db.der" ::/xyncos-mok.cer
run mcopy -i "$esp" "$here/limine.conf" ::/EFI/BOOT/limine.conf
run mcopy -i "$esp" "$uki.signed" ::/EFI/Linux/xyncos-mainline.efi

step "Building the ISO"
image="$output/xyncos-rolling-x86_64_v3.iso"
run mkdir -p "$output"
# The appended partition is the El Torito image for CDs and the EFI system
# partition for USB drives. There is no BIOS boot image.
run xorriso -as mkisofs -quiet -iso-level 3 -r -J -V XYNCOS \
  -append_partition 2 0xef "$esp" -appended_part_as_gpt \
  -e --interval:appended_partition_2:all:: -no-emul-boot \
  -o "$image" "$iso"
if ! $dry_run; then
  report="$(xorriso -indev "$image" -report_el_torito plain 2> /dev/null)"
  platforms="$(awk '/^El Torito boot img/ && $6 ~ /^[0-9]+$/ { print $7 }' <<< "$report" | sort -u)"
  [ "$platforms" = UEFI ] || die "expected only UEFI boot images, got: ${platforms:-none}"
  step "Built $image ($(du -h "$image" | cut -f 1))"
fi
