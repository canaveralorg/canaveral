#!/bin/bash
# Builds the Canaveral guest agent for the ARM64 Linux desktop and browser
# images. Run from a checkout on ARM64 Linux with the pinned Rust toolchain, on
# a system whose glibc is not newer than Debian 13's (2.41). With PROBE it also
# builds the session probe, which the image trial runs to check that the agent
# serves the protocol. The probe is a trial tool and is never installed in an image.
set -euo pipefail
out=${1:?usage: build.sh OUTPUT [PROBE]}
probe=${2:-}
[[ $(uname -sm) == 'Linux aarch64' ]] || { echo 'Requires ARM64 Linux' >&2; exit 1; }
[[ ! -e $out ]] || { echo 'Choose a new output path' >&2; exit 1; }
out=$(realpath -m "$out")
if [[ -n $probe ]]; then
  [[ ! -e $probe ]] || { echo 'Choose a new probe path' >&2; exit 1; }
  probe=$(realpath -m "$probe")
fi
# Cargo reads rust-toolchain.toml from the working directory.
cd "$(dirname "$0")/../../.."
cargo build --locked --release --target-dir target -p canaveral-agent --bin canaveral-agent
install -m 0755 target/release/canaveral-agent "$out"
sha256sum "$out"
if [[ -n $probe ]]; then
  # The crate's own test dependency enables a feature that refuses to compile
  # without debug assertions, so the probe builds with them. The agent above
  # does not use them, and the probe never ships.
  CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true cargo build --locked --release --target-dir target -p canaveral-agent --example session_probe
  install -m 0755 target/release/examples/session_probe "$probe"
  sha256sum "$probe"
fi
