#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/drain-move.mjs. See
# tools/lab/cluster.md#planned-drain-move. Every operation reads state, except
# drain and undrain, which run the managed CLI on c1 with the lab operator
# session. Nothing here touches a guest outside the receipt's installation.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab drain-move: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
owner=$base/owner
marker=/etc/canaveral-lab-guest
state=/var/lib/canaveral-core
operator=$state/lab-operator
account=canaveral-core
daemon=/usr/lib/canaveral-core/canaverald
unit=canaveral-core.service
supervisor_unit=canaveral-supervisor.service
supervisor_state=/var/lib/canaveral-supervisor
cgroup=/sys/fs/cgroup/canaveral.slice/canaveral-vm.slice
proc=/proc
runtimes=$PWD/runtimes
api=127.0.0.1:7401
uuid_re='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
as_daemon() { runuser -u "$account" -- "$@"; }

stamp() {
  local uptime realtime
  realtime=$(date -u +%s%N)
  read -r uptime _ < "$proc/uptime"
  [[ $uptime =~ ^([0-9]+)\.([0-9]{2})$ ]] || die 'unexpected /proc/uptime format'
  jq -cn --arg boot "$(cat "$proc/sys/kernel/random/boot_id")" \
    --arg boottime "$((10#${BASH_REMATCH[1]}))${BASH_REMATCH[2]}0000000" --arg realtime "$realtime" \
    '{boot:$boot, boottime_ns:$boottime, realtime_ns:$realtime}'
}

# The managed owner stamp, an active managed daemon and the receipt's
# installation and node identity. A guest of another deployment fails here.
verify_install() {
  local pin=$1 name=$2 address=$3 installation=$4 node=$5 fragment pid identity
  [[ -f $marker && -d $base && ! -L $base && $(stat -c '%u:%a' "$base") == 0:755 &&
     -f $owner && ! -L $owner ]] || die 'expected a managed, provisioned phase1 lab guest'
  jq -e --arg pin "$pin" --arg name "$name" --arg address "$address" \
    '.build_sha256 == $pin and .guest == $name and .address == $address' "$owner" >/dev/null ||
    die 'the guest is not the deployed slot, address or build'
  [[ $(systemctl show -p ActiveState --value "$unit") == active ]] || die 'the managed daemon is not active'
  fragment=$(systemctl show -p FragmentPath --value "$unit")
  pid=$(systemctl show -p MainPID --value "$unit")
  [[ $fragment == "/etc/systemd/system/$unit" && $(readlink "$proc/$pid/exe") == "$daemon" ]] ||
    die 'unexpected active daemon unit or executable'
  if [[ -f $state/identity.json ]]; then
    identity=$(as_daemon jq -c '{installation:.installationId, node:.nodeId}' "$state/identity.json")
  else
    identity=$(as_daemon jq -c '{installation:.installation_id, node:.node_id}' "$state/node-enrolment.json")
  fi || die 'cannot read the local node identity'
  jq -e --arg installation "$installation" --arg node "$node" \
    '.installation == $installation and .node == $node' <<< "$identity" >/dev/null ||
    die 'the guest belongs to another installation or node'
}

# The CLI must be the managed root-owned binary from the staged build.
verify_cli() {
  local pin=$1 manifest=$runtimes/$1/phase1.json expected actual
  [[ -f $manifest && ! -L $manifest && $(stat -c %s -- "$manifest") -le 65536 ]] || die 'missing staged build manifest'
  read -r actual _ < <(sha256sum -- "$manifest")
  [[ $actual == "$pin" ]] || die 'staged build manifest digest differs'
  expected=$(jq -er '.binaries[] | select(.name == "canaveral").sha256 | select(test("^[0-9a-f]{64}$"))' "$manifest") ||
    die 'missing staged CLI digest'
  [[ -f $base/canaveral && ! -L $base/canaveral && $(stat -c '%u:%a' -- "$base/canaveral") == 0:755 ]] ||
    die 'unexpected managed CLI file'
  read -r actual _ < <(sha256sum -- "$base/canaveral")
  [[ $actual == "$expected" ]] || die 'managed CLI digest differs'
  [[ -f $operator/session.json && ! -L $operator/session.json ]] || die 'lab operator session missing'
  printf '%s\n' "$actual"
}

cli() {
  as_daemon "$base/canaveral" --output json --api "http://$api" --session-file "$operator/session.json" "$@"
}

# The CLI's last JSON problem on stderr, reduced to its typed fields.
cli_problem() {
  jq -Rsc --argjson exit "$1" '[split("\n")[] | fromjson? | objects] | last //
    {code:"unparsed_cli_error"} | {exit:$exit, code:(.code // null), apiCode:(.apiCode // null),
    status:(.status // null), operationId:(.operationId // null), etag:(.etag // null),
    title:((.title // null) | if type == "string" then .[0:200] else null end)}'
}

# Read-only CLI calls die with the typed code, never raw output.
read_cli() {
  local out err code
  out=$(mktemp) err=$(mktemp)
  if cli "$@" > "$out" 2> "$err"; then
    jq -ce . "$out" || die 'the CLI returned invalid JSON'
  else
    code=$?
    die "the CLI refused a read: $(cli_problem "$code" < "$err" | jq -r '.apiCode // .code')"
  fi
  rm -f -- "$out" "$err"
}

# A placement hold change. The outcome, including a refusal, is returned as
# data so the Mac keeps the typed error in its evidence.
hold() {
  local verb=$1 node=$2 version=$3 operation=$4 out err code before after
  [[ $node =~ $uuid_re && $version =~ ^[1-9][0-9]{0,15}$ && $operation =~ $uuid_re ]] ||
    die "invalid $verb arguments"
  out=$(mktemp) err=$(mktemp)
  before=$(stamp)
  if cli --operation-id "$operation" node "$verb" "$node" --version "$version" > "$out" 2> "$err"; then
    after=$(stamp)
    jq -cn --slurpfile result "$out" --argjson before "$before" --argjson after "$after" \
      '{ok:true, exit:0, result:($result[0] // null), before:$before, after:$after}' 2>/dev/null ||
      jq -cn --argjson before "$before" --argjson after "$after" \
        '{ok:true, exit:0, result:null, before:$before, after:$after}'
  else
    code=$?
    after=$(stamp)
    jq -cn --argjson error "$(cli_problem "$code" < "$err")" --argjson before "$before" --argjson after "$after" \
      '{ok:false, exit:$error.exit, error:$error, before:$before, after:$after}'
  fi
  rm -f -- "$out" "$err"
}

cli_check() {
  local digest drain=false undrain=false
  digest=$(verify_cli "$1")
  if cli node drain --help >/dev/null 2>&1; then drain=true; fi
  if cli node undrain --help >/dev/null 2>&1; then undrain=true; fi
  jq -cn --arg digest "$digest" --argjson drain "$drain" --argjson undrain "$undrain" \
    '{cli_sha256:$digest, drain:$drain, undrain:$undrain}'
}

nodes() {
  local list id usage='{}'
  list=$(read_cli node list --limit 100)
  jq -e '.nextCursor == null' <<< "$list" >/dev/null || die 'the node list has more than one page'
  for id in $(jq -r '.items[] | select(.cluster.roles.host | index("vm")) | .id' <<< "$list"); do
    [[ $id =~ $uuid_re ]] || die 'invalid node ID'
    usage=$(jq -c --arg id "$id" --argjson row "$(read_cli node usage "$id")" '. + {($id):$row}' <<< "$usage")
  done
  jq -c --argjson usage "$usage" '{nodes:[.items[] | {id, name, version, state:.cluster.state,
    incarnation:.cluster.incarnation, roles:.cluster.roles, budgets:.cluster.budgets,
    tenancy:.cluster.tenancy, placement:.cluster.placement, ledgerRevision:.cluster.ledgerRevision}],
    usage:$usage}' <<< "$list"
}

vm() {
  [[ $1 =~ $uuid_re && $2 =~ $uuid_re && $3 =~ $uuid_re ]] || die 'vm requires organisation, project and VM UUIDs'
  local before shown
  before=$(stamp)
  shown=$(read_cli permanent --organisation "$1" --project "$2" vm show "$3")
  jq -c --argjson before "$before" --argjson after "$(stamp)" \
    --arg digest "$(jq -cS .spec <<< "$shown" | sha256sum | cut -d' ' -f1)" \
    '{id, generation, version, state, spec, spec_sha256:$digest, conditions,
      observed:[.observed[] | {replica, generation, permitId, sequence, state, stopEvidence}],
      before:$before, after:$after}' <<< "$shown"
}

scopes() {
  local path id populated
  for path in "$cgroup"/canaveral-vm-*.scope; do
    [[ -d $path && ! -L $path ]] || continue
    id=${path##*/canaveral-vm-}
    id=${id%.scope}
    [[ $id =~ $uuid_re ]] || continue
    populated=false
    if [[ -f $path/cgroup.events ]] && grep -Fxq 'populated 1' "$path/cgroup.events"; then populated=true; fi
    printf '%s %s\n' "$id" "$populated"
  done | jq -Rsc '[split("\n")[] | select(length > 0) | split(" ") | {execution:.[0], populated:(.[1] == "true")}]'
}

host() {
  local name=$1 before list status after
  [[ $name == cnv-lab-h[12] ]] || die 'host state applies only to a VM host'
  before=$(stamp)
  list=$(scopes)
  after=$(stamp)
  status=$(jq -c '{host, roster_loaded}' "$supervisor_state/placement-status.json") ||
    die 'cannot read the supervisor placement status'
  jq -cn --argjson scopes "$list" --argjson placement "$status" --argjson before "$before" --argjson after "$after" \
    --arg supervisor "$(systemctl show -p ActiveState --value "$supervisor_unit")" \
    --arg pid "$(systemctl show -p MainPID --value "$supervisor_unit")" \
    '{scopes:$scopes, placement:$placement, supervisor:{state:$supervisor, pid:$pid}, before:$before, after:$after}'
}

since_ok() { [[ $1 =~ ^[0-9]{10}$ ]] || die 'invalid journal lower bound'; }

# Every supervisor placement record with its journal clocks. A record does
# not name the workload; the Mac selects executions from heartbeat receipts.
supervisor() {
  local name=$1 since=$2
  [[ $name == cnv-lab-h[12] ]] || die 'supervisor records exist only on a VM host'
  since_ok "$since"
  journalctl -b -u "$supervisor_unit" --since="@$since" -o json --no-pager |
    jq -sc '[.[] | . as $entry | (.MESSAGE | strings | fromjson? | objects) as $line |
      select($line.target == "canaveral::vm_placement_evidence") | $line.fields |
      {event, execution, boot, permit, deadline_ns, requested_ns, stopped_ns, dispatched_ns, returned_ns, state,
       cause:(.cause // null), message:(.message // null),
       journal_boot:$entry._BOOT_ID, realtime_us:$entry.__REALTIME_TIMESTAMP, monotonic_us:$entry.__MONOTONIC_TIMESTAMP}]'
}

receipts() {
  local workload=$1 since=$2
  [[ $workload =~ $uuid_re ]] || die 'invalid workload selector'
  since_ok "$since"
  journalctl -b -u "$unit" --since="@$since" -o cat --no-pager |
    jq -Rsc --arg workload "$workload" '[split("\n")[] | fromjson? | objects |
      select(.target == "canaveral::heartbeat_receipt") | .fields.receipt | strings | fromjson? | objects |
      select(.workloadId == $workload) |
      {received, decided, stage, sender:{nodeId:.sender.nodeId}, workloadId, executionId, placementGeneration,
       hostBootId, hostSupervisor, challenge, raftRoleSampledAfterDecision, raftTermSampledAfterDecision,
       outcome, reason, cause, grantDeadlineHostBootNs}]'
}

withdrawals() {
  local name=$1 since=$2
  [[ $name == cnv-lab-h[12] ]] || die 'withdrawals exist only on a VM host'
  since_ok "$since"
  journalctl -b -u "$unit" --since="@$since" -o cat --no-pager |
    jq -Rsc '[split("\n")[] | fromjson? | objects |
      select(.target == "canaveral::vm_withdrawal_evidence") | .fields | select(.event == "withdrawal") |
      {event, node, incarnation, execution, permit, boot, asked_ns, boot_ns, refusal, state}]'
}

# On the proposing leader the permit commit falls between the two clock reads.
permits() {
  local workload=$1 since=$2
  [[ $workload =~ $uuid_re ]] || die 'invalid workload selector'
  since_ok "$since"
  journalctl -b -u "$unit" --since="@$since" -o cat --no-pager |
    jq -Rsc --arg workload "$workload" '[split("\n")[] | fromjson? | objects |
      select(.target == "canaveral::vm_permit_evidence") | .fields | select(.workload == $workload) |
      select(.event == "permit_committed") |
      {event, workload, permit, node, incarnation, generation, boot, boot_ns, committed_by_ns, index}]'
}

conditions() {
  local since=$1
  since_ok "$since"
  journalctl -b -u "$unit" --since="@$since" -o json --no-pager |
    jq -sc '[.[] | . as $entry | (.MESSAGE | strings | fromjson? | objects) as $line |
      ($line.fields.condition | strings) as $condition |
      select($condition | test("^(protected_(host|vm)_|loss_|mesh_|no_qualified_timing_profile$)|revo")) |
      {condition:$condition, node:$line.fields.node, incarnation:$line.fields.incarnation,
       step:$line.fields.step, boot:$entry._BOOT_ID, realtime_us:$entry.__REALTIME_TIMESTAMP,
       monotonic_us:$entry.__MONOTONIC_TIMESTAMP}]'
}

drain_main() {
  local pin=$1 name=$2 address=$3 installation=$4 node=$5 operation=$6
  shift 6
  [[ $pin =~ ^[0-9a-f]{64}$ && $name =~ ^cnv-lab-(c[1-4]|h[12])$ &&
     $address =~ ^192\.168\.104\.[0-9]{1,3}$ && $installation =~ $uuid_re && $node =~ $uuid_re ]] ||
    die 'expected a build digest, phase1 slot, address, installation and node'
  verify_install "$pin" "$name" "$address" "$installation" "$node"
  case $operation in
    cli-check|nodes|vm|drain|undrain)
      [[ $name == cnv-lab-c1 ]] || die 'the operator CLI session stays on c1' ;;
  esac
  case $operation in
    cli-check) [[ $# == 0 ]] || die 'cli-check takes no arguments'; cli_check "$pin" ;;
    nodes) [[ $# == 0 ]] || die 'nodes takes no arguments'; verify_cli "$pin" >/dev/null; nodes ;;
    vm) [[ $# == 3 ]] || die 'vm takes three UUIDs'; verify_cli "$pin" >/dev/null; vm "$@" ;;
    drain|undrain) [[ $# == 3 ]] || die "$operation takes a node, version and operation ID"
      verify_cli "$pin" >/dev/null; hold "$operation" "$@" ;;
    host) [[ $# == 0 ]] || die 'host takes no arguments'; host "$name" ;;
    supervisor|withdrawals) [[ $# == 1 ]] || die "$operation takes a journal lower bound"; "$operation" "$name" "$1" ;;
    receipts|permits) [[ $# == 2 && $name == cnv-lab-c[1-4] ]] || die "$operation takes a workload and lower bound on a control"
      "$operation" "$@" ;;
    conditions) [[ $# == 1 ]] || die 'conditions takes a journal lower bound'; conditions "$1" ;;
    *) die 'unknown drain-move operation' ;;
  esac
}

# Streamed with bash -c: elevate once. Sourcing the file permits offline
# tests of its functions.
if [[ -z ${BASH_SOURCE[0]:-} ]]; then
  if [[ ${1:-} == --privileged && $EUID == 0 ]]; then
    shift
    [[ $(uname -s) == Linux && $(uname -m) == aarch64 && -d /run/systemd/system ]] ||
      die 'expected a systemd Linux ARM64 guest'
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    drain_main "$@"
  else
    exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" drain-move-guest --privileged "$@"
  fi
fi
