#!/bin/bash
# Run with bash -c in the phase1 guest's /opt/canaveral-lab. Stdin carries
# phase1.json, then the four or five binaries in manifest order without separators.
set -euo pipefail
export LC_ALL=C
umask 077

die() {
  printf 'lab stage: %s\n' "$1" >&2
  exit 1
}

[[ $# == 7 || $# == 8 ]] || die 'expected commit, build digest and five or six byte lengths'
[[ $1 =~ ^[0-9a-f]{40}$ && $2 =~ ^[0-9a-f]{64}$ ]] || die 'invalid commit or build digest'
for size in "${@:3}"; do
  [[ $size =~ ^[1-9][0-9]{0,8}$ ]] || die 'invalid byte length'
done
(( $3 <= 65536 && $4 + $5 + $6 + $7 + ${8:-0} <= 268435456 )) || die 'byte length exceeds its limit'
programs=(canaverald canaveral qemu-helper qemu-native)
if [[ $# == 8 ]]; then programs+=(vm-supervisor); fi
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux aarch64 guest'

mkdir -p -m 0700 runtimes
[[ -d runtimes && -O runtimes && ! -L runtimes && $(stat -c %a runtimes) == 700 ]] ||
  die 'expected a private runtime directory'
cd runtimes
commit=$1
build_sha256=$2
target=linux-arm64
destination=./$build_sha256
incoming=$(mktemp -d -- ./.incoming.XXXXXXXX)
trap 'rm -rf -- "$incoming"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

receive() {
  local name=$1 size=$2 path="$incoming/$1"
  dd bs=64K iflag=fullblock,count_bytes count="$size" status=none > "$path" || die "cannot receive $name"
  [[ $(stat -c %s -- "$path") == "$size" ]] || die "incorrect byte length for $name"
}

check_digest() {
  local name=$1 expected=$2 actual
  actual=$(sha256sum -- "$incoming/$name") || die "cannot hash $name"
  [[ ${actual%% *} == "$expected" ]] || die "SHA-256 mismatch for $name"
}

receive phase1.json "$3"
check_digest phase1.json "$build_sha256"
sizes=$(IFS=,; echo "${*:4}")
metadata=$(jq -ser --arg commit "$commit" --arg target "$target" --argjson sizes "[$sizes]" --arg names "${programs[*]}" '
  def digest: type == "string" and test("\\A[0-9a-f]{64}\\z");
  def state_number: type == "number" and . >= 1 and . <= 9999999999 and . == floor;
  select(length == 1) | .[0] |
  select(.commit == $commit and .target == $target and (has("test_data") | not)) |
  select((.versions.canaverald | type == "string" and test("\\A[^[:space:][:cntrl:]]+\\z")) and
         .versions.canaveral == .versions.canaverald) |
  select((.binaries | map(.name)) == ($names | split(" ")) and
         (.binaries | map(.size)) == $sizes and all(.binaries[]; .sha256 | digest) and (.openapi_sha256 | digest)) |
  select(.state_format | (.schema | state_number) and (.raft | state_number) and
         (.snapshot | type == "string" and test("\\A[A-Z0-9]{1,16}\\z"))) |
  [.versions.canaverald, .openapi_sha256,
   "schema=\(.state_format.schema | floor) raft=\(.state_format.raft | floor) snapshot=\(.state_format.snapshot)"] |
  join("\t")
' "$incoming/phase1.json") || die 'invalid phase1.json for the requested commit, target or lengths'
IFS=$'\t' read -r version api_sha256 state_format <<< "$metadata"

shift 3
for name in "${programs[@]}"; do
  receive "$name" "$1"
  check_digest "$name" "$(jq -er --arg name "$name" '.binaries[] | select(.name == $name) | .sha256' "$incoming/phase1.json")"
  shift
done
dd bs=1 count=1 status=none > "$incoming/probe.out" || die 'cannot verify end of input'
[[ ! -s $incoming/probe.out ]] || die 'unexpected bytes after runtime'

probe() {
  local name=$1 argument=$2 expected=$3
  timeout -k 5s 30s env -i "$incoming/$name" "$argument" </dev/null > "$incoming/probe.out" ||
    die "$name $argument failed"
  printf '%s\n' "$expected" | cmp -s -- - "$incoming/probe.out" || die "$name $argument does not match phase1.json"
}

for name in "${programs[@]}"; do chmod -- 0700 "$incoming/$name"; done
probe canaverald --version "canaverald $version"
probe canaveral --version "canaveral $version"
probe canaverald --state-format-version "$state_format"
timeout -k 5s 30s env -i "$incoming/canaverald" --openapi </dev/null > "$incoming/probe.out" ||
  die 'canaverald --openapi failed'
check_digest probe.out "$api_sha256"
timeout -k 5s 30s env -i "$incoming/qemu-native" --list </dev/null > "$incoming/probe.out" ||
  die 'qemu-native --list failed'
grep -Fxq 'real_qemu_kvm_boot: test' "$incoming/probe.out" || die 'missing native KVM boot test'
if [[ -f $incoming/vm-supervisor ]]; then
  test_name=node_enrolment::control::renewal_tests::vm_placement_tests::process::separate_supervisor_confirms_real_kvm_watchdog_halt
  timeout -k 5s 30s env -i "$incoming/vm-supervisor" --ignored --list --exact "$test_name" </dev/null > "$incoming/probe.out" ||
    die 'vm-supervisor --list failed'
  grep -Fxq "$test_name: test" "$incoming/probe.out" || die 'missing supervised KVM expiry test'
fi
rm -- "$incoming/probe.out"

# Both paths share a parent. GNU mv uses a no-replace rename on Linux.
# A skipped move leaves the source in place regardless of its exit status.
mv -nT -- "$incoming" "$destination" || [[ -e $destination || -L $destination ]] || die 'cannot publish runtime'
if [[ -e $incoming ]]; then
  [[ -d $destination && ! -L $destination ]] || die 'published runtime is not a directory'
  shopt -s dotglob nullglob
  entries=("$destination"/*)
  [[ ${#entries[@]} == $((1 + ${#programs[@]})) ]] ||
    die 'published runtime has unexpected contents'
  for name in phase1.json "${programs[@]}"; do
    path="$destination/$name"
    [[ -f $path && ! -L $path ]] || die "published runtime has an invalid $name"
    [[ $name == phase1.json || -x $path ]] || die "published $name is not executable"
    cmp -s -- "$incoming/$name" "$path" ||
      die "published runtime differs at $name"
  done
fi

jq -cn --arg commit "$commit" --arg build_sha256 "$build_sha256" --arg version "$version" --arg target "$target" \
  '{commit: $commit, build_sha256: $build_sha256, version: $version, target: $target}'
