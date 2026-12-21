#!/usr/bin/env bash
# Run only through lab run in an owned default-profile ARM64 build guest.
# The build user supplies the two binaries from this checkout. Only the
# isolated network fixture runs as root. The VM supervisor drops privilege.
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
[[ $EUID == 0 && $(uname -m) == aarch64 &&
   $(hostname) == lima-cvl-lab-[ab] &&
   $PWD == /opt/canaveral-lab/source &&
   -f /etc/canaveral-lab-guest && ! -L /etc/canaveral-lab-guest &&
   $(stat -c '%u:%a:%s' /etc/canaveral-lab-guest) == 0:600:0 &&
   -c /dev/net/tun && -c /dev/kvm ]] || {
  echo 'requires a disposable aarch64 KVM build guest' >&2
  exit 1
}
media=false
if [[ $# == 1 && $1 == --media ]]; then
  media=true
elif ! [[ $# == 2 && $1 =~ ^/opt/canaveral-lab/target/debug/deps/canaverald-[0-9a-f]{16}$ &&
   $2 == /opt/canaveral-lab/target/debug/examples/qemu-helper &&
   -x $1 && -x $2 && ! -L $1 && ! -L $2 ]]; then
  exit 1
fi
kernel=/boot/vmlinuz-$(uname -r)
[[ -r /usr/lib/ipxe/qemu/efi-virtio.rom && -x /usr/sbin/conntrack ]] || {
  echo 'install ipxe-qemu and conntrack in the disposable guest first' >&2
  exit 1
}
for driver in VIRTIO_NET VIRTIO_PCI PCI_HOST_GENERIC; do
  grep -qx "CONFIG_$driver=y" "/boot/config-$(uname -r)"
done
work=$(mktemp -d /opt/cvl-wire.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
umask 022
gzip -dc "$kernel" > "$work/Image"
head -c 1048576 /dev/zero > "$work/base.raw"
mkdir -p "$work/initramfs/"{bin,dev,proc}
mknod "$work/initramfs/dev/console" c 5 1
mknod "$work/initramfs/dev/null" c 1 3
install -m 0555 /bin/busybox "$work/initramfs/bin/"
install -m 0555 tools/lab/ingress-vm/init "$work/initramfs/init"
cc -static -O2 -Wall -Wextra -Werror tools/lab/ingress-vm/echo.c -o "$work/initramfs/bin/guest-probe"
cd "$work"
# The init script selects the guest address and routes. Bind the serial
# marker to that script as well as to the process answering requests.
marker=CANAVERAL_PHASE1_BOOT_$(sha256sum initramfs/init initramfs/bin/guest-probe | sha256sum | cut -d' ' -f1)
echo "$marker" > initramfs/marker
(cd initramfs && find . -print0 | cpio --null -o -H newc --quiet) > initrd
chmod 0444 base.raw Image initrd
if "$media"; then
  # One-way transfer from the disposable builder to the nested host.
  printf '%s\n' "$marker" > marker
  sha256sum base.raw Image initrd marker > checksums
  tar -cf - base.raw Image initrd marker checksums
  exit 0
fi
install -m 0555 "$1" "$work/supervisor"
install -m 0555 "$2" "$work/qemu-helper"
chmod 0711 "$work"
sha256sum supervisor qemu-helper base.raw Image initrd
test_name=node_enrolment::executor::worker::ingress::native::routed_ingress_cuts_a_live_kvm_stream_before_reopening_other_backends
./supervisor --list --ignored --exact "$test_name" | grep -Fx "$test_name: test"
log=$work/result
umask 077
set +e
systemd-run --quiet --wait --collect --pipe -p KillMode=control-group \
  -p RuntimeMaxSec=280 -p TimeoutStopSec=10 -p PrivateTmp=yes -p LimitNOFILE=65536 \
  /usr/bin/env CNV_INGRESS_FIXTURE=1 CVL_ROUTED_PROBE=1 \
    CNV_QEMU_SYSTEM=/usr/bin/qemu-system-aarch64 CNV_QEMU_IMG=/usr/bin/qemu-img \
    CNV_QEMU_HELPER="$work/qemu-helper" CNV_QEMU_BASE="$work/base.raw" \
    CNV_QEMU_BASE_SHA256="$(sha256sum base.raw | cut -d' ' -f1)" \
    CNV_QEMU_KERNEL="$work/Image" CNV_QEMU_INITRD="$work/initrd" CNV_QEMU_SERIAL_MARKER="$marker" \
    /usr/bin/unshare --net -- /bin/sh -ec '
      ip link set lo up
      if test -f /proc/sys/net/bridge/bridge-nf-call-iptables; then
        sysctl -qw net.bridge.bridge-nf-call-iptables=0
      fi
      exec "$1" --exact "$2" --ignored --nocapture --test-threads=1
    ' fixture "$work/supervisor" "$test_name" >"$log" 2>&1
status=$?
set -e
cat "$log"
if ((status != 0)); then exit "$status"; fi
# Public test, supervised control child and its separate supervisor must all run.
[[ $(grep -c '^test result: ok\. 1 passed; 0 failed;' "$log") == 3 ]]
