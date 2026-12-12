#!/bin/bash
# Produce ordinary files only. Run on a Debian 13 builder.
set -euo pipefail
umask 022
cd "$(dirname "$0")/../../.."
source_dir=$PWD/tools/canaveral-os
host=$(uname -m)
case "${USB_ARCH:-$host}" in
  arm64|aarch64) arch=arm64; mkosi_arch=arm64; console=ttyAMA0 ;;
  amd64|x86_64) arch=amd64; mkosi_arch=x86-64; console=tty1 ;;
  *) echo "Unsupported image architecture" >&2; exit 1 ;;
esac
out=${USB_OUTPUT:-"$PWD/target/usb"}
mkdir -p "$out"
out=$(realpath "$out")
work=$(mktemp -d "$out/build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
profile=${USB_PROFILE:-release}
case $profile in
  release) flags=(--release) ;;
  debug) flags=() ;;
  *) exit 2 ;;
esac
target_dir=${CARGO_TARGET_DIR:-target}
case "$host:$arch" in
  aarch64:arm64|x86_64:amd64) ;;
  aarch64:amd64)
    flags+=(--target x86_64-unknown-linux-gnu)
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc
    target_dir=$target_dir/x86_64-unknown-linux-gnu ;;
  *) echo "Unsupported builder and target combination" >&2; exit 1 ;;
esac
cargo build --locked "${flags[@]}" -p canaverald -p canaveral-cli
bin=$(realpath "$target_dir/$profile")
build_image() (
  kind=$1
  mkdir "$work/$kind"
  cd "$work/$kind"
  cp -R "$source_dir"/mkosi.{conf,extra,finalize,postinst,repart} .
  usr=mkosi.extra/usr
  units=$usr/lib/systemd/system
  preset=$usr/lib/systemd/system-preset/10-canaveral.preset
  rm "$units/serial-getty@ttyAMA0.service.d/lab-shell.conf"
  rm -r "$usr/lib/sysupdate.d"
  sed -i "s/^Architecture=.*/Architecture=$mkosi_arch/; s/linux-image-arm64/linux-image-$arch/; s/console=ttyAMA0/console=$console systemd.getty_auto=no/" mkosi.conf
  if [[ $console = tty1 ]]; then
    # Debian enables this instance independently of the getty generator.
    # shellcheck disable=SC2016
    echo 'systemctl --root="$BUILDROOT" mask getty@tty1.service' >> mkosi.finalize
  fi
  printf '        iproute2\n        util-linux\n' >> mkosi.conf
  mkdir -p "$usr/lib/canaveral-core"
  if [[ $kind = node ]]; then
    printf '        openssl\n        jq\n' >> mkosi.conf
    # Keep Debian's default interface naming and request magic-packet wake
    # on devices whose driver and firmware support it.
    mkdir -p "$usr/lib/systemd/network/99-default.link.d"
    printf '[Link]\nWakeOnLan=magic\n' > "$usr/lib/systemd/network/99-default.link.d/80-canaveral.conf"
    # Accept a connection only from the daemon account. Each root service has
    # a fixed command. No client data is interpreted by a privileged process.
    for action in reboot shutdown; do
      command=$action
      if [[ $action == shutdown ]]; then command=poweroff; fi
      sed "s/@ACTION@/$action/g" "$source_dir/usb/power.socket.in" > "$units/canaveral-$action.socket"
      sed "s/@COMMAND@/$command/g" "$source_dir/usb/power@.service.in" > "$units/canaveral-$action@.service"
      echo "enable canaveral-$action.socket" >> "$preset"
    done
    install -m755 "$bin/canaverald" "$usr/lib/canaveral-core/"
    install -m755 "$source_dir/usb/start-node" "$usr/lib/canaveral-core/"
    install -m755 "$source_dir/usb/ensure-identity" "$usr/lib/canaveral-core/"
    install -Dm644 "$source_dir/usb/node.conf" "$usr/lib/sysusers.d/canaveral-core.conf"
    mkdir -p mkosi.extra/etc/canaveral-core
    echo '{}' > mkosi.extra/etc/canaveral-core/config.json
    sed -e 's|^ExecStart=.*|ExecStart=/usr/lib/canaveral-core/start-node|' \
        -e 's/AF_INET6/AF_INET6 AF_NETLINK/' \
        -e 's/After=network.target/After=network-online.target\nWants=network-online.target/' \
        "$source_dir/../../crates/canaveral-install/fixtures/canaveral-core.service" > "$units/canaveral-core.service"
    install -m755 "$source_dir/usb/check-node" "$usr/lib/canaveral-core/"
    sed -i '/^echo "canaveral-health: OK/i /usr/lib/canaveral-core/check-node || fail "node unavailable"' "$usr/lib/canaveral-os/health"
    # There is no previous release to fall back to on a fresh install.
    sed -i -e '/^After=/a After=canaveral-core.service' -e '/^FailureAction=/d' "$units/canaveral-health.service"
    # Expand BUILDROOT inside mkosi.finalize.
    # shellcheck disable=SC2016
    echo 'systemd-sysusers --root="$BUILDROOT"' >> mkosi.finalize
    echo 'enable canaveral-core.service' >> "$preset"
  else
    printf '        zstd\n        qrencode\n' >> mkosi.conf
    # Distinct boot labels ensure that a newly installed disk cannot become
    # the live system's root. The installer stores no state on either disk.
    sed -i 's/^ImageId=canaveral$/ImageId=canaveral-usb/' mkosi.conf
    ln -s /dev/null "$units/systemd-boot-random-seed.service"
    rm mkosi.repart/{20-root-b,30-var}.conf "$units/canaveral-health.service"
    echo 'tmpfs /var tmpfs nosuid,nodev 0 0' > mkosi.extra/etc/fstab
    sed -i 's/enable canaveral-health.service/enable canaveral-usb.service/' "$preset"
    install -m644 "$source_dir/usb/canaveral-usb.service" "$units/"
    install -m755 "$bin/canaveral-usb" "$usr/lib/canaveral-core/"
    payload=$usr/lib/canaveral-os
    image=$work/node/output/canaveral_1.raw
    sha256sum < "$image" | cut -d' ' -f1 > "$payload/node.sha256"
    stat -c %s "$image" > "$payload/node.size"
    zstd -q -T2 -3 "$image" -o "$payload/node.zst"
  fi
  mkosi --output-dir="$PWD/output" --package-cache-dir="$out/packages" build
)
build_image node
build_image usb
cd "$out"
file=canaveral-usb-$arch.raw.zst
zstd -q -T2 -3 "$work/usb/output/canaveral-usb_1.raw" -o "$file"
sha256sum "$file" > "$file.sha256"
