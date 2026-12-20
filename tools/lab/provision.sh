#!/usr/bin/env bash
# Executed inside the disposable Linux guest.
set -euo pipefail

lab=/opt/canaveral-lab
profile=${1:-default}
packages=(
  build-essential ca-certificates curl xz-utils git jq pkg-config
  iproute2 iputils-ping kmod nftables tcpdump wireguard-tools xxd
  qemu-system-arm qemu-utils busybox-static cpio
)
if [[ ${1:-default} == cluster ]]; then
  packages+=(e2fsprogs util-linux conntrack iputils-arping)
fi
if [[ $profile == phase1 ]]; then
  # Phase 1 uses prebuilt binaries. Leave compilers and SDKs off the small disks.
  packages=(ca-certificates curl jq iproute2 iputils-ping kmod nftables wireguard-tools
            qemu-system-arm qemu-utils busybox-static cpio e2fsprogs util-linux nodejs adjtimex procps)
fi

# A systemd-networkd restart, for example by unattended upgrades, can drop
# eth0's DHCP address and every mesh peer route through it. Give phase 1 guests
# both static drop-ins before any mesh exists; the mesh worker adds the peer
# routes. Foreign routes stay managed, the default: with that off, a later
# restart still dropped the address and routes. Never reload or restart
# networking here: the files apply when networkd next starts.
if [[ $profile == phase1 ]]; then
  die() { printf 'lab provisioning: %s\n' "$*" >&2; exit 1; }
  network="/run/systemd/network/10-netplan-eth0.network"
  active=$(LC_ALL=C networkctl status eth0 --no-pager | sed -n 's/^ *Network File: //p') ||
    die 'cannot inspect the eth0 network file'
  [[ -f $network && ! -L $network && $active == "$network" ]] || die "eth0 does not use the expected $network"
  dropins=(
    "/etc/systemd/networkd.conf.d/canaveral-mesh.conf"
    $'[Network]\nManageForeignRoutes=yes\nManageForeignRoutingPolicyRules=no'
    "/etc/systemd/network/10-netplan-eth0.network.d/keep-dhcp.conf"
    $'[Network]\nKeepConfiguration=dhcp'
  )
  # Check both targets before writing either. Only an identical file is ours.
  for ((i = 0; i < ${#dropins[@]}; i += 2)); do
    path=${dropins[i]} directory=${dropins[i]%/*}
    [[ ! -L $directory && (! -d $directory || -x $directory) ]] || die "refusing unexpected directory $directory"
    if [[ -e $path || -L $path ]]; then
      [[ -f $path && ! -L $path && $(cat "$path") == "${dropins[i + 1]}" ]] || die "refusing to replace foreign $path"
    fi
  done
  for ((i = 0; i < ${#dropins[@]}; i += 2)); do
    path=${dropins[i]} directory=${dropins[i]%/*}
    [[ ! -e $path ]] || continue
    [[ -d $directory ]] || sudo -n install -d -m 0755 "$directory"
    # Publish a complete file without following a pre-existing temporary
    # name or replacing any target that appeared since the check above.
    (
      temporary=$(sudo -n mktemp "$directory/.canaveral-mesh.XXXXXXXX")
      trap 'sudo -n rm -f -- "$temporary"' EXIT
      printf '%s\n' "${dropins[i + 1]}" | sudo -n tee "$temporary" >/dev/null
      sudo -n chmod 0644 "$temporary"
      sudo -n ln -T "$temporary" "$path"
    )
  done
fi

sudo -n env DEBIAN_FRONTEND=noninteractive apt-get update
sudo -n env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${packages[@]}"

if [[ ${1:-default} == cluster ]]; then
  # The routed mesh needs forwarding between the guest NIC and its owned veth.
  mesh_sysctl=/etc/sysctl.d/90-canaveral-lab-mesh.conf
  printf 'net.ipv4.ip_forward = 1\n' | sudo -n tee "$mesh_sysctl" >/dev/null
  sudo -n chmod 0644 "$mesh_sysctl"
  sudo -n sysctl -p "$mesh_sysctl"
fi

sudo -n install -d -m 0755 -o "$(id -u)" -g "$(id -g)" "$lab"
mkdir -p "$lab/bin" "$lab/source" "$lab/target" "$lab/cargo" "$lab/rustup"

if [[ $profile == phase1 ]]; then
  # The standalone QMP fault worker uses a fixed path under every profile.
  # Phase 1 installs Node from Ubuntu instead of downloading a toolchain.
  ln -sfn /usr/bin/node "$lab/bin/node"
  # Identify the disposable guest for streamed lab commands.
  sudo -n install -m 0600 /dev/null /etc/canaveral-lab-guest
  printf '%s\n' 'Canaveral phase 1 runtime tools ready.'
  exit 0
fi

node_version=24.11.0
node_dist="node-v$node_version-linux-arm64"
download=$(mktemp -d)
trap 'rm -rf "$download"' EXIT
(
  cd "$download"
  base="https://nodejs.org/dist/v$node_version"
  curl -fsSL --retry 3 -O "$base/SHASUMS256.txt"
  curl -fsSL --retry 3 -O "$base/$node_dist.tar.xz"
  grep -E "  $node_dist\.tar\.xz$" SHASUMS256.txt | sha256sum --strict -c -
  tar -xJf "$node_dist.tar.xz" -C "$lab"
)
ln -sfn "$lab/$node_dist/bin/node" "$lab/bin/node"
ln -sfn "$lab/$node_dist/bin/npm" "$lab/bin/npm"
ln -sfn "$lab/$node_dist/bin/npx" "$lab/bin/npx"

export CARGO_HOME="$lab/cargo" RUSTUP_HOME="$lab/rustup"
if [[ ! -x "$CARGO_HOME/bin/rustup" ]]; then
  curl -fsSL --retry 3 -o "$download/rustup.sh" https://sh.rustup.rs
  bash "$download/rustup.sh" -y --profile minimal --default-toolchain none --no-modify-path
fi
# Only guests provisioned for fault rehearsals accept the streamed helper.
sudo -n install -m 0600 /dev/null /etc/canaveral-lab-guest
printf '%s\n' 'Canaveral lab tools ready. Cargo reads rust-toolchain.toml from the synced tree.'
