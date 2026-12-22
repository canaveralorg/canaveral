#!/bin/sh
# Acceptance for the layout that runs from memory, run inside the lab VM after
# building releases 1, 2 and 3 --broken with CANAVERAL_OS_LAYOUT=ram.
#   network: a machine without any disk boots over the network and forgets its
#     state
#   usb: a USB stick boots beside an installed disk; neither changes, and the
#     node keeps running once the stick is gone
#   disk: installed on a disk, state survives an update and a rollback, and a
#     second installed disk in the same machine stays untouched
#   missing: installed, but the state partition is gone; the node stops, even
#     with another installed disk and a Canaveral USB stick attached
#   addon: installed, but the add-on that asks for the state is gone; the node
#     stops too
# Usage: ram-scenario.sh [network|usb|disk|missing|addon]...
# Each step has its own machine, so separate runs can go side by side.
set -eu
CANAVERAL_OS_RELEASES=${CANAVERAL_OS_RELEASES:-${CANAVERAL_OS_WORK:-$HOME/canaveral-os}/releases-buildroot-arm64-ram}
. "$(dirname "$0")/lib.sh"
node=ram
. "$(dirname "$0")/steps.sh"
[ "$mirror_port" = 8080 ] || { echo "the image's sysupdate transfers expect the mirror on port 8080" >&2; exit 2; }
[ $# -gt 0 ] || set -- network usb disk missing addon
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
media() { # media VERSION SUFFIX FILE: a copy of a release's disk or USB image
  cp --sparse=always "$releases/$1/canaveral-ram_$1.$2" "$dir/$3"
}
sum() { sha256sum < "$dir/$1"; }

network() {
  step "network: no disk at all, booted over TFTP"
  fresh
  node_start_network "$node" "$releases/1" canaveral-ram_1.efi; booted 1 0
  out=$(run "$ram_facts"); echo "$out"
  in_memory 1 "$out"
  expect "the machine has no disk" "$out" '^disks:$'
  # The same system started from a copy of the image in a file must not pass.
  # shellcheck disable=SC2016 # the node expands it
  out=$(run 'cat /dev/loop0 > /var/copy.erofs; mkdir /run/copy; mount -t erofs -o loop,ro /var/copy.erofs /run/copy; for d in dev proc sys; do mount --bind /$d /run/copy/$d; done; chroot /run/copy /usr/lib/canaveral-os/health; echo probe: $?; umount -R /run/copy')
  expect "the probe refuses a root that is a file" "$out" 'canaveral-health: FAIL: root is not in memory'
  expect "the probe reports the failure" "$out" '^probe: 1$'
  run "echo gone-after-reboot > /var/lib/canaveral-marker" >/dev/null || die "cannot write /var"
  reboot_node; booted 1 "$reboot_off"
  out=$(run "ls -d /var/lib/canaveral-marker 2>/dev/null || echo marker: none")
  expect "a reboot starts from nothing" "$out" '^marker: none$'
}

usb() {
  step "usb: booted from a stick beside an installed Canaveral disk"
  fresh; media 1 usb.raw usb.raw; media 2 raw disk.raw
  stick=$(sum usb.raw); disk=$(sum disk.raw)
  node_start "$node" -nic user,model=virtio-net-pci \
    -drive "if=none,id=stick,format=raw,file=$dir/usb.raw" -device qemu-xhci \
    -device usb-storage,id=usb-stick,drive=stick,bootindex=1 \
    -drive "if=none,id=disk,format=raw,file=$dir/disk.raw" -device virtio-blk-pci,drive=disk,bootindex=2
  booted 1 0
  out=$(run "$ram_facts"); echo "$out"
  in_memory 1 "$out"
  expect "it sees the stick and the disk" "$out" '^disks: sda vda$'
  core=/usr/lib/canaveral-core/canaverald
  before=$(run "sha256sum $core") || die "cannot read $core"
  node_monitor "$node" "device_del usb-stick"; sleep 5
  # Drop the page cache, so the program has to be read again from the image.
  after=$(run "sync; echo 3 > /proc/sys/vm/drop_caches && sha256sum $core") || die "cannot read $core without the stick"
  expect "a program reads the same without the stick" "$after" "^$before\$"
  out=$(run "$ram_facts")
  expect "the stick is gone" "$out" '^disks: vda$'
  in_memory 1 "$out"
  out=$(run "/usr/lib/canaveral-os/health; echo probe: \$?")
  expect "the probe still passes" "$out" "^probe: 0\$"
  # shellcheck disable=SC2016 # the node expands it
  out=$(run 'mkdir /run/lab; echo "exit 3" > /run/lab/systemctl; chmod +x /run/lab/systemctl; PATH=/run/lab:$PATH /usr/lib/canaveral-os/health; echo probe: $?')
  expect "the probe fails unless the state check succeeded" "$out" "canaveral-health: FAIL: nothing checked this disk"
  expect "the probe reports the failure" "$out" "^probe: 1\$"
  power_off
  [ "$(sum usb.raw)" = "$stick" ] || die "the stick changed"
  [ "$(sum disk.raw)" = "$disk" ] || die "the installed disk changed"
  echo "ok: the stick and the installed disk are unchanged"
}

disk() {
  step "disk: installed, update to 2, roll back from 3"
  fresh; mirror=1; mirror_stop; rm -rf "$work/mirror"; mirror_start
  media 1 raw disk.raw; media 3 raw other.raw; other=$(sum other.raw)
  # The other disk has the same partition labels and is found first.
  node_start "$node" -nic user,model=virtio-net-pci \
    -drive "if=none,id=other,format=raw,file=$dir/other.raw" -device virtio-blk-pci,drive=other,bootindex=2 \
    -drive "if=none,id=disk,format=raw,file=$dir/disk.raw" -device virtio-blk-pci,drive=disk,bootindex=1
  booted 1 0
  out=$(run "$ram_facts; ls /efi/EFI/Linux; findmnt -n -r -o SOURCE,FSTYPE /efi"); echo "$out"
  expect "root is a read-only erofs in memory" "$out" '^/dev/loop[0-9]* erofs ro'
  expect "/var is on the disk it was started from" "$out" '^/dev/vdb2 ext4 rw'
  expect "/efi is on the disk it was started from" "$out" '^/dev/vdb1 vfat$'
  run "echo node-state-survives > /var/lib/canaveral-marker" >/dev/null || die "cannot write /var"
  # A newer A/B release on the same mirror is not for this layout.
  decoy canaveral_9.efi canaveral_9.root-arm64.raw
  publish 2; update
  out=$(run "ls /efi/EFI/Linux")
  expect "release 2 staged with 3 tries" "$out" 'canaveral-ram_2+3-0\.efi'
  reboot_node; booted 2 "$reboot_off"
  blessed 2
  out=$(run "ls /efi/EFI/Linux; cat /var/lib/canaveral-marker"); echo "$out"
  expect "release 2 blessed" "$out" 'canaveral-ram_2\.efi'
  expect "/var kept across the update" "$out" '^node-state-survives$'
  publish 3; update
  reboot_node; off=$reboot_off
  node_wait "$node" "canaveral-health: FAIL: release 3 was built to fail" "$off" 900 || die "release 3 never ran its probe"
  booted 2 "$off"
  boots=$(node_log "$node" "$off" | grep -a -c "Kernel command line: .*canaveral.release=3 " || true)
  [ "$boots" -eq 3 ] || die "expected 3 boots of release 3, saw $boots"
  out=$(run "ls /efi/EFI/Linux; cat /var/lib/canaveral-marker"); echo "$out"
  expect "release 3 marked bad" "$out" 'canaveral-ram_3+0-3\.efi'
  expect "/var kept across the rollback" "$out" '^node-state-survives$'
  power_off
  [ "$(sum other.raw)" = "$other" ] || die "the other disk changed"
  echo "ok: the other installed disk is unchanged"
}

missing() {
  step "missing: installed, but the state partition is gone"
  fresh; media 1 raw disk.raw; media 2 raw other.raw; media 2 usb.raw usb.raw
  /usr/sbin/sfdisk --quiet --delete "$dir/disk.raw" 2
  other=$(sum other.raw)
  node_start "$node" -nic user,model=virtio-net-pci \
    -drive "if=none,id=other,format=raw,file=$dir/other.raw" -device virtio-blk-pci,drive=other,bootindex=2 \
    -drive "if=none,id=stick,format=raw,file=$dir/usb.raw" -device qemu-xhci -device usb-storage,drive=stick,bootindex=3 \
    -drive "if=none,id=disk,format=raw,file=$dir/disk.raw" -device virtio-blk-pci,drive=disk,bootindex=1
  node_wait "$node" "Dependency failed for.*Local File Systems" 0 300 || die "the node did not stop on its missing state"
  sleep 30
  node_log "$node" 0 | grep -a -q "Kernel command line: .*canaveral.release=1 " || die "it booted from another disk"
  if node_log "$node" 0 | grep -a -E "canaveral-health: OK|Started.*[Cc]anaveral"; then die "the node came up"; fi
  node_stop "$node"; sleep 2
  [ "$(sum other.raw)" = "$other" ] || die "the other disk changed"
  echo "ok: the node stopped, and did not use the other disk's state"
}

addon() {
  step "addon: installed, but the add-on that asks for the state is gone"
  fresh; media 1 raw disk.raw
  lost_addon -device virtio-blk-pci,drive=disk
  step "addon: the state partition is gone too"
  fresh; media 1 raw disk.raw
  /usr/sbin/sfdisk --quiet --delete "$dir/disk.raw" 2
  lost_addon -device virtio-blk-pci,drive=disk
  step "addon: the same on a USB disk that appears 15 seconds late"
  # An add-on that only slows USB disks down takes the place of the lost one.
  fresh; media 1 raw disk.raw
  lost_addon -device qemu-xhci -device usb-storage,drive=disk
  # Losing the disk must not read as a medium that keeps nothing. Stand-ins
  # take it away at two moments of the real check: as it reads the partition,
  # and right after it waited for the disk.
  step "addon: the USB disk goes away during the check"
  # shellcheck disable=SC2016 # the node expands it
  run 'mkdir -p /run/lab /run/systemd/system/canaveral-state-check.service.d; printf "#!/bin/sh\nexit 0\n" > /run/lab/udevadm; printf "#!/bin/sh\necho 1 > /sys/block/sda/device/delete\nexec /usr/bin/cat \"\$@\"\n" > /run/lab/cat; chmod +x /run/lab/*; printf "[Service]\nEnvironment=PATH=/run/lab:/usr/sbin:/usr/bin:/sbin:/bin\n" > /run/systemd/system/canaveral-state-check.service.d/lab.conf; systemctl daemon-reload; test -e /sys/block/sda' ||
    die "cannot prepare the check"
  still_stopped "start canaveral-core" "the disk this system was started from went away"
  run "rm /run/lab/cat; test ! -e /sys/block/sda" || die "the check did not lose the disk"
  still_stopped "start canaveral-core" "the disk this system was started from went away"
}
lost_addon() { # lost_addon QEMU_ARGUMENTS...: how disk.raw is attached
  start=$(/usr/sbin/sfdisk --json "$dir/disk.raw" | jq ".partitiontable.partitions[0].start")
  esp="$dir/disk.raw@@$((start * 512))"
  mdel -i "$esp" ::/loader/addons/state.addon.efi
  ukify build --stub=/usr/lib/systemd/boot/efi/addonaa64.efi.stub \
    --cmdline="usb_storage.delay_use=15" --output="$dir/slow.addon.efi" >/dev/null
  mcopy -i "$esp" "$dir/slow.addon.efi" ::/loader/addons/
  node_start "$node" -nic user,model=virtio-net-pci -drive "if=none,id=disk,format=raw,file=$dir/disk.raw" "$@"
  stopped 0 "this is an installed disk"
  node_log "$node" 0 | grep -a "Attached SCSI disk" || true
  # Leaving the emergency shell runs the check again.
  still_stopped default "this is an installed disk"
  still_stopped "start canaveral-core" "this is an installed disk"
}
still_stopped() { # still_stopped "SYSTEMCTL ARGUMENTS" REASON
  retry_off=$(log_size "$node")
  node_send "$node" "systemctl --no-block $1"
  stopped "$retry_off" "$2"
  echo "ok: systemctl $1 did not start it"
}
# Wait after byte OFFSET for the check to fail for REASON, then ask systemd in
# the emergency shell: canaverald never started since boot, nor is it about to.
stopped() { # stopped OFFSET REASON
  node_wait "$node" "canaveral-state: FAIL: $2" "$1" 300 || die "the check did not fail: $2"
  sleep 20
  node_send "$node" ""; tries=0
  until run "stty -echo" 10 >/dev/null 2>&1; do
    [ "$((tries += 1))" -lt 10 ] || die "no emergency shell"
  done
  out=$(run "systemctl show -p ActiveState,ExecMainStartTimestampMonotonic canaveral-core | cat; echo jobs: \$(systemctl list-jobs --no-legend | grep -c canaveral); echo processes: \$(ps | grep -c [c]anaverald)"); echo "$out"
  expect "canaverald is not active" "$out" "^ActiveState=inactive\$"
  expect "canaverald was never started" "$out" "^ExecMainStartTimestampMonotonic=0\$"
  expect "canaverald is not waiting to start" "$out" "^jobs: 0\$"
  expect "canaverald is not running" "$out" "^processes: 0\$"
  if node_log "$node" 0 | grep -a "canaveral-health: OK"; then die "the probe passed"; fi
}

for name in "$@"; do
  case $name in
    network|usb|disk|missing|addon) node=ram-$name; "$name"; node_stop "$node" ;;
    *) echo "unknown step: $name" >&2; exit 2 ;;
  esac
done
step "PASS: $*"
