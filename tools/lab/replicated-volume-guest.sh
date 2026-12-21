#!/usr/bin/env bash
# The host supplies this script to exactly three disposable, linked lab guests.
# Use a private, newly allocated loop file only. Never accept a device argument.
set -euo pipefail
export LANG=C LC_ALL=C
umask 077
fail() { echo "replica guest refused: $*" >&2; exit 1; }
[[ ( $# == 4 || ( $# == 5 && $5 == service ) ) && $4 == disposable-lab-volume-guests &&
   $2 =~ ^[a-f0-9]{16}$ ]] || fail arguments
mode=${5:-partition}
bytes=134217728
if [[ $mode == service ]]; then
  bytes=3221225472
  case $1 in
    preflight|prepare|up|status|seed|primary|secondary|cut-secondary|heal|down|cold|pre-clean|cleanup) ;;
    *) fail 'raw writes forbidden on service backing' ;;
  esac
fi
# Keep the NVMe runner's slot names on the wire. Here A and B have disks
# and C is a diskless third vote.
case "$3" in target) slot=a ;; first) slot=b ;; second) slot=c ;; *) fail slot ;; esac
run=$2 verb=$1
[[ $EUID == 0 && $(hostname) == "lima-cvl-lab-vol-$slot" ]] || fail guest
marker=/etc/canaveral-lab-guest
[[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]] || fail marker
[[ $(cat /sys/module/drbd/version) == 9.3.4 && $(uname -r) == 6.8.0-147-* ]] || fail 'DRBD 9 required'
[[ $(cat /sys/class/net/cvlvol0/ifalias) == canaveral-storage-lab ]] || fail 'private volume link required'
case "$slot" in a) index=1 ;; b) index=2 ;; c) index=3 ;; esac
[[ $(ip -o -4 addr show dev cvlvol0 | awk '{print $4}') == "10.77.0.$index/24" ]] || fail address
[[ $(wg show cvlvol0 listen-port) == 41963 ]] || fail transport
# Bind the lock to this guest, not to the storage device. The holder must
# not inherit the lock when systemd starts it.
exec 8</etc/canaveral-lab-guest
flock -w 30 8 || fail busy
dir=/var/lib/cvl-drbd-proof
device=/dev/drbd71
hint=/var/lib/drbd/drbd-minor-71.lkbd
name=cvl-$run
boot=$(cat /proc/sys/kernel/random/boot_id)
report() { printf '%s %s %s %s %s %s\n' "$run" "$slot" "$verb" "$boot" "$(cut -d' ' -f1 /proc/uptime)" "$1"; }
owned() {
  [[ -d $dir && ! -L $dir && $(realpath -e "$dir") == "$dir" &&
     $(stat -c %u:%g:%a "$dir") == 0:0:700 &&
     -f $dir/id && ! -L $dir/id && $(cat "$dir/id") == "$run" &&
     -f $dir/mode && ! -L $dir/mode && $(cat "$dir/mode") == "$mode" ]] || fail ownership
  cd "$dir"
}
fresh() {
  [[ ! -e $hint && ! -L $hint && ! -e $dir && ! -L $dir && ! -e $device && ! -L $device && ! -e /sys/block/drbd71 ]] || fail 'residue'
  [[ $(drbdsetup status --json | jq -e length) == 0 ]] || fail 'other DRBD resources'
  ip -j link show cvlvol0 | jq -e '.[0].flags | index("UP") != null' >/dev/null || fail link
  [[ -z $(ls -A /sys/class/nvme) && ! -e /var/lib/canaveral-lab-volume ]] || fail 'other volumes'
  [[ ! -d /sys/kernel/config/nvmet/subsystems || -z $(ls -A /sys/kernel/config/nvmet/subsystems) ]] || fail 'exports present'
  [[ $(df -m --output=avail /var/lib | tail -1) -gt $((bytes / 1048576 + 512)) ]] || fail capacity
  [[ $(wg show cvlvol0 peers | wc -l) == 2 ]] || fail peers
}
backing() {
  [[ $slot != c && -f disk && ! -L disk && -f loop && ! -L loop ]] || fail 'no owned backing'
  local node
  node=$(cat loop)
  [[ $node =~ ^/dev/loop[0-9]+$ && -b $node && $(stat -c %u:%g:%a:%h:%s disk) == 0:0:600:1:"$bytes" &&
     $(losetup -ln -O BACK-FILE "$node") == "$dir/disk" ]] || fail 'backing changed'
  printf '%s\n' "$node"
}
adm() { timeout --kill-after=3 30 drbdadm -c "$dir/resource.res" "$@" "$name"; }
status() { drbdsetup status "$name" --json --verbose --statistics | jq -ce --arg name "$name" '
  select(length==1) | .[0] | select(.name==$name and (.devices|length)==1 and .devices[0].minor==71)'; }
current() {
  if [[ $slot != c ]]; then
    [[ -L backing && $(readlink backing) == "$(backing)" ]] || fail 'backing link'
  fi
  status > /dev/null
  [[ -b $device && ! -L $device && $(cat /sys/block/drbd71/dev) == "147:71" &&
     $(stat -c %t:%T "$device") == 93:47 ]] || fail minor
}
pattern() {
  local char=$1
  printf '%s/%s' "$run" "$char" | awk '{for(i=0;i<4096;i++)printf "%s", substr($0,i%length($0)+1,1)}'
}
digest() {
  dd if="$1" bs=4096 count=1 iflag=direct status=none | sha256sum | cut -d' ' -f1
}
init() {
  fresh
  mkdir -m 700 -- "$dir"
  cd "$dir"
  echo "$run" >id
  echo "$mode" >mode
  if [[ $slot != c ]]; then
    (set -C; : >disk)
    fallocate -l "$bytes" disk
    losetup --find --show --nooverlap --direct-io=on "$dir/disk" >loop
    ln -s "$(backing)" backing
    cmp -n "$bytes" "$(backing)" /dev/zero || fail 'backing not blank'
  fi
  cat >resource.res <<CONFIG
global { usage-count no; }
resource $name {
  options {
    auto-promote no;
    quorum majority;
    on-no-quorum io-error;
    on-no-data-accessible io-error;
  }
  net { protocol C; }
  on lima-cvl-lab-vol-a {
    node-id 0;
    device $device;
    disk $dir/backing;
    address ipv4 10.77.0.1:7789;
    meta-disk internal;
  }
  on lima-cvl-lab-vol-b {
    node-id 1;
    device $device;
    disk $dir/backing;
    address ipv4 10.77.0.2:7789;
    meta-disk internal;
  }
  on lima-cvl-lab-vol-c {
    node-id 2;
    device $device;
    disk none;
    address ipv4 10.77.0.3:7789;
  }
  connection-mesh { hosts lima-cvl-lab-vol-a lima-cvl-lab-vol-b lima-cvl-lab-vol-c; }
}
CONFIG
  timeout 10 drbdadm -c "$dir/resource.res" dump "$name" >/dev/null
  if [[ $slot != c ]]; then
    adm create-md >format.log
  fi
  if [[ $slot == a && $mode == partition ]]; then
    cc -std=c11 -O2 -Wall -Wextra -Werror -x c -o writer - << 'WRITER'
/* VOLUME_WRITER */
WRITER
  fi
  report prepared
}
guard_role() {
  current
  status | jq -e --arg role "$1" --argjson quorum "$2" '
    .role == $role and .devices[0].quorum == $quorum' >/dev/null || fail "expected $1, quorum $2"
}
no_children() {
  [[ ! -e /sys/block/drbd71 && ! -e $device && ! -L $device ]] || fail busy
  [[ $(drbdsetup status --json | jq -e length) == 0 ]] || fail resource
}
# Keep the descriptor open across the partition. Require an actual pwrite(2)
# refusal. A failed open, seek, fsync, late result or timeout cannot pass.
unit=$name-holder
holder() {
  [[ $slot == a && ! -e holder.sh && ! -e control ]]
  pattern first >first.bin
  pattern stale >stale.bin
  cat >holder.sh <<'HOLD'
set -eu
exec 9<>/dev/drbd71
./writer 0 <first.bin
: >control
for i in 1 2; do
  while [[ ! -e try$i ]]; do sleep 0.1; done
  rc=0
  ./writer 0 <stale.bin 2>"error$i" || rc=$?
  printf '%d\n' "$rc" >"exit$i"
  : >"done$i"
done
while [[ ! -e release ]]; do sleep 0.2; done
HOLD
  systemd-run --quiet --collect --unit="$unit" -p RuntimeMaxSec=900 -p UMask=0077 \
    --working-directory="$dir" /bin/bash "$dir/holder.sh"
  local i
  for ((i=0;i<100;i++)); do
    if [[ -f control ]]; then break; fi
    sleep 0.1
  done
  [[ -f control ]]
  held
}
held() {
  [[ $slot == a && -f control ]]
  local pid
  pid=$(systemctl show -p MainPID --value "$unit")
  [[ $pid =~ ^[1-9][0-9]*$ && $(readlink "/proc/$pid/fd/9") == "$device" &&
    $(readlink "/proc/$pid/cwd") == "$dir" ]] || fail holder
  if [[ ! -e pid ]]; then echo "$pid" >pid; fi
  [[ $pid == "$(cat pid)" ]] || fail 'holder changed'
}
reject() {
  local n=$1 i
  guard_role Primary false
  held
  mkdir "try$n"
  for ((i=0;i<120;i++)); do
    if [[ -f done$n ]]; then break; fi
    sleep 0.1
  done
  held
  guard_role Primary false
  [[ -f done$n && $(cat "exit$n") == 1 && $(cat "error$n") == pwrite:EIO ]] || fail 'unproven stale write'
  report pwrite:EIO
}
# Stop the holder and demote before healing. A failed demotion never
# reconnects a writable partition or removes the backing.
retire() {
  if systemctl is-active --quiet "$unit"; then
    [[ $slot == a && -f holder.sh ]]
    local pid
    pid=$(systemctl show -p MainPID --value "$unit")
    [[ $pid =~ ^[1-9][0-9]*$ && $(readlink "/proc/$pid/cwd") == "$dir" ]] || fail 'unknown holder'
    systemctl stop "$unit"
  fi
  if [[ -e /sys/block/drbd71 ]]; then
    current
    if status | jq -e '.role == "Primary"' >/dev/null; then adm secondary; fi
    status | jq -e '.role == "Secondary" and (.devices[0].open|not)' >/dev/null
  fi
  if [[ $slot != c && -d partition ]]; then
    ip link set dev cvlvol0 up
    rmdir partition
  fi
}
# Check all three guests before the first cleanup, then repeat the same
# checks inside the guest lock immediately before releasing each disk.
service_idle() {
  [[ $mode == service && ! -e /srv/cvl-pilot && ! -L /srv/cvl-pilot &&
     -z $(ls -A /sys/class/nvme) ]] || fail 'consumer still present'
  local part pending
  for part in hosts subsystems ports; do
    [[ ! -d /sys/kernel/config/nvmet/$part || -z $(ls -A "/sys/kernel/config/nvmet/$part") ]] || fail exported
  done
  if [[ ! -e $dir && ! -L $dir ]]; then
    fresh
    return
  fi
  owned
  pending=$(find . -mindepth 1 -maxdepth 1 -type d ! -name initialized ! -name partition -print -quit)
  [[ -z $pending && ! -e volume-export && ! -L volume-export ]] || fail 'consumer state remains'
  if [[ -e /sys/block/drbd71 ]]; then
    current
    status | jq -e '.role=="Secondary" and .devices[0].open==false' >/dev/null || fail 'resource still in use'
  fi
}
cleanup() {
  if [[ $mode == service ]]; then service_idle; fi
  if [[ ! -e $dir && ! -L $dir ]]; then
    fresh
    return
  fi
  owned
  retire
  if [[ -e /sys/block/drbd71 ]]; then adm down; fi
  no_children
  if [[ -e $hint ]]; then
    [[ $slot != c && -f $hint && ! -L $hint &&
      $(head -1 "$hint") == "$bytes"$'\t'"$dir/backing" ]] || fail 'unrelated last-known disk'
    rm -- "$hint"
  fi
  if [[ -s loop ]]; then
    if [[ -n $(losetup -j "$dir/disk") ]]; then
      local dev
      dev=$(backing)
      [[ -z $(ls -A "/sys/class/block/${dev##*/}/holders") ]] || fail 'still used'
      losetup -d "$dev"
      udevadm settle --timeout=10
    fi
  fi
  if [[ -f disk ]]; then
    [[ -z $(losetup -j "$dir/disk") ]] || fail 'still attached'
  fi
  rm -f -- resource.res up.log format.log writer pid holder.sh control first.bin stale.bin \
     done1 done2 exit1 exit2 error1 error2 backing loop disk
  local marker
  for marker in try1 try2 initialized release; do
    if [[ -d $marker ]]; then rmdir "$marker"; fi
  done
  rm -f -- capacity
  [[ $(ls -A) == $'id\nmode' ]] || fail 'unexpected files'
  rm -- id mode
  cd /
  rmdir "$dir"
  fresh
}
case "$verb" in
  preflight) fresh; report ready ;;
  prepare) init ;;
  up)
    owned
    [[ ! -e $device && ! -L $device && ! -e /sys/block/drbd71 ]] || fail busy
    if [[ $slot != c ]]; then
      [[ -L backing && $(readlink backing) == "$(backing)" ]] || fail 'backing link'
    fi
    adm up >up.log
    current
    # Read back the live kernel settings on both connections.
    drbdsetup show "$name" --show-defaults | awk '
      $1=="quorum" && $2=="majority;" {q++}
      $1=="on-no-quorum" && $2=="io-error;" {e++}
      $1=="auto-promote" && $2=="no;" {a++}
      $1=="protocol" && $2=="C;" {c++}
      $1=="allow-two-primaries" && $2=="no;" {s++}
      END {exit !(q==1 && e==1 && a==1 && c==2 && s==2)}
    ' || fail policy
    report up ;;
  status) owned; current; report "$(status)" ;;
  seed)
    owned
    [[ $slot == a && ! -e initialized ]]
    guard_role Secondary true
    status | jq -e '.devices[0].written==0 and .devices[0]."disk-state"=="Inconsistent" and
      (.connections|length)==2 and all(.connections[]; ."connection-state"=="Connected" and ."peer-role"=="Secondary")' >/dev/null
    mkdir initialized
    timeout 20 drbdadm -c "$dir/resource.res" new-current-uuid --clear-bitmap "$name/0"
    report seeded ;;
  primary)
    owned
    [[ $slot != c ]]
    guard_role Secondary true
    status | jq -e '.devices[0]."disk-state"=="UpToDate"' >/dev/null
    adm primary
    guard_role Primary true
    report primary ;;
  cut-secondary)
    owned; [[ $mode == service && $slot != c ]]
    guard_role Secondary true
    status | jq -e '(.devices[0].open|not) and (.devices[0]."disk-state" == "UpToDate")' >/dev/null
    mkdir partition
    ip link set dev cvlvol0 down
    report isolated ;;
  cold)
    owned; [[ $mode == service && $slot != c && -f capacity ]]
    no_children
    length=$(cat capacity)
    [[ $length =~ ^[0-9]+$ && $length -gt 3000000000 && $length -lt $bytes ]]
    # Compare exactly DRBD's logical address space. The end of each backing
    # file contains local metadata that must differ between the two nodes.
    raw=$(backing)
    # Probing the entire backing would find DRBD's own end signature.
    [[ $(blkid -p -S "$length" -s TYPE -o value "$raw") == ext4 ]]
    LC_ALL=C dumpe2fs -h "$raw" 2>/dev/null | awk -v length_bytes="$length" '
      /^Block count:/ { n=$3 }
      /^Block size:/ { size=$3 }
      END { exit !(n && size && n * size == length_bytes) }'
    e2fsck -fn "$raw" >/dev/null
    report "$(head -c "$length" "$raw" | sha256sum | cut -d' ' -f1)" ;;
  hold)
    owned; guard_role Primary true; holder; report "$(digest "$device")" ;;
  raw)
    owned
    report "$(digest "$(backing)")" ;;
  read)
    owned; guard_role Primary true; report "$(digest "$device")" ;;
  replace)
    owned; [[ $slot == b ]]
    guard_role Primary true
    pattern second | dd of="$device" bs=4096 count=1 iflag=fullblock oflag=direct conv=fsync,notrunc status=none
    guard_role Primary true; report "$(digest "$device")" ;;
  isolate)
    owned; [[ $slot == a ]]
    guard_role Primary true
    held
    mkdir partition
    ip link set dev cvlvol0 down
    report isolated ;;
  reject-1|reject-2)
    owned; reject "${verb#reject-}" ;;
  release)
    owned; held; mkdir release
    for i in {1..100}; do if ! systemctl is-active --quiet "$unit"; then break; fi; sleep 0.1; done
    if systemctl is-active --quiet "$unit"; then fail 'holder busy'; fi
    report released ;;
  secondary)
    owned; current; adm secondary; status | jq -e '.role=="Secondary" and (.devices[0].open|not)' >/dev/null
    report secondary ;;
  heal)
    owned; [[ $slot != c && -d partition ]]
    if systemctl is-active --quiet "$unit"; then fail 'holder busy'; fi
    if [[ -e /sys/block/drbd71 ]]; then
      status | jq -e '.role=="Secondary" and (.devices[0].open|not)' >/dev/null
    fi
    ip link set dev cvlvol0 up
    rmdir partition
    report healed ;;
  down)
    owned; current
    status | jq -e '.role=="Secondary" and (.devices[0].open|not)' >/dev/null
    if [[ $mode == service && $slot != c ]]; then
      status | jq -e '.devices[0]."disk-state"=="UpToDate"' >/dev/null
      echo "$(( $(cat /sys/class/block/drbd71/size) * 512 ))" >capacity
    fi
    adm down
    no_children
    report down ;;
  pre-clean)
    service_idle
    report idle ;;
  cleanup) cleanup; report clean ;;
  *) fail 'unknown operation' ;;
esac
