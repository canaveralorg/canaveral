#!/bin/bash
# Builds the static ARM64 musl guest agent and boot bundle binary that the Linux
# guest builder ships, and checks that both are fully static executables. Shared
# by tools/build/linux-guest-builder/build-rust.sh, which supplies its own verified
# toolchain, and by the core/linux-agent job. Run from a checkout on ARM64 Linux
# with the aarch64-unknown-linux-musl target installed.
set -euo pipefail
out=${1:?usage: build-static.sh OUTDIR}
[[ $(uname -sm) == 'Linux aarch64' ]] || { echo 'Requires ARM64 Linux' >&2; exit 1; }
[[ ! -e $out ]] || { echo 'Choose a new output directory' >&2; exit 1; }
out=$(realpath -m "$out")
# Cargo reads rust-toolchain.toml from the working directory.
cd "$(dirname "$0")/../../.."
export RUSTFLAGS='-C target-feature=+crt-static -C relocation-model=static'
cargo build --locked --release --target aarch64-unknown-linux-musl -p canaveral-agent --bin canaveral-agent
cargo build --locked --release --target aarch64-unknown-linux-musl -p canaveral-boot-bundle --bin canaveral-bootstrap
mkdir -p "$out"
for name in canaveral-agent canaveral-bootstrap; do
  binary="target/aarch64-unknown-linux-musl/release/$name"
  readelf -h -l "$binary" > "$out/$name.elf.txt"
  grep -q 'Type:.*EXEC' "$out/$name.elf.txt"
  if grep -E 'INTERP|DYNAMIC' "$out/$name.elf.txt"; then exit 1; fi
  install -m 0755 "$binary" "$out/$name"
done
sha256sum "$out/canaveral-agent" "$out/canaveral-bootstrap"
