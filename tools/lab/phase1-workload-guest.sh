#!/bin/bash
# Streamed to cvl-lab-c1 by phase1-workload.mjs, after lab has checked the
# deployed slots under the lifecycle lock. Declares or reads the lab's
# protected Linux VM through the operator session that deploy left on c1.
# The session, the CLI's error text and operator files never leave c1: only
# a well-formed problem code is reported.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab workload: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
state=/var/lib/canaveral-core
operator="$state/lab-operator"
daemon=/usr/lib/canaveral-core/canaverald
unit=canaveral-core.service
account=canaveral-core
api=127.0.0.1:7401
uuid_re='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
as_daemon() { runuser -u "$account" -- "$@"; }

privileged=false
if [[ ${1:-} == --privileged && $EUID == 0 ]]; then privileged=true; shift; fi
# The build, slot, mesh endpoint, management address, installation and node
# all come from the deployment receipt the Mac checked.
[[ $# -ge 7 && $1 =~ ^[0-9a-f]{64}$ && $2 == cvl-lab-c1 && $3 == 198.18.124.1 &&
  $4 =~ ^192\.168\.104\.[0-9]{1,3}$ && $5 =~ $uuid_re && $6 =~ $uuid_re ]] ||
  die 'expected the build digest, the c1 slot and its receipt identity'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
pin=$1 name=$2 endpoint=$3 address=$4 installation=$5 node=$6 operation=$7
shift 7
case $operation in
  inventory) [[ $# == 0 ]] ;;
  status) [[ $# == 4 && $1 =~ $uuid_re && $2 =~ $uuid_re && $3 =~ $uuid_re && $4 =~ $uuid_re ]] ;;
  create) [[ $# == 5 && $1 =~ $uuid_re && $2 =~ $uuid_re && $3 =~ $uuid_re && $4 =~ $uuid_re &&
    ( $5 == none || $5 =~ $uuid_re ) ]] ;;
  *) false ;;
esac || die 'invalid workload operation or arguments'
runtime="$PWD/runtimes/$pin"

# lab shell runs this as the unprivileged guest user in /opt/canaveral-lab.
# Check the user's staged runtime, then run the same text as root.
if ! $privileged; then
  for path in "$PWD/runtimes" "$runtime"; do
    [[ -d $path && -O $path && ! -L $path && $(stat -c %a "$path") == 700 ]] ||
      die 'expected the private staged runtime of the deployed build'
  done
  exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" phase1-workload-guest \
    --privileged "$pin" "$name" "$endpoint" "$address" "$installation" "$node" "$operation" "$@"
fi

scratch=$(mktemp -d)
cleanup=("$scratch")
trap 'rm -rf -- "${cleanup[@]}"' EXIT

# Everything is checked before the operator session is used.
verify_deployment() {
  local current size expected pid
  current=$(ip -j -4 addr show scope global | jq -er '
    [.[].addr_info[].local | select(startswith("192.168.104."))] | select(length == 1) | .[0]') ||
    die 'expected one management address on the pinned Lima network'
  [[ $current == "$address" ]] || die 'the c1 management address differs from the receipt'
  [[ -d $base && ! -L $base && $(stat -c '%u:%a' -- "$base") == 0:755 &&
    -f $base/owner && ! -L $base/owner ]] || die 'no managed deployment on c1'
  [[ $(cat -- "$base/owner") == "$(jq -cn --arg pin "$pin" --arg name "$name" --arg address "$address" \
    '{build_sha256:$pin, guest:$name, address:$address}')" ]] ||
    die 'the managed deployment owner, address or build differs from the receipt'
  [[ -f $runtime/phase1.json && ! -L $runtime/phase1.json ]] || die 'missing staged phase1.json'
  size=$(stat -c %s -- "$runtime/phase1.json")
  [[ $size =~ ^[0-9]+$ && $size -gt 0 && $size -le 65536 ]] || die 'invalid staged phase1.json size'
  cp -- "$runtime/phase1.json" "$scratch/phase1.json"
  [[ $(sha256sum -- "$scratch/phase1.json") == "$pin "* ]] || die 'staged phase1.json digest differs'
  expected=$(staged_digest canaveral) || die 'missing staged CLI digest'
  [[ -f $base/canaveral && ! -L $base/canaveral && $(stat -c '%u:%a' -- "$base/canaveral") == 0:755 &&
    $(sha256sum -- "$base/canaveral") == "$expected "* ]] ||
    die 'the managed CLI differs from the staged build'
  expected=$(staged_digest canaverald) || die 'missing staged daemon digest'
  [[ -f $daemon && ! -L $daemon && $(sha256sum -- "$daemon") == "$expected "* ]] ||
    die 'the installed daemon differs from the staged build'
  [[ $(systemctl show -p ActiveState --value "$unit") == active ]] || die 'the managed daemon is not active'
  pid=$(systemctl show -p MainPID --value "$unit")
  [[ $pid =~ ^[1-9][0-9]*$ && $(systemctl show -p FragmentPath --value "$unit") == "/etc/systemd/system/$unit" &&
    $(readlink "/proc/$pid/exe") == "$daemon" ]] || die 'unexpected active daemon unit or executable'
  [[ -f $state/identity.json && ! -L $state/identity.json ]] || die 'the c1 system identity is missing'
  as_daemon jq -e --arg installation "$installation" --arg node "$node" \
    '.installationId == $installation and .nodeId == $node and .replicated == true' \
    "$state/identity.json" >/dev/null 2>&1 || die 'the c1 system identity differs from the receipt'
  [[ -d $operator && ! -L $operator && $(stat -c '%U:%a' -- "$operator") == "$account:700" &&
    -f $operator/session.json && ! -L $operator/session.json ]] || die 'the lab operator session is missing'
}
staged_digest() {
  jq -er --arg name "$1" '[.binaries[] | select(.name == $name).sha256] | select(length == 1) | .[0] |
    select(test("^[0-9a-f]{64}$"))' "$scratch/phase1.json"
}

cli() {
  as_daemon "$base/canaveral" --output json --api "http://$api" --session-file "$operator/session.json" "$@"
}
# Runs the CLI with its output in $scratch/out. On failure $problem holds
# the problem code of the CLI's one-line JSON error, never its text, and is
# not_found only for an API 404 (exit 4).
problem=
call() {
  local status=0
  problem=
  cli "$@" > "$scratch/out" 2> "$scratch/err" || status=$?
  ((status != 0)) || return 0
  problem=$(jq -Rrs --argjson exit "$status" '
    [split("\n")[] | fromjson? | objects | select(.code | type == "string" and test("^[a-z_]{1,64}$"))] |
    last | if . == null then "unknown"
      elif .code == "not_found" then (if .status == 404 and $exit == 4 then "not_found" else "unknown" end)
      else .code end' < "$scratch/err" 2>/dev/null) || problem=unknown
  return 1
}
# Succeeds when found, fails when not found; ends the run on any other refusal.
lookup() {
  local what=$1
  shift
  call "$@" && return 0
  [[ $problem == not_found ]] || die "could not read the $what ($problem)"
  return 1
}
need() {
  local what=$1
  shift
  call "$@" || die "could not $what ($problem)"
}
# Stores standard input in a file the daemon account can read, beside its
# session. Root's scratch directory is closed to that account.
spec_file=
group=
private_input() {
  local input_path
  [[ -n $group ]] || group=$(id -g "$account")
  input_path=$(mktemp "$operator/request.XXXXXXXX")
  cleanup+=("$input_path")
  cat > "$input_path"
  chown "$account:$group" "$input_path"
  printf -v "$1" '%s' "$input_path"
}

# The lab VM. A spec with secrets or volumes is never sent from here.
desired_spec() {
  jq -cn --arg image "$1" '{schemaVersion:1,name:"lab-vm",workload:{kind:"vm",config:{
    architecture:"aarch64",boot:{platform:"linux",image:{id:$image}},
    resources:{cpuMillicores:1000,memoryBytes:402653184,diskBytes:1048576,gpuMemoryBytes:0},
    volumes:[],secrets:[]}}}'
}
initial_budget='{"cpuMillicores":1500,"memoryBytes":1073741824,"diskBytes":1073741824,"gpuMemoryBytes":0}'
zero_budget='{"cpuMillicores":0,"memoryBytes":0,"diskBytes":0,"gpuMemoryBytes":0}'

nodes_summary() {
  need 'list the nodes' node list
  jq -ce 'select(.nextCursor == null) | [.items[] | {id, version, name, state:.cluster.state,
    roles:.cluster.roles, draining:.cluster.placement.draining, fenced:.cluster.placement.fenced,
    permanent:.cluster.budgets.permanent}]' "$scratch/out" || die 'unexpected node list'
}

# Sets the initial permanent budget on one VM host. Only an all-zero budget
# is replaced, at the version just read; every other budget is kept.
prepare_host() {
  local id=$1 shown permanent budgets budgets_file
  need 'read the host node' node show "$id"
  shown=$(jq -ce '{version, state:.cluster.state, roles:.cluster.roles, budgets:.cluster.budgets}' "$scratch/out") ||
    die 'unexpected host node'
  jq -e '.state == "active" and .roles.control == false and .roles.host == ["vm"]' <<< "$shown" >/dev/null ||
    die 'the budget host is not an active VM host'
  permanent=$(jq -c .budgets.permanent <<< "$shown")
  if jq -e --argjson want "$initial_budget" '. == $want' <<< "$permanent" >/dev/null; then
    host_status="kept"
    return
  fi
  jq -e --argjson zero "$zero_budget" '. == $zero' <<< "$permanent" >/dev/null ||
    die 'refusing to replace a nonzero permanent budget on the host'
  budgets=$(jq -c --argjson want "$initial_budget" '.budgets | .permanent = $want' <<< "$shown")
  private_input budgets_file <<< "$budgets"
  need 'set the host budget' node update "$id" --version "$(jq -r .version <<< "$shown")" --budgets-file "$budgets_file"
  need 'read the host node' node show "$id"
  jq -e --argjson want "$budgets" '.cluster.budgets == $want' "$scratch/out" >/dev/null ||
    die 'the host budget differs after the update'
  host_status="set"
}

# Prints {found:false} or the organisation's checked identity.
read_org() {
  if lookup organisation org show "$1"; then
    jq -ce --arg id "$1" '{found:true, matches:(.id == $id and .name == "labvm"), state}' "$scratch/out" ||
      die 'unexpected organisation'
  else
    echo '{"found":false}'
  fi
}
read_project() {
  if lookup project project --organisation "$1" show "$2"; then
    jq -ce --arg org "$1" --arg id "$2" '{found:true,
      matches:(.id == $id and .name == "labvm" and .project.organisationId == $org)}' "$scratch/out" ||
      die 'unexpected project'
  else
    echo '{"found":false}'
  fi
}
# Condition messages and stop evidence stay in the guest.
read_vm() {
  if lookup VM permanent --organisation "$1" --project "$2" vm show "$3"; then
    jq -ce --arg org "$1" --arg project "$2" --arg id "$3" --argjson want "$4" '{found:true,
      matches:(.id == $id and .project == {organisationId:$org, projectId:$project}),
      specMatches:(.spec == $want), generation, state,
      conditions:[.conditions[] | {type, reason}],
      observed:[.observed[] | {replica, state, generation, restarts, exits}]}' "$scratch/out" ||
      die 'unexpected VM resource'
  else
    echo '{"found":false}'
  fi
}

verify_deployment
case $operation in
  inventory)
    nodes=$(nodes_summary)
    jq -cn --argjson nodes "$nodes" '{nodes:$nodes}'
    ;;
  status)
    org_id=$1 project_id=$2 vm_id=$3 spec=$(desired_spec "$4")
    nodes=$(nodes_summary)
    usage='[]'
    while IFS= read -r id; do
      need 'read node usage' node usage "$id"
      usage=$(jq -c --arg id "$id" --argjson usage "$usage" \
        '$usage + [{nodeId:$id, ledgerRevision, permanent:(.permanent | {configured, reserved, free})}]' \
        "$scratch/out") || die 'unexpected node usage'
    done < <(jq -r '.[] | select(.roles.host | index("vm")) | .id' <<< "$nodes")
    org=$(read_org "$org_id")
    project='{"found":false}' vm='{"found":false}'
    if jq -e .found <<< "$org" >/dev/null; then project=$(read_project "$org_id" "$project_id"); fi
    if jq -e .found <<< "$project" >/dev/null; then vm=$(read_vm "$org_id" "$project_id" "$vm_id" "$spec"); fi
    jq -cn --argjson nodes "$nodes" --argjson usage "$usage" --argjson org "$org" \
      --argjson project "$project" --argjson vm "$vm" \
      '{nodes:$nodes, usage:$usage, organisation:$org, project:$project, vm:$vm}'
    ;;
  create)
    org_id=$1 project_id=$2 vm_id=$4 spec=$(desired_spec "$3")
    host_status="none"
    if [[ $5 != none ]]; then prepare_host "$5"; fi

    org_status=exists
    org=$(read_org "$org_id")
    if ! jq -e .found <<< "$org" >/dev/null; then
      need 'create the organisation' org create labvm --id "$org_id" --self-owner
      org=$(read_org "$org_id")
      org_status=created
    fi
    jq -e '.found and .matches' <<< "$org" >/dev/null ||
      die 'the organisation exists with a different identity or name'

    project_status=exists
    project=$(read_project "$org_id" "$project_id")
    if ! jq -e .found <<< "$project" >/dev/null; then
      need 'create the project' project --organisation "$org_id" create labvm --id "$project_id"
      project=$(read_project "$org_id" "$project_id")
      project_status=created
    fi
    jq -e '.found and .matches' <<< "$project" >/dev/null ||
      die 'the project exists with a different identity or name'

    vm_status=exists
    vm=$(read_vm "$org_id" "$project_id" "$vm_id" "$spec")
    if ! jq -e .found <<< "$vm" >/dev/null; then
      private_input spec_file <<< "$spec"
      need 'create the VM' permanent --organisation "$org_id" --project "$project_id" \
        vm create "$vm_id" --spec "$spec_file"
      vm=$(read_vm "$org_id" "$project_id" "$vm_id" "$spec")
      vm_status=created
    fi
    jq -e '.found and .matches' <<< "$vm" >/dev/null || die 'the VM exists in another scope'
    jq -e .specMatches <<< "$vm" >/dev/null || die 'the existing VM has a different spec'
    jq -cn --arg host "$host_status" --arg org "$org_status" --arg project "$project_status" \
      --arg status "$vm_status" --argjson vm "$vm" '{host:$host, organisation:$org, project:$project,
        vm:({status:$status} + ($vm | {generation, state, conditions, observed}))}'
    ;;
esac
