#!/bin/bash
# Streamed to the owned phase1 host, with stdin carrying Image then initrd.
set -euo pipefail
export LC_ALL=C
umask 077
die() { printf 'lab boot-probe: %s\n' "$1" >&2; exit 1; }

[[ $# == 8 && $1 =~ ^[0-9a-f]{32}$ && $6 =~ ^CANAVERAL_PHASE1_BOOT_[0-9a-f]{64}$ ]] ||
  die 'bad run identifier or marker'
for pin in "$2" "$3" "$4" "$5"; do
  [[ $pin =~ ^[0-9a-f]{64}$ ]] || die 'invalid digest'
done
[[ $7 =~ ^[1-9][0-9]{0,8}$ && $8 =~ ^[1-9][0-9]{0,8}$ ]] || die 'invalid media length'
(( $7 <= 134217728 && $8 <= 17825792 )) || die 'invalid media length'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 && $(id -u) != 0 &&
   $(stat -c %u:%a /etc/canaveral-lab-guest) == 0:600 ]] || die 'requires a provisioned ARM64 guest and non-root worker'

runtime=$PWD/runtimes/$2
for path in "$PWD/runtimes" "$runtime"; do
  [[ -d $path && -O $path && ! -L $path && $(stat -c %a "$path") == 700 ]] ||
    die 'expected a private staged runtime'
done
verify() {
  local sum
  [[ -f $1 && ! -L $1 && -O $1 ]] || die "expected a regular file: $1"
  sum=$(sha256sum -- "$1") || die "cannot hash $1"
  [[ ${sum%% *} == "$2" ]] || die "digest mismatch for $1"
}

manifest=$runtime/phase1.json
verify "$manifest" "$2"
commit=$(jq -er 'select(.target == "linux-arm64") | .commit' "$manifest")
[[ $commit =~ ^[0-9a-f]{40}$ ]] || die 'unexpected runtime commit'
for program in qemu-helper qemu-native; do
  expected=$(jq -er --arg name "$program" '.binaries[] | select(.name == $name) | .sha256' "$manifest")
  [[ $expected =~ ^[0-9a-f]{64}$ && -x $runtime/$program ]] || die "invalid $program"
  verify "$runtime/$program" "$expected"
done

unit=canaveral-lab-boot-$1.service
pending=false
cleanup() {
  if $pending; then
    sudo -n systemctl stop "$unit" >/dev/null 2>&1 ||
      printf 'lab boot-probe: check %s before retrying\n' "$unit" >&2
  fi
  rm -rf -- "$media"
}
media=$(mktemp -d "$PWD/.boot.XXXXXXXX")
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
receive() {
  dd bs=64K iflag=fullblock,count_bytes count="$2" status=none > "$media/$1"
  [[ $(stat -c %s "$media/$1") == "$2" ]] || die "truncated $1"
  verify "$media/$1" "$3"
}
receive Image "$7" "$3"
receive initrd "$8" "$4"
dd bs=1 count=1 status=none > "$media/trailing"
[[ ! -s $media/trailing ]] || die 'unexpected bytes after initrd'
head -c 1048576 /dev/zero > "$media/base.raw"
verify "$media/base.raw" "$5"
chmod 0400 "$media/"{base.raw,Image,initrd}

# A private per-run unit makes interrupted cleanup address only this run.
# Keep the guest lock inside that unit even if the SSH client goes away.
uid=$(id -u)
kernel_release=$(uname -r)
qemu_package=$(dpkg-query -W -f='${Version}' qemu-system-arm)
started=$(date +%s)
run_probe() {
  sudo -n systemd-run --quiet --collect --wait --pipe --unit="$unit" \
    --uid="$uid" --gid="$(id -g)" -p SupplementaryGroups=kvm -p NoNewPrivileges=yes \
    -p PrivateTmp=yes -p KillMode=control-group -p RuntimeMaxSec=90s -p TimeoutStopSec=5s \
    /usr/bin/flock --nonblock --no-fork "$PWD/runtimes" /usr/bin/env -i PATH=/usr/bin:/bin \
    CNV_QEMU_SYSTEM=/usr/bin/qemu-system-aarch64 CNV_QEMU_IMG=/usr/bin/qemu-img \
    CNV_QEMU_HELPER="$runtime/qemu-helper" CNV_QEMU_BASE="$media/base.raw" CNV_QEMU_BASE_SHA256="$5" \
    CNV_QEMU_KERNEL="$media/Image" CNV_QEMU_INITRD="$media/initrd" CNV_QEMU_SERIAL_MARKER="$6" \
    'CNV_QEMU_CMDLINE=console=ttyAMA0 rdinit=/init panic=-1' \
    "$runtime/qemu-native" --ignored --exact real_qemu_kvm_boot --test-threads=1 --color never
}
pending=true
if ! run_probe "$@" </dev/null > "$media/report"; then
  tail -30 "$media/report" >&2
  die 'KVM lifecycle failed'
fi
pending=false
# libtest exits zero if the filter matched no tests.
if ! grep -Fxq 'test real_qemu_kvm_boot ... ok' "$media/report" ||
   ! grep -Eq '^test result: ok\. 1 passed; 0 failed; 0 ignored;' "$media/report"; then
  die 'expected one passing KVM boot test'
fi
jq -cn --arg id "$1" --arg commit "$commit" --arg pin "$2" --arg kernel "$3" --arg initrd "$4" \
  --arg base "$5" --arg marker "$6" --argjson uid "$uid" --argjson started "$started" --argjson finished "$(date +%s)" \
  --arg release "$kernel_release" --arg qemu "$qemu_package" \
  '{run_id:$id, commit:$commit, build_sha256:$pin, kernel_sha256:$kernel, initrd_sha256:$initrd,
    kernel_release:$release, qemu_package:$qemu,
    base_sha256:$base, marker:$marker, uid:$uid, started:$started, finished:$finished, result:"real_qemu_kvm_boot passed"}'
