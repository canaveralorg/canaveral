#!/bin/bash
# Streamed to c1 to manage phase 1 workload resources.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab workload: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
state=/var/lib/canaveral-core
operator="$state/lab-operator"
account=canaveral-core
as_daemon() { runuser -u "$account" -- "$@"; }

[[ $# -ge 4 && $1 =~ ^[0-9a-f]{64}$ && $2 == cnv-lab-c1 &&
   $3 == '198.18.124.1' ]] || die 'expected phase1 c1 as the workload host'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
pin=$1 name=$2 endpoint=$3 operation=$4
shift 4
api='127.0.0.1:7401'

[[ -f $base/owner && ! -L $base/owner ]] || die 'managed deployment not found on c1'
[[ -f $operator/session.json && ! -L $operator/session.json ]] || die 'operator session missing'
[[ -f $base/canaveral && -x $base/canaveral && ! -L $base/canaveral ]] || die 'managed CLI binary missing'

cli() {
  as_daemon "$base/canaveral" --output json --api "http://$api" \
    --session-file "$operator/session.json" "$@"
}

scratch=$(mktemp -d /tmp/.canaveral-lab-workload.XXXXXXXX)
trap 'rm -rf -- "${scratch:?}"' EXIT

api_code() {
  jq -Rrse 'split("\n") | map(fromjson? | objects | (.apiCode // .code) | strings) | last // empty'
}

# Runs cli. Returns 0 on success (stdout in $scratch/out), 2 on not_found, dies on other errors.
try_cli() {
  if cli "$@" > "$scratch/out" 2> "$scratch/err"; then
    return 0
  fi
  local code
  if code=$(api_code < "$scratch/err") && [[ $code == not_found ]]; then
    return 2
  fi
  die "unexpected CLI error: $(head -c 200 "$scratch/err" 2>/dev/null)"
}

uuid_re='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'

case "$operation" in
  create-org)
    [[ $# -ge 1 && $1 =~ $uuid_re ]] || die 'create-org requires a valid org UUID'
    org_id=$1
    if try_cli org show "$org_id"; then
      jq -cn --arg id "$org_id" '{status:"exists",organisationId:$id}'
    else
      cli org create "Phase 1 Lab" --id "$org_id" --self-owner > /dev/null ||
        die 'could not create organisation'
      jq -cn --arg id "$org_id" '{status:"created",organisationId:$id}'
    fi
    ;;
  create-project)
    [[ $# -ge 2 && $1 =~ $uuid_re && $2 =~ $uuid_re ]] ||
      die 'create-project requires org-id and project-id UUIDs'
    org_id=$1 project_id=$2
    account_id=$(as_daemon cat "$operator/account-id") ||
      die 'missing operator account ID'
    if try_cli project --organisation "$org_id" show "$project_id"; then
      jq -cn --arg id "$project_id" '{status:"exists",projectId:$id}'
    else
      cli project --organisation "$org_id" create "Phase 1 Lab" --id "$project_id" \
        --first-owner "$account_id" > /dev/null ||
        die 'could not create project'
      jq -cn --arg id "$project_id" '{status:"created",projectId:$id}'
    fi
    ;;
  create-vm)
    [[ $# -ge 4 && $1 =~ $uuid_re && $2 =~ $uuid_re &&
       $3 =~ $uuid_re && $4 =~ $uuid_re ]] ||
      die 'create-vm requires org-id, project-id, image-id and vm-id UUIDs'
    org_id=$1 project_id=$2 image_id=$3 vm_id=$4
    jq -cn --arg image "$image_id" '{
      "schemaVersion":1,"name":"phase1-lab-vm",
      "workload":{"kind":"vm","config":{
        "architecture":"aarch64",
        "resources":{"cpuMillicores":500,"memoryBytes":268435456,
          "diskBytes":268435456,"gpuMemoryBytes":0},
        "boot":{"platform":"linux","image":{"id":$image}},
        "volumes":[],"secrets":[]}}}' > "$scratch/spec.json"
    chown "$account" "$scratch/spec.json"
    if try_cli permanent --organisation "$org_id" --project "$project_id" vm show "$vm_id"; then
      jq -cn --arg id "$vm_id" '{status:"exists",vmId:$id}'
    else
      cli permanent --organisation "$org_id" --project "$project_id" \
        vm create "$vm_id" --spec "$scratch/spec.json" > /dev/null ||
        die 'could not create VM'
      jq -cn --arg id "$vm_id" '{status:"created",vmId:$id}'
    fi
    ;;
  show-org)
    [[ $# -ge 1 && $1 =~ $uuid_re ]] || die 'show-org requires a UUID'
    cli org show "$1"
    ;;
  show-project)
    [[ $# -ge 2 && $1 =~ $uuid_re && $2 =~ $uuid_re ]] ||
      die 'show-project requires org-id and project-id UUIDs'
    cli project --organisation "$1" show "$2"
    ;;
  show-vm)
    [[ $# -ge 3 && $1 =~ $uuid_re && $2 =~ $uuid_re && $3 =~ $uuid_re ]] ||
      die 'show-vm requires org-id, project-id and vm-id UUIDs'
    cli permanent --organisation "$1" --project "$2" vm show "$3"
    ;;
  list-vm-nodes)
    cli node list 2>/dev/null |
      jq -ce '{nodes:[.items // [] | .[] |
        select(.cluster.roles.host | type == "array" and contains(["vm"])) |
        {id,state:.cluster.state,roles:.cluster.roles}]}'
    ;;
  node-usage)
    [[ $# -ge 1 && $1 =~ $uuid_re ]] || die 'node-usage requires a node UUID'
    cli node usage "$1"
    ;;
  *) die "unknown workload operation: $operation" ;;
esac
