#!/bin/sh
# Build one Canaveral OS release with Buildroot inside the lab VM.
# Usage: buildroot-build.sh VERSION [--broken]
# Output: ~/canaveral-os/releases-buildroot-ARCH/VERSION/, with the file names
# build.sh uses. Point scenario.sh at them with CANAVERAL_OS_RELEASES.
# CANAVERAL_OS_LAYOUT=ram builds the layout that runs from memory instead, into
# releases-buildroot-ARCH-ram/, for ram-scenario.sh.
# See src/os/buildroot/README.md.
set -eu
version=$1
case $version in ''|*[!A-Za-z0-9-]*) echo "invalid version: $version" >&2; exit 2 ;; esac
layout=${CANAVERAL_OS_LAYOUT:-ab}
case $layout in ab|ram) ;; *) echo "unknown layout: $layout" >&2; exit 2 ;; esac
broken=0
if [ "${2:-}" = --broken ] || [ "${CANAVERAL_OS_BROKEN:-}" = 1 ]; then broken=1; fi
src=${CANAVERAL_OS_SRC:-/src/src/os}
work=${CANAVERAL_OS_WORK:-$HOME/canaveral-os}
defconfig=${CANAVERAL_OS_DEFCONFIG:-canaveral_aarch64_defconfig}
case $defconfig in canaveral_aarch64_defconfig) arch=arm64 ;; canaveral_x86_64_defconfig) arch=x86-64 ;;
  *) echo "unknown defconfig: $defconfig" >&2; exit 2 ;; esac

# Buildroot 2026.11, pinned by commit.
br_tag=2026.11
br_commit=fdd5941e9753447802dc5fdcd67da3fc31f86659
br=$work/buildroot
if [ ! -d "$br/.git" ]; then
  git clone -q --depth 1 --branch "$br_tag" https://gitlab.com/buildroot.org/buildroot.git "$br"
fi
[ "$(git -C "$br" rev-parse HEAD)" = "$br_commit" ] || {
  echo "$br is not Buildroot $br_tag ($br_commit)" >&2; exit 1; }

out=$work/buildroot-output/${defconfig%_defconfig}
# Both layouts and every release of an architecture share this tree.
mkdir -p "$work/buildroot-output"; exec 9> "$out.lock"; flock -n 9 || { echo "another build is using $out" >&2; exit 1; }
export BR2_DL_DIR="$work/buildroot-dl"
make -s -C "$br" O="$out" BR2_EXTERNAL="$src/buildroot" "$defconfig" >/dev/null
export CANAVERAL_OS_LAYOUT="$layout" CANAVERAL_OS_VERSION="$version" CANAVERAL_OS_BROKEN="$broken"
# Buildroot does not notice changes to the unit, configuration and drop-in the
# package installs, so install it again for every release.
make -C "$br" O="$out" BR2_JLEVEL="${CANAVERAL_OS_JOBS:-0}" canaveral-core-reinstall
make -C "$br" O="$out" BR2_JLEVEL="${CANAVERAL_OS_JOBS:-0}"

rel=$work/releases-buildroot-$arch/$version name=canaveral_$version
set -- "$name.root-$arch.raw"
if [ "$layout" = ram ]; then
  rel=$work/releases-buildroot-$arch-ram/$version name=canaveral-ram_$version
  set -- "$name.usb.raw" "canaveral-ram-net_$version.efi"
fi
rm -rf "$rel"; mkdir -p "$rel"
for f in "$name.raw" "$name.efi" "$@"; do
  cp --sparse=always "$out/images/$f" "$rel/"
done
ls -l "$rel"
