#!/bin/bash
# Builds the Canaveral guest agent for the ARM64 Linux desktop and browser
# images. Run from a checkout on ARM64 Linux with the pinned Rust toolchain, on
# a system whose glibc is not newer than Debian 13's (2.41).
set -euo pipefail
out=${1:?usage: build.sh OUTPUT}
[[ $(uname -sm) == 'Linux aarch64' ]] || { echo 'Requires ARM64 Linux' >&2; exit 1; }
[[ ! -e $out ]] || { echo 'Choose a new output path' >&2; exit 1; }
out=$(realpath -m "$out")
# Cargo reads rust-toolchain.toml from the working directory.
cd "$(dirname "$0")/../.."
cargo build --locked --release --target-dir target -p canaveral-agent --bin canaveral-agent
install -m 0755 target/release/canaveral-agent "$out"
sha256sum "$out"
