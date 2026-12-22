#!/bin/sh
# Buildroot post-image script: build release $CANAVERAL_OS_VERSION's UKI,
# root partition image and installable disk. The names and the partition
# layout match the mkosi build (src/os/README.md#layout), so the lab
# scenario and the sysupdate transfers work on either.
# Arguments: BINARIES_DIR EFI_ARCH CONSOLE ROOT_TYPE_UUID ARCH
set -eu
bin=$1 efiarch=$2 console=$3 roottype=$4 arch=$5
: "${CANAVERAL_OS_VERSION:?set CANAVERAL_OS_VERSION}"
layout=${CANAVERAL_OS_LAYOUT:-ab}
case $layout in
ab) name=canaveral_$CANAVERAL_OS_VERSION ;;
ram) name=canaveral-ram_$CANAVERAL_OS_VERSION ;;
*) echo "unknown CANAVERAL_OS_LAYOUT: $layout" >&2; exit 2 ;;
esac

# Kconfig silently drops options it does not know or whose dependencies are
# missing, so check that the built kernel has every option the fragments set.
fragments=$(sed -n 's/^BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES="\(.*\)"$/\1/p' "$BR2_CONFIG" |
  sed "s|\$(BR2_EXTERNAL_CANAVERAL_OS_PATH)|$BR2_EXTERNAL_CANAVERAL_OS_PATH|g")
for fragment in $fragments; do
  while read -r option; do
    case $option in CONFIG_*) ;; *) continue ;; esac
    grep -qFx "$option" "$BUILD_DIR"/linux-[0-9]*/.config || {
      echo "$fragment: $option is not in the built kernel" >&2
      exit 1
    }
  done < "$fragment"
done

stub=$(ls "$BUILD_DIR"/systemd-*/buildroot-build/src/boot/linux"$efiarch".efi.stub | head -n 1)
kernel=$bin/Image
[ -f "$kernel" ] || kernel=$bin/bzImage
ukify=$HOST_DIR/bin/ukify
[ -x "$ukify" ] || ukify=ukify
build_uki() { # build_uki NAME CMDLINE [UKIFY OPTIONS...]
  uki=$bin/$1.efi cmdline=$2; shift 2
  "$ukify" build --linux="$kernel" --stub="$stub" \
    --os-release=@"$TARGET_DIR/usr/lib/os-release" \
    --cmdline="$cmdline ro console=$console panic=10" "$@" --output="$uki"
}
case $layout in
ab)
  # The kernel with no initrd, and a command line that only boots this
  # release's root slot.
  build_uki "$name" "root=PARTLABEL=$name rootfstype=erofs" ;;
ram)
  # The whole release in one file: the initramfs carries the root image.
  # gpt_auto is off so systemd never mounts a partition it finds by itself.
  ram=$bin/ram; rm -rf "$ram"
  mkdir -p "$ram/bin" "$ram/lib" "$ram/dev" "$ram/proc" "$ram/sys" "$ram/sysroot"
  # glibc looks in /lib64 on both architectures, and the root has a merged /usr.
  ln -s lib "$ram/lib64"; ln -s . "$ram/usr"
  cp "$(dirname "$0")/ram-init" "$ram/init"
  cp "$TARGET_DIR/bin/busybox" "$ram/bin/"
  for applet in sh mount switch_root; do ln -s busybox "$ram/bin/$applet"; done
  # Busybox needs its loader and libraries at the paths it was linked for.
  loader=$(readelf -l "$ram/bin/busybox" | sed -n "s/.*interpreter: \\(.*\\)]/\\1/p")
  mkdir -p "$ram$(dirname "$loader")"; cp -L "$TARGET_DIR$loader" "$ram$loader"
  for lib in $(readelf -d "$ram/bin/busybox" | sed -n "s/.*(NEEDED).*\\[\\(.*\\)]/\\1/p"); do
    cp -L "$TARGET_DIR/lib/$lib" "$ram/lib/"
  done
  cp "$bin/rootfs.erofs" "$ram/"
  (cd "$ram" && find . | LC_ALL=C sort | cpio -o -H newc -R 0:0 --quiet) > "$bin/ram.cpio"
  # The release file does not say whether the node keeps state: the medium it
  # is on does, with an add-on. A network boot has no add-ons, so it gets its
  # own copy, under a name that sysupdate never installs on a disk.
  cmdline_ram="canaveral.layout=ram canaveral.release=$CANAVERAL_OS_VERSION systemd.gpt_auto=0"
  build_uki "$name" "$cmdline_ram" --initrd="$bin/ram.cpio"
  build_uki "canaveral-ram-net_$CANAVERAL_OS_VERSION" "$cmdline_ram canaveral.state=none" \
    --initrd="$bin/ram.cpio" ;;
esac

# The release's root, as sysupdate writes it into the inactive slot.
if [ "$layout" = ab ]; then cp "$bin/rootfs.erofs" "$bin/$name.root-$arch.raw"; fi

# ESP: systemd-boot and this release's UKI. No default entry, so
# systemd-boot picks the newest release that still has tries left.
efiarch_upper=$(printf '%s' "$efiarch" | tr '[:lower:]' '[:upper:]')
rm -rf "$bin/esp" "$bin/esp-disk"
mkdir -p "$bin/esp/EFI/BOOT" "$bin/esp/EFI/Linux" "$bin/esp/loader"
cp "$bin/efi-part/EFI/BOOT/boot$efiarch.efi" "$bin/esp/EFI/BOOT/BOOT$efiarch_upper.EFI"
cp "$bin/$name.efi" "$bin/esp/EFI/Linux/"
echo 'timeout 0' > "$bin/esp/loader/loader.conf"

if [ "$layout" = ram ]; then
  # Two media with the same release, each with an add-on that systemd-boot's
  # stub applies to every release on it. The USB image is only an ESP, and its
  # add-on says the node keeps nothing. The disk image has a state partition,
  # and its add-on mounts that from the disk the node was started from (see
  # board/ram). A node whose state is missing stops instead of starting blank.
  addon() { # addon DIRECTORY NAME CMDLINE
    mkdir -p "$bin/$1/loader/addons"
    "$ukify" build --stub="$(dirname "$stub")/addon$efiarch.efi.stub" \
      --cmdline="$3" --output="$bin/$1/loader/addons/$2.addon.efi"
  }
  cp -R "$bin/esp" "$bin/esp-disk"
  addon esp live "canaveral.state=none"
  addon esp-disk state "canaveral.state=disk systemd.mount-extra=/dev/canaveral/canaveral-var:/var:ext4:nosuid,nodev systemd.mount-extra=/dev/canaveral/esp:/efi:vfat:umask=0077,noauto,x-systemd.automount"
  cfg=$bin/genimage-$name.cfg
  cat > "$cfg" <<CFG
image esp.vfat {
  vfat { files = { "esp/EFI", "esp/loader" } }
  size = 1G
}
image esp-disk.vfat {
  vfat { files = { "esp-disk/EFI", "esp-disk/loader" } }
  size = 1G
}
image var.ext4 {
  ext4 { label = "canaveral-var" use-mke2fs = true }
  empty = true
  size = 1G
}
image $name.usb.raw {
  hdimage { partition-table-type = "gpt" }
  partition "esp" {
    partition-type-uuid = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
    image = "esp.vfat"
  }
}
image $name.raw {
  hdimage { partition-table-type = "gpt" }
  partition "esp" {
    partition-type-uuid = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
    image = "esp-disk.vfat"
  }
  partition "canaveral-var" {
    partition-type-uuid = "4d21b016-b534-45c2-a9fb-5c16e091fd2d"
    image = "var.ext4"
  }
}
CFG
  support/scripts/genimage.sh -c "$cfg"
  exit 0
fi

cfg=$bin/genimage-$name.cfg
cat > "$cfg" <<CFG
image esp.vfat {
  vfat { files = { "esp/EFI", "esp/loader" } }
  size = 512M
}
image var.ext4 {
  ext4 { label = "canaveral-var" use-mke2fs = true }
  empty = true
  size = 1G
}
image $name.raw {
  hdimage { partition-table-type = "gpt" }
  partition "esp" {
    partition-type-uuid = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
    image = "esp.vfat"
  }
  partition "$name" {
    partition-type-uuid = "$roottype"
    image = "$name.root-$arch.raw"
    size = 2G
  }
  partition "_empty" {
    partition-type-uuid = "$roottype"
    size = 2G
  }
  partition "canaveral-var" {
    partition-type-uuid = "4d21b016-b534-45c2-a9fb-5c16e091fd2d"
    image = "var.ext4"
  }
}
CFG
support/scripts/genimage.sh -c "$cfg"
