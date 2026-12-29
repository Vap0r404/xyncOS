#!/usr/bin/env bash
# Boot the ISO in QEMU with UEFI Secure Boot enforced and wait for a login prompt.
#
# Usage: test-iso.sh [--untrusted] [--log FILE] [--timeout SECONDS] image.iso
#   --untrusted  enroll unrelated keys, and expect the firmware to reject the ISO.
#                As on most PCs, Microsoft's keys are enrolled in both cases.
#   --log        where to write the serial console (default: a temporary file)
#   --timeout    default: 300
#
# Enrolls the certificates from the ISO in a new, empty firmware variable store.
# Uses KVM if it is available.
set -euo pipefail

untrusted=false
log=
timeout=300
iso=
code=/usr/share/OVMF/OVMF_CODE_4M.secboot.fd
vars=/usr/share/OVMF/OVMF_VARS_4M.fd

die() {
  echo "error: $*" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  case $1 in
    --untrusted) untrusted=true ;;
    --log | --timeout)
      [ $# -ge 2 ] || die "$1 needs a value"
      declare "${1#--}=$2"
      shift
      ;;
    -*) die "unknown option: $1" ;;
    *) iso="$1" ;;
  esac
  shift
done
[ -f "$iso" ] || die "no such ISO: ${iso:-none given}"
[[ $timeout =~ ^[0-9]+$ ]] || die "not a number of seconds: $timeout"
for tool in openssl qemu-system-x86_64 virt-fw-vars xorriso; do
  command -v "$tool" > /dev/null || die "missing tool: $tool"
done
for file in "$code" "$vars"; do
  [ -f "$file" ] || die "missing the OVMF firmware: $file"
done

work="$(mktemp -d)"
qemu=
cleanup() {
  if [ -n "$qemu" ]; then kill "$qemu" 2> /dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT
log="${log:-$work/serial.log}"
: > "$log"

if $untrusted; then
  mkdir "$work/keys"
  for name in PK KEK db; do
    openssl req -new -x509 -newkey rsa:2048 -noenc -days 1 -subj "/CN=unrelated $name/" \
      -keyout /dev/null -out "$work/keys/$name.crt" 2> /dev/null
  done
else
  xorriso -osirrox on -indev "$iso" -extract /secureboot "$work/keys" 2> /dev/null
  # The directories on the ISO are read-only, so cleanup would fail without root.
  chmod -R u+w "$work/keys"
fi
owner="$(cat /proc/sys/kernel/random/uuid)"
virt-fw-vars --input "$vars" --output "$work/vars.fd" --secure-boot \
  --set-pk "$owner" "$work/keys/PK.crt" \
  --add-kek "$owner" "$work/keys/KEK.crt" \
  --add-db "$owner" "$work/keys/db.crt"

if [ -w /dev/kvm ]; then
  accel=(-accel kvm -cpu host)
else
  echo "KVM is not available, this will be slow"
  accel=(-accel "tcg,thread=multi" -cpu max)
fi

# SMM protects the variable store, so that the guest cannot turn Secure Boot off.
qemu-system-x86_64 -machine q35,smm=on "${accel[@]}" -smp 2 -m 2048 \
  -global driver=cfi.pflash01,property=secure,value=on \
  -drive if=pflash,format=raw,unit=0,readonly=on,file="$code" \
  -drive if=pflash,format=raw,unit=1,file="$work/vars.fd" \
  -cdrom "$iso" -nic none -display none -monitor none -no-reboot \
  -serial "file:$log" &
qemu=$!

if $untrusted; then
  expected='Access Denied|Security Violation'
else
  expected='xyncos login:'
fi
deadline=$((SECONDS + timeout))
result=
while [ -z "$result" ]; do
  if grep -aqE 'Kernel panic|initramfs: cannot start' "$log"; then
    result="the system did not start"
  elif grep -aqE "$expected" "$log"; then
    result=ok
  elif ! kill -0 "$qemu" 2> /dev/null; then
    result="QEMU exited"
  elif [ "$SECONDS" -ge "$deadline" ]; then
    result="no match for '$expected' after $timeout seconds"
  else
    sleep 1
  fi
done

if [ "$result" = ok ]; then
  if $untrusted; then
    if grep -aq 'Linux version' "$log"; then result="the kernel started without a trusted signature"; fi
  elif ! grep -aqi 'secure boot enabled' "$log"; then
    result="the kernel did not report Secure Boot"
  fi
fi
if [ "$result" != ok ]; then
  tail -n 60 "$log" >&2
  die "$result"
fi
if $untrusted; then
  echo "PASS: the firmware rejected the ISO without its keys"
else
  echo "PASS: booted to a login prompt with Secure Boot enforced"
fi
