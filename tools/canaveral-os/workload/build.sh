#!/bin/bash
# Build the arm64 lab OS, never an installer or a release artifact.
set -euo pipefail
cd "$(dirname "$0")/../../.."
test "$(uname -m)" = aarch64
out=${WORKLOAD_DIR:-$HOME/canaveral-workload}
mkdir -p "$out"
out=$(realpath "$out")
if [[ ! -d /opt/canaveral-container-runtime ]]; then
    bash script/lab/container-runtime.sh
fi
(cd /opt/canaveral-container-runtime && sha256sum --check binaries.sha256)
if [[ ! -e $out/canaveral_1.raw ]]; then
    (
        tree=$(mktemp -d "$out/tree.XXXXXXXX")
        trap 'rm -rf -- "$tree"' EXIT
        cp -R tools/canaveral-os/mkosi.{conf,extra,finalize,postinst,repart} "$tree/"
        cd "$tree"
        # Keep the lab serial shell on this private test disk only.
        cat >> mkosi.conf <<'PACKAGES'
        iproute2
        util-linux
        procps
        nftables
        conntrack
        wireguard-tools
        jq
        e2fsprogs
        openssl
        ca-certificates
        curl
        socat
PACKAGES
        mkosi --output-dir="$out" --package-cache-dir="$out/packages" build
    )
fi
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$out/target"}
export CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked -p canaverald -p canaveral-cli
install -m 755 "$CARGO_TARGET_DIR/debug/"{canaveral,canaverald} "$out/"
cc -std=c17 -O2 -Wall -Wextra -Werror -static -o "$out/hello" crates/canaveral-container/tests/fixtures/host_http.c
