#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/pause-expiry.mjs. It only
# reads: the supervised execution's scope, its QEMU process and QMP socket
# and that socket's listeners, the lab fault unit and its journal, and the
# mesh worker's status report. `ping` sends ICMP echo requests. It never
# connects to QMP, never stops, resumes or starts a VM and changes no rule,
# unit or file. See tools/lab/cluster.md.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab pause-expiry: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
qmp_path='^/var/lib/canaveral-supervisor/vm/[A-Za-z0-9_-]{22}/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/qmp\.sock$'
mesh_report=/run/canaveral-core/mesh-status.json
fault_state=/run/canaveral-lab-fault.
namespace=cnv-mesh
wireguard=cnvwg0
uuid='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'

slot_endpoint() {
  case $1 in
    cnv-lab-c[1-4]) printf '198.18.124.%s\n' "${1#cnv-lab-c}" ;;
    cnv-lab-h1) printf '198.18.124.5\n' ;;
    cnv-lab-h2) printf '198.18.124.6\n' ;;
  esac
}

[[ $# -ge 4 && $1 =~ ^[0-9a-f]{64}$ && $2 =~ ^cnv-lab-(c[1-4]|h[12])$ && $3 == "$(slot_endpoint "$2")" ]] ||
  die 'expected a build digest and a phase1 slot'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
if [[ $EUID != 0 ]]; then
  exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" pause-expiry-guest "$@"
fi
pin=$1 name=$2 operation=$4
shift 4

# Only a disposable lab guest whose managed deployment this build owns.
[[ -f /etc/canaveral-lab-guest && -f $base/owner && ! -L $base/owner ]] || die 'expected an owned managed lab deployment'
jq -e --arg pin "$pin" --arg name "$name" '.build_sha256 == $pin and .guest == $name' "$base/owner" >/dev/null ||
  die 'the deployment owner differs from this build and slot'

host_only() { [[ $name == cnv-lab-h[12] ]] || die "$1 runs on a host slot only"; }
boot_id() {
  local boot
  boot=$(cat /proc/sys/kernel/random/boot_id)
  [[ $boot =~ $uuid ]] || die 'unexpected boot ID'
  printf '%s\n' "$boot"
}
# CLOCK_BOOTTIME in the 10 ms steps of /proc/uptime, as the clock
# calibration samples it, so these stamps map onto the Mac's timeline.
uptime_ns() {
  [[ $1 =~ ^([0-9]{1,10})\.([0-9]{2})$ ]] || die 'unexpected uptime'
  printf '%d0000000\n' "$((10#${BASH_REMATCH[1]}${BASH_REMATCH[2]}))"
}
boottime_ns() {
  local up
  read -r up _ < /proc/uptime
  uptime_ns "$up"
}

start_ticks() {
  local stat state start
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
  read -r state _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ start _ <<< "${stat##*) }"
  [[ $start =~ ^[0-9]{1,20}$ && $state =~ ^[A-Za-z]$ ]] || die 'unexpected process start time'
  printf '%s %s\n' "$start" "$state"
}

# The supervised execution's scope, every QEMU in it with its QMP monitor
# arguments, the QMP socket and every process that listens on it. The runner
# binds these to one VM and lab fault vm-pause-managed checks them again.
# After the VM is gone the recorded QMP path is passed back in.
managed_vm() {
  local execution=$1 path=${2:-} scope dir events procs populated=false present=false qemus='[]' listeners='[]'
  local pid exe start state cgroup euid arg next qmp socket=false dev=null ino=null owner=null mode=null
  local ticks members=0 owner_uid dir_mode parent directories='[]'
  host_only managed-vm
  [[ $execution =~ $uuid ]] || die 'invalid execution'
  [[ -z $path || $path =~ $qmp_path ]] || die 'invalid QMP path'
  scope="/canaveral.slice/canaveral-vm.slice/canaveral-vm-$execution.scope"
  dir="/sys/fs/cgroup$scope"
  events="$dir/cgroup.events"
  procs="$dir/cgroup.procs"
  if [[ -d $dir && ! -L $dir ]]; then
    present=true
    if [[ -f $events ]] && grep -Fxq 'populated 1' "$events"; then populated=true; fi
  fi
  if [[ $present == true && -f $procs ]]; then
    while read -r pid; do
      [[ $pid =~ ^[1-9][0-9]{0,9}$ ]] || die 'unexpected scope member'
      members=$((members + 1))
      exe=$(readlink "/proc/$pid/exe" 2>/dev/null) || continue
      [[ ${exe##*/} == qemu-system-* ]] || continue
      ticks=$(start_ticks "$pid") || continue
      read -r start state <<< "$ticks"
      cgroup=$(sed -n 's/^0:://p' "/proc/$pid/cgroup" 2>/dev/null) || continue
      [[ $cgroup =~ ^/[A-Za-z0-9_.@:/-]{0,255}$ ]] || cgroup=unknown
      euid=$(awk '$1 == "Uid:" { print $3 }' "/proc/$pid/status" 2>/dev/null) || continue
      [[ $euid =~ ^[0-9]{1,10}$ ]] || die 'unexpected QEMU user'
      qmp='[]' next=false
      while IFS= read -r -d '' arg; do
        if $next; then
          [[ ${#arg} -le 512 ]] || arg=oversized
          qmp=$(jq -c --arg value "$arg" '. + [$value]' <<< "$qmp")
          next=false
        elif [[ $arg =~ ^--?qmp ]]; then
          [[ $arg == -qmp ]] && next=true || qmp=$(jq -c --arg value "$arg" '. + [$value]' <<< "$qmp")
        fi
      done < "/proc/$pid/cmdline"
      [[ ${exe} =~ ^/[A-Za-z0-9_./+-]{1,255}$ ]] || exe=unknown
      qemus=$(jq -c --argjson pid "$pid" --arg exe "$exe" --arg start "$start" --arg state "$state" --arg cgroup "$cgroup" \
        --argjson euid "$euid" --argjson qmp "$qmp" \
        '. + [{pid:$pid, exe:$exe, start_ticks:$start, state:$state, cgroup:$cgroup, euid:$euid, qmp:$qmp}]' <<< "$qemus")
    done < "$procs"
  fi
  # Without a recorded path, the single QEMU's single QMP monitor names it.
  if [[ -z $path ]] && (( $(jq length <<< "$qemus") == 1 )); then
    qmp=$(jq -r 'if (.[0].qmp | length) == 1 then .[0].qmp[0] else "" end' <<< "$qemus")
    if [[ $qmp =~ ^unix:(/[^,]+),server=on,wait=off$ ]]; then
      qmp=${BASH_REMATCH[1]}
      [[ $qmp =~ $qmp_path ]] && path=$qmp
    fi
  fi
  if [[ -n $path ]]; then
    # Each directory down to the socket: a real directory, its owner and
    # whether group or others can write it. The runner compares the owners.
    for parent in /var/lib/canaveral-supervisor /var/lib/canaveral-supervisor/vm "${path%/*/*}" "${path%/*}"; do
      owner_uid=null dir_mode=null
      if [[ -d $parent && ! -L $parent ]]; then
        read -r owner_uid dir_mode < <(stat -c '%u %a' "$parent")
        [[ $owner_uid =~ ^[0-9]{1,10}$ && $dir_mode =~ ^[0-7]{3,4}$ ]] || die 'unexpected QMP directory identity'
        dir_mode=$((8#$dir_mode))
      fi
      directories=$(jq -c --arg path "$parent" --arg uid "$owner_uid" --arg mode "$dir_mode" \
        '. + [{path:$path, uid:($uid | fromjson), mode:($mode | fromjson)}]' <<< "$directories")
    done
    if [[ -S $path && ! -L $path ]]; then
      socket=true
      read -r dev ino owner mode < <(stat -c '%d %i %u %a' "$path")
      [[ $dev =~ ^[0-9]{1,20}$ && $ino =~ ^[0-9]{1,20}$ && $owner =~ ^[0-9]{1,10}$ && $mode =~ ^[0-7]{3,4}$ ]] ||
        die 'unexpected QMP socket identity'
      mode=$((8#$mode))
    fi
    while read -r pid; do
      [[ $pid =~ ^[1-9][0-9]{0,9}$ && -d /proc/$pid ]] || continue
      # A listener that exits during the read is not reported.
      cgroup=$(sed -n 's/^0:://p' "/proc/$pid/cgroup" 2>/dev/null) || continue
      [[ $cgroup =~ ^/[A-Za-z0-9_.@:/-]{0,255}$ ]] || cgroup=unknown
      exe=$(readlink "/proc/$pid/exe" || true)
      [[ $exe =~ ^/[A-Za-z0-9_./+-]{1,255}$ ]] || exe=unknown
      ticks=$(start_ticks "$pid") || continue
      read -r start state <<< "$ticks"
      listeners=$(jq -c --argjson pid "$pid" --arg cgroup "$cgroup" --arg exe "$exe" --arg start "$start" \
        '. + [{pid:$pid, cgroup:$cgroup, exe:$exe, start_ticks:$start}]' <<< "$listeners")
    done < <(ss -H -x -l -p | awk -v path="$path" '{ for (i = 1; i <= NF; i++) if ($i == path) { print; next } }' |
      grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -un)
  fi
  jq -nc --arg boot "$(boot_id)" --arg now "$(boottime_ns)" --arg scope "$scope" --argjson present "$present" \
    --argjson populated "$populated" --argjson members "$members" --argjson qemus "$qemus" --arg path "$path" \
    --argjson socket "$socket" --argjson directories "$directories" --arg dev "$dev" --arg ino "$ino" --arg owner "$owner" \
    --arg mode "$mode" --argjson listeners "$listeners" '
    {boot:$boot, sampled_boottime_ns:$now,
     scope:{path:$scope, present:$present, populated:$populated, members:$members},
     qemu:$qemus,
     socket:{path:(if $path == "" then null else $path end), present:$socket, directories:$directories,
       identity:(if $socket then $dev + ":" + $ino else null end),
       uid:(if $socket then ($owner | tonumber) else null end),
       mode:(if $socket then ($mode | tonumber) else null end)},
     listeners:$listeners}'
}

# The transient unit lab fault vm-pause runs for fault ID: its state and the
# applied and cleanup events it logged. When cleanup failed, the retained
# directory's recorded fixture identity is reported, never changed.
pause_unit() {
  local id=$1 unit load active sub log line at event path applied=null cleanup=null cleanup_at=null retained=null identity=null
  local managed_pause=null managed_resume=null outcome
  host_only pause-unit
  [[ $id =~ ^[0-9a-f]{32}$ ]] || die 'invalid fault ID'
  unit="canaveral-lab-fault-$id.service"
  load=$(systemctl show --property=LoadState --value "$unit")
  active=$(systemctl show --property=ActiveState --value "$unit")
  sub=$(systemctl show --property=SubState --value "$unit")
  [[ $load =~ ^[a-z-]{1,32}$ && $active =~ ^[a-z-]{1,32}$ && $sub =~ ^[a-z-]{0,32}$ ]] || die 'unexpected fault unit state'
  log=$(journalctl -b --no-pager -o cat -u "$unit")
  while IFS= read -r line; do
    if [[ $line =~ ^[0-9T:.Z-]+\ uptime=[0-9]{1,10}\.[0-9]{2}\ id=$id\ managed_(pause|resume)\ outcome=([a-z_]{1,32})(\ check=[a-z]{0,16})?$ ]]; then
      outcome=${BASH_REMATCH[2]}
      if [[ ${BASH_REMATCH[1]} == pause ]]; then managed_pause=$outcome; else managed_resume=$outcome; fi
      continue
    fi
    [[ $line =~ ^[0-9T:.Z-]+\ uptime=([0-9]{1,10}\.[0-9]{2})\ id=$id\ (applied|cleanup_finished|cleanup_failed\ state=([^ ]+))$ ]] ||
      continue
    at=${BASH_REMATCH[1]} event=${BASH_REMATCH[2]} path=${BASH_REMATCH[3]:-}
    case $event in
      applied) applied=$(uptime_ns "$at") ;;
      cleanup_finished) cleanup=finished; cleanup_at=$(uptime_ns "$at") ;;
      *)
        [[ $path == "$fault_state"* && ${path#"$fault_state"} =~ ^[A-Za-z0-9]{8}$ ]] || continue
        cleanup=failed cleanup_at=$(uptime_ns "$at") retained=$path
        ;;
    esac
  done <<< "$log"
  if [[ $retained != null && -d $retained && ! -L $retained && -f $retained/qmp-id && ! -L $retained/qmp-id ]]; then
    identity=$(head -c 64 "$retained/qmp-id")
    [[ $identity =~ ^[0-9]{1,20}:[0-9]{1,20}$ ]] || identity=invalid
  elif [[ $retained != null && -d $retained && ! -L $retained && -f $retained/qmp-managed && ! -L $retained/qmp-managed ]]; then
    identity=$(head -c 512 "$retained/qmp-managed")
    [[ $identity =~ ,socket=([0-9]{1,20}:[0-9]{1,20}), ]] && identity=${BASH_REMATCH[1]} || identity=invalid
  fi
  jq -nc --arg boot "$(boot_id)" --arg now "$(boottime_ns)" --arg id "$id" --arg load "$load" --arg active "$active" \
    --arg sub "$sub" --arg applied "$applied" --arg cleanup "$cleanup" --arg at "$cleanup_at" --arg retained "$retained" \
    --arg identity "$identity" --arg managed_pause "$managed_pause" --arg managed_resume "$managed_resume" '
    def opt: if . == "null" then null else . end;
    {boot:$boot, sampled_boottime_ns:$now, id:$id, unit:{load:$load, active:$active, sub:$sub},
     applied_boottime_ns:($applied | opt), cleanup:($cleanup | opt), cleanup_boottime_ns:($at | opt),
     retained_state:($retained | opt), retained_identity:($identity | opt),
     managed:{pause:($managed_pause | opt), resume:($managed_resume | opt)}}'
}

# The mesh worker's own report: gate, condition and the kernel deadline it
# installed, on this boot's CLOCK_BOOTTIME. canaverald status --local omits
# the deadline, so it is read back here.
mesh() {
  [[ -f $mesh_report && ! -L $mesh_report ]] || die 'no mesh status report'
  (( $(stat -c %s "$mesh_report") <= 1048576 )) || die 'oversized mesh status report'
  jq -ce --arg boot "$(boot_id)" --arg now "$(boottime_ns)" --arg uuid "$uuid" '
    def whole: select(type == "number" and . >= 0 and . == floor);
    {boot:$boot, sampled_boottime_ns:$now,
     gate:(.gate | select(. == "open" or . == "closed" or . == "expired")),
     condition:(.condition | select(type == "string" and test("^[a-z_]{1,40}$"))),
     observed_at:(.observedAt | whole),
     grant_revision:(.grantRevision // null | if . == null then null else whole end),
     kernel_deadline:(.kernelDeadline // null | if . == null then null else
       select(type == "array" and length == 2) |
       {boot:(.[0] | select(type == "string" and test($uuid))),
        secs:(.[1].secs | whole | tostring),
        nanos:(.[1].nanos | whole | select(. < 1000000000) | tostring)} end)}' "$mesh_report" ||
    die 'unexpected mesh status report'
}

# Echo requests over the overlay (inside the mesh namespace through the
# WireGuard interface) or the direct user-v2 underlay. Reports only counts
# and a fixed error class, never ping's text.
probe() {
  local kind=$1 address=$2 count=$3 started finished output sent=0 received=0 error=null
  local -a command
  [[ $count =~ ^([1-9]|1[0-9]|20)$ ]] || die 'invalid ping count'
  case $kind in
    overlay)
      [[ $address =~ ^[0-9a-f:]{2,39}$ && $address == *:* ]] || die 'invalid overlay address'
      command=(ip netns exec "$namespace" ping -6 -n -I "$wireguard" -c "$count" -i 0.2 -W 1 "$address")
      ;;
    underlay)
      if ! [[ $address =~ ^192\.168\.104\.([1-9][0-9]{0,2})$ ]] || (( BASH_REMATCH[1] > 254 )); then
        die 'invalid underlay address'
      fi
      command=(ping -4 -n -c "$count" -i 0.2 -W 1 "$address")
      ;;
    *) die 'unknown ping kind' ;;
  esac
  started=$(boottime_ns)
  output=$("${command[@]}" 2>&1) || true
  finished=$(boottime_ns)
  if [[ $output =~ ([0-9]+)\ packets\ transmitted,\ ([0-9]+)\ (packets\ )?received ]]; then
    sent=${BASH_REMATCH[1]} received=${BASH_REMATCH[2]}
    if [[ $sent != "$count" ]] || (( received > sent )); then die 'unexpected ping counts'; fi
    [[ $output != *'+'*' errors'* ]] || error=send_errors
  elif [[ $output == *'Network is unreachable'* || $output == *'No route to host'* ]]; then
    error=unreachable
  elif [[ $output == *'Operation not permitted'* ]]; then
    error=not_permitted
  elif [[ $output == *'Cannot assign requested address'* || $output == *'Cannot find device'* ||
          $output == *'unknown iface'* || $output == *'SO_BINDTODEVICE'* ]]; then
    error=no_interface
  elif [[ $output == *'Cannot open network namespace'* ]]; then
    error=no_namespace
  else
    die 'unexpected ping output'
  fi
  jq -nc --arg boot "$(boot_id)" --arg kind "$kind" --arg address "$address" --argjson count "$count" \
    --argjson sent "$sent" --argjson received "$received" --arg error "$error" --arg started "$started" --arg finished "$finished" '
    {boot:$boot, kind:$kind, address:$address, count:$count, sent:$sent, received:$received,
     error:(if $error == "null" then null else $error end),
     started_boottime_ns:$started, finished_boottime_ns:$finished}'
}

case $operation in
  managed-vm) [[ $# == 1 || $# == 2 ]] || die 'managed-vm takes an execution ID and an optional QMP path'; managed_vm "$@" ;;
  pause-unit) [[ $# == 1 ]] || die 'pause-unit takes one fault ID'; pause_unit "$1" ;;
  mesh) [[ $# == 0 ]] || die 'mesh takes no arguments'; mesh ;;
  ping) [[ $# == 3 ]] || die 'ping takes a kind, an address and a count'; probe "$@" ;;
  *) die 'unknown pause-expiry operation' ;;
esac
