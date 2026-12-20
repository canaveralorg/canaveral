#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/loss-timing.mjs. See
# docs/lab.md#lab-loss-timing-profile. Read-only: it reports the daemon's
# identity and unit, whether any loss timing profile is configured, granted
# renewal receipts and loss timing conditions on voters, and supervisor
# records on hosts. It changes no file, unit or process. A reset keeps the
# boot's journal, so it reads only what the current installation logged.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

owner=/opt/canaveral-lab-managed/owner
marker=/etc/canaveral-lab-guest
state=/var/lib/canaveral-core
config=/etc/canaveral-core/config.json
daemon=/usr/lib/canaveral-core/canaverald
unit=canaveral-core.service
supervisor=canaveral-supervisor.service
account=canaveral-core
proc=/proc
variable=CANAVERAL_CORE_LOSS_TIMING_PROFILE

die() { printf 'lab loss-timing: %s\n' "$1" >&2; exit 1; }

verify_owner() {
  local pin=$1 name=$2 address=$3
  [[ -f $marker && -f $owner && ! -L $owner ]] ||
    die 'expected a managed, provisioned phase1 lab guest'
  jq -e --arg pin "$pin" --arg name "$name" --arg address "$address" \
    '.build_sha256 == $pin and .guest == $name and .address == $address' "$owner" >/dev/null ||
    die 'the guest is not the deployed slot, address or build'
}

# Control slots hold the replica identity; host-only slots hold enrolment.
identity() {
  local name=$1
  if [[ $name == cnv-lab-c* ]]; then
    runuser -u "$account" -- jq -ce '{installation_id:.installationId, node_id:.nodeId}' "$state/identity.json"
  else
    runuser -u "$account" -- jq -ce '{installation_id, node_id}' "$state/node-enrolment.json"
  fi || die 'cannot read the daemon identity'
}

field() { sed -n "s/^$1=//p" <<< "$2"; }

# Reports presence only: never the values of the daemon's environment.
unit_state() {
  local show active fragment drop_ins pid environment exe='' process=false manager=false configured=false
  show=$(systemctl show -p ActiveState -p FragmentPath -p DropInPaths -p MainPID "$unit") ||
    die 'cannot read the daemon unit'
  active=$(field ActiveState "$show")
  fragment=$(field FragmentPath "$show")
  drop_ins=$(field DropInPaths "$show")
  pid=$(field MainPID "$show")
  if [[ $pid =~ ^[1-9][0-9]*$ ]]; then
    exe=$(readlink "$proc/$pid/exe") || exe=''
    if grep -qz "^$variable=" "$proc/$pid/environ"; then process=true; fi
  fi
  environment=$(systemctl show-environment) || die 'cannot read the service manager environment'
  if grep -q "^$variable=" <<< "$environment"; then manager=true; fi
  if jq -e 'has("loss_timing_profile")' "$config" >/dev/null 2>&1; then configured=true; fi
  jq -cn --arg active "$active" --argjson fragment "$([[ $fragment == "/etc/systemd/system/$unit" ]] && echo true || echo false)" \
    --argjson drop_ins "$([[ -z $drop_ins ]] && echo false || echo true)" \
    --argjson executable "$([[ -n $exe && $exe == "$daemon" ]] && echo true || echo false)" \
    --argjson process "$process" --argjson manager "$manager" --argjson configured "$configured" '
    {active:$active, managed_fragment:$fragment, drop_ins:$drop_ins, managed_executable:$executable,
     profile_configured:{process_environment:$process, manager_environment:$manager, config_field:$configured}}'
}

# When the current installation created its state directory, in Unix seconds.
# A reset purges that directory, so earlier journal lines are another
# installation's. Restarts and reboots keep it.
installed_since() {
  local born
  born=$(stat -c %W -- "$state") || die 'cannot read when this installation began'
  [[ $born =~ ^[1-9][0-9]*$ ]] || die 'cannot tell when this installation began'
  echo "$born"
}

invocation() {
  local id
  id=$(systemctl show -p InvocationID --value "$unit") || die 'cannot read the daemon unit'
  [[ $id =~ ^[0-9a-f]{32}$ ]] || die 'the daemon unit has no invocation ID'
  echo "$id"
}

# Granted renewal receipts on this boot from the current installation, one row
# per execution, sending host, host boot and workload.
renewals() {
  journalctl -b -u "$unit" --since="@$1" -o cat --no-pager | { grep -F 'canaveral::heartbeat_receipt' || true; } |
    jq -Rsc '[split("\n")[] | fromjson? | objects | select(.target == "canaveral::heartbeat_receipt") |
      .fields.receipt | strings | fromjson? | objects | select(.outcome == "granted") |
      {execution:.executionId, node:.sender.nodeId, host_boot:.hostBootId, workload:.workloadId}] |
      group_by([.execution, .node, .host_boot, .workload]) | map(.[0] + {grants:length})'
}

# Loss timing conditions the leader's detector logged in the running daemon
# invocation, with the committed profile digest where the line carries one.
# The committed profile itself comes from each voter's status --local.
conditions() {
  journalctl -q -b -u "$unit" "_SYSTEMD_INVOCATION_ID=$1" -o json --no-pager |
    jq -sc '[.[] | (.MESSAGE | strings | fromjson? | objects) as $line |
      ($line.fields.condition | strings) as $condition |
      select($condition | test("^(loss_timing_profile_|no_qualified_timing_profile$|protected_host_loss_recorded$)")) |
      {condition:$condition, version:($line.fields.version // $line.fields.profile_version // null),
       digest:($line.fields.digest // null)}] |
      group_by([.condition, .version, .digest]) | map(.[0] + {count:length})'
}

# Supervisor placement records on this host's current boot from the current
# installation, per execution.
executions() {
  local boot=$1
  journalctl -b -u "$supervisor" --since="@$2" -o cat --no-pager |
    jq -Rsc --arg boot "$boot" '[split("\n")[] | fromjson? | objects |
      select(.target == "canaveral::vm_placement_evidence") | .fields | select(.boot == $boot)] |
      group_by(.execution) | map({execution:.[0].execution,
        deadline:any(.[]; .deadline_ns != null), stopped:any(.[]; .stopped_ns != null)})'
}

observe() {
  local pin=$1 name=$2 address=$3 boot since invoked role=voter renewals=null conditions=null executions=null
  verify_owner "$pin" "$name" "$address"
  boot=$(cat "$proc/sys/kernel/random/boot_id")
  since=$(installed_since) || exit 1
  if [[ $name == cnv-lab-h* ]]; then
    role=host
    executions=$(executions "$boot" "$since")
  else
    invoked=$(invocation) || exit 1
    renewals=$(renewals "$since")
    conditions=$(conditions "$invoked")
  fi
  jq -cn --arg guest "$name" --arg role "$role" --arg boot "$boot" --argjson identity "$(identity "$name")" \
    --argjson unit "$(unit_state)" --argjson renewals "$renewals" --argjson conditions "$conditions" \
    --argjson executions "$executions" '
    {guest:$guest, role:$role, boot_id:$boot, identity:$identity, unit:$unit,
     renewals:$renewals, conditions:$conditions, executions:$executions}'
}

loss_timing_main() {
  local pin=$1 name=$2 operation=$3
  shift 3
  [[ $pin =~ ^[0-9a-f]{64}$ && $name =~ ^cnv-lab-(c[1-4]|h[12])$ ]] || die 'expected a build digest and phase1 slot'
  case $operation in
    observe)
      [[ $# == 1 && $1 =~ ^192\.168\.104\.[0-9]{1,3}$ ]] || die 'observe takes the management address'
      observe "$pin" "$name" "$1"
      ;;
    *) die 'unknown loss-timing operation' ;;
  esac
}

# Streamed with bash -c: elevate once to read the journal and the daemon's
# process. Sourcing the file permits offline tests of its functions.
if [[ -z ${BASH_SOURCE[0]:-} ]]; then
  if [[ ${1:-} == --privileged && $EUID == 0 ]]; then
    shift
    [[ $(uname -s) == Linux && -d /run/systemd/system ]] || die 'expected a systemd Linux guest'
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    loss_timing_main "$@"
  else
    exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" loss-timing-guest --privileged "$@"
  fi
fi
