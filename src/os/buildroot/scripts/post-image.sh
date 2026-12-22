#!/bin/sh
# Buildroot post-image script: build release $CANAVERAL_OS_VERSION's UKI,
# root partition image and installable disk. The names and the partition
# layout match the mkosi build (src/os/README.md#layout), so the lab
# scenario and the sysupdate transfers work on either.
# Arguments: BINARIES_DIR EFI_ARCH CONSOLE ROOT_TYPE_UUID ARCH
set -eu
bin=$1 efiarch=$2 console=$3 roottype=$4 arch=$5
: "${CANAVERAL_OS_VERSION:?set CANAVERAL_OS_VERSION}"
name=canaveral_$CANAVERAL_OS_VERSION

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

# Unified kernel image: the kernel with no initrd, and a command line that
# only boots this release's root slot.
stub=$(ls "$BUILD_DIR"/systemd-*/buildroot-build/src/boot/linux"$efiarch".efi.stub | head -n 1)
kernel=$bin/Image
[ -f "$kernel" ] || kernel=$bin/bzImage
ukify=$HOST_DIR/bin/ukify
[ -x "$ukify" ] || ukify=ukify
"$ukify" build --linux="$kernel" --stub="$stub" \
  --os-release=@"$TARGET_DIR/usr/lib/os-release" \
  --cmdline="root=PARTLABEL=$name rootfstype=erofs ro console=$console panic=10" \
  --output="$bin/$name.efi"

# The release's root, as sysupdate writes it into the inactive slot.
cp "$bin/rootfs.erofs" "$bin/$name.root-$arch.raw"

# ESP: systemd-boot and this release's UKI. No default entry, so
# systemd-boot picks the newest release that still has tries left.
efiarch_upper=$(printf '%s' "$efiarch" | tr '[:lower:]' '[:upper:]')
rm -rf "$bin/esp"
mkdir -p "$bin/esp/EFI/BOOT" "$bin/esp/EFI/Linux" "$bin/esp/loader"
cp "$bin/efi-part/EFI/BOOT/boot$efiarch.efi" "$bin/esp/EFI/BOOT/BOOT$efiarch_upper.EFI"
cp "$bin/$name.efi" "$bin/esp/EFI/Linux/"
echo 'timeout 0' > "$bin/esp/loader/loader.conf"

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
