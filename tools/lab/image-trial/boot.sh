#!/bin/bash
# Boots a built desktop or browser image on a copy-on-write overlay and checks
# it from inside the guest. Run as root on a disposable ARM64 Linux runner with
# QEMU, its ARM64 firmware, libguestfs and, for browser images, ImageMagick.
# An optional PROBE (from tools/build/linux-agent/build.sh) is uploaded to the guest,
# where the trial uses it to run one protocol session against the agent.
# TRIAL_SERIAL_LOG names the file that keeps the guest's console output.
set -euo pipefail
umask 077
usage='usage: boot.sh IMAGE.qcow2 desktop|browser [PROBE]'
base=$(realpath "${1:?$usage}")
kind=${2:?$usage}
probe=${3:-}
case $kind in desktop|browser) ;; *) echo "$usage" >&2; exit 2 ;; esac
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
# The guest's console output. umask 077 would hide it from the user who uploads it.
serial=$(realpath -m "${TRIAL_SERIAL_LOG:-$work/serial.log}")
guest=
cleanup() {
  if [[ -f $serial ]]; then chmod 0644 "$serial" || true; fi
  if [[ -n $guest ]]; then
    kill "$guest" 2>/dev/null || true
    wait "$guest" 2>/dev/null || true
  fi
  rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
cd "$work"
qemu-img create -q -f qcow2 -F qcow2 -b "$base" disk
cp /usr/share/AAVMF/AAVMF_VARS.fd vars.fd
export LIBGUESTFS_BACKEND=direct
accel=(-accel tcg -cpu max)
if [[ -c /dev/kvm ]]; then
  accel=(-accel kvm -cpu host)
else
  export LIBGUESTFS_HV="$here/qemu-tcg.sh"
fi
trial=(
  --mkdir /root/trial --write "/root/trial/kind:$kind"
  --upload "$here/guest.sh:/root/trial/guest.sh"
  --upload "$here/trial.service:/etc/systemd/system/trial.service"
  --link /etc/systemd/system/trial.service:/etc/systemd/system/multi-user.target.wants/trial.service
)
if [[ -n $probe ]]; then
  trial+=(--upload "$(realpath "$probe"):/root/trial/session-probe" --chmod 0755:/root/trial/session-probe)
fi
if [[ $kind == browser ]]; then
  # Next to node_modules, which is where Node.js looks for playwright-core.
  trial+=(--upload "$here/browsers.mjs:/opt/playwright/trial.mjs" --chmod 0644:/opt/playwright/trial.mjs)
fi
virt-customize --no-network -a disk "${trial[@]}"

timeout --kill-after=15s 25m qemu-system-aarch64 -machine virt "${accel[@]}" -smp 2 -m 4096 \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.fd \
  -drive if=pflash,format=raw,file=vars.fd -drive if=virtio,format=qcow2,file=disk \
  -nic none -display none -serial "file:$serial" -monitor none -no-reboot &
guest=$!
guest_status=0
wait "$guest" || guest_status=$?
guest=
# The guest writes the marker only after every check passed.
stage=$(virt-cat -a disk /root/trial/result) || stage=unknown
case "$stage" in agent|chromium|firefox|webkit|passed) ;; *) stage=unknown ;; esac
if (( guest_status != 0 )); then
  echo "Guest exited with status $guest_status during $stage" >&2
  tail -n 200 "$serial" >&2 || true
  exit "$guest_status"
fi
if [[ $stage != passed ]]; then
  echo "Guest failed during $stage" >&2
  tail -n 200 "$serial" >&2 || true
  exit 1
fi
if [[ -n $probe ]]; then
  echo 'canaveral-agent completed the handshake and files.stat session'
else
  echo 'canaveral-agent started and announced its generation'
fi
[[ $kind == browser ]] || exit 0
convert -size 48x64 xc:'#135389' xc:'#e7a729' +append -depth 8 rgb:expected.rgb
for engine in chromium firefox webkit; do
  virt-cat -a disk "/root/trial/$engine.png" > page.png
  test "$(identify -format '%m %wx%h' page.png)" = 'PNG 96x64'
  convert page.png -depth 8 rgb:actual.rgb
  cmp expected.rgb actual.rgb
  echo "$engine launched and rendered 6,144 expected pixels"
done
