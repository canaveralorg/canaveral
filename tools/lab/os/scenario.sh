#!/bin/sh
# Prototype acceptance, run inside the lab VM after:
#   build.sh 1; build.sh 2; build.sh 3 --broken
# Checks that release 1 boots, that an update to 2 trial-boots and is blessed,
# and that release 3, which fails its health probe, rolls back to 2.
set -eu
. "$(dirname "$0")/lib.sh"
node=${1:-node-1}
. "$(dirname "$0")/steps.sh"
dir=$(node_dir "$node")
[ "$mirror_port" = 8080 ] || { echo "the image's sysupdate transfers expect the mirror on port 8080" >&2; exit 2; }
echo "releases: $releases"

cleanup() { node_stop "$node"; mirror_stop; }
trap cleanup EXIT
trap 'exit 130' INT TERM

node_stop "$node"; mirror_stop
rm -rf "$dir" "$work/mirror"; mkdir -p "$dir"
cp --sparse=always "$releases/1/canaveral_1.raw" "$dir/disk.raw"
cp /usr/share/AAVMF/AAVMF_VARS.fd "$dir/vars.fd"
mirror_start

step "1. install and boot release 1"
node_start "$node"; booted 1 0
out=$(run "grep IMAGE_VERSION /usr/lib/os-release; findmnt -n -o PARTLABEL /; findmnt -n -o PARTLABEL /var; findmnt -n -o OPTIONS / | tr , '\n' | grep -x ro; echo timers: \$(systemctl show -P UnitFileState systemd-sysupdate.timer systemd-sysupdate-reboot.timer | sort -u); ls /efi/EFI/Linux")
echo "$out"
expect "release 1 runs" "$out" 'IMAGE_VERSION="1"'
expect "root is slot canaveral_1" "$out" '^canaveral_1$'
expect "root is read-only" "$out" '^ro$'
expect "/var is the state partition" "$out" '^canaveral-var$'
expect "automatic updates are off" "$out" "^timers: disabled$"
run "echo node-state-survives > /var/lib/canaveral-marker" >/dev/null || die "cannot write /var"

step "2. update to release 2"
publish 2
update
out=$(run "ls /efi/EFI/Linux")
expect "release 2 staged with 3 tries" "$out" 'canaveral_2+3-0\.efi'
reboot_node; off=$reboot_off
booted 2 "$off"
node_wait "$node" "Finished.*\\(systemd-bless-boot\\|Mark the Current Boot Loader Entry as Good\\)" "$off" 60 || die "release 2 was not blessed"
out=$(run "grep IMAGE_VERSION /usr/lib/os-release; findmnt -n -o PARTLABEL /; ls /efi/EFI/Linux; cat /var/lib/canaveral-marker")
echo "$out"
expect "release 2 runs" "$out" 'IMAGE_VERSION="2"'
expect "root is slot canaveral_2" "$out" '^canaveral_2$'
expect "release 2 blessed" "$out" 'canaveral_2\.efi'
expect "/var kept across the update" "$out" '^node-state-survives$'

step "3. update to release 3, which fails its probe"
publish 3
update
out=$(run "ls /efi/EFI/Linux")
expect "release 3 staged with 3 tries" "$out" 'canaveral_3+3-0\.efi'
reboot_node; off=$reboot_off
node_wait "$node" "canaveral-health: FAIL" "$off" 900 || die "release 3 never ran its probe"
echo "release 3 failed its probe; waiting for its tries to run out"
booted 2 "$off"
log=$(node_log "$node" "$off")
boots=$(printf '%s\n' "$log" | grep -a -c "Kernel command line: root=PARTLABEL=canaveral_3 " || true)
fails=$(printf '%s\n' "$log" | grep -a -c "canaveral-health: FAIL" || true)
echo "release 3: $boots boots, $fails failed probes"
[ "$boots" -eq 3 ] || die "expected 3 boots of release 3, saw $boots"
[ "$fails" -eq 3 ] || die "expected 3 failed probes, saw $fails"
out=$(run "grep IMAGE_VERSION /usr/lib/os-release; findmnt -n -o PARTLABEL /; ls /efi/EFI/Linux; cat /var/lib/canaveral-marker")
echo "$out"
expect "fell back to release 2" "$out" 'IMAGE_VERSION="2"'
expect "release 3 marked bad" "$out" 'canaveral_3+0-3\.efi'
expect "/var kept across the rollback" "$out" '^node-state-survives$'

step "PASS"
