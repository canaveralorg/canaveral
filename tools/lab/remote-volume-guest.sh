#!/usr/bin/env bash
# Guest side of tools/lab/remote-volume.mjs, the NVMe over TCP storage
# handover rehearsal. The Mac streams this file with `lab run NAME --root --
# bash -c SCRIPT cvl-remote-volume VERB RUN ROLE CONFIRM [ARG...]`. Each call
# does one small verb and prints `key=value` records; the Mac judges them.
#
# Roles: target (cvl-lab-vol-a, 10.77.0.1), first (vol-b, .2), second (vol-c,
# .3). The target exports one scratch file over the overlay only. The first
# host writes to it; the target then withdraws it in its own kernel, without
# asking the first host to disconnect, and re-exports the same file to the
# second host under a new NQN.
#
# Every verb refuses unless: explicit opt-in token, a 16-hex run id, root, the
# exact hostname of the role, /etc/canaveral-lab-guest as a root:root regular
# 0600 file, and (all verbs but cleanup) kernel 6.8.0-147, nvme-cli 2.8 and the
# role's exact overlay address as the only address on cvlvol0, a WireGuard
# interface that is up. Nothing here touches a host device, a network setting,
# a firewall, a loop device or any file outside /var/lib/canaveral-lab-volume.
# Disconnects name one controller; there is no disconnect-all and no rm -r.
#
# Exit status: 0 done, 1 failed, 2 refused (a guard), 3 inconclusive.
set -euo pipefail
umask 077
export LC_ALL=C
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

readonly confirm_token=disposable-lab-volume-guests
readonly marker=/etc/canaveral-lab-guest
readonly base=/var/lib/canaveral-lab-volume
readonly overlay_if=cvlvol0
readonly target_address=10.77.0.1
readonly port=4420
readonly port_id=1
readonly kernel_prefix=6.8.0-147-
readonly subsystem_prefix=nqn.2026-12.studio.seventwo.canaveral:lab-volume
readonly nvmet=/sys/kernel/config/nvmet
readonly volume_bytes=33554432
readonly block=4096
readonly region_blocks=256 # one region per MiB: region N starts at block N*256
readonly key_re='^[a-z][a-z0-9_]{0,40}$'
readonly val_re='^[A-Za-z0-9._:/@,+=-]{0,200}$'
readonly nvme_re='^nvme version 2\.8([. ]|$)'
readonly up_re='<([^>]*,)?UP(,[^>]*)?>'
readonly hostnqn_re='^nqn\.2014-08\.org\.nvmexpress:uuid:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
readonly uuid_re='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
readonly ipv4_re='^([0-9]{1,3}\.){3}[0-9]{1,3}$'

# ---------------------------------------------------------------- records
emit() {
  if ! [[ $1 =~ $key_re && $2 =~ $val_re ]]; then
    printf 'cvl-remote-volume: record %s is not printable\n' "$1" >&2
    exit 1
  fi
  printf '%s=%s\n' "$1" "$2"
}
refuse() { emit refused "$1"; printf 'cvl-remote-volume: refused: %s\n' "$2" >&2; exit 2; }
fail() { printf 'cvl-remote-volume: failed: %s\n' "$1" >&2; exit 1; }
unsure() { printf 'cvl-remote-volume: inconclusive: %s\n' "$1" >&2; exit 3; }
safe() { printf '%s' "$1" | tr -c 'A-Za-z0-9._:/@,+=-' '_' | cut -c1-120; }

# ------------------------------------------------- guards, pure predicates
# Each takes what it judges as an argument, so tests feed fixtures.
role_hostname() {
  case $1 in
    target) echo lima-cvl-lab-vol-a ;;
    first) echo lima-cvl-lab-vol-b ;;
    second) echo lima-cvl-lab-vol-c ;;
    *) return 1 ;;
  esac
}
role_address() {
  case $1 in
    target) echo 10.77.0.1 ;;
    first) echo 10.77.0.2 ;;
    second) echo 10.77.0.3 ;;
    *) return 1 ;;
  esac
}
host_ok() { [[ $2 == "$(role_hostname "$1" 2>/dev/null || echo -)" ]]; }
# `stat -c '%F|%u|%g|%a'` of the marker. An empty marker is still a regular file.
marker_ok() { [[ $1 == 'regular file|0|0|600' || $1 == 'regular empty file|0|0|600' ]]; }
dir_ok() { [[ $1 == 'directory|0|0|700' ]]; }
file_ok() { [[ $1 == 'regular file|0|0|600|1' || $1 == 'regular empty file|0|0|600|1' ]]; }
kernel_ok() { [[ $1 == "$kernel_prefix"* ]]; }
nvme_cli_ok() { [[ $1 =~ $nvme_re ]]; }
# `ip -o -4 addr show`: the role's /24 appears once, on cvlvol0, which has no other address.
overlay_ok() {
  awk -v want="$(role_address "$1")/24" -v ifn="$overlay_if" '
    $3 == "inet" { if ($4 == want) { total++; if ($2 == ifn) good++ } if ($2 == ifn) onif++ }
    END { exit !(total == 1 && good == 1 && onif == 1) }' <<< "$2"
}
# `ip -d -o link show dev cvlvol0`
wireguard_ok() { [[ $1 =~ $up_re && $1 =~ [[:space:]]wireguard[[:space:]] ]]; }
# `ss -H -ltn`: the local addresses that listen on the NVMe port.
listeners_of() { awk -v tail=":$port" '{ if (substr($4, length($4) - length(tail) + 1) == tail) print $4 }' <<< "$1" | sort | paste -sd, -; }
listener_ok() { [[ $(listeners_of "$1") == "$target_address:$port" ]]; }
other_addresses() { # ip -o -4 addr show, the role's address: every other non-loopback IPv4
  awk -v want="$(role_address "$2")/24" '$3 == "inet" && $2 != "lo" && $4 != want { split($4, a, "/"); print a[1] }' <<< "$1" | sort | paste -sd, -
}
nqn_for() { printf '%s:%s-%s' "$subsystem_prefix" "$run" "$1"; }
tag_ok() { [[ $1 == first || $1 == second ]]; }
region_ok() { [[ $1 =~ ^[0-3]$ ]]; }
tagname_ok() { [[ $1 =~ ^(base[0-3]|first|second|stale[12])$ ]]; }
oncs_reservations() { # hex oncs -> advertised | absent | unknown
  if [[ $1 =~ ^0x[0-9a-f]+$ ]]; then
    if (( $1 & 0x20 )); then echo advertised; else echo absent; fi
  else
    echo unknown
  fi
}
# Four 4096-byte regions of distinct, run-specific text. The Mac recomputes the
# same bytes and compares digests.
pattern() {
  awk -v run="$run" -v tag="$1" 'BEGIN {
    s = ""
    for (i = 0; length(s) < 4096; i++) s = s sprintf("cvlvol:%s:%s:%05d\n", run, tag, i)
    printf "%s", substr(s, 1, 4096)
  }'
}

stat_of() { stat -c '%F|%u|%g|%a' -- "$1" 2>/dev/null || true; }

guard_identity() {
  [[ $confirm == "$confirm_token" ]] || refuse opt-in 'the explicit opt-in token is missing'
  [[ $run =~ ^[0-9a-f]{16}$ ]] || refuse run-id 'the run id is not 16 lowercase hex digits'
  role_hostname "$role" > /dev/null || refuse role 'unknown role'
  [[ $EUID -eq 0 ]] || refuse not-root 'the verb must run as root'
  host_ok "$role" "$(hostname)" || refuse hostname "this guest is not $(role_hostname "$role")"
  marker_ok "$(stat_of "$marker")" || refuse marker "$marker is not a root:root regular mode 0600 file"
  exec 8<"$marker"
  flock -w 30 8 || refuse busy 'another lab operation holds this guest'
}
guard_full() {
  guard_identity
  kernel_ok "$(uname -r)" || refuse kernel "the kernel is not $kernel_prefix*"
  nvme_cli_ok "$(nvme version 2> /dev/null | head -n 1 || true)" || refuse nvme-cli 'nvme-cli 2.8 is required'
  overlay_ok "$role" "$(ip -o -4 addr show 2> /dev/null || true)" ||
    refuse overlay "$overlay_if must hold $(role_address "$role")/24 as its only address, and that address must be on no other interface"
  wireguard_ok "$(ip -d -o link show dev "$overlay_if" 2> /dev/null || true)" ||
    refuse overlay-link "$overlay_if is not an up WireGuard interface"
}

# ------------------------------------------------------------------ state
run_dir=
state=
set_paths() { run_dir=$base/$run; state=$run_dir/state; }
state_put() { printf '%s=%s\n' "$1" "$2" >> "$state"; }
state_get() { awk -F= -v k="$1" '$1 == k { v = substr($0, length(k) + 2); f = 1 } END { if (f) print v; else exit 1 }' "$state"; }
make_base() {
  if [[ -e $base || -L $base ]]; then
    dir_ok "$(stat_of "$base")" || refuse base-dir "$base is not a private root directory"
  else
    install -d -m 0700 -o root -g root -- "$base"
  fi
}
open_run() {
  dir_ok "$(stat_of "$run_dir")" || refuse run-dir "$run_dir is missing or not private"
  file_ok "$(stat -c '%F|%u|%g|%a|%h' -- "$state" 2> /dev/null || true)" || refuse state-file 'the state file is not private'
}
make_run() {
  make_base
  mkdir -m 0700 -- "$run_dir"
  (set -C; : > "$state")
  state_put role "$role"
}
require_base_empty() {
  if [[ -e $base || -L $base ]]; then
    dir_ok "$(stat_of "$base")" || refuse base-dir "$base is not a private root directory"
    [[ -z $(ls -A -- "$base") ]] || refuse stale-state "$base holds another run; clean it with its run id first"
  fi
}
write_pattern() { # tag -> run_dir/pattern-TAG.bin
  tagname_ok "$1" || fail 'unknown pattern'
  pattern "$1" > "$run_dir/pattern-$1.bin"
  [[ $(stat -c %s -- "$run_dir/pattern-$1.bin") -eq $block ]] || fail 'pattern size'
}
wait_for() { # seconds command...
  local n=$1 i
  shift
  for ((i = 0; i < n * 5; i++)); do
    if "$@"; then return 0; fi
    sleep 0.2
  done
  return 1
}
cfg_write() { printf '%s\n' "$2" > "$1"; }

# --------------------------------------------------------------- sysfs scans
ctrls_for_nqn() { # exact subsystem NQN -> controller names
  local d v
  for d in /sys/class/nvme/nvme[0-9]*; do
    [[ -d $d ]] || continue
    read -r v 2> /dev/null < "$d/subsysnqn" || continue
    if [[ $v == "$1" ]]; then printf '%s\n' "${d##*/}"; fi
  done
}
subsys_for_nqn() { # exact subsystem NQN -> nvme-subsystem directories
  local d v
  for d in /sys/class/nvme-subsystem/nvme-subsys[0-9]*; do
    [[ -d $d ]] || continue
    read -r v 2> /dev/null < "$d/subsysnqn" || continue
    if [[ $v == "$1" ]]; then printf '%s\n' "$d"; fi
  done
}
csv() { paste -sd, -; }
namespace_names() { # subsystem dir, controller
  local p n
  for p in "$1"/nvme[0-9]*n[0-9]* "/sys/class/nvme/$2"/nvme[0-9]*n[0-9]*; do
    [[ -e $p ]] || continue
    n=${p##*/}
    if [[ $n =~ ^nvme[0-9]+n[0-9]+$ ]]; then printf '%s\n' "$n"; fi
  done | sort -u
}
ctrl_state() { # controller -> state, or absent
  local v
  if read -r v 2> /dev/null < "/sys/class/nvme/$1/state"; then printf '%s' "$v"; else printf absent; fi
}
tcp_open() { timeout 3 bash -c 'exec 3<>"/dev/tcp/$1/$2"' _ "$1" "$2" 2> /dev/null; }
ctrl_live() { [[ $(ctrl_state "$1") == live ]]; }
no_subsystems() { [[ -z $(subsys_for_nqn "$(nqn_for first)")$(subsys_for_nqn "$(nqn_for second)") ]]; }
region_sha() { # device-or-file region direct
  dd if="$1" bs=$block count=1 skip=$(($2 * region_blocks)) iflag=direct status=none | sha256sum | cut -d' ' -f1
}

# -------------------------------------------------------------- verb: preflight
preflight_target_state() {
  local d
  modprobe nvmet-tcp 2> /dev/null || refuse module 'nvmet-tcp cannot be loaded'
  [[ $(findmnt -n -o FSTYPE --target /sys/kernel/config 2> /dev/null || true) == configfs ]] || refuse configfs 'configfs is not mounted'
  for d in ports subsystems hosts; do
    [[ -d $nvmet/$d ]] || refuse nvmet "nvmet configfs has no $d"
    [[ -z $(ls -A -- "$nvmet/$d") ]] || refuse nvmet-busy "nvmet already has $d; this rehearsal needs a clean target"
  done
  [[ -z $(listeners_of "$(ss -H -ltn)") ]] || refuse port-busy "something already listens on port $port"
  require_base_empty
  case $(stat -f -c %T /var/lib) in ext2/ext3 | xfs) ;; *) refuse filesystem 'the scratch directory needs ext4 or xfs for direct I/O' ;; esac
  [[ $(df -m --output=avail /var/lib | tail -n 1 | tr -d ' ') -ge 256 ]] || refuse space 'less than 256 MiB free'
}
preflight_initiator_state() {
  local tag
  modprobe nvme-tcp 2> /dev/null || refuse module 'nvme-tcp cannot be loaded'
  for tag in first second; do
    [[ -z $(subsys_for_nqn "$(nqn_for "$tag")") && -z $(ctrls_for_nqn "$(nqn_for "$tag")") ]] ||
      refuse nqn-present "a subsystem with this run's $tag NQN already exists"
  done
  if grep -qs "traddr=$target_address," /sys/class/nvme/nvme[0-9]*/address; then
    refuse foreign-controller "an NVMe controller to $target_address already exists"
  fi
  require_base_empty
}
verb_preflight() {
  local ipv4
  ipv4=$(ip -o -4 addr show)
  emit hostname "$(hostname)"
  emit kernel "$(uname -r)"
  emit nvme_cli "$(safe "$(nvme version | head -n 1)")"
  emit overlay "$(role_address "$role")"
  emit marker ok
  if [[ $role == target ]]; then
    preflight_target_state
    emit nvmet_clean 1
    emit fs "$(stat -f -c %T /var/lib | tr / _)"
    emit other_ipv4 "$(other_addresses "$ipv4" target)"
  else
    preflight_initiator_state
    emit nvme_tcp 1
  fi
}

# ----------------------------------------------------------- target verbs
need_target() { [[ $role == target ]] || refuse role "$verb runs on the target"; }
need_initiator() { [[ $role == first || $role == second ]] || refuse role "$verb runs on an initiator"; }
emit_regions() { # file-or-device
  local i
  for i in 0 1 2 3; do emit "r$i" "$(region_sha "$1" "$i")"; done
}

verb_target_prepare() {
  local i img
  need_target
  preflight_target_state
  make_run
  img=$run_dir/volume.img
  (set -C; : > "$img")
  truncate -s "$volume_bytes" "$img"
  for i in 0 1 2 3; do
    write_pattern "base$i"
    dd if="$run_dir/pattern-base$i.bin" of="$img" bs=$block count=1 seek=$((i * region_blocks)) conv=notrunc status=none
  done
  sync "$img"
  file_ok "$(stat -c '%F|%u|%g|%a|%h' -- "$img")" || fail 'the scratch file is not private'
  [[ $(stat -c %s -- "$img") -eq $volume_bytes ]] || fail 'the scratch file has the wrong size'
  state_put image "$img"
  emit volume_bytes "$volume_bytes"
  emit_regions "$img"
}

# Export the scratch file under a new subsystem restricted to one host NQN.
verb_target_export() {
  local tag=$1 hostnqn=$2 nqn sub p ns uuid
  need_target
  tag_ok "$tag" || refuse usage 'unknown tag'
  [[ $hostnqn =~ $hostnqn_re ]] || refuse usage 'invalid host NQN'
  open_run
  nqn=$(nqn_for "$tag")
  sub=$nvmet/subsystems/$nqn
  p=$nvmet/ports/$port_id
  ns=$sub/namespaces/1
  [[ ! -e $sub && ! -e $nvmet/hosts/$hostnqn ]] || refuse exists "the $tag subsystem or host already exists"
  if [[ $tag == first ]]; then
    [[ ! -e $p ]] || refuse port-exists 'the nvmet port already exists'
  else
    [[ $(state_get port_created) == 1 && $(<"$p/addr_traddr") == "$target_address" && $(<"$p/addr_trsvcid") == "$port" ]] ||
      refuse port-foreign 'the nvmet port is not this run'"'"'s'
  fi
  uuid=$(< /proc/sys/kernel/random/uuid)
  [[ $uuid =~ $uuid_re ]] || fail 'kernel uuid'
  state_put "nqn.$tag" "$nqn"
  state_put "hostnqn.$tag" "$hostnqn"
  mkdir -- "$sub"
  cfg_write "$sub/attr_allow_any_host" 0
  mkdir -- "$ns"
  cfg_write "$ns/device_path" "$run_dir/volume.img"
  cfg_write "$ns/device_uuid" "$uuid"
  cfg_write "$ns/device_nguid" "$uuid"
  cfg_write "$ns/enable" 1
  mkdir -- "$nvmet/hosts/$hostnqn"
  ln -s -- "$nvmet/hosts/$hostnqn" "$sub/allowed_hosts/$hostnqn"
  if [[ $tag == first ]]; then
    mkdir -- "$p"
    state_put port_created 1
    cfg_write "$p/addr_adrfam" ipv4
    cfg_write "$p/addr_trtype" tcp
    cfg_write "$p/addr_traddr" "$target_address"
    cfg_write "$p/addr_trsvcid" "$port"
  fi
  ln -s -- "$sub" "$p/subsystems/$nqn"
  listener_ok "$(ss -H -ltn)" || fail "the listener is not exactly $target_address:$port"
  emit nqn "$nqn"
  emit hostnqn "$hostnqn"
  emit ns_uuid "$uuid"
  emit allow_any_host "$(<"$sub/attr_allow_any_host")"
  # shellcheck disable=SC2012 # configfs names are plain.
  emit allowed_hosts "$(ls -A -- "$sub/allowed_hosts" | csv)"
  emit ns_enabled "$(<"$ns/enable")"
  emit listeners "$(listeners_of "$(ss -H -ltn)")"
}

verb_target_exposure() {
  local ip open='' closed='' others
  need_target
  open_run
  listener_ok "$(ss -H -ltn)" || fail "the listener is not exactly $target_address:$port"
  others=$(other_addresses "$(ip -o -4 addr show)" target)
  for ip in 127.0.0.1 ${others//,/ }; do
    [[ $ip =~ $ipv4_re ]] || fail 'unexpected address'
    if tcp_open "$ip" "$port"; then open+=${open:+,}$ip; else closed+=${closed:+,}$ip; fi
  done
  emit listeners "$(listeners_of "$(ss -H -ltn)")"
  emit other_ipv4 "$others"
  emit closed_local "$closed"
  emit open_local "$open"
}

verb_target_read() {
  need_target
  open_run
  emit volume_bytes "$(stat -c %s -- "$run_dir/volume.img")"
  emit_regions "$run_dir/volume.img"
}

# The kernel logs a denied or unknown connect with the exact NQNs. Both NQNs
# of the run are unique, so a match belongs to this run.
verb_target_log() {
  local kind=$1 tag=$2 hostnqn=$3 nqn needle
  need_target
  tag_ok "$tag" || refuse usage 'unknown tag'
  [[ $hostnqn =~ $hostnqn_re ]] || refuse usage 'invalid host NQN'
  nqn=$(nqn_for "$tag")
  case $kind in
    not-allowed) needle="connect by host $hostnqn for subsystem $nqn not allowed" ;;
    invalid-subsystem) needle="connect request for invalid subsystem $nqn" ;;
    *) refuse usage 'unknown log kind' ;;
  esac
  emit kind "$kind"
  emit matches "$(dmesg | grep -cF -- "$needle" || true)"
}

# Storage-side withdrawal of one export. The order is the claim: (1) remove the
# host from the ACL so no new connection is allowed, (2) disable the namespace,
# a synchronous barrier after which the kernel serves no I/O for the file to
# any controller, (3) unlink the subsystem from the port, which tears down its
# controllers, (4) remove the leftovers. Nothing asks the initiator to act.
withdraw_export() { # tag strict(1|0)
  local tag=$1 strict=$2 nqn sub ns hostnqn
  nqn=$(nqn_for "$tag")
  sub=$nvmet/subsystems/$nqn
  ns=$sub/namespaces/1
  if [[ ! -d $sub ]]; then
    [[ $strict == 0 ]] || fail "the $tag subsystem is not present"
    return 0
  fi
  if [[ -d $ns && $(<"$ns/device_path") != "$run_dir/volume.img" ]]; then
    refuse foreign-subsystem "the $tag subsystem does not export this run's file"
  fi
  hostnqn=$(state_get "hostnqn.$tag" 2> /dev/null || true)
  if [[ -n $hostnqn && -L $sub/allowed_hosts/$hostnqn ]]; then rm -- "$sub/allowed_hosts/$hostnqn"; fi
  [[ -z $(ls -A -- "$sub/allowed_hosts") ]] || fail "the $tag subsystem still allows a host"
  emit "${tag}_acl_removed" 1
  if [[ -d $ns ]]; then
    cfg_write "$ns/enable" 0
    [[ $(<"$ns/enable") == 0 ]] || fail "the $tag namespace is still enabled"
  fi
  emit "${tag}_ns_disabled" 1
  emit "${tag}_ns_disabled_ns" "$(date +%s%N)"
  if [[ -L $nvmet/ports/$port_id/subsystems/$nqn ]]; then rm -- "$nvmet/ports/$port_id/subsystems/$nqn"; fi
  [[ ! -e $nvmet/ports/$port_id/subsystems/$nqn ]] || fail "the $tag subsystem is still linked to the port"
  emit "${tag}_unlinked" 1
  if [[ -d $ns ]]; then rmdir -- "$ns"; fi
  rmdir -- "$sub"
  if [[ -n $hostnqn && -d $nvmet/hosts/$hostnqn ]]; then rmdir -- "$nvmet/hosts/$hostnqn"; fi
  emit "${tag}_removed" 1
  emit "${tag}_order" acl-ns-unlink-remove
}
verb_target_withdraw() {
  need_target
  tag_ok "$1" || refuse usage 'unknown tag'
  open_run
  withdraw_export "$1" 1
  emit listeners "$(listeners_of "$(ss -H -ltn)")"
}

# ------------------------------------------------------- initiator verbs
verb_initiator_probe() {
  local ip open='' closed=''
  need_initiator
  if tcp_open "$target_address" "$port"; then emit reachable 1; else emit reachable 0; fi
  if [[ $1 != none ]]; then
    for ip in ${1//,/ }; do
      [[ $ip =~ $ipv4_re ]] || refuse usage 'invalid address'
      if tcp_open "$ip" "$port"; then open+=${open:+,}$ip; else closed+=${closed:+,}$ip; fi
    done
  fi
  emit closed "$closed"
  emit open "$open"
}

verb_initiator_connect() {
  local ns_uuid=$1 hostnqn=$2 tag=$role nqn ctrl dev subsys names got oncs addr hostid
  need_initiator
  [[ $ns_uuid =~ $uuid_re && $hostnqn =~ $hostnqn_re ]] || refuse usage 'invalid namespace uuid or host NQN'
  nqn=$(nqn_for "$tag")
  hostid=${hostnqn##*:}
  [[ -z $(subsys_for_nqn "$nqn") && -z $(ctrls_for_nqn "$nqn") ]] || refuse nqn-present 'this NQN is already attached'
  make_run
  state_put "nqn.$tag" "$nqn"
  state_put "hostnqn.$tag" "$hostnqn"
  timeout 60 nvme connect -t tcp -a "$target_address" -s "$port" -n "$nqn" --hostnqn "$hostnqn" --hostid "$hostid" \
    --nr-io-queues=1 --ctrl-loss-tmo=600 --reconnect-delay=2 --keep-alive-tmo=5 > /dev/null || fail 'nvme connect failed'
  ctrl=$(ctrls_for_nqn "$nqn")
  [[ $ctrl =~ ^nvme[0-9]+$ ]] || unsure 'expected exactly one controller for the NQN'
  state_put "ctrl.$tag" "$ctrl"
  wait_for 15 ctrl_live "$ctrl" || unsure 'the controller did not become live'
  subsys=$(subsys_for_nqn "$nqn")
  [[ -d $subsys && $subsys != *$'\n'* ]] || unsure 'expected exactly one subsystem for the NQN'
  names=$(namespace_names "$subsys" "$ctrl")
  [[ $names =~ ^nvme[0-9]+n[0-9]+$ ]] || unsure 'expected exactly one namespace for the controller'
  dev=$names
  wait_for 15 test -b "/dev/$dev" || unsure "/dev/$dev did not appear"
  state_put "dev.$tag" "$dev"
  read -r got 2> /dev/null < "/sys/block/$dev/uuid" || unsure 'the namespace uuid is not readable'
  [[ ${got,,} == "$ns_uuid" ]] || fail 'the namespace uuid is not the one the target exported'
  read -r addr < "/sys/class/nvme/$ctrl/address"
  oncs=$(nvme id-ctrl "/dev/$ctrl" 2> /dev/null | awk '$1 == "oncs" { print $3; exit }' || true)
  emit nqn "$nqn"
  emit controller "$ctrl"
  emit device "$dev"
  emit ctrl_state "$(ctrl_state "$ctrl")"
  emit ctrl_transport "$(< "/sys/class/nvme/$ctrl/transport")"
  emit ctrl_address "$addr"
  emit ctrl_hostnqn "$(< "/sys/class/nvme/$ctrl/hostnqn")"
  emit ns_uuid "${got,,}"
  emit size_bytes "$(($(< "/sys/block/$dev/size") * 512))"
  emit oncs "${oncs:-none}"
  emit reservations "$(oncs_reservations "${oncs:-none}")"
}

# Try to connect where the host must not be allowed. A connect that works is
# disconnected by its exact controller name and reported.
verb_initiator_attempt() {
  local tag=$1 hostnqn=$2 nqn before after rc=0 c new=
  need_initiator
  tag_ok "$tag" || refuse usage 'unknown tag'
  [[ $hostnqn =~ $hostnqn_re ]] || refuse usage 'invalid host NQN'
  nqn=$(nqn_for "$tag")
  before=$(ctrls_for_nqn "$nqn" | csv)
  timeout 30 nvme connect -D -t tcp -a "$target_address" -s "$port" -n "$nqn" --hostnqn "$hostnqn" --hostid "${hostnqn##*:}" \
    --nr-io-queues=1 --ctrl-loss-tmo=0 > /dev/null 2>&1 || rc=$?
  after=$(ctrls_for_nqn "$nqn" | csv)
  emit before "$before"
  emit after "$after"
  emit connect_rc "$rc"
  if [[ $before != "$after" ]]; then
    for c in $(ctrls_for_nqn "$nqn"); do
      if [[ ,$before, != *",$c,"* ]]; then
        new+=${new:+,}$c
        timeout 30 nvme disconnect --device="$c" > /dev/null 2>&1 || true
      fi
    done
    emit result connected
    emit new_controllers "$new"
  elif [[ $rc -eq 0 ]]; then
    emit result ambiguous
  else
    emit result refused
  fi
}

device_for_role() { # live precondition for I/O verbs
  local dev ctrl
  dev=$(state_get "dev.$role") || fail 'no attached device recorded'
  ctrl=$(state_get "ctrl.$role")
  [[ -b /dev/$dev && $(ctrl_state "$ctrl") == live ]] || fail "the $role controller is not live"
  printf '%s' "$dev"
}
verb_initiator_write() {
  local region=$1 tag=$2 dev
  need_initiator
  region_ok "$region" || refuse usage 'unknown region'
  tagname_ok "$tag" || refuse usage 'unknown pattern'
  open_run
  dev=$(device_for_role)
  write_pattern "$tag"
  dd if="$run_dir/pattern-$tag.bin" of="/dev/$dev" bs=$block count=1 seek=$((region * region_blocks)) oflag=direct conv=fsync status=none
  nvme flush "/dev/$dev" > /dev/null
  emit region "$region"
  emit flushed 1
  emit sha "$(region_sha "/dev/$dev" "$region")"
}
verb_initiator_read() {
  local dev
  need_initiator
  open_run
  dev=$(device_for_role)
  emit_regions "/dev/$dev"
}

# A process that holds the first host's block device open (fd 9) from before
# the withdrawal, and later tries to write through that same descriptor.
verb_holder_start() {
  local dev pid start i
  need_initiator
  open_run
  dev=$(device_for_role)
  write_pattern stale1
  write_pattern stale2
  write_pattern base1
  write_pattern base3
  cc -std=c11 -O2 -Wall -Wextra -Werror -x c -o "$run_dir/write" - << 'WRITER'
/* VOLUME_WRITER */
WRITER
  cat > "$run_dir/holder.sh" << 'HOLDER'
#!/usr/bin/env bash
set -u
dir=$1 dev=$2 started=$SECONDS
exec 9<> "/dev/$dev" || exit 1
# Prove this descriptor and this exact writer work before withdrawal.
"$dir/write" 0 < "$dir/pattern-first.bin" || exit 1
"$dir/write" 1 < "$dir/pattern-base1.bin" || exit 1
"$dir/write" 3 < "$dir/pattern-base3.bin" || exit 1
: > "$dir/holder.ready"
for n in 1 2; do
  while [[ ! -e $dir/go.$n ]]; do
    (( SECONDS - started < 1800 )) || exit 0
    sleep 0.2
  done
  read -r region tag < "$dir/go.$n"
  "$dir/write" "$region" < "$dir/pattern-$tag.bin" 2> "$dir/holder-err.$n"
  echo $? > "$dir/holder-rc.$n.tmp"
  mv -- "$dir/holder-rc.$n.tmp" "$dir/holder-rc.$n"
done
HOLDER
  setsid bash "$run_dir/holder.sh" "$run_dir" "$dev" 8<&- < /dev/null > /dev/null 2> "$run_dir/holder.log" &
  pid=$!
  wait_for 10 test -e "$run_dir/holder.ready" || fail 'the holder did not open the device'
  start=$(awk '{ print $22 }' "/proc/$pid/stat")
  [[ $(tr '\0' ' ' < "/proc/$pid/cmdline") == *"$run_dir/holder.sh"* ]] || fail 'the holder process is not the one started'
  [[ $(readlink "/proc/$pid/fd/9") == "/dev/$dev" ]] || fail 'the holder does not hold the device open'
  state_put holder.pid "$pid"
  state_put holder.start "$start"
  emit holder_write flushed
  emit holder_fd "/dev/$dev"
  emit holder_alive 1
}
holder_alive() { # prints 1 or 0; true only for the process this run started
  local pid start
  pid=$(state_get holder.pid 2> /dev/null || true)
  start=$(state_get holder.start 2> /dev/null || true)
  [[ -n $pid && -n $start && $(awk '{ print $22 }' "/proc/$pid/stat" 2> /dev/null || true) == "$start" &&
    $(tr '\0' ' ' < "/proc/$pid/cmdline" 2> /dev/null || true) == *"$run_dir/holder.sh"* ]]
}
verb_holder_attempt() {
  local n=$1 region tag rc='' err=''
  need_initiator
  [[ $n == 1 || $n == 2 ]] || refuse usage 'attempt is 1 or 2'
  open_run
  holder_alive || fail 'the holder is not running'
  if [[ $n == 1 ]]; then region=1 tag=stale1; else region=3 tag=stale2; fi
  printf '%s %s\n' "$region" "$tag" > "$run_dir/go.$n.tmp"
  mv -- "$run_dir/go.$n.tmp" "$run_dir/go.$n"
  wait_for 20 test -e "$run_dir/holder-rc.$n" || true
  emit attempt_n "$n"
  emit attempt_region "$region"
  if [[ -e $run_dir/holder-rc.$n ]]; then
    read -r rc < "$run_dir/holder-rc.$n"
    read -r err 2> /dev/null < "$run_dir/holder-err.$n" || true
    if [[ $rc == 0 ]]; then emit attempt ok; else emit attempt error; fi
    emit attempt_rc "$rc"
    emit attempt_err "$(safe "$err")"
  else
    emit attempt hung
    emit attempt_rc none
    emit attempt_err none
  fi
}

# Controller state as the first host sees it. Corroboration only: the verdict
# rests on the target's and the second host's read-back.
verb_initiator_state() {
  local ctrl st i nqn
  need_initiator
  open_run
  nqn=$(nqn_for "$role")
  ctrl=$(state_get "ctrl.$role")
  for ((i = 0; i < 20; i++)); do
    st=$(ctrl_state "$ctrl")
    [[ $st == live ]] || break
    sleep 1
  done
  emit controller "$ctrl"
  emit ctrl_state "$st"
  emit subsystems "$(subsys_for_nqn "$nqn" | wc -l | tr -d ' ')"
  if holder_alive; then emit holder_alive 1; else emit holder_alive 0; fi
}

# Detach this run's controllers by exact name, stop the process this run
# started and check what is left. Used by teardown and cleanup.
detach_run() {
  local tag nqn c pid start
  for tag in first second; do
    nqn=$(nqn_for "$tag")
    for c in $(ctrls_for_nqn "$nqn"); do
      timeout 30 nvme disconnect --device="$c" > /dev/null 2>&1 || true
    done
  done
  if [[ -f $state ]] && holder_alive; then
    pid=$(state_get holder.pid)
    kill -TERM "$pid" 2> /dev/null || true
    wait_for 5 test ! -e "/proc/$pid" || kill -KILL "$pid" 2> /dev/null || true
    wait_for 10 test ! -e "/proc/$pid" || true
  fi
}
initiator_residue() { # prints a comma list of what is left
  local tag res=()
  for tag in first second; do
    [[ -z $(ctrls_for_nqn "$(nqn_for "$tag")") ]] || res+=("controller-$tag")
  done
  wait_for 15 no_subsystems || res+=(subsystem)
  if [[ -f $state ]] && holder_alive; then res+=(holder); fi
  printf '%s' "${res[*]:-none}" | tr ' ' ,
}
verb_initiator_teardown() {
  need_initiator
  open_run
  detach_run
  emit residue "$(initiator_residue)"
}

# ----------------------------------------------------------------- cleanup
# Removes only what a run created, proven by the run directory, the NQNs that
# carry the run id and the recorded names. Safe to repeat.
remove_run_files() {
  local f residue=0
  dir_ok "$(stat_of "$run_dir")" || return 0
  for f in "$run_dir"/*; do
    [[ -e $f || -L $f ]] || continue
    case ${f##*/} in
      state | volume.img | write | holder-rc.?.tmp | holder.sh | holder.ready | holder.log | pattern-*.bin | go.? | go.?.tmp | holder-rc.? | holder-err.?)
        if [[ -f $f && ! -L $f ]]; then rm -- "$f"; else residue=1; fi ;;
      *) residue=1 ;;
    esac
  done
  if [[ $residue == 0 ]]; then rmdir -- "$run_dir"; fi
  rmdir -- "$base" 2> /dev/null || true
}
verb_cleanup() {
  local res=() tag p
  if [[ ! -e $run_dir && ! -L $run_dir ]]; then
    emit cleanup nothing-owned
  else
    dir_ok "$(stat_of "$run_dir")" || refuse run-dir "$run_dir is not private; leaving it alone"
    emit cleanup run-dir
  fi
  if [[ $role == target ]]; then
    for tag in first second; do
      [[ -d $nvmet/subsystems/$(nqn_for "$tag") && ! -d $run_dir ]] && refuse foreign-subsystem 'a subsystem of this run exists without its run directory'
      withdraw_export "$tag" 0
    done
    p=$nvmet/ports/$port_id
    if [[ -d $p ]] && [[ $(state_get port_created 2> /dev/null || true) == 1 && -z $(ls -A -- "$p/subsystems") ]]; then
      rmdir -- "$p"
    fi
    for tag in first second; do
      [[ ! -e $nvmet/subsystems/$(nqn_for "$tag") ]] || res+=("subsystem-$tag")
    done
    [[ ! -d $p ]] || res+=(port)
    [[ -z $(listeners_of "$(ss -H -ltn)") ]] || res+=(listener)
  else
    detach_run
    res+=("$(initiator_residue)")
    [[ ${res[0]} != none ]] || res=()
  fi
  remove_run_files
  [[ ! -e $run_dir ]] || res+=(run-dir)
  emit residue "$(printf '%s' "${res[*]:-none}" | tr ' ' ,)"
}

# ------------------------------------------------------------------- main
main() {
  verb=${1:-} run=${2:-} role=${3:-} confirm=${4:-}
  [[ $# -ge 4 ]] || refuse usage 'expected VERB RUN ROLE CONFIRM'
  shift 4
  emit verb "$verb"
  emit run "$run"
  emit role "$role"
  if [[ $verb == cleanup ]]; then guard_identity; else guard_full; fi
  set_paths
  case $verb:$# in
    preflight:0) verb_preflight ;;
    target-prepare:0) verb_target_prepare ;;
    target-export:2) verb_target_export "$@" ;;
    target-exposure:0) verb_target_exposure ;;
    target-read:0) verb_target_read ;;
    target-log:3) verb_target_log "$@" ;;
    target-withdraw:1) verb_target_withdraw "$@" ;;
    initiator-probe:1) verb_initiator_probe "$@" ;;
    initiator-connect:2) verb_initiator_connect "$@" ;;
    initiator-attempt:2) verb_initiator_attempt "$@" ;;
    initiator-write:2) verb_initiator_write "$@" ;;
    initiator-read:0) verb_initiator_read ;;
    holder-start:0) verb_holder_start ;;
    holder-attempt:1) verb_holder_attempt "$@" ;;
    initiator-state:0) verb_initiator_state ;;
    initiator-teardown:0) verb_initiator_teardown ;;
    cleanup:0) verb_cleanup ;;
    *) refuse usage "unknown verb or wrong argument count: $verb" ;;
  esac
  emit boot "$(cat /proc/sys/kernel/random/boot_id)"
  emit uptime "$(cut -d' ' -f1 /proc/uptime)"
  emit status ok
}

# Tests source this file with CVLVOL_LIB=1 to call the predicates.
if [[ ${CVLVOL_LIB:-} != 1 ]]; then main "$@"; fi
