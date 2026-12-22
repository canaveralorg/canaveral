#!/bin/sh
# Acceptance for the layout that runs from memory, run inside the lab VM after
# building releases 1, 2 and 3 --broken with CANAVERAL_OS_LAYOUT=ram.
#   1. a machine without any disk boots over the network and forgets its state
#   2. a USB stick boots beside an installed disk, which stays untouched, and
#      the node keeps running once the stick is gone
#   3. installed on a disk: state survives an update and a rollback
#   4. installed on a disk whose state partition is missing: the node stops
# Usage: ram-scenario.sh [network|usb|disk|missing]...
# Each step has its own machine, so separate runs can go side by side.
set -eu
CANAVERAL_OS_RELEASES=${CANAVERAL_OS_RELEASES:-${CANAVERAL_OS_WORK:-$HOME/canaveral-os}/releases-buildroot-arm64-ram}
. "$(dirname "$0")/lib.sh"
node=ram
. "$(dirname "$0")/steps.sh"
[ "$mirror_port" = 8080 ] || { echo "the image's sysupdate transfers expect the mirror on port 8080" >&2; exit 2; }
[ $# -gt 0 ] || set -- network usb disk missing
echo "releases: $releases"

mirror=0
cleanup() { node_stop "$node"; if [ "$mirror" = 1 ]; then mirror_stop; fi; }
trap cleanup EXIT
trap 'exit 130' INT TERM

fresh() {
  dir=$(node_dir "$node")
  node_stop "$node"; sleep 1
  rm -rf "$dir"; mkdir -p "$dir"
  cp /usr/share/AAVMF/AAVMF_VARS.fd "$dir/vars.fd"
}
in_memory() { # in_memory OUTPUT: checks shared by the boots that keep nothing
  expect "root is a read-only erofs in memory" "$1" '^/dev/loop[0-9]* erofs ro'
  expect "/var is in memory" "$1" '^tmpfs tmpfs rw'
  expect "canaverald runs" "$1" '^core: active$'
}
# shellcheck disable=SC2016 # the node expands these
facts='findmnt -n -r -o SOURCE,FSTYPE,OPTIONS /; findmnt -n -r -o SOURCE,FSTYPE,OPTIONS /var; echo core: $(systemctl is-active canaveral-core); echo disks: $(ls /sys/block | grep -v ^loop); echo mounted: $(findmnt -n -r -o SOURCE | grep -E "^/dev/(vd|sd|nvme)"); free -m'

network() {
  step "network: no disk at all, booted over TFTP"
  fresh
  node_start_network "$node" "$releases/1" canaveral_1.efi; booted 1 0
  out=$(run "$facts"); echo "$out"
  in_memory "$out"
  expect "the machine has no disk" "$out" '^disks:$'
  run "echo gone-after-reboot > /var/lib/canaveral-marker" >/dev/null || die "cannot write /var"
  reboot_node; booted 1 "$reboot_off"
  out=$(run "ls -d /var/lib/canaveral-marker 2>/dev/null || echo marker: none")
  expect "a reboot starts from nothing" "$out" '^marker: none$'
}

usb() {
  step "usb: booted from a stick beside an installed Canaveral disk"
  fresh
  cp --sparse=always "$releases/1/canaveral_1.usb.raw" "$dir/usb.raw"
  cp --sparse=always "$releases/2/canaveral_2.raw" "$dir/disk.raw"
  before=$(sha256sum < "$dir/disk.raw")
  node_start "$node" -nic user,model=virtio-net-pci \
    -drive "if=none,id=stick,format=raw,file=$dir/usb.raw" -device qemu-xhci \
    -device usb-storage,id=usb-stick,drive=stick,bootindex=1 \
    -drive "if=none,id=disk,format=raw,file=$dir/disk.raw" -device virtio-blk-pci,drive=disk,bootindex=2
  booted 1 0
  out=$(run "$facts"); echo "$out"
  in_memory "$out"
  expect "it sees the stick and the disk" "$out" '^disks: sda vda$'
  expect "it mounted neither" "$out" '^mounted:$'
  node_monitor "$node" "device_del usb-stick"; sleep 5
  # Drop the page cache, so programs have to be read again from the image.
  out=$(run "echo 3 > /proc/sys/vm/drop_caches; $facts; cat /usr/bin/* /usr/lib/canaveral-core/* | wc -c")
  expect "the stick is gone" "$out" '^disks: vda$'
  expect "the node still runs without it" "$out" '^core: active$'
  run "systemctl poweroff" 20 >/dev/null 2>&1 || true
  node_wait "$node" "reboot: Power down" 0 120 || die "the node did not power off"
  [ "$(sha256sum < "$dir/disk.raw")" = "$before" ] || die "the installed disk changed"
  echo "ok: the installed disk is unchanged"
}

disk() {
  step "disk: installed, update to 2, roll back from 3"
  fresh; mirror=1; mirror_stop; rm -rf "$work/mirror"; mirror_start
  cp --sparse=always "$releases/1/canaveral_1.raw" "$dir/disk.raw"
  node_start "$node"; booted 1 0
  out=$(run "$facts; findmnt -n -o PARTLABEL /var; ls /efi/EFI/Linux"); echo "$out"
  expect "root is a read-only erofs in memory" "$out" '^/dev/loop[0-9]* erofs ro'
  expect "/var is the state partition" "$out" '^canaveral-var$'
  run "echo node-state-survives > /var/lib/canaveral-marker" >/dev/null || die "cannot write /var"
  publish 2; update
  out=$(run "ls /efi/EFI/Linux")
  expect "release 2 staged with 3 tries" "$out" 'canaveral_2+3-0\.efi'
  reboot_node; booted 2 "$reboot_off"
  node_wait "$node" "Finished.*Mark the Current Boot Loader Entry as Good" "$reboot_off" 60 || die "release 2 was not blessed"
  out=$(run "ls /efi/EFI/Linux; cat /var/lib/canaveral-marker"); echo "$out"
  expect "release 2 blessed" "$out" 'canaveral_2\.efi'
  expect "/var kept across the update" "$out" '^node-state-survives$'
  publish 3; update
  reboot_node; off=$reboot_off
  node_wait "$node" "canaveral-health: FAIL" "$off" 900 || die "release 3 never ran its probe"
  booted 2 "$off"
  boots=$(node_log "$node" "$off" | grep -a -c "Kernel command line: .*canaveral.release=3 " || true)
  [ "$boots" -eq 3 ] || die "expected 3 boots of release 3, saw $boots"
  out=$(run "ls /efi/EFI/Linux; cat /var/lib/canaveral-marker"); echo "$out"
  expect "release 3 marked bad" "$out" 'canaveral_3+0-3\.efi'
  expect "/var kept across the rollback" "$out" '^node-state-survives$'
}

missing() {
  step "missing: installed, but the state partition is gone"
  fresh
  cp --sparse=always "$releases/1/canaveral_1.raw" "$dir/disk.raw"
  /usr/sbin/sfdisk --quiet --delete "$dir/disk.raw" 2
  node_start "$node"
  node_wait "$node" "Dependency failed for.*Local File Systems" 0 300 || die "the node did not stop on its missing state"
  sleep 30
  if node_log "$node" 0 | grep -a -E "canaveral-health: OK|Started.*[Cc]anaveral"; then die "the node came up blank"; fi
  echo "ok: the node stopped instead of starting blank"
}

for name in "$@"; do
  case $name in
    network|usb|disk|missing) node=ram-$name; "$name"; node_stop "$node" ;;
    *) echo "unknown step: $name" >&2; exit 2 ;;
  esac
done
step "PASS: $*"
