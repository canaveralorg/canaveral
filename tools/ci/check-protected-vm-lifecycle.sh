#!/usr/bin/env bash
# Launch one guest on the disposable hosted runner through the installed service.
set -euo pipefail
[[ ${RUNNER_ENVIRONMENT:-} == github-hosted ]]
if ! sudo -n test -c /dev/kvm; then
  echo 'The hosted runner offers no /dev/kvm. The native VM lifecycle did not run.'
  exit 0
fi
binary=$(realpath "$1")
fixture_unit=$(realpath "$2")
test_binary=$(realpath "$3")
service=canaveral-supervisor.service
unit=/run/systemd/system/$service
installed=/usr/lib/canaveral-core/canaveral-supervisor
state=/var/lib/canaveral-supervisor
[[ ! -e $installed && ! -e $unit && ! -e $state ]]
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
  sudo systemctl stop "$service" >/dev/null 2>&1 || true
  sudo rm -f "$unit" "$installed"
  sudo rm -rf "$state" "$root"
  sudo systemctl daemon-reload
}
trap cleanup EXIT
arch=$(uname -m)
case "$arch" in
  x86_64) qemu_package=qemu-system-x86; serial=ttyS0 ;;
  aarch64) qemu_package=qemu-system-arm; serial=ttyAMA0 ;;
  *) echo "Unsupported test architecture $arch" >&2; exit 1 ;;
esac
if ! command -v "qemu-system-$arch" >/dev/null || ! command -v qemu-img >/dev/null || ! command -v cpio >/dev/null; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends "$qemu_package" qemu-utils cpio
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
