#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/pause-expiry.mjs, and for
# pings by tools/lab/proof7-split.mjs. It reads the supervised execution's
# scope and QEMU, the supervisor's placement and lab sleep evidence and the
# mesh worker's status report, and `ping` sends ICMP echo requests. Its only
# writes are one lab sleep request, which `sleep-request` creates for the
# supervisor and `sleep-clear` removes again. It never signals, stops, pauses,
# resumes or starts a process or VM, never connects to QMP and changes no
# rule or unit. See tools/lab/cluster.md#rehearse-a-vm-pause-past-expiry.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab pause-expiry: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
marker=/etc/canaveral-lab-guest
state=/var/lib/canaveral-core
account=canaveral-core
daemon=/usr/lib/canaveral-core/canaverald
core_unit=canaveral-core.service
supervisor_unit=canaveral-supervisor.service
qemu=/usr/bin/qemu-system-aarch64
mesh_report=/run/canaveral-core/mesh-status.json
# The supervisor's lab sleep rehearsal reads exactly one request per
# execution here: a root-owned regular file in a root-owned directory that
# neither group nor others can write.
sleep_dir=/run/canaveral-lab-sleep
reader_gid=
# The supervisor refuses a request with less than 30 s left; the helper
# leaves it 5 s more to read the file.
sleep_lead_ns=35000000000
# The armed due is the grant deadline less the supervisor's loss charge,
# rounded down to its timer quantum: 250 to 275 ms earlier today.
arm_lead_max_ns=1000000000
namespace=cnv-mesh
wireguard=cnvwg0
uuid='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
uuid_v4='^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$'
decimal='^(0|[1-9][0-9]{0,19})$'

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
[[ -f $marker && -f $base/owner && ! -L $base/owner ]] || die 'expected an owned managed lab deployment'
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

scope_of() { printf '/canaveral.slice/canaveral-vm.slice/canaveral-vm-%s.scope\n' "$1"; }
request_of() { printf '%s/%s.json\n' "$sleep_dir" "$1"; }

# The execution's scope and every QEMU in it. Other members, such as helper
# processes, are only counted: a helper alone is not a VM. The lab sleep
# request for the execution, if one is there, is reported by its nonce.
vm() {
  local execution=$1 scope dir populated=false present=false qemus='[]' members=0 others=0
  local pid exe ticks start state cgroup request request_present=false request_nonce=null
  host_only vm
  [[ $execution =~ $uuid ]] || die 'invalid execution'
  scope=$(scope_of "$execution")
  dir="/sys/fs/cgroup$scope"
  if [[ -d $dir && ! -L $dir ]]; then
    present=true
    if [[ -f $dir/cgroup.events ]] && grep -Fxq 'populated 1' "$dir/cgroup.events"; then populated=true; fi
  fi
  if [[ $present == true && -f $dir/cgroup.procs ]]; then
    while read -r pid; do
      [[ $pid =~ ^[1-9][0-9]{0,9}$ ]] || die 'unexpected scope member'
      members=$((members + 1))
      # A member that exits during the read is not reported.
      exe=$(readlink "/proc/$pid/exe" 2>/dev/null) || continue
      if [[ ${exe##*/} != qemu-system-* ]]; then others=$((others + 1)); continue; fi
      ticks=$(start_ticks "$pid") || continue
      read -r start state <<< "$ticks"
      cgroup=$(sed -n 's/^0:://p' "/proc/$pid/cgroup" 2>/dev/null) || continue
      [[ $cgroup =~ ^/[A-Za-z0-9_.@:/-]{0,255}$ ]] || cgroup=unknown
      [[ $exe =~ ^/[A-Za-z0-9_./+-]{1,255}$ ]] || exe=unknown
      qemus=$(jq -c --argjson pid "$pid" --arg exe "$exe" --arg start "$start" --arg state "$state" --arg cgroup "$cgroup" \
        '. + [{pid:$pid, exe:$exe, start_ticks:$start, state:$state, cgroup:$cgroup}]' <<< "$qemus")
    done < "$dir/cgroup.procs"
  fi
  request=$(request_of "$execution")
  if [[ -e $request || -L $request ]]; then
    request_present=true
    if [[ -f $request && ! -L $request && $(stat -c %s "$request") -le 4096 ]]; then
      request_nonce=$(jq -r --arg uuid "$uuid_v4" '.nonce | strings | select(test($uuid))' "$request" 2>/dev/null) || true
      [[ -n $request_nonce ]] || request_nonce=null
    fi
  fi
  jq -nc --arg boot "$(boot_id)" --arg now "$(boottime_ns)" --arg scope "$scope" --argjson present "$present" \
    --argjson populated "$populated" --argjson members "$members" --argjson others "$others" --argjson qemus "$qemus" \
    --argjson request "$request_present" --arg nonce "$request_nonce" '
    {boot:$boot, sampled_boottime_ns:$now,
     scope:{path:$scope, present:$present, populated:$populated, members:$members, others:$others},
     qemu:$qemus,
     request:{present:$request, nonce:(if $nonce == "null" then null else $nonce end)}}'
}

# The supervisor's own records for one execution on this boot, in journal
# order: its launches (with the permit), the last 32 placement deadlines and
# lab sleep `armed` records and their counts, its confirmed stops, and every
# other lab sleep rehearsal record. Each row carries `seq`, its place among
# the execution's records, so rows of different kinds can be ordered. Each
# field is checked; a record that fails a check is only counted.
#
# The two deadlines differ. A placement `deadline` record carries the grant
# deadline, sent + duration; the `armed` record that follows it carries the
# due the watchdog enforces, which is earlier, and only that one is a valid
# request deadline. The placement `stop` record also carries the grant
# deadline, and during a rehearsed sleep it is written after the wake, not at
# the halt: the `empty` record marks the halt.
supervisor_records() {
  local execution=$1
  host_only supervisor
  [[ $execution =~ $uuid ]] || die 'invalid execution'
  journalctl -b -u "$supervisor_unit" -o cat --no-pager |
    jq -Rnc --arg execution "$execution" --arg boot "$(boot_id)" --arg now "$(boottime_ns)" \
      --arg uuid "$uuid" --arg v4 "$uuid_v4" --arg decimal "$decimal" '
      def n: select(type == "string" and test($decimal));
      def on: if . == null then null else n end;
      def u: select(type == "string" and test($uuid));
      def name: select(type == "string" and test("^[a-z_]{1,32}$"));
      reduce (inputs | fromjson? | objects | select((.fields | type) == "object" and .fields.execution == $execution)) as $line
        ({launches:[], deadlines:[], deadline_count:0, armed:[], armed_count:0, stops:[], sleep:[], invalid:0, seq:0};
         ($line.fields) as $f | .seq as $seq | .seq += 1 |
         if $line.target == "canaveral::vm_placement_evidence" then
           if $f.event == "launch" then
             [{seq:$seq, boot:($f.boot | u), permit:($f.permit | n), dispatched_ns:($f.dispatched_ns | n),
               returned_ns:($f.returned_ns | n), state:($f.state | name)}][0] as $row |
             if $row then .launches += [$row] else .invalid += 1 end
           elif $f.event == "deadline" then
             [{seq:$seq, boot:($f.boot | u), deadline_ns:($f.deadline_ns | n)}][0] as $row |
             if $row then .deadline_count += 1 | .deadlines = (.deadlines + [$row])[-32:] else .invalid += 1 end
           elif $f.event == "stop" then
             [{seq:$seq, boot:($f.boot | u), permit:($f.permit | n), stopped_ns:($f.stopped_ns | n), cause:($f.cause | name),
               requested_ns:($f.requested_ns | on), deadline_ns:($f.deadline_ns | on)}][0] as $row |
             if $row then .stops += [$row] else .invalid += 1 end
           else . end
         elif $line.target == "canaveral::lab_sleep_evidence" and $f.event == "armed" then
           [{seq:$seq, boot:($f.boot | u), permit:($f.permit | n), boot_ns:($f.boot_ns | on),
             deadline_ns:($f.deadline_ns | n)} | select($f.nonce == null and $f.reason == null)][0] as $row |
           if $row then .armed_count += 1 | .armed = (.armed + [$row])[-32:] else .invalid += 1 end
         elif $line.target == "canaveral::lab_sleep_evidence" then
           [{seq:$seq, event:($f.event | select(. == "paused" or . == "empty" or . == "woke" or . == "refused" or . == "failed")),
             execution:$execution, permit:($f.permit | n), boot:($f.boot | u),
             nonce:(if $f.nonce == null then null else $f.nonce | select(type == "string" and test($v4)) end),
             boot_ns:($f.boot_ns | on), deadline_ns:($f.deadline_ns | on),
             reason:(if $f.reason == null then null
               else $f.reason | select(type == "string") | if test("^[A-Za-z0-9_ .,:()/-]{1,200}$") then . else "unprintable" end end)}][0] as $row |
           if $row then .sleep += [$row] else .invalid += 1 end
         else . end) |
      {boot:$boot, sampled_boottime_ns:$now} + del(.seq)'
}

# The live daemon and supervisor units of the deployment, with the
# invocations the runner recorded, and the receipt's installation and node.
verify_deployment() {
  local installation=$1 node=$2 core=$3 supervisor=$4 pid identity file fields
  [[ $(systemctl show -p ActiveState --value "$core_unit") == active &&
     $(systemctl show -p InvocationID --value "$core_unit") == "$core" ]] || die 'the daemon is not the recorded live unit'
  pid=$(systemctl show -p MainPID --value "$core_unit")
  [[ $pid =~ ^[1-9][0-9]{0,9}$ && $(readlink "/proc/$pid/exe") == "$daemon" ]] || die 'unexpected daemon executable'
  [[ $(systemctl show -p ActiveState --value "$supervisor_unit") == active &&
     $(systemctl show -p InvocationID --value "$supervisor_unit") == "$supervisor" ]] ||
    die 'the supervisor is not the recorded live unit'
  pid=$(systemctl show -p MainPID --value "$supervisor_unit")
  [[ $pid =~ ^[1-9][0-9]{0,9}$ && -d /proc/$pid ]] || die 'the supervisor has no main process'
  if [[ -f $state/identity.json ]]; then
    file=$state/identity.json fields='{installation:.installationId, node:.nodeId}'
  else
    file=$state/node-enrolment.json fields='{installation:.installation_id, node:.node_id}'
  fi
  [[ -f $file && ! -L $file ]] || die 'cannot read the local node identity'
  identity=$(runuser -u "$account" -- jq -c "$fields" "$file") || die 'cannot read the local node identity'
  jq -e --arg installation "$installation" --arg node "$node" \
    '.installation == $installation and .node == $node' <<< "$identity" >/dev/null ||
    die 'the guest belongs to another installation or node'
}

# The observed QEMU, by PID and start ticks, alive in the populated scope.
verify_vm() {
  local execution=$1 pid=$2 start=$3 scope dir ticks now state
  scope=$(scope_of "$execution")
  dir="/sys/fs/cgroup$scope"
  if ! [[ -d $dir && ! -L $dir && -f $dir/cgroup.events ]] || ! grep -Fxq 'populated 1' "$dir/cgroup.events"; then
    die 'the execution scope is not populated'
  fi
  grep -Fxq -- "$pid" "$dir/cgroup.procs" || die 'the observed QEMU is not in the execution scope'
  [[ $(readlink "/proc/$pid/exe" 2>/dev/null) == "$qemu" &&
     $(sed -n 's/^0:://p' "/proc/$pid/cgroup" 2>/dev/null) == "$scope" ]] || die 'the observed QEMU changed'
  ticks=$(start_ticks "$pid") || die 'the observed QEMU exited'
  read -r now state <<< "$ticks"
  [[ $now == "$start" && $state != [ZX] ]] || die 'the observed QEMU changed'
}

# The supervisor's own records name this permit for the execution's only
# launch on this boot, and this deadline as the due of its last `armed`
# record, announced after the last placement deadline and earlier than that
# grant deadline by at most `arm_lead_max_ns`. No stop and no other lab
# sleep record yet: any of those means the execution's request is used up.
verify_armed() {
  local execution=$1 permit=$2 deadline=$3 boot=$4 records grant
  records=$(supervisor_records "$execution")
  grant=$(jq -er --arg permit "$permit" --arg deadline "$deadline" --arg boot "$boot" '
    select(.invalid == 0 and (.launches | length) == 1 and .launches[0].permit == $permit and .launches[0].boot == $boot and
      (.deadlines | length) > 0 and .deadlines[-1].boot == $boot and (.armed | length) > 0 and .armed[-1].boot == $boot and
      .armed[-1].permit == $permit and .armed[-1].deadline_ns == $deadline and .armed[-1].seq > .deadlines[-1].seq and
      (.stops | length) == 0 and (.sleep | length) == 0) | .deadlines[-1].deadline_ns' <<< "$records") ||
    die 'the permit or deadline is not the one the supervisor armed'
  if ! [[ $grant =~ $decimal ]] || (( grant <= deadline || grant - deadline > arm_lead_max_ns )); then
    die 'the armed deadline does not belong to the last placement deadline'
  fi
}

# Publish the directory with its final group and mode. An inaccessible
# directory can use up the worker's single poll even before a request exists.
safe_dir() {
  local staging
  reader_gid=$(id -g canaveral-supervisor) || die 'no supervisor group'
  [[ $reader_gid =~ ^[1-9][0-9]{0,9}$ ]] || die 'invalid supervisor group'
  if [[ ! -e $sleep_dir && ! -L $sleep_dir && ${1:-} == create ]]; then
    staging=$(mktemp -d -- "$sleep_dir.XXXXXXXX")
    if ! chgrp -- "$reader_gid" "$staging" || ! chmod 0750 "$staging" ||
       ! mv -n -T -- "$staging" "$sleep_dir" || [[ -d $staging ]]; then
      rmdir -- "$staging" 2>/dev/null || true
      die 'could not publish the supervisor request directory'
    fi
  fi
  [[ -d $sleep_dir && ! -L $sleep_dir && $(stat -c '%u:%g:%a' -- "$sleep_dir") == "0:$reader_gid:750" ]] ||
    die 'the lab sleep directory is not root-owned and private to the supervisor group'
}

# Create the request exclusively and atomically. The body goes into a
# private file named for this nonce, created with O_EXCL, and is renamed to
# the request name with RENAME_NOREPLACE (GNU mv -n), which leaves the
# temporary name in place if any file has the request name. Never a hard
# link: while two names share the file it has two links, and a supervisor
# that reads it then refuses it and uses up the execution's only request.
# The supervisor never sees a partial request, and nothing is replaced. The
# published file is then read back: one link, root-owned, mode 0640, these
# exact bytes. sleep-clear removes either name after any interruption.
sleep_request() {
  local execution=$1 permit=$2 boot=$3 nonce=$4 not_after=$5 installation=$6 node=$7 core=$8 supervisor=$9
  local pid=${10} start=${11} before request temp body written published
  host_only sleep-request
  [[ $execution =~ $uuid && $permit =~ $decimal && $boot =~ $uuid && $nonce =~ $uuid_v4 && $not_after =~ $decimal &&
     $installation =~ $uuid && $node =~ $uuid && $core =~ ^[0-9a-f]{32}$ && $supervisor =~ ^[0-9a-f]{32}$ &&
     $pid =~ ^[1-9][0-9]{0,9}$ && $start =~ ^[0-9]{1,20}$ ]] || die 'invalid sleep request'
  before=$(boottime_ns)
  [[ $(boot_id) == "$boot" ]] || die 'the guest boot differs'
  verify_deployment "$installation" "$node" "$core" "$supervisor"
  verify_vm "$execution" "$pid" "$start"
  verify_armed "$execution" "$permit" "$not_after" "$boot"
  (( not_after - $(boottime_ns) >= sleep_lead_ns )) || die 'the deadline is too close for a sleep request'
  safe_dir create
  request=$(request_of "$execution")
  temp="$sleep_dir/.$execution.$nonce.tmp"
  [[ ! -e $request && ! -L $request ]] || die 'a sleep request for this execution already exists'
  [[ ! -e $temp && ! -L $temp ]] || die 'a temporary sleep request already exists'
  body=$(jq -nc --arg execution "$execution" --arg permit "$permit" --arg boot "$boot" --arg nonce "$nonce" \
    --arg not_after "$not_after" '{execution:$execution, permit:$permit, boot:$boot, nonce:$nonce, not_after_ns:$not_after}')
  (set -o noclobber; printf '%s' "$body" > "$temp") || die 'cannot create the temporary sleep request'
  [[ -f $temp && ! -L $temp && $(stat -c '%u:%a:%h' -- "$temp") == 0:600:1 ]] || die 'unexpected temporary sleep request'
  if ! chgrp -- "$reader_gid" "$temp" || ! chmod 0640 "$temp" ||
     [[ $(stat -c '%u:%g:%a:%h' -- "$temp") != "0:$reader_gid:640:1" ]]; then
    rm -f -- "$temp"
    die 'incorrect sleep request group or mode'
  fi
  mv -n -T -- "$temp" "$request" 2>/dev/null || true
  if [[ -e $temp || -L $temp ]]; then
    rm -f -- "$temp"
    die 'a sleep request for this execution already exists'
  fi
  written=$(boottime_ns)
  published=$(stat -c '%u:%g:%a:%h:%s' -- "$request" 2>/dev/null) || published=
  [[ -f $request && ! -L $request && $published == "0:$reader_gid:640:1:${#body}" && $(cat -- "$request") == "$body" ]] ||
    die 'the published sleep request differs from the one written'
  jq -nc --arg boot "$boot" --arg before "$before" --arg written "$written" --arg path "$request" --argjson body "$body" \
    --argjson size "${#body}" '
    {boot:$boot, sampled_boottime_ns:$before, written_boottime_ns:$written, path:$path, request:$body,
     published:{owner:0, mode:"640", group:"canaveral-supervisor", links:1, size:$size}}'
}

# Remove only the request this nonce wrote, and its temporary file. Running
# it again changes nothing. A request with another nonce or one that is not a
# small root-owned regular file stays where it is and is reported.
sleep_clear() {
  local execution=$1 nonce=$2 request temp outcome=absent temp_removed=false present=false
  host_only sleep-clear
  [[ $execution =~ $uuid && $nonce =~ $uuid_v4 ]] || die 'invalid sleep request selector'
  request=$(request_of "$execution")
  temp="$sleep_dir/.$execution.$nonce.tmp"
  if [[ -e $sleep_dir || -L $sleep_dir ]]; then
    safe_dir
    if [[ -f $temp && ! -L $temp && $(stat -c %u -- "$temp") == 0 ]]; then rm -f -- "$temp"; temp_removed=true; fi
    [[ ! -e $temp && ! -L $temp ]] || die 'unexpected temporary sleep request'
    if [[ -e $request || -L $request ]]; then
      outcome=foreign
      if [[ -f $request && ! -L $request && $(stat -c '%u:%s' -- "$request") =~ ^0:[0-9]{1,4}$ ]] &&
         jq -e --arg execution "$execution" --arg nonce "$nonce" \
           '.execution == $execution and .nonce == $nonce' "$request" >/dev/null 2>&1; then
        rm -f -- "$request"
        outcome=removed
      fi
    fi
    if [[ -e $request || -L $request ]]; then present=true; fi
  fi
  jq -nc --arg boot "$(boot_id)" --arg now "$(boottime_ns)" --arg outcome "$outcome" --argjson temp "$temp_removed" \
    --argjson present "$present" '{boot:$boot, sampled_boottime_ns:$now, outcome:$outcome, temp_removed:$temp, present_after:$present}'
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
  vm) [[ $# == 1 ]] || die 'vm takes an execution ID'; vm "$1" ;;
  supervisor) [[ $# == 1 ]] || die 'supervisor takes an execution ID'; supervisor_records "$1" ;;
  sleep-request) [[ $# == 11 ]] || die 'sleep-request takes eleven arguments'; sleep_request "$@" ;;
  sleep-clear) [[ $# == 2 ]] || die 'sleep-clear takes an execution ID and a nonce'; sleep_clear "$@" ;;
  mesh) [[ $# == 0 ]] || die 'mesh takes no arguments'; mesh ;;
  ping) [[ $# == 3 ]] || die 'ping takes a kind, an address and a count'; probe "$@" ;;
  *) die 'unknown pause-expiry operation' ;;
esac
