#!/usr/bin/env bash
# Run protected guests on the disposable hosted runner through installed services.
set -euo pipefail
[[ ${RUNNER_ENVIRONMENT:-} == github-hosted ]]
if ! sudo -n test -c /dev/kvm; then
  echo 'The hosted runner offers no /dev/kvm. The native VM lifecycle did not run.'
  if [[ ${4:-} == split ]]; then exit 1; fi
  exit 0
fi
binary=$(realpath "$1")
fixture_unit=$(realpath "$2")
test_binary=$(realpath "$3")
service=canaveral-supervisor.service
unit=/run/systemd/system/$service
installed=/usr/lib/canaveral-core/canaveral-supervisor
state=/var/lib/canaveral-supervisor
peer_service=canaveral-supervisor-peer.service
peer_unit=/run/systemd/system/$peer_service
peer_state=/var/lib/canaveral-supervisor-peer
mode=lifecycle
if (( $# == 4 )); then mode=$4; fi
[[ $mode == lifecycle || $mode == split ]]
[[ ! -e $installed && ! -e $unit && ! -e $state && ! -e $peer_unit && ! -e $peer_state ]]
root=$(mktemp -d)
child=
inspect_service() {
  local worker_pid worker_groups
  systemctl show "$service" -p MainPID -p PrivateDevices -p DevicePolicy -p DeviceAllow -p ProtectSystem -p NoNewPrivileges
  sudo namei -l "$installed" "/usr/bin/qemu-system-$(uname -m)" /usr/bin/qemu-img /dev/kvm
  worker_pid=$(systemctl show "$service" -p MainPID --value)
  if [[ $worker_pid != 0 ]]; then
    sudo awk '/^(Uid|Gid|Groups|NoNewPrivs):/' "/proc/$worker_pid/status"
    worker_groups=$(sudo awk '/^Groups:/ {for (i=2; i<=NF; i++) printf "%s%s", i==2 ? "" : ",", $i}' "/proc/$worker_pid/status")
    if sudo nsenter --mount="/proc/$worker_pid/ns/mnt" -- /usr/bin/setpriv \
      --reuid=canaveral-supervisor --regid=canaveral-supervisor --groups="$worker_groups" --no-new-privs \
      /bin/sh -c 'exec 3<>/dev/kvm'; then
      echo 'The supervisor identity can open /dev/kvm in the worker mount namespace.'
    else
      echo 'The supervisor identity could not open /dev/kvm in the worker mount namespace.'
    fi
  fi
}

cleanup() {
  local result=$?
  if [[ -n $child ]]; then kill "$child" >/dev/null 2>&1 || true; fi
  if ((result != 0)); then
    cat "$root/test.log" 2>/dev/null || true
    sudo find "$state/vm" -name launch-failure.json -type f -print -exec cat {} \; 2>/dev/null || true
    sudo find "$state/vm" -name qemu-stderr.log -type f -print -exec tail -c 8192 {} \; 2>/dev/null || true
    sudo find "$state/vm" -maxdepth 3 -printf '%M %u:%g %y %p\n' 2>/dev/null || true
    sudo find "$state/vm" -mindepth 2 -maxdepth 2 -type d 2>/dev/null | while IFS= read -r instance; do
      qmp_socket="$instance/qmp.sock"
      printf 'QMP socket path length %d bytes: %s\n' "${#qmp_socket}" "$qmp_socket"
    done || true
    sudo find /sys/fs/cgroup/canaveral.slice/canaveral-vm.slice -maxdepth 2 -type f \
      \( -name cgroup.events -o -name cgroup.procs \) -print -exec cat {} \; 2>/dev/null || true
    sudo journalctl -u "$service" --no-pager -n 60 || true
  fi
  if [[ $mode == split ]]; then
    if ((result != 0)); then sudo journalctl -u "$peer_service" --no-pager -n 60 || true; fi
    sudo systemctl stop "$peer_service" >/dev/null 2>&1 || true
  fi
  sudo systemctl stop "$service" >/dev/null 2>&1 || true
  sudo rm -f "$unit" "$peer_unit" "$installed"
  sudo rm -rf "$state" "$peer_state" "$root"
  sudo systemctl daemon-reload
}
trap cleanup EXIT
arch=$(uname -m)
case "$arch" in
  x86_64) qemu_package=qemu-system-x86; serial=ttyS0 ;;
  aarch64) qemu_package=qemu-system-arm; serial=ttyAMA0 ;;
  *) echo "Unsupported test architecture $arch" >&2; exit 1 ;;
esac
if ! command -v "qemu-system-$arch" >/dev/null || ! command -v qemu-img >/dev/null || ! command -v cpio >/dev/null || ! command -v sqlite3 >/dev/null; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends "$qemu_package" qemu-utils cpio sqlite3
fi
for user in canaveral-core canaveral-supervisor; do
  id "$user" >/dev/null 2>&1 || sudo useradd --system --user-group "$user"
done
getent group kvm >/dev/null || sudo groupadd --system kvm
sudo chgrp kvm /dev/kvm
sudo chmod 660 /dev/kvm
chmod 755 "$root"
mkdir -p "$root/initramfs/dev"
cat > "$root/init.c" <<'INIT'
#include <unistd.h>

int main(void) {
    for (;;) pause();
}
INIT
cc -static -O2 -Wall -Wextra -Werror -o "$root/initramfs/init" "$root/init.c"
sudo mknod -m 0600 "$root/initramfs/dev/console" c 5 1
(cd "$root/initramfs" && find . -print0 | cpio --null -o -H newc --quiet) > "$root/initrd"
sudo install -o root -g root -m 0444 "/boot/vmlinuz-$(uname -r)" "$root/kernel"
truncate -s 16M "$root/disk"
sudo chown root:root "$root/disk" "$root/initrd"
sudo chmod 0444 "$root/disk" "$root/initrd"

sudo install -D -m 755 "$binary" "$installed"
sudo install -m 644 "$fixture_unit" "$unit"
sudo install -o root -g root -m 0555 "$test_binary" "$root/vm-lifecycle-test"
sudo install -d -o canaveral-core -g canaveral-core -m 0755 "$root/fixture"
sudo install -d -o canaveral-supervisor -g canaveral-supervisor -m 0700 "$state"
if [[ $mode == split ]]; then
  sudo install -d -o canaveral-supervisor -g canaveral-supervisor -m 0700 "$peer_state"
  # Mount the peer's state and socket directories at its own canonical paths.
  sed -e 's/^StateDirectory=canaveral-supervisor$/StateDirectory=canaveral-supervisor-peer/' \
      -e 's/^RuntimeDirectory=canaveral-supervisor$/RuntimeDirectory=canaveral-supervisor-peer/' \
      -e 's|^ExecStart=.*|ExecStart=+/usr/bin/unshare --mount /bin/sh -ec "mount --bind /var/lib/canaveral-supervisor-peer /var/lib/canaveral-supervisor; mount --bind /run/canaveral-supervisor-peer /run/canaveral-supervisor; exec /usr/lib/canaveral-core/canaveral-supervisor --vm-supervisor-service"|' \
      "$fixture_unit" > "$root/peer.service"
  sudo install -m 644 "$root/peer.service" "$peer_unit"
  sudo systemctl daemon-reload
  # shellcheck disable=SC2024
  sudo -n -u canaveral-core env CANAVERAL_CI_VM_PROMISES="$root" CANAVERAL_CI_VM_CONSOLE="$serial" \
    timeout 430s "$root/vm-lifecycle-test" installed_supervisors_keep_both_kvm_guests_running_in_a_two_voter_split --ignored --nocapture > "$root/test.log" 2>&1 &
  child=$!
  for _ in {1..650}; do
    if [[ -f $root/fixture/placement-0.json && -f $root/fixture/placement-1.json ]]; then break; fi
    kill -0 "$child"
    sleep 0.1
  done
  sudo install -o canaveral-supervisor -g canaveral-supervisor -m 0600 "$root/fixture/placement-0.json" "$state/placement.json"
  sudo install -o canaveral-supervisor -g canaveral-supervisor -m 0600 "$root/fixture/placement-1.json" "$peer_state/placement.json"
  sudo systemctl start "$service"
  sudo systemctl start "$peer_service"
  wait "$child"
  child=
  cat "$root/test.log"
  grep -Fq 'Both original KVM guests continued past the ordinary lease horizon' "$root/test.log"
  exit
fi
sudo systemctl daemon-reload
# The outer runner owns the log outside the isolated daemon account.
# shellcheck disable=SC2024
sudo -n -u canaveral-core env CANAVERAL_CI_VM_LIFECYCLE="$root" CANAVERAL_CI_VM_CONSOLE="$serial" \
  timeout 210s "$root/vm-lifecycle-test" installed_supervisor_creates_and_deletes_one_kvm_guest --nocapture > "$root/test.log" 2>&1 &
child=$!
for _ in {1..300}; do
  if [[ -f $root/fixture/placement.json ]]; then break; fi
  kill -0 "$child"
  sleep 0.1
done
sudo install -o canaveral-supervisor -g canaveral-supervisor -m 0600   "$root/fixture/placement.json" "$state/placement.json"
sudo systemctl start "$service"
inspect_service
wait "$child"
child=
cat "$root/test.log"
grep -Fq 'One KVM guest was created, started, scoped, deleted and retired' "$root/test.log"
