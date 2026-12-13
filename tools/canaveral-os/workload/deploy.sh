#!/usr/bin/env bash
# Run from private builder scratch containing node.pem and the CLI session.
set +x
set -euo pipefail
umask 077

app=${2-hello}
if [[ $# -lt 1 || $# -gt 2 || ( $1 != deploy && $1 != verify ) || ( $app != hello && $app != ntfy ) ]]; then
    printf 'Usage: CLI=/path/to/canaveral %s {deploy|verify} [hello|ntfy]\n' "${0##*/}" >&2
    exit 2
fi

fail() {
    printf '%s workload: %s\n' "$app" "$*" >&2
    exit 1
}

[[ -n ${CLI:-} ]] || fail 'set CLI to the Canaveral executable'
command -v -- "$CLI" >/dev/null 2>&1 || fail 'Canaveral CLI is unavailable'
command -v jq >/dev/null 2>&1 || fail 'jq is unavailable'
[[ -r node.pem && -r session ]] || fail 'node.pem and session must be readable in the working directory'

readonly api=https://10.0.2.15:8443
readonly org=10000000-0000-4000-8000-000000000001
readonly project=10000000-0000-4000-8000-000000000002
readonly service=10000000-0000-4000-8000-000000000003
readonly image=10000000-0000-4000-8000-000000000004
readonly -a cli=("$CLI" --api "$api" --ca-cert "$PWD/node.pem" --session-file "$PWD/session" --output json)
readonly -a service_scope=(permanent --organisation "$org" --project "$project" service)

cnv() {
    "${cli[@]}" "$@" 2>/dev/null
}

set_project_policy() {
    local url="$api/api/v1/organisations/$org/projects/$project/ephemeral-policy"
    local policy=$1 operation_id http_status

    # The CLI has no policy subcommand. Pass the session header on curl's
    # config stream so the bearer is absent from arguments and files.
    local -a request=(curl -q --silent --fail --max-time 30 --noproxy '*' --cacert "$PWD/node.pem" --config - "$url")
    session_header() {
        jq -er --arg origin "$api" '
            select(.origin == $origin) | .token |
            select(test("\\Acnv_session_[A-Za-z0-9_-]{43}\\z")) |
            "header = \"Authorization: Bearer " + . + "\""
        ' "$PWD/session" 2>/dev/null
    }

    session_header | "${request[@]}" 2>/dev/null |
        jq -e 'select(.imageSources | type == "array") | .imageSources = ["registry"]' \
            > "$policy" 2>/dev/null ||
        fail 'could not read project image policy'
    read -r operation_id < /proc/sys/kernel/random/uuid || fail 'could not generate policy operation ID'
    http_status=$(session_header | "${request[@]}" --request PUT \
        --header 'Content-Type: application/json' --header "Operation-Id: $operation_id" \
        --data-binary "@$policy" --output /dev/null --write-out '%{http_code}' 2>/dev/null) ||
        fail "could not set project image policy (HTTP ${http_status:-000})"
    [[ $http_status == 2[0-9][0-9] ]] || fail "could not set project image policy (HTTP $http_status)"
}

deploy() (
    local nodes node version attempt code
    command -v curl >/dev/null 2>&1 || fail 'curl is unavailable'
    nodes=$(cnv node list --limit 2) || fail "could not list nodes (CLI exit $?)"
    read -r node version < <(jq -er '
        select(.nextCursor == null and (.items | length) == 1) | .items[0] |
        select(.cluster.roles.control == true and .cluster.state == "active" and
               .inventory.platform == "linux" and .inventory.architecture == "aarch64") |
        [.id, .version] | @tsv
    ' <<< "$nodes" 2>/dev/null) || fail 'expected one active aarch64 Linux control node'
    [[ $node =~ ^[[:xdigit:]]{8}(-[[:xdigit:]]{4}){3}-[[:xdigit:]]{12}$ && $version =~ ^[0-9]+$ ]] ||
        fail 'invalid control node ID or version'

    inputs=$(mktemp -d "$PWD/.workload-deploy.XXXXXXXX") || fail 'could not create private input directory'
    trap 'rm -rf -- "${inputs:?}"' EXIT

    printf '%s\n' '{"control":true,"host":["container"]}' > "$inputs/roles.json"
    jq -n --arg org "$org" '{kind:"dedicated",organisationId:$org}' > "$inputs/tenancy.json"
    jq -n --arg app "$app" '
        {cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
        {permanent:($zero + {cpuMillicores:500,memoryBytes:134217728,
         diskBytes:(if $app == "ntfy" then 134217728 else 67108864 end)}),
         ephemeral:$zero,headroom:$zero,failoverReserve:null}
    ' > "$inputs/budgets.json"
    jq -n --arg image "$image" --arg app "$app" '
        {schemaVersion:1,name:$app,workload:{kind:"service",config:{
         architecture:"aarch64",replicas:1,containers:[{name:$app,image:{id:$image},
         resources:({cpuMillicores:250,gpuMemoryBytes:0} +
           (if $app == "ntfy" then {memoryBytes:134217728,diskBytes:134217728}
            else {memoryBytes:33554432,diskBytes:8388608} end)),
         ports:[{name:"http",port:8080}],healthCheck:{port:"http",intervalSeconds:5,
         timeoutSeconds:1,successThreshold:2,failureThreshold:1},
         restartPolicy:"never",volumes:[],secrets:[]}]}}}
    ' > "$inputs/service.json"

    cnv org create "$app-lab" --id "$org" --self-owner >/dev/null ||
        fail "could not create organisation (CLI exit $?)"
    cnv project --organisation "$org" create "$app" --id "$project" >/dev/null ||
        fail "could not create project (CLI exit $?)"
    set_project_policy "$inputs/policy.json"
    for attempt in 1 2 3; do
        version=$(cnv node show "$node" | jq -er .version) || fail 'could not read current node version'
        if cnv node update "$node" --version "$version" --roles-file "$inputs/roles.json" \
            --tenancy-file "$inputs/tenancy.json" --budgets-file "$inputs/budgets.json" >/dev/null; then
            break
        else
            code=$?
            [[ $code == 5 && $attempt -lt 3 ]] || fail "could not configure control node (CLI exit $code)"
        fi
    done
    cnv "${service_scope[@]}" create "$service" --spec "$inputs/service.json" >/dev/null ||
        fail "could not create $app service (CLI exit $?)"
)

wait_ready() {
    local deadline=$((SECONDS + 120)) status permit remaining previous=0
    if [[ $1 == verify ]]; then
        read -r previous < deploy.permit
        [[ $previous =~ ^[1-9][0-9]*$ ]] || fail 'missing original execution permit'
    fi
    while (( (remaining = deadline - SECONDS) > 0 )); do
        if status=$(timeout -k 1s "${remaining}s" "${cli[@]}" "${service_scope[@]}" show "$service" 2>/dev/null) &&
            permit=$(jq -er --arg id "$service" --arg org "$org" --arg project "$project" --arg image "$image" --arg app "$app" '
                select(.id == $id and .project.organisationId == $org and .project.projectId == $project and
                       .state == "desired" and .spec.name == $app and .spec.workload.kind == "service") |
                select(.spec.workload.config | .architecture == "aarch64" and .replicas == 1 and
                       (.containers | length) == 1 and .containers[0].name == $app and
                       .containers[0].image.id == $image) |
                .generation as $generation |
                .observed[] | select(.replica == 0 and .generation == $generation and .state == "ready") |
                .permitId' <<< "$status"); then
            if [[ $permit =~ ^[1-9][0-9]*$ && $permit != "$previous" ]]; then
                printf '%s\n' "$permit" > "$1.permit"
                printf '%s service %s ready on permit %s\n' "$app" "$service" "$permit"
                return
            fi
        fi
        sleep 2
    done
    fail "service $service did not report a fresh ready permit within 120s"
}

if [[ $1 == deploy ]]; then deploy; fi
wait_ready "$1"
