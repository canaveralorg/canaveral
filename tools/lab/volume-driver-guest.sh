#!/usr/bin/env bash
# One boot only. Run inside a fresh, marked storage guest, before opening
# the private storage link. The package source is scoped to the download.
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C DEBIAN_FRONTEND=noninteractive
[[ $# == 2 && $1 == disposable-lab-volume-guests && $2 =~ ^[abc]$ ]] || exit 2
[[ $EUID == 0 && $(hostname) == "lima-cvl-lab-vol-$2" ]] || exit 2
marker=/etc/canaveral-lab-guest
[[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]] || exit 2
kernel=$(uname -r)
[[ $kernel == 6.8.0-147-generic && $(uname -m) == aarch64 ]] || exit 2
grep -qx 'VERSION_CODENAME=noble' /etc/os-release
[[ ! -e /sys/module/drbd && ! -e /sys/class/net/cvlvol0 && ! -e /var/lib/cvl-drbd-proof &&
   ! -e /var/lib/canaveral-lab-volume && ! -e /srv/cvl-pilot && -z $(ls -A /sys/class/nvme) ]] || exit 2
if compgen -G '/etc/drbd.d/*.res' >/dev/null || compgen -G '/dev/drbd*' >/dev/null; then exit 2; fi
# Use only the freshly provisioned guest account as build user.
builder=${SUDO_USER:?run through lab run --root}
[[ $(id -u "$builder") -gt 0 ]] || exit 2
[[ $(df -m --output=avail /var/tmp | tail -1) -gt 7500 ]]
umask 022
scratch=$(mktemp -d /var/tmp/cvl-drbd.XXXXXXXX)
trap 'rm -rf -- "$scratch"' EXIT
cd "$scratch"
chmod 0755 "$scratch"
packages=(ca-certificates curl gnupg jq "linux-modules-extra-$kernel" "linux-headers-$kernel"
  wireguard-tools nvme-cli gcc-13 libelf-dev flex bison patch pkg-config libssl-dev bc lz4 coccinelle)
if [[ $2 == c ]]; then packages+=(ffmpeg golang-go); fi
apt-get update -qq
apt-get install -y --no-install-recommends "${packages[@]}"
[[ ! -e /sys/module/drbd ]] || exit 2
fp=CC1B5A793C04BB3905AD837734893610CEAA9512
curl --proto '=https' -fsSL --max-time 60 "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0x$fp" >linbit.asc
[[ $(gpg --batch --with-colons --show-keys linbit.asc | awk -F: '$1=="pub"{key=1} key && $1=="fpr"{print $10; key=0}') == "$fp" ]]
gpg --batch --dearmor <linbit.asc >linbit.gpg
echo "deb [signed-by=$scratch/linbit.gpg] https://ppa.launchpadcontent.net/linbit/linbit-drbd9-stack/ubuntu noble main" >linbit.list
opts=(-o "Dir::Etc::sourcelist=$scratch/linbit.list" -o Dir::Etc::sourceparts=- -o APT::Get::List-Cleanup=0)
apt-get "${opts[@]}" -qq update
apt-get "${opts[@]}" download 'drbd-dkms=9.3.4-1ppa1~noble1' 'drbd-utils=9.36.1-1ppa1~noble1'
sha256sum --strict -c - <<'PINS'
d06689f59471dd0c96a81b5d83228f0c08d6e99fd02c26a379303669bde6d7f7  drbd-dkms_9.3.4-1ppa1~noble1_all.deb
d3b92afac5064627342c61bba940c01d0fa947bfaf0fb59e09ae31ebc6bf07c6  drbd-utils_9.36.1-1ppa1~noble1_arm64.deb
PINS
# No DKMS registration or online compatibility build. The kernel module
# lives only until this disposable guest shuts down.
dpkg-deb -x drbd-dkms_*.deb source
install -d -o "$(id -u "$builder")" -g "$(id -g "$builder")" -m 700 build
runuser -u "$builder" -- cp -r source/usr/src/drbd-*/src/drbd build/
runuser -u "$builder" -- make -C build/drbd -j2 SPAAS=false "KDIR=/lib/modules/$kernel/build"
out=./build/drbd/build-$kernel
[[ ! -e /sys/module/drbd && $(modinfo -F version "$out/drbd.ko") == 9.3.4 ]]
modprobe lru_cache
modprobe libcrc32c
insmod "$out/drbd.ko"
insmod "$out/drbd_transport_tcp.ko"
apt-get install -y --no-install-recommends ./drbd-utils_9.36.1-1ppa1~noble1_arm64.deb
[[ $(cat /sys/module/drbd/version) == 9.3.4 ]]
drbdadm --version | grep -Fx DRBDADM_VERSION=9.36.1
drbdsetup status --json | jq -e 'length==0' >/dev/null
modprobe nvmet-tcp
modprobe nvme-tcp
nvme version | grep -E '^nvme version 2\.8([. ]|$)'
