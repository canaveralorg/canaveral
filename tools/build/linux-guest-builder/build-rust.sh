#!/bin/bash
set -euo pipefail
RECIPE_DIR="$(cd "$(dirname "$0")" && pwd)"
: "${BUILD:?absolute build directory required}"
cd "$BUILD"
INPUTS="$BUILD/inputs" bash "$RECIPE_DIR/verify-build-inputs.sh"
mkdir rust
for name in rust-1.99.1-aarch64-unknown-linux-gnu rust-std-1.99.1-aarch64-unknown-linux-musl; do
  tar -xf "inputs/$name.tar.xz"
  bash "$name/install.sh" --prefix="$BUILD/rust" --without=rust-docs
done
export PATH="$BUILD/rust/bin:$PATH" CARGO_BUILD_JOBS=2
# The static build and its checks are shared with the core/linux-agent job. It
# builds in repo/target, where the rootfs and input steps read the binaries, and
# leaves the ELF reports for the recipe's outputs.
bash repo/tools/build/linux-agent/build-static.sh "$BUILD/static"
cp "$BUILD/static/canaveral-agent.elf.txt" "$BUILD/static/canaveral-bootstrap.elf.txt" "$BUILD/"
