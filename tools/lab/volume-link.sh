#!/usr/bin/env bash
# Private, in-memory WireGuard network for the three disposable storage guests.
# Only public keys cross the guest boundary. Never route a default via a peer.
set -euo pipefail

[[ $# -eq 1 && ( $1 == up || $1 == down ) && ${CANAVERAL_LAB_PROFILE:-} == cluster &&
   -n ${CANAVERAL_LAB_HOME:-} && $CANAVERAL_LAB_HOME == /* ]] ||
  { echo 'Set a dedicated cluster lab home and pass up or down.' >&2; exit 2; }
lab=$(cd -- "$(dirname -- "$0")" && pwd)/lab
slots=(a b c)

guest() {
  local slot=$1
  shift
  "$lab" run "cvl-lab-vol-$slot" --root -- bash -ec '
    set -uo pipefail
    [[ $EUID -eq 0 && $(hostname) == "lima-cvl-lab-vol-$1" ]]
    marker=/etc/canaveral-lab-guest
    [[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]]
    idle() {
      [[ ! -e /var/lib/cvl-drbd-proof && ! -e /var/lib/canaveral-lab-volume && ! -e /srv/cvl-pilot &&
         ! -e /sys/block/drbd71 && ! -e /dev/drbd71 ]]
      [[ ! -d /sys/class/nvme || -z $(ls -A /sys/class/nvme) ]]
      [[ ! -d /sys/kernel/config/nvmet/subsystems || -z $(ls -A /sys/kernel/config/nvmet/subsystems) ]]
      if [[ -d /sys/class/net/cvlvol0 ]]; then
        [[ $(cat /sys/class/net/cvlvol0/ifalias) == canaveral-storage-lab ]]
        [[ $(wg show cvlvol0 listen-port) == 41963 ]]
      fi
    }
    case "$2" in
      idle) idle ;;
      preflight)
        idle
        command -v wg >/dev/null
        ! ip link show cvlvol0 >/dev/null 2>&1 || exit 1
        [[ -z $(ip route show 10.77.0.0/24) ]]
        ip -4 -o addr show dev eth0 scope global | awk "{print \$4}"
        ;;
      open)
        ip link add dev cvlvol0 type wireguard
        ip link set dev cvlvol0 alias canaveral-storage-lab
        wg genkey | wg set cvlvol0 private-key /dev/stdin listen-port 41963
        ip addr add "10.77.0.$3/24" dev cvlvol0
        # The user-mode Ethernet link has no jumbo frames.
        ip link set dev cvlvol0 mtu 1380 up
        wg show cvlvol0 public-key
        ;;
      peer) wg set cvlvol0 peer "$3" allowed-ips "10.77.0.$4/32" endpoint "$5:41963" ;;
      check) ping -n -I cvlvol0 -W 2 -c 2 "10.77.0.$3" >/dev/null ;;
      close)
        idle
        if [[ -d /sys/class/net/cvlvol0 ]]; then ip link delete dev cvlvol0; fi
        ;;
      *) exit 2 ;;
    esac
  ' volume-link "$slot" "$@"
}

if [[ $1 == down ]]; then
  for slot in "${slots[@]}"; do guest "$slot" idle; done
  for slot in "${slots[@]}"; do guest "$slot" close; done
  echo 'Removed storage links.'
  exit
fi

for i in 0 1 2; do
  ip=$(guest "${slots[i]}" preflight)
  if ! [[ $ip =~ ^192\.168\.104\.([1-9][0-9]{0,2})/24$ ]] || (( BASH_REMATCH[1] > 254 )); then
    echo 'Expected one private lab address per guest.' >&2
    exit 1
  fi
  underlay[i]=${ip%/*}
done
[[ ${underlay[0]} != "${underlay[1]}" && ${underlay[1]} != "${underlay[2]}" &&
   ${underlay[0]} != "${underlay[2]}" ]] ||
  { echo 'Storage guests must have distinct addresses.' >&2; exit 1; }

opened=()
rollback() {
  local name
  for name in "${opened[@]}"; do guest "$name" close || echo "Check volume link $name." >&2; done
}
trap rollback EXIT
for i in 0 1 2; do
  opened+=("${slots[i]}")
  public[i]=$(guest "${slots[i]}" open "$((i+1))")
  [[ ${public[i]} =~ ^[A-Za-z0-9+/]{43}=$ ]]
done
for i in 0 1 2; do
  for j in 0 1 2; do
    if (( i != j )); then guest "${slots[i]}" peer "${public[j]}" "$((j+1))" "${underlay[j]}"; fi
  done
done
for i in 0 1 2; do guest "${slots[i]}" check "$(((i+1)%3+1))"; done
trap - EXIT
echo 'Verified all three storage links.'
