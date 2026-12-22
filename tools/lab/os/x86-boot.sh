#!/bin/sh
# Boot an x86-64 Canaveral OS release once and wait for its health probe.
# The lab VM is arm64, so QEMU emulates the machine (TCG) and a boot takes
# minutes. This checks the image boots and passes its probe; it does not
# replace a run on real x86-64 hardware.
# "Finished Wait for Network to be Online" means networkd configured the NIC.
# Usage: x86-boot.sh VERSION    (after CANAVERAL_OS_DEFCONFIG=canaveral_x86_64_defconfig buildroot-build.sh VERSION)
set -eu
. "$(dirname "$0")/lib.sh"
version=$1
valid_name "$version" || { echo "invalid version: $version" >&2; exit 2; }
node=x86-$version
dir=$(node_dir "$node")
node_stop "$node"
rm -rf "$dir"; mkdir -p "$dir"
cp --sparse=always "$work/releases-buildroot-x86-64/$version/canaveral_$version.raw" "$dir/disk.raw"
cp /usr/share/OVMF/OVMF_VARS_4M.fd "$dir/vars.fd"
trap 'node_stop "$node"' EXIT
qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 4 -m 2048 \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -drive if=pflash,format=raw,file="$dir/vars.fd" \
  -drive if=none,id=disk,format=raw,file="$dir/disk.raw" \
  -device nvme,drive=disk,serial=canaveral \
  -nic user,model=e1000e \
  -chardev "socket,id=s0,path=$dir/serial.sock,server=on,wait=off,logfile=$dir/serial.log" \
  -serial chardev:s0 -display none -monitor none \
  -daemonize -pidfile "$dir/qemu.pid"
if node_wait "$node" "canaveral-health: OK release $version" 0 1500 &&
   node_wait "$node" "Finished.*Wait for Network to be Online" 0 10; then
  node_log "$node" 0 | grep -a -E "Kernel command line|nvme0n1|e1000e|Wait for Network to be Online|canaveral-health" | head -n 12
  echo "PASS: x86-64 release $version booted from NVMe, configured its NIC and passed its probe"
else
  node_log "$node" 0 | tail -n 40
  echo "FAIL: x86-64 release $version did not configure its NIC and pass its probe" >&2
  exit 1
fi
