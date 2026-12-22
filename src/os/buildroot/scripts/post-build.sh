#!/bin/sh
# Buildroot post-build script: turn the target tree into release
# $CANAVERAL_OS_VERSION. Buildroot runs it after the overlay is copied, on
# every build, so it must undo what an earlier release left in the tree.
# Arguments: TARGET_DIR EFI_ARCH CONSOLE ROOT_TYPE_UUID ARCH
set -eu
target=$1
: "${CANAVERAL_OS_VERSION:?set CANAVERAL_OS_VERSION}"

# sysupdate reads the running release from IMAGE_VERSION (%A).
release=$target/usr/lib/os-release
sed -i '/^IMAGE_ID=/d; /^IMAGE_VERSION=/d' "$release"
printf 'IMAGE_ID=canaveral\nIMAGE_VERSION="%s"\n' "$CANAVERAL_OS_VERSION" >> "$release"

# The shared transfer names the arm64 root image; fetch this image's own.
sed -i "s/\.root-arm64\.raw/.root-$5.raw/" "$target/usr/lib/sysupdate.d/10-root.transfer"

# The RAM layout has no root slots, and mounts no disk unless the boot
# partition's add-on asks for one (see post-image.sh). Its releases have their
# own name, so neither layout ever installs the other's from a shared mirror.
# Buildroot copies the overlay again on every build, so the A/B layout gets
# these files back.
ram=$(dirname "$0")/../board/ram
boot_disk=$target/usr/lib/canaveral-os/boot-disk
rules=$target/usr/lib/udev/rules.d/61-canaveral-boot-disk.rules
unit=$target/usr/lib/systemd/system/canaveral-state-ignored.service
rm -f "$boot_disk" "$rules" "$unit"
if [ "${CANAVERAL_OS_LAYOUT:-ab}" = ram ]; then
  rm -f "$target/usr/lib/sysupdate.d/10-root.transfer"
  sed -i "s/canaveral_@/canaveral-ram_@/" "$target/usr/lib/sysupdate.d/20-uki.transfer"
  : > "$target/etc/fstab"
  install -m 0755 "$ram/boot-disk" "$boot_disk"
  install -m 0644 "$ram/61-canaveral-boot-disk.rules" "$rules"
  install -m 0644 "$ram/canaveral-state-ignored.service" "$unit"
fi

# Mount point for the ESP on the read-only root.
mkdir -p "$target/efi"

# A deliberately bad release is identical except that its probe fails.
rm -f "$target/usr/lib/canaveral-os/break-health"
if [ "${CANAVERAL_OS_BROKEN:-0}" = 1 ]; then
  : > "$target/usr/lib/canaveral-os/break-health"
fi

# Units are enabled and disabled by src/os/mkosi.extra's preset, which Buildroot
# applies with `systemctl preset-all` when it assembles the root filesystem.
