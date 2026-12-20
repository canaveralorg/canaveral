#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/pause-expiry.mjs. It only
# reads: the lab QMP fixture socket and its listener, the lab fault unit and
# its journal, and the mesh worker's status report. `ping` sends ICMP echo
# requests. It never connects to QMP, never stops, resumes or starts a VM and
# changes no rule, unit or file. See tools/lab/cluster.md.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab pause-expiry: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
fixture_dir=/run/canaveral-lab-qemu
fixture_socket="$fixture_dir/qmp.sock"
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

# The fixture that lab fault vm-pause addresses, and every process that
# listens on it. The runner compares each listener's cgroup with the
# supervised execution's scope; this verb only reports.
fixture() {
  local execution=$1 scope events populated=false private=false present=false dev=null ino=null owner=null
  local listeners='[]' pid cgroup comm exe start stat
  host_only fixture
  [[ $execution =~ $uuid ]] || die 'invalid execution'
  scope="/canaveral.slice/canaveral-vm.slice/canaveral-vm-$execution.scope"
  events="/sys/fs/cgroup$scope/cgroup.events"
  if [[ -f $events ]] && grep -Fxq 'populated 1' "$events"; then populated=true; fi
  if [[ -d $fixture_dir && ! -L $fixture_dir && $(stat -c '%u %a' "$fixture_dir") == '0 700' ]]; then private=true; fi
  if [[ -S $fixture_socket && ! -L $fixture_socket ]]; then
    present=true
    read -r dev ino owner < <(stat -c '%d %i %u' "$fixture_socket")
    [[ $dev =~ ^[0-9]{1,20}$ && $ino =~ ^[0-9]{1,20}$ && $owner =~ ^[0-9]{1,10}$ ]] || die 'unexpected fixture socket identity'
    while read -r pid; do
      [[ $pid =~ ^[1-9][0-9]{0,9}$ && -d /proc/$pid ]] || continue
      # A listener that exits during the read is not reported.
      cgroup=$(sed -n 's/^0:://p' "/proc/$pid/cgroup" 2>/dev/null) || continue
      [[ $cgroup =~ ^/[A-Za-z0-9_.@:/-]{0,255}$ ]] || cgroup=unknown
      comm=$(tr -cd 'A-Za-z0-9_.:-' < "/proc/$pid/comm" 2>/dev/null | head -c 16) || continue
      exe=$(readlink "/proc/$pid/exe" || true)
      exe=${exe##*/}
      [[ $exe =~ ^[A-Za-z0-9_.+-]{1,64}$ ]] || exe=unknown
      stat=$(cat "/proc/$pid/stat" 2>/dev/null) || continue
      read -r _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ start _ <<< "${stat##*) }"
      [[ $start =~ ^[0-9]{1,20}$ ]] || die 'unexpected listener start time'
      listeners=$(jq -c --argjson pid "$pid" --arg cgroup "$cgroup" --arg comm "$comm" --arg exe "$exe" --arg start "$start" \
        '. + [{pid:$pid, cgroup:$cgroup, comm:$comm, exe:$exe, start_ticks:$start}]' <<< "$listeners")
    done < <(ss -H -x -l -p | awk -v path="$fixture_socket" '{ for (i = 1; i <= NF; i++) if ($i == path) { print; next } }' |
      grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -un)
  fi
  jq -nc --arg boot "$(boot_id)" --arg now "$(boottime_ns)" --arg scope "$scope" --argjson populated "$populated" \
    --argjson private "$private" --argjson present "$present" --arg dev "$dev" --arg ino "$ino" --arg owner "$owner" \
    --arg path "$fixture_socket" --argjson listeners "$listeners" '
    {boot:$boot, sampled_boottime_ns:$now, scope:{path:$scope, populated:$populated},
     socket:{path:$path, present:$present, directory_private:$private,
       identity:(if $present then $dev + ":" + $ino else null end),
       uid:(if $present then ($owner | tonumber) else null end)},
     listeners:$listeners}'
}

# The transient unit lab fault vm-pause runs for fault ID: its state and the
# applied and cleanup events it logged. When cleanup failed, the retained
# directory's recorded fixture identity is reported, never changed.
pause_unit() {
  local id=$1 unit load active sub log line at event path applied=null cleanup=null cleanup_at=null retained=null identity=null
  host_only pause-unit
  [[ $id =~ ^[0-9a-f]{32}$ ]] || die 'invalid fault ID'
  unit="canaveral-lab-fault-$id.service"
  load=$(systemctl show --property=LoadState --value "$unit")
  active=$(systemctl show --property=ActiveState --value "$unit")
  sub=$(systemctl show --property=SubState --value "$unit")
  [[ $load =~ ^[a-z-]{1,32}$ && $active =~ ^[a-z-]{1,32}$ && $sub =~ ^[a-z-]{0,32}$ ]] || die 'unexpected fault unit state'
  log=$(journalctl -b --no-pager -o cat -u "$unit")
  while IFS= read -r line; do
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
  fi
  jq -nc --arg boot "$(boot_id)" --arg now "$(boottime_ns)" --arg id "$id" --arg load "$load" --arg active "$active" \
    --arg sub "$sub" --arg applied "$applied" --arg cleanup "$cleanup" --arg at "$cleanup_at" --arg retained "$retained" \
    --arg identity "$identity" '
    def opt: if . == "null" then null else . end;
    {boot:$boot, sampled_boottime_ns:$now, id:$id, unit:{load:$load, active:$active, sub:$sub},
     applied_boottime_ns:($applied | opt), cleanup:($cleanup | opt), cleanup_boottime_ns:($at | opt),
     retained_state:($retained | opt), retained_identity:($identity | opt)}'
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
  fixture) [[ $# == 1 ]] || die 'fixture takes one execution ID'; fixture "$1" ;;
  pause-unit) [[ $# == 1 ]] || die 'pause-unit takes one fault ID'; pause_unit "$1" ;;
  mesh) [[ $# == 0 ]] || die 'mesh takes no arguments'; mesh ;;
  ping) [[ $# == 3 ]] || die 'ping takes a kind, an address and a count'; probe "$@" ;;
  *) die 'unknown pause-expiry operation' ;;
esac
