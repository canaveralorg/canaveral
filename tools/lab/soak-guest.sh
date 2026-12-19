#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/soak.mjs. See docs/lab.md#netem-soak.
# It changes only egress on the guest's user-v2 link: one root prio qdisc
# with a fixed handle, one netem child and one u32 filter per cluster peer.
# A transient systemd timer removes them if the Mac never asks.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

handle=c5a1
netem_handle=c5a2
state=/run/canaveral-lab-soak
owner=/opt/canaveral-lab-managed/owner
marker=/etc/canaveral-lab-guest
proc=/proc
profile_name=home-jitter-v1
# Each direction of a cluster path gets this once, from its sender.
profile=(delay 30ms 20ms distribution normal loss 2% limit 10000)
cleanup_margin=90

die() { printf 'lab soak: %s\n' "$1" >&2; exit 1; }

lab_ip() {
  [[ $1 =~ ^192\.168\.104\.([1-9][0-9]{0,2})$ ]] && (( BASH_REMATCH[1] >= 2 && BASH_REMATCH[1] <= 254 ))
}
mesh_ip() {
  [[ $1 =~ ^198\.18\.124\.[1-6]$ ]]
}

stamp() {
  local uptime realtime seconds fraction
  realtime=$(date -u +%s%N)
  read -r uptime _ < "$proc/uptime"
  [[ $uptime =~ ^([0-9]+)\.([0-9]{2})$ ]] || die 'unexpected /proc/uptime format'
  seconds=${BASH_REMATCH[1]} fraction=${BASH_REMATCH[2]}
  jq -cn --arg boot "$(cat "$proc/sys/kernel/random/boot_id")" \
    --arg boottime "$((10#$seconds))${fraction}0000000" --arg realtime "$realtime" \
    '{boot:$boot, boottime_ns:$boottime, realtime_ns:$realtime}'
}

# Find the single interface that carries the deployed management address.
link_of() {
  local address=$1
  lab_ip "$address" || die 'invalid management address'
  ip -j -4 address show scope global | jq -er --arg address "$address" '
    [.[] | select(any(.addr_info[]; .local == $address and .prefixlen == 24)) | .ifname] |
    select(length == 1) | .[0] | select(test("^[A-Za-z0-9_][A-Za-z0-9_.-]{0,14}$") and . != "lo")' ||
    die 'expected exactly one user-v2 interface with the deployed management address'
}

# The management SSH session must not cross the link the soak impairs.
ssh_separate() {
  local iface=$1 client client_port server server_port
  read -r client client_port server server_port <<< "${SSH_CONNECTION:-}"
  [[ -n $client && -n $client_port && -n $server && -n $server_port &&
     $client != 192.168.104.* && $server != 192.168.104.* ]] ||
    die 'cannot verify that SSH is separate from the user-v2 link'
  if [[ $client =~ ^[0-9]+(\.[0-9]+){3}$ ]]; then
    ip -j -4 route get "$client" | jq -e --arg iface "$iface" 'length == 1 and .[0].dev != $iface' >/dev/null ||
      die 'the SSH client is routed through the user-v2 link'
  fi
}

qdiscs() {
  tc -j qdisc show dev "$1" | jq -ce 'map({kind, handle, parent: (.parent // null), root: (.root // false)})'
}

root_of() {
  tc -j qdisc show dev "$1" | jq -er '[.[] | select(.root == true)] |
    if length == 1 then .[0].kind + " " + .[0].handle else "invalid" end'
}

verify_owner() {
  local pin=$1 name=$2 address=$3
  [[ -f $marker && -f $owner && ! -L $owner ]] ||
    die 'expected a managed, provisioned phase1 lab guest'
  jq -e --arg pin "$pin" --arg name "$name" --arg address "$address" \
    '.build_sha256 == $pin and .guest == $name and .address == $address' "$owner" >/dev/null ||
    die 'the guest is not the deployed slot, address or build'
}

ready() {
  local iface=$1 root
  [[ ! -e $state && ! -L $state ]] || die "an earlier soak is still recorded in $state; heal it first"
  root=$(root_of "$iface") || die 'cannot read the user-v2 qdiscs'
  # Default root qdiscs carry handle 0:. Anything else belongs to someone.
  [[ $root == *' 0:' ]] || die "refusing to replace a non-default root qdisc on $iface: $root"
  [[ -d /sys/module/sch_netem ]] || modinfo -F filename sch_netem >/dev/null 2>&1 ||
    die 'the guest kernel has no sch_netem module'
}

check() {
  local pin=$1 name=$2 address=$3 iface
  verify_owner "$pin" "$name" "$address"
  iface=$(link_of "$address")
  ssh_separate "$iface"
  ready "$iface"
  jq -cn --arg name "$name" --arg iface "$iface" --arg address "$address" \
    --argjson qdiscs "$(qdiscs "$iface")" --argjson at "$(stamp)" \
    '{guest:$name, iface:$iface, address:$address, qdiscs:$qdiscs, at:$at}'
}

# Runs in the timer's service and in heal. Removes only this soak's root.
soak_cleanup() {
  local id=$1 active iface root
  [[ -f $state/active ]] || return 0
  read -r active iface < "$state/active"
  [[ $active == "$id" ]] || return 0
  root=$(root_of "$iface") || return 1
  if [[ $root == "prio $handle:" ]]; then
    tc qdisc del dev "$iface" root || return 1
    root=$(root_of "$iface") || return 1
  fi
  if [[ $root != *' 0:' ]]; then
    printf 'lab soak: id=%s could not restore the default root qdisc on %s\n' "$id" "$iface" >&2
    return 1
  fi
  rm -rf -- "$state"
  printf 'lab soak: id=%s removed\n' "$id"
}

write_cleanup() {
  {
    printf 'set -euo pipefail\nexport LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin\n'
    printf 'handle=%q state=%q\n' "$handle" "$state"
    declare -f root_of soak_cleanup
    printf 'soak_cleanup "$1"\n'
  } > "$state/cleanup"
}

batch() {
  local iface=$1 target
  shift
  printf 'qdisc add dev %s root handle %s: prio bands 4 priomap 1 2 2 2 1 2 0 0 1 1 1 1 1 1 1 1\n' "$iface" "$handle"
  printf 'qdisc add dev %s parent %s:4 handle %s: netem %s\n' "$iface" "$handle" "$netem_handle" "${profile[*]}"
  for target in "$@"; do
    printf 'filter add dev %s parent %s: protocol ip prio 1 u32 match ip dst %s/32 flowid %s:4\n' \
      "$iface" "$handle" "$target" "$handle"
  done
}

valid_id() { [[ $1 =~ ^[0-9a-f]{32}$ ]] || die 'invalid soak ID'; }

start() {
  local pin=$1 name=$2 address=$3 id=$4 seconds=$5 iface target before after unit
  shift 5
  valid_id "$id"
  [[ $seconds =~ ^[1-9][0-9]{2,3}$ && $seconds -ge 300 && $seconds -le 3600 ]] || die 'invalid soak duration'
  (( $# >= 1 && $# <= 10 )) || die 'expected one to ten peer addresses'
  for target in "$@"; do
    { lab_ip "$target" || mesh_ip "$target"; } && [[ $target != "$address" ]] || die 'invalid soak peer address'
  done
  verify_owner "$pin" "$name" "$address"
  iface=$(link_of "$address")
  ssh_separate "$iface"
  ready "$iface"
  mkdir -m 0700 -- "$state"
  printf '%s %s\n' "$id" "$iface" > "$state/active"
  write_cleanup
  batch "$iface" "$@" > "$state/batch"
  unit="canaveral-lab-soak-$id"
  # Register removal before the first change, so a lost SSH session or a
  # killed Mac still ends the impairment.
  systemd-run --quiet --collect --unit="$unit" --on-active="$((seconds + cleanup_margin))s" \
    --timer-property=AccuracySec=1s /bin/bash "$state/cleanup" "$id" ||
    { rm -rf -- "$state"; die 'could not register the cleanup timer'; }
  before=$(stamp)
  if ! tc -batch "$state/batch" >&2; then
    soak_cleanup "$id" >&2 || true
    systemctl stop "$unit.timer" 2>/dev/null || true
    die 'tc refused the soak qdiscs; the partial change was removed'
  fi
  after=$(stamp)
  jq -cn --arg id "$id" --arg iface "$iface" --arg name "$profile_name" --arg netem "${profile[*]}" \
    --arg unit "$unit.timer" --argjson deadline "$((seconds + cleanup_margin))" \
    --argjson qdiscs "$(qdiscs "$iface")" --argjson before "$before" --argjson after "$after" \
    '{id:$id, iface:$iface, profile:{name:$name, netem:$netem}, targets:$ARGS.positional,
      cleanup_timer:$unit, cleanup_after_s:$deadline, qdiscs:$qdiscs, before:$before, after:$after}' \
    --args "$@"
}

netem_stats() {
  tc -s -j qdisc show dev "$1" | jq -c --arg handle "$netem_handle:" '
    [.[] | select(.kind == "netem" and .handle == $handle) |
      {packets, bytes, drops, overlimits, requeues, options}] | .[0] // null'
}

heal() {
  local address=$1 id=$2 active recorded iface present=false stats=null root
  valid_id "$id"
  iface=$(link_of "$address")
  if [[ $(systemctl show -p LoadState --value "canaveral-lab-soak-$id.timer") != not-found ]]; then
    systemctl stop "canaveral-lab-soak-$id.timer"
  fi
  root=$(root_of "$iface") || die 'cannot read the user-v2 qdiscs'
  if [[ -f $state/active ]]; then
    read -r active recorded < "$state/active"
    [[ $active == "$id" ]] || die 'another soak is recorded in this guest'
    [[ $recorded == "$iface" ]] || die 'the recorded soak link differs from the management link'
    if [[ $root == "prio $handle:" ]]; then
      present=true
      stats=$(netem_stats "$iface")
    fi
    soak_cleanup "$id" >&2 || die "could not remove the soak qdiscs; retry heal or remove $handle: on $iface"
  elif [[ $root == "prio $handle:" ]]; then
    die "a soak qdisc on $iface has no record; remove $handle: after checking it"
  fi
  jq -cn --arg id "$id" --arg iface "$iface" --argjson present "$present" --argjson stats "$stats" \
    --argjson qdiscs "$(qdiscs "$iface")" --argjson at "$(stamp)" \
    '{id:$id, iface:$iface, present:$present, netem:$stats, qdiscs_after:$qdiscs, at:$at}'
}

# Loss, replacement and suspicion conditions the daemon logs, and on a host
# every supervisor placement record, from the given guest wall-clock second.
conditions() {
  local name=$1 since=$2 core supervisor=null
  [[ $since =~ ^[0-9]{10}$ ]] || die 'invalid journal lower bound'
  core=$(journalctl -b -u canaveral-core.service --since="@$since" -o json --no-pager |
    jq -sc '[.[] | . as $entry | (.MESSAGE | strings | fromjson? | objects) as $line |
      ($line.fields.condition | strings) as $condition |
      select($condition | test("^(protected_(host|vm)_|loss_|no_qualified_timing_profile$)")) |
      {condition:$condition, node:$line.fields.node, incarnation:$line.fields.incarnation,
       step:$line.fields.step, boot:$entry._BOOT_ID, realtime_us:$entry.__REALTIME_TIMESTAMP,
       monotonic_us:$entry.__MONOTONIC_TIMESTAMP}]')
  if [[ $name == cnv-lab-h[12] ]]; then
    supervisor=$(journalctl -b -u canaveral-supervisor.service --since="@$since" -o cat --no-pager |
      jq -Rsc '[split("\n")[] | fromjson? | objects | select(.target == "canaveral::vm_placement_evidence") |
        .fields | {execution, boot, deadline_ns, stopped_ns}]')
  fi
  jq -cn --argjson core "$core" --argjson supervisor "$supervisor" '{core:$core, supervisor:$supervisor}'
}

soak_main() {
  local pin=$1 name=$2 operation=$3
  shift 3
  [[ $pin =~ ^[0-9a-f]{64}$ && $name =~ ^cnv-lab-(c[1-4]|h[12])$ ]] || die 'expected a build digest and phase1 slot'
  case $operation in
    check) [[ $# == 1 ]] || die 'check takes the management address'; check "$pin" "$name" "$1" ;;
    start) [[ $# -ge 4 ]] || die 'start takes an address, ID, duration and peers'; start "$pin" "$name" "$@" ;;
    heal) [[ $# == 2 ]] || die 'heal takes the management address and a soak ID'; heal "$@" ;;
    conditions) [[ $# == 1 ]] || die 'conditions takes a journal lower bound'; conditions "$name" "$1" ;;
    *) die 'unknown soak operation' ;;
  esac
}

# Streamed with bash -c: elevate once, keeping the SSH endpoints for the
# separation check. Sourcing the file permits offline tests of its functions.
if [[ -z ${BASH_SOURCE[0]:-} ]]; then
  if [[ ${1:-} == --privileged && $EUID == 0 ]]; then
    shift
    [[ $(uname -s) == Linux && -d /run/systemd/system ]] || die 'expected a systemd Linux guest'
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    soak_main "$@"
  else
    exec sudo -n -- /usr/bin/env "SSH_CONNECTION=${SSH_CONNECTION-}" /bin/bash -c "$BASH_EXECUTION_STRING" \
      soak-guest --privileged "$@"
  fi
fi
