#!/bin/bash
# Streamed to the owned phase1 host, with stdin carrying Image then initrd.
set -euo pipefail
export LC_ALL=C
umask 077
mode=boot
executable=qemu-native
test_name=real_qemu_kvm_boot
runtime_limit=90s
test_options=(--ignored)
if [[ ${1:-} == renewal ]]; then
  mode=renewal
  expected_commit=${2:-}
  shift 2
  executable=vm-supervisor
  test_name=node_enrolment::control::renewal_tests::vm_placement_tests::process::separate_supervisor_confirms_real_kvm_watchdog_halt
  # Control has 287 seconds and its child can use 120 more for cleanup.
  runtime_limit=420s
elif [[ ${1:-} == maintenance ]]; then
  # Only the ignored maintenance tests, chosen by a fixed case
  # name. Nothing else from the caller reaches the test program.
  mode=maintenance
  case_name=${2:-}
  expected_commit=${3:-}
  shift 3
  executable=vm-supervisor
  process=node_enrolment::control::renewal_tests::vm_placement_tests::process
  case $case_name in
    pre-ack)
      test_name=$process::pre_ack::real_kvm_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement
      # Control has 287 seconds and the supervisor can use 120 more.
      runtime_limit=420s
      ;;
    extension)
      test_name=$process::extension::real_kvm_outlives_the_ordinary_deadline_on_an_installed_extension_without_control
      # Control has 317 seconds and the supervisor can use 150 more.
      runtime_limit=480s
      ;;
    session)
      test_name=node_enrolment::supervisor::sessions::live::tests::maintenance::socket::kvm::a_native_session_installs_a_store_activation_and_outlives_its_ordinary_lease_without_control
      # This case emits its observations from the test process itself.
      test_options=(--nocapture --ignored)
      runtime_limit=420s
      ;;
    *) printf 'lab maintenance-probe: unknown case\n' >&2; exit 1 ;;
  esac
fi
die() { printf 'lab %s-probe: %s\n' "$mode" "$1" >&2; exit 1; }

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
if [[ $mode != boot ]]; then
  [[ $commit == "$expected_commit" ]] || die 'unexpected supervised build commit'
fi
for program in qemu-helper "$executable"; do
  expected=$(jq -er --arg name "$program" '.binaries[] | select(.name == $name) | .sha256' "$manifest")
  [[ $expected =~ ^[0-9a-f]{64}$ && -x $runtime/$program ]] || die "invalid $program"
  verify "$runtime/$program" "$expected"
done

unit=canaveral-lab-$mode-$1.service
pending=false
worker_tmp=''
cleanup() {
  if $pending; then
    sudo -n systemctl stop "$unit" >/dev/null 2>&1 ||
      printf 'lab %s-probe: check %s before retrying\n' "$mode" "$unit" >&2
  fi
  if [[ -n $worker_tmp ]]; then
    rmdir -- "$worker_tmp" 2>/dev/null ||
      printf 'lab %s-probe: retained private worker state at %s\n' "$mode" "$worker_tmp" >&2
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
tmp_property=PrivateTmp=yes
if [[ $mode != boot ]]; then
  # A failed supervisor deliberately retains its launch and halt evidence.
  # Give the service a private /tmp that survives service teardown if nonempty.
  worker_tmp=$(mktemp -d "$PWD/.$mode-$1.XXXXXXXX")
  tmp_property="BindPaths=$worker_tmp:/tmp"
fi
run_probe() {
  sudo -n systemd-run --quiet --collect --wait --pipe --unit="$unit" \
    --uid="$uid" --gid="$(id -g)" -p SupplementaryGroups=kvm -p NoNewPrivileges=yes \
    -p "$tmp_property" -p KillMode=control-group -p RuntimeMaxSec="$runtime_limit" -p TimeoutStopSec=5s \
    /usr/bin/flock --nonblock --no-fork "$PWD/runtimes" /usr/bin/env -i PATH=/usr/bin:/bin \
    CNV_QEMU_SYSTEM=/usr/bin/qemu-system-aarch64 CNV_QEMU_IMG=/usr/bin/qemu-img \
    CNV_QEMU_HELPER="$runtime/qemu-helper" CNV_QEMU_BASE="$media/base.raw" CNV_QEMU_BASE_SHA256="$5" \
    CNV_QEMU_KERNEL="$media/Image" CNV_QEMU_INITRD="$media/initrd" CNV_QEMU_SERIAL_MARKER="$6" \
    'CNV_QEMU_CMDLINE=console=ttyAMA0 rdinit=/init panic=-1' \
    "$runtime/$executable" "${test_options[@]}" --exact "$test_name" --test-threads=1 --color never
}
pending=true
if ! run_probe "$@" </dev/null > "$media/report" 2> "$media/diagnostics"; then
  tail -30 "$media/diagnostics" >&2
  tail -30 "$media/report" >&2
  die 'KVM lifecycle failed'
fi
pending=false
# libtest exits zero if the filter matched no tests. The supervisor test
# re-executes itself with --nocapture, producing two complete summaries.
passes=$(grep -Ec '^test result: ok\. 1 passed; 0 failed; 0 ignored;' "$media/report" || true)
extra='{}'
if [[ $mode == renewal ]]; then
  if [[ $passes != 2 || $(grep -c '^test result:' "$media/report") != 2 ]] ||
     ! grep -Fxq "test $test_name ... " "$media/report" ||
     ! grep -Fxq "test $test_name ... ok" "$media/report" ||
     ! grep -Fxq 'ok' "$media/report"; then
    die 'expected passing supervisor child and parent tests'
  fi
  # Only forward the four observations from the pinned test. The Mac
  # matches their exact formats, run UUIDs and boot-clock bounds.
  extra=$(jq -ce --rawfile diagnostics "$media/diagnostics" '
    (.binaries | map({key: .name, value: .sha256}) | from_entries) as $hash |
    {observations: ($diagnostics | split("\n") | map(select(startswith("QEMU run ") or startswith("run ")))),
     helper_sha256: $hash["qemu-helper"], supervisor_sha256: $hash["vm-supervisor"]}
    | select(.observations | length == 4)
  ' "$manifest") || die 'missing or repeated KVM observations'
elif [[ $mode == maintenance && $case_name == session ]]; then
  # One live session in this process. A printed observation alone cannot
  # establish that the worker stopped and the private slot was cleaned up.
  if [[ $passes != 1 || $(grep -c '^test result:' "$media/report") != 1 ]] ||
     ! grep -Fxq -- "test $test_name ... ok" "$media/report"; then
    die 'expected one passing live session test'
  fi
  extra=$(jq -ce --rawfile diagnostics "$media/diagnostics" --rawfile report "$media/report" '
    (.binaries | map({key: .name, value: .sha256}) | from_entries) as $hash |
    {case: "session",
     observations: ($diagnostics | split("\n") | map(select(startswith("live session QEMU ")))),
     libtest: ($report | split("\n") | map(select(startswith("test ") or . == "ok"))),
     helper_sha256: $hash["qemu-helper"], supervisor_sha256: $hash["vm-supervisor"]}
    | select((.observations | length == 1) and (.libtest | length == 2))
  ' "$manifest") || die 'missing or repeated session observation or summary'
elif [[ $mode == maintenance ]]; then
  # Control runs the test, the supervisor and relay children run it again
  # with --nocapture, and all three share this output. Control kills the
  # relay, so only Control and the supervisor finish. Their start lines can
  # interleave, so count them: three starts, one child ok after the last
  # one, one ok of Control on its own line and two passing summaries.
  start="test $test_name ... "
  starts=$(grep -Fo -- "$start" "$media/report" | wc -l || true)
  finished=$(grep -Fo -- "${start}ok" "$media/report" | wc -l || true)
  if [[ $passes != 2 || $(grep -c '^test result:' "$media/report") != 2 ||
        $((starts)) != 3 || $((finished)) != 1 || $(grep -cx 'ok' "$media/report") != 1 ]] ||
     ! grep -Fxq -- "$start" "$media/report"; then
    die 'expected passing supervisor child and Control tests'
  fi
  # Forward the four observations and the libtest lines. The Mac matches
  # them again against the case's formats, run UUIDs and boot-clock bounds.
  extra=$(jq -ce --rawfile diagnostics "$media/diagnostics" --rawfile report "$media/report" --arg case "$case_name" '
    (.binaries | map({key: .name, value: .sha256}) | from_entries) as $hash |
    {case: $case,
     observations: ($diagnostics | split("\n") | map(select(startswith("QEMU run ") or startswith("run ")))),
     libtest: ($report | split("\n") | map(select(startswith("test ") or . == "ok"))),
     helper_sha256: $hash["qemu-helper"], supervisor_sha256: $hash["vm-supervisor"]}
    | select((.observations | length == 4) and (.libtest | length <= 8))
  ' "$manifest") || die 'missing or repeated KVM observations'
elif [[ $passes != 1 ]] || ! grep -Fxq 'test real_qemu_kvm_boot ... ok' "$media/report"; then
  die 'expected one passing KVM boot test'
fi
jq -cn --arg id "$1" --arg commit "$commit" --arg pin "$2" --arg kernel "$3" --arg initrd "$4" \
  --arg base "$5" --arg marker "$6" --argjson uid "$uid" --argjson started "$started" --argjson finished "$(date +%s)" \
  --arg release "$kernel_release" --arg qemu "$qemu_package" \
  --arg result "$test_name passed" --argjson extra "$extra" \
  '{run_id:$id, commit:$commit, build_sha256:$pin, kernel_sha256:$kernel, initrd_sha256:$initrd,
    kernel_release:$release, qemu_package:$qemu,
    base_sha256:$base, marker:$marker, uid:$uid, started:$started, finished:$finished, result:$result} + $extra'
