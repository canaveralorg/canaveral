#!/usr/bin/env bash
# Run on a trusted Linux arm64 builder, outside the rehearsal slots.
set -euo pipefail
umask 077
cd "$(dirname "$0")/../.."
if [[ ! ${1:-} =~ ^[0-9a-f]{40}$ ]] ||
   [[ $# != 1 && ( $# != 2 || $2 != --supervised ) ]]; then
  echo 'usage: bash tools/lab/build-phase1.sh FULL_COMMIT [--supervised]' >&2
  exit 2
fi
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || { echo 'requires a Linux ARM64 builder' >&2; exit 1; }
check_source() {
  local current changes
  current=$(git rev-parse HEAD)
  changes=$(git status --porcelain --untracked-files=normal)
  [[ $current == "$1" && -z $changes ]] || { echo 'expected a clean checkout at FULL_COMMIT' >&2; exit 1; }
}
check_source "$1"
mkdir -p target
build=$(mktemp -d "$PWD/target/phase1.XXXXXXXX")
out="$build/runtime"
mkdir "$out"
export CARGO_TARGET_DIR="$build/cargo" CARGO_BUILD_JOBS=2
cargo_home=${CARGO_HOME:-$HOME/.cargo}
CARGO_ENCODED_RUSTFLAGS=$(printf '%s\037%s' "--remap-path-prefix=$cargo_home=/cargo" "--remap-path-prefix=$PWD=/canaveral")
export CARGO_ENCODED_RUSTFLAGS
export CFLAGS="-ffile-prefix-map=$cargo_home=/cargo -ffile-prefix-map=$PWD=/canaveral"
# The daemon has a dev dependency on its own package. A qualified feature
# can select that dependency and leave the release binary without the hook.
# lab-sleep-rehearsal lets the supervisor rehearse a planned host sleep on
# request; see docs/vm-dispatch.md. No other build turns it on.
cargo build --locked --release -p canaverald -p canaveral-cli --features lab-raft-faults,lab-sleep-rehearsal
cargo build --locked --release -p canaveral-vm --example qemu-helper
cargo test --locked --release -p canaveral-vm --test native --no-run --message-format=json,json-render-diagnostics > "$build/artifacts.jsonl"
native=$(jq -ser '
  [.[] | select(.reason == "compiler-artifact" and .target.name == "native" and
                 .target.kind == ["test"] and .executable != null) | .executable]
  | select(length == 1) | .[0]' "$build/artifacts.jsonl")
cp "$CARGO_TARGET_DIR/release/"{canaverald,canaveral,examples/qemu-helper} "$out/"
cp "$native" "$out/qemu-native"
lab_binaries=("$out/qemu-helper" "$out/qemu-native")
if [[ ${2:-} == --supervised ]]; then
  cargo test --locked --release -p canaverald --bin canaverald --features native-host-fixture \
    --no-run --message-format=json,json-render-diagnostics > "$build/supervisor-artifacts.jsonl"
  supervisor=$(jq -ser '
    [.[] | select(.reason == "compiler-artifact" and .target.name == "canaverald" and
                   .target.kind == ["bin"] and .profile.test == true and
                   (.executable | type == "string" and length > 0)) | .executable]
    | if length == 1 then .[0] else error("expected exactly one canaverald test executable") end
  ' "$build/supervisor-artifacts.jsonl")
  cp -- "$supervisor" "$out/vm-supervisor"
  lab_binaries+=("$out/vm-supervisor")
fi
check_source "$1"
# The release describer checks the CLI and daemon for private paths.
# Check the lab-only executables too, including the build output path.
for binary in "${lab_binaries[@]}"; do
  for private in "$HOME" "$PWD" "$CARGO_TARGET_DIR" "$cargo_home"; do
    if LC_ALL=C grep -aFq -- "$private" "$binary"; then
      echo 'a lab executable contains a builder path' >&2
      exit 1
    else
      [[ $? == 1 ]] || exit 1
    fi
  done
done
node tools/release/cli.mjs describe --build "$out" --target linux-arm64 >/dev/null
cd "$out"
./canaverald --openapi | cmp - "$OLDPWD/src/core/api/openapi.json"
if ! ./canaverald serve --help | grep -F -- '--loss-timing-lab' >/dev/null ||
   ! LC_ALL=C grep -aFq 'lab dropped outbound Raft request' ./canaverald; then
  echo 'phase 1 daemon lacks the lab timing option or the Raft fault hook' >&2
  exit 1
fi
if ! LC_ALL=C grep -aFq 'canaveral::lab_sleep_evidence' ./canaverald; then
  echo 'phase 1 daemon lacks the lab sleep rehearsal' >&2
  exit 1
fi
./qemu-native --list | grep -Fx 'real_qemu_kvm_boot: test'
sha() { sha256sum "$1" | cut -d' ' -f1; }
supervisor_record='[]'
if [[ ${2:-} == --supervised ]]; then
  supervisor_test=node_enrolment::control::renewal_tests::vm_placement_tests::process::separate_supervisor_confirms_real_kvm_watchdog_halt
  ./vm-supervisor --list --ignored --exact "$supervisor_test" | grep -Fx -- "$supervisor_test: test"
  supervisor_record=$(jq -cn --arg hash "$(sha vm-supervisor)" \
    --argjson size "$(stat -c %s vm-supervisor)" \
    '[{name:"vm-supervisor", sha256:$hash, size:$size}]')
fi
jq --arg commit "$1" --arg api "$(sha "$OLDPWD/src/core/api/openapi.json")" \
  --arg helper "$(sha qemu-helper)" --argjson helper_size "$(stat -c %s qemu-helper)" \
  --arg probe "$(sha qemu-native)" --argjson probe_size "$(stat -c %s qemu-native)" \
  --argjson supervisor "$supervisor_record" -e '
  select(.commit == $commit and .target == "linux-arm64" and .versions.canaveral == .versions.canaverald)
  | .openapi_sha256 = $api
  | .binaries += [{name:"qemu-helper", sha256:$helper, size:$helper_size},
                  {name:"qemu-native", sha256:$probe, size:$probe_size}] + $supervisor
  | select((.binaries | map(.size) | add) <= 268435456)
' build.json > phase1.json
printf 'directory=%s\ncommit=%s\n' "$out" "$1"
sha256sum phase1.json
