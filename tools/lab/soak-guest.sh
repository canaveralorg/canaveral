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
# Band 4 (index 3) is netem's. No priority maps to it, so only the peer
# filters below can send a packet there.
priomap='1 2 2 2 1 2 0 0 1 1 1 1 1 1 1 1'
cleanup_margin=90
# With management SSH on its own interface, Lima's user-v2 gateway is .1 and
# guests start at .2. Lima 2.3.1 can instead carry SSH over the sole user-v2
# link, eth0: then .2 is the gateway and SSH client, and a guest can take .1.
dedicated_gateway=192.168.104.1
shared_gateway=192.168.104.2
# Set by soak_link: the layout, the address the soak must never impair and
# the SSH client.
link_mode='' gateway='' ssh_client=''

die() { printf 'lab soak: %s\n' "$1" >&2; exit 1; }

# A user-v2 address: 192.168.104.1 to .254, written without leading zeros.
lab_ip() {
  [[ $1 =~ ^192\.168\.104\.([1-9][0-9]{0,2})$ ]] && (( BASH_REMATCH[1] <= 254 ))
}
mesh_ip() {
  [[ $1 =~ ^198\.18\.124\.[1-6]$ ]]
}
# The value u32 prints for an IPv4 address.
hex_ip() {
  local IFS=.
  # shellcheck disable=SC2086 # Split the dotted quad.
  set -- $1
  printf '%02x%02x%02x%02x' "$1" "$2" "$3" "$4"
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

# Decide how management SSH reaches this guest. On a dedicated link SSH must
# not cross it. On the shared link the SSH client must be the sole default
# gateway, observed on this interface, and SSH must end at the deployed
# address. Never infer either layout from a peer.
soak_link() {
  local iface=$1 address=$2 client client_port server server_port extra
  read -r client client_port server server_port extra <<< "${SSH_CONNECTION:-}"
  [[ -n $client && -n $server && $client_port =~ ^[1-9][0-9]{0,4}$ && $client_port -le 65535 &&
     $server_port == 22 && -z $extra && ${SSH_CONNECTION:-} == "$client $client_port $server $server_port" ]] ||
    die 'cannot verify the SSH endpoints'
  if [[ $client != *192.168.104.* && $server != *192.168.104.* ]]; then
    if [[ $client =~ ^[0-9]+(\.[0-9]+){3}$ ]]; then
      ip -j -4 route get "$client" | jq -e --arg iface "$iface" 'length == 1 and .[0].dev != $iface' >/dev/null ||
        die 'cannot verify that SSH is separate from the user-v2 link'
    fi
    link_mode=dedicated gateway=$dedicated_gateway
  else
    [[ $iface == eth0 && $client == "$shared_gateway" && $server == "$address" ]] ||
      die 'cannot verify the user-v2 SSH gateway on the shared link'
    ip -j -4 route show default | jq -se --arg iface "$iface" --arg client "$client" --arg server "$server" '
      length == 1 and (.[0] | type == "array" and length == 1 and (.[0] |
        .dev == $iface and .gateway == $client and .prefsrc == $server))' >/dev/null ||
      die 'the sole default route does not match the SSH gateway on the shared user-v2 link'
    link_mode=shared gateway=$client
  fi
  ssh_client=$client
  [[ $address != "$gateway" ]] || die 'the management address is the user-v2 gateway'
}

link_json() {
  jq -cn --arg mode "$link_mode" --arg gateway "$gateway" --arg client "$ssh_client" \
    '{mode:$mode, gateway:$gateway, ssh_client:$client}'
}

# Syntax first, before anything is read from the guest.
valid_peers() {
  local address=$1 target seen=' '
  shift
  (( $# >= 1 && $# <= 10 )) || die 'expected one to ten peer addresses'
  for target in "$@"; do
    { lab_ip "$target" || mesh_ip "$target"; } && [[ $target != "$address" && $seen != *" $target "* ]] ||
      die 'invalid soak peer address'
    seen+="$target "
  done
}

# No peer filter may match the SSH client or the gateway: SSH replies leave
# with the client as destination, and the filters match only destinations.
safe_peers() {
  local target
  for target in "$@"; do
    [[ $target != "$gateway" && $target != "$ssh_client" ]] ||
      die "refusing to impair the user-v2 gateway or SSH client $target"
  done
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
  soak_link "$iface" "$address"
  ready "$iface"
  jq -cn --arg name "$name" --arg iface "$iface" --arg address "$address" --argjson link "$(link_json)" \
    --argjson qdiscs "$(qdiscs "$iface")" --argjson at "$(stamp)" \
    '{guest:$name, iface:$iface, address:$address, link:$link, qdiscs:$qdiscs, at:$at}'
}

# Runs in the timer's service, in heal and when a start is rolled back.
# Removes only this soak's root, then records whether the kernel restored
# exactly the qdiscs seen before the start.
soak_cleanup() {
  local id=$1 by=$2 active iface root after restored=false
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
  after=$(qdiscs "$iface") || return 1
  [[ -f $state/original && $after == "$(cat "$state/original")" ]] && restored=true
  jq -cn --arg id "$id" --arg by "$by" --argjson restored "$restored" --argjson qdiscs "$after" \
    '{id:$id, by:$by, restored:$restored, qdiscs_after:$qdiscs}' > "$state/recovery.new" &&
    mv -f -- "$state/recovery.new" "$state/recovery" || return 1
  rm -f -- "$state/active"
  printf 'lab soak: id=%s removed by %s; original qdiscs restored: %s\n' "$id" "$by" "$restored"
}

write_cleanup() {
  {
    printf 'set -euo pipefail\nexport LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin\n'
    printf 'handle=%q state=%q\n' "$handle" "$state"
    declare -f qdiscs root_of soak_cleanup
    printf 'soak_cleanup "$1" timer\n'
  } > "$state/cleanup"
}

batch() {
  local iface=$1 target
  shift
  printf 'qdisc add dev %s root handle %s: prio bands 4 priomap %s\n' "$iface" "$handle" "$priomap"
  printf 'qdisc add dev %s parent %s:4 handle %s: netem %s\n' "$iface" "$handle" "$netem_handle" "${profile[*]}"
  for target in "$@"; do
    printf 'filter add dev %s parent %s: protocol ip prio 1 u32 match ip dst %s/32 flowid %s:4\n' \
      "$iface" "$handle" "$target" "$handle"
  done
}

# Read back what the kernel holds: our prio root with no priority mapped to
# the netem band, one netem child in that band, and exactly one exact-address
# destination filter per peer. Nothing may match the gateway or SSH client.
verify_applied() {
  local iface=$1 filters line observed='' expected flowids=0 protected
  local match_re='^[[:space:]]*match ([0-9a-f]{8})/ffffffff at 16[[:space:]]*$'
  local flowid_re="(^|[[:space:]])[*]?flowid $handle:4([[:space:]]|\$)"
  shift
  tc -j qdisc show dev "$iface" | jq -e --arg root "$handle:" --arg netem "$netem_handle:" '
    type == "array" and
    ([.[] | select(.root == true)] | length == 1 and (.[0] | .kind == "prio" and .handle == $root and
      .options.bands == 4 and (.options.priomap | type == "array" and length == 16 and
        all(.[]; type == "number" and . >= 0 and . <= 2))))
    and ([.[] | select(.kind == "netem")] | length == 1 and (.[0] | .handle == $netem and .parent == $root + "4"))
    and all(.[]; .root == true or .handle == $netem or
      (.kind != "netem" and ((.parent // "") | IN($root + "1", $root + "2", $root + "3"))))' >/dev/null ||
    return 1
  filters=$(tc filter show dev "$iface" parent "$handle:") || return 1
  while IFS= read -r line; do
    if [[ $line =~ (^|[[:space:]])match[[:space:]] ]]; then
      [[ $line =~ $match_re ]] || return 1
      observed+="${BASH_REMATCH[1]}"$'\n'
    fi
    if [[ $line == *flowid* || $line == *classid* ]]; then
      [[ $line =~ $flowid_re ]] || return 1
      flowids=$((flowids + 1))
    fi
  done <<< "$filters"
  expected=$(for line in "$@"; do hex_ip "$line"; printf '\n'; done | sort)
  [[ $flowids == "$#" && $(printf '%s' "$observed" | sort) == "$expected" ]] || return 1
  for protected in "$gateway" "$ssh_client"; do
    if [[ $protected =~ ^[0-9]+(\.[0-9]+){3}$ && $'\n'$observed == *$'\n'"$(hex_ip "$protected")"$'\n'* ]]; then
      return 1
    fi
  done
}

valid_id() { [[ $1 =~ ^[0-9a-f]{32}$ ]] || die 'invalid soak ID'; }

timer_loaded() { [[ $(systemctl show -p LoadState --value "$1.timer") != not-found ]]; }

# Undo a start that failed after the timer was registered. The timer stays
# unless removal succeeded.
rollback() {
  local id=$1 unit=$2 why=$3
  if soak_cleanup "$id" rollback >&2; then
    if timer_loaded "$unit"; then systemctl stop "$unit.timer" || true; fi
    die "$why; the partial change was removed"
  fi
  die "$why; removal failed, so $unit.timer still removes it"
}

start() {
  local pin=$1 name=$2 address=$3 id=$4 seconds=$5 iface before after unit
  shift 5
  valid_id "$id"
  [[ $seconds =~ ^[1-9][0-9]{2,3}$ && $seconds -ge 300 && $seconds -le 3600 ]] || die 'invalid soak duration'
  valid_peers "$address" "$@"
  verify_owner "$pin" "$name" "$address"
  iface=$(link_of "$address")
  soak_link "$iface" "$address"
  safe_peers "$@"
  ready "$iface"
  mkdir -m 0700 -- "$state"
  printf '%s %s\n' "$id" "$iface" > "$state/active"
  qdiscs "$iface" > "$state/original" || { rm -rf -- "$state"; die 'cannot read the user-v2 qdiscs'; }
  write_cleanup
  batch "$iface" "$@" > "$state/batch"
  unit="canaveral-lab-soak-$id"
  # Register removal before the first change, so a lost SSH session or a
  # killed Mac still ends the impairment.
  systemd-run --quiet --collect --unit="$unit" --on-active="$((seconds + cleanup_margin))s" \
    --timer-property=AccuracySec=1s /bin/bash "$state/cleanup" "$id" ||
    { rm -rf -- "$state"; die 'could not register the cleanup timer'; }
  before=$(stamp)
  tc -batch "$state/batch" >&2 || rollback "$id" "$unit" 'tc refused the soak qdiscs'
  verify_applied "$iface" "$@" || rollback "$id" "$unit" 'the applied qdiscs or filters differ from the plan'
  after=$(stamp)
  jq -cn --arg id "$id" --arg iface "$iface" --arg name "$profile_name" --arg netem "${profile[*]}" \
    --arg unit "$unit.timer" --argjson deadline "$((seconds + cleanup_margin))" --argjson link "$(link_json)" \
    --argjson original "$(cat "$state/original")" --argjson qdiscs "$(qdiscs "$iface")" \
    --argjson before "$before" --argjson after "$after" \
    '{id:$id, iface:$iface, link:$link, profile:{name:$name, netem:$netem}, targets:$ARGS.positional,
      cleanup_timer:$unit, cleanup_after_s:$deadline, original_qdiscs:$original, qdiscs:$qdiscs,
      before:$before, after:$after}' \
    --args "$@"
}

netem_stats() {
  tc -s -j qdisc show dev "$1" | jq -c --arg handle "$netem_handle:" '
    [.[] | select(.kind == "netem" and .handle == $handle) |
      {packets, bytes, drops, overlimits, requeues, options}] | .[0] // null'
}

# Remove this soak, or report its removal by the timer or a rollback. The
# timer is stopped only once removal is confirmed.
heal() {
  local address=$1 id=$2 active recorded iface present=false stats=null root recovery=null owned=false
  local unit="canaveral-lab-soak-$id"
  valid_id "$id"
  iface=$(link_of "$address")
  root=$(root_of "$iface") || die 'cannot read the user-v2 qdiscs'
  if [[ -f $state/active ]]; then
    read -r active recorded < "$state/active"
    [[ $active == "$id" ]] || die 'another soak is recorded in this guest'
    [[ $recorded == "$iface" ]] || die 'the recorded soak link differs from the management link'
    if [[ $root == "prio $handle:" ]]; then
      present=true
      stats=$(netem_stats "$iface")
    fi
    soak_cleanup "$id" heal >&2 ||
      die "could not remove the soak qdiscs; retry heal, or $unit.timer removes them"
  elif [[ $root == "prio $handle:" ]]; then
    die "a soak qdisc on $iface has no record; remove $handle: after checking it"
  fi
  if [[ -f $state/recovery ]]; then
    recovery=$(jq -ce --arg id "$id" 'select(.id == $id and (.by | IN("heal", "timer", "rollback")) and
      (.restored | type == "boolean") and (.qdiscs_after | type == "array"))' "$state/recovery") ||
      die 'another soak recovery is recorded in this guest'
    owned=true
  fi
  if timer_loaded "$unit"; then systemctl stop "$unit.timer"; fi
  if [[ $owned == true ]]; then rm -rf -- "$state"; fi
  jq -cn --arg id "$id" --arg iface "$iface" --argjson present "$present" --argjson stats "$stats" \
    --argjson recovery "$recovery" --argjson qdiscs "$(qdiscs "$iface")" --argjson at "$(stamp)" \
    '{id:$id, iface:$iface, present:$present, netem:$stats, recovery:$recovery, qdiscs_after:$qdiscs, at:$at}'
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
  if [[ $name == cvl-lab-h[12] ]]; then
    supervisor=$(journalctl -b -u canaveral-supervisor.service --since="@$since" -o cat --no-pager |
      jq -Rsc '[split("\n")[] | fromjson? | objects | select(.target == "canaveral::vm_placement_evidence") |
        .fields | {execution, boot, deadline_ns, stopped_ns}]')
  fi
  jq -cn --argjson core "$core" --argjson supervisor "$supervisor" '{core:$core, supervisor:$supervisor}'
}

soak_main() {
  local pin=$1 name=$2 operation=$3
  shift 3
  [[ $pin =~ ^[0-9a-f]{64}$ && $name =~ ^cvl-lab-(c[1-4]|h[12])$ ]] || die 'expected a build digest and phase1 slot'
  case $operation in
    check) [[ $# == 1 ]] || die 'check takes the management address'; check "$pin" "$name" "$1" ;;
    start) [[ $# -ge 4 ]] || die 'start takes an address, ID, duration and peers'; start "$pin" "$name" "$@" ;;
    heal) [[ $# == 2 ]] || die 'heal takes the management address and a soak ID'; heal "$@" ;;
    conditions) [[ $# == 1 ]] || die 'conditions takes a journal lower bound'; conditions "$name" "$1" ;;
    *) die 'unknown soak operation' ;;
  esac
}

# Streamed with bash -c: elevate once, keeping the SSH endpoints for the
# link check. Sourcing the file permits offline tests of its functions.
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
