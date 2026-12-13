#!/bin/bash
# Build the arm64 lab OS, never an installer or a release artifact.
set -euo pipefail
if (( $# > 1 )) || [[ ${1-hello} != hello && ${1-} != ntfy && ${1-} != trio && ${1-} != postgres ]]; then
    echo "Usage: $0 [hello|ntfy|trio|postgres]" >&2
    exit 2
fi
cd "$(dirname "$0")/../../.."
test "$(uname -m)" = aarch64
out=${WORKLOAD_DIR:-$HOME/canaveral-workload}
mkdir -p "$out"
out=$(realpath "$out")
profile=lan-v1
if [[ ${1-} == postgres ]]; then
    bash tools/canaveral-os/workload/postgres.sh build "$out"
fi
if [[ ${1-} == trio ]]; then
    profile=trio-v1
    command -v go >/dev/null || { echo 'Install golang-go in the builder' >&2; exit 1; }
fi
if [[ ${1-} == ntfy ]]; then
    (
        archive=$(mktemp "$out/ntfy.XXXXXXXX")
        trap 'rm -f -- "$archive" "$archive.bin"' EXIT
        release=ntfy_2.38.4_linux_arm64
        curl --proto '=https' --proto-redir '=https' --fail --location --retry 2 --max-time 120 \
            --output "$archive" "https://github.com/binwiederhier/ntfy/releases/download/v2.38.4/$release.tar.gz"
        echo "1e381f852f231a08e6f989dc9a6c6450017bbc092bf53da4b915a4ee68a354a7  $archive" | sha256sum --check
        tar -xOzf "$archive" "$release/ntfy" > "$archive.bin"
        chmod 0755 "$archive.bin"
        mv -T "$archive.bin" "$out/ntfy"
    )
fi
if [[ ! -d /opt/canaveral-container-runtime ]]; then
    bash script/lab/container-runtime.sh
fi
(cd /opt/canaveral-container-runtime && sha256sum --check binaries.sha256)
# Older cached lab images lack the static network for the private LAN.
if [[ ! -e $out/$profile/canaveral_1.raw ]]; then
    (
        tree=$(mktemp -d "$out/tree.XXXXXXXX")
        trap 'rm -rf -- "$tree"' EXIT
        cp -R tools/canaveral-os/mkosi.{conf,extra,finalize,postinst,repart} "$tree/"
        cd "$tree"
        # A separate, unrouted two-host Ethernet segment for the ntfy trial.
        cat > mkosi.extra/usr/lib/systemd/network/20-workload-lan.network <<'NETWORK'
[Match]
MACAddress=52:54:00:76:00:02

[Network]
Address=192.168.76.2/30
LinkLocalAddressing=no
IPv6AcceptRA=no
NETWORK
        if [[ $profile == trio-v1 ]]; then
            for n in 1 2 3; do
                cat > "mkosi.extra/usr/lib/systemd/network/21-trio-$n.network" <<NETWORK
[Match]
MACAddress=52:54:00:76:00:1$n

[Network]
Address=192.168.76.1$n/24
LinkLocalAddressing=no
IPv6AcceptRA=no
NETWORK
            done
        fi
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
        mkdir -p "$out/$profile"
        mkosi --output-dir="$out/$profile" --package-cache-dir="$out/packages" build
    )
fi
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$out/target"}
export CARGO_PROFILE_DEV_DEBUG=0
features=()
if [[ ${1-} == postgres ]]; then
    cargo build --locked -p canaveral-domain --example postgres-lab
    install -m755 "$CARGO_TARGET_DIR/debug/examples/postgres-lab" "$out/"
fi
if [[ ${1-} == ntfy || ${1-} == postgres ]]; then features=(--features canaverald/lab-data); fi
cargo build --locked -p canaverald -p canaveral-cli "${features[@]}"
install -m 755 "$CARGO_TARGET_DIR/debug/"{canaveral,canaverald} "$out/"
cc -std=c17 -O2 -Wall -Wextra -Werror -static -o "$out/hello" crates/canaveral-container/tests/fixtures/host_http.c
