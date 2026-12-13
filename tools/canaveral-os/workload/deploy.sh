#!/usr/bin/env bash
# Run from private builder scratch containing node.pem and the CLI session.
set +x
set -euo pipefail
umask 077

app=${2-hello}
if [[ $# -lt 1 || $# -gt 2 || ( $1 != deploy && $1 != verify && $1 != withdraw ) || ( $app != hello && $app != ntfy && $app != postgres && $app != trio ) || ( $1 == withdraw && $app != ntfy && $app != postgres ) || ( $app == trio && $1 != deploy ) ]]; then
    printf 'Usage: CLI=/path/to/canaveral %s {deploy|verify} [hello|ntfy|postgres] | withdraw {ntfy|postgres} | deploy trio\n' "${0##*/}" >&2
    exit 2
fi

fail() {
    printf '%s workload: %s\n' "$app" "$*" >&2
    exit 1
}

[[ -n ${CLI:-} ]] || fail 'set CLI to the Canaveral executable'
command -v -- "$CLI" >/dev/null 2>&1 || fail 'Canaveral CLI is unavailable'
command -v jq >/dev/null 2>&1 || fail 'jq is unavailable'
command -v timeout >/dev/null 2>&1 || fail 'timeout is unavailable'
[[ -r node.pem && -r session ]] || fail 'node.pem and session must be readable in the working directory'

if [[ $app == trio ]]; then
    readonly api=https://192.168.76.11:8443 ingress_address=192.168.76.11
else
    readonly api=https://10.0.2.15:8443 ingress_address=192.168.76.2
fi
readonly org=10000000-0000-4000-8000-000000000001
readonly project=10000000-0000-4000-8000-000000000002
readonly service=10000000-0000-4000-8000-000000000003
readonly image=10000000-0000-4000-8000-000000000004
readonly route=10000000-0000-4000-8000-000000000005
readonly publisher=10000000-0000-4000-8000-000000000006
readonly -a cli=("$CLI" --api "$api" --ca-cert "$PWD/node.pem" --session-file "$PWD/session" --output json)
readonly -a service_scope=(permanent --organisation "$org" --project "$project" service)
readonly -a ingress_scope=(ingress project --organisation "$org" --project "$project")

errors=$(mktemp "$PWD/.workload-errors.XXXXXXXX") || fail 'could not create private diagnostics file'
trap 'rm -f -- "$errors"' EXIT

cnv() {
    local result code
    if result=$(timeout -k 1s "${CLI_TIMEOUT:-30}s" "${cli[@]}" "$@" 2> "$errors"); then
        printf '%s\n' "$result"
    else
        result=$?
        code=$(jq -r 'select(.code | type == "string") | .code | select(test("^[a-z][a-z0-9_]{0,95}$"))' "$errors" 2>/dev/null | head -c 96) || code=
        printf '%s workload: CLI exit %s, API code %s\n' "$app" "$result" "${code:-unavailable}" >&2
        return "$result"
    fi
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

    jq -n --arg app "$app" '{control:true,host:(["container"] + (if $app != "hello" then ["ingress"] else [] end))}' > "$inputs/roles.json"
    jq -n --arg org "$org" '{kind:"dedicated",organisationId:$org}' > "$inputs/tenancy.json"
    jq -n --arg app "$app" '
        {cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
        {permanent:($zero + {cpuMillicores:500,memoryBytes:134217728,
         diskBytes:(if $app != "hello" then 134217728 else 67108864 end)}),
         ephemeral:$zero,headroom:$zero,failoverReserve:null}
    ' > "$inputs/budgets.json"
    if [[ $app == postgres ]]; then
        # The real plan requires a volume. In this disposable lab the executor
        # supplies that exact disk directly, outside the managed volume API.
        local volume
        read -r volume < disk/data.uuid
        "$POSTGRES_PLAN" "$org" "$project" "$image" "$volume" |
            jq -e --arg disk "$volume" '
              select(.workload.config.containers[0].volumes == [{id:$disk}]) |
              .workload.config.containers[0].volumes = []' > "$inputs/service.json"
    else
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
    fi

    cnv org create "$app-lab" --id "$org" --self-owner >/dev/null ||
        fail "could not create organisation (CLI exit $?)"
    local -a owner=()
    if [[ $app == ntfy || $app == postgres ]]; then owner=(--first-owner "$publisher"); fi
    cnv project --organisation "$org" create "$app" --id "$project" "${owner[@]}" >/dev/null ||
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
    if [[ $app == ntfy || $app == postgres ]]; then
        cnv ingress operator set-addresses "$node" --address "$ingress_address" >/dev/null || fail 'could not allow ingress address'
        cnv ingress operator set-delegation --organisation "$org" --project "$project" --range 9000-9000 >/dev/null || fail 'could not delegate ingress port'
        cnv "${ingress_scope[@]}" grant "$publisher" >/dev/null || fail 'could not grant owner publication permission'
        printf '%s\n' "$node" > deploy.node
    fi
    cnv "${service_scope[@]}" create "$service" --spec "$inputs/service.json" >/dev/null ||
        fail "could not create $app service (CLI exit $?)"
)

publication_status() {
    cnv "${ingress_scope[@]}" show "$route"
}

wait_publication() {
    local wanted=$1 claim=$2 deadline=$((SECONDS + 120)) remaining status='{}'
    while (( (remaining = deadline - SECONDS) > 0 )); do
        if status=$(CLI_TIMEOUT=$remaining publication_status) &&
            jq -e --arg route "$route" --arg state "$wanted" --argjson claim "$claim" '
                .routeId == $route and .state == $state and
                (if $state == "inert" then true else .port == 9000 and .claimGeneration == $claim end)
            ' <<< "$status" >/dev/null; then
            printf '%s route %s %s (claim %s)\n' "$app" "$route" "$wanted" "$claim"
            return
        fi
        sleep 2
    done
    # Emit only bounded enum values, never an unfiltered API reply.
    jq -r '[.state,.reason] | map(select(type == "string" and test("^[a-z_]{1,96}$"))) | join(" ")' <<< "$status" >&2 || true
    fail "route $route did not become $wanted within 120s"
}

publish_app() (
    local inputs generation claim node status
    inputs=$(mktemp -d "$PWD/.workload-ingress.XXXXXXXX") || fail 'could not create ingress inputs'
    trap 'rm -rf -- "${inputs:?}"' EXIT
    read -r node < deploy.node
    jq -n --arg service "$service" --arg name "$app-tcp" --arg app "$app" '{schemaVersion:1,name:$name,workload:{kind:"route",config:{
        listener:{kind:"tcp",port:9000},backend:{kind:"service",serviceId:$service,port:(if $app == "postgres" then "postgres" else "http" end)},audience:"public"}}}' > "$inputs/route.json"
    generation=$(cnv permanent --organisation "$org" --project "$project" route create "$route" --spec "$inputs/route.json" | jq -er '.generation') || fail 'could not create TCP route'
    cnv "${ingress_scope[@]}" publish "$route" --generation "$generation" --bind "$node@$ingress_address" >/dev/null || fail 'could not publish TCP route'
    status=$(publication_status) || fail 'could not read published claim'
    claim=$(jq -er '.claimGeneration | select(type == "number" and . > 0)' <<< "$status") || fail 'missing publication claim generation'
    printf '%s\n' "$claim" > deploy.claim
    wait_publication serving "$claim"
)

wait_ready() {
    local budget=120 status='{}' permit remaining previous=0
    if [[ $app == postgres ]]; then budget=300; fi
    local deadline=$((SECONDS + budget))
    if [[ $1 == verify ]]; then
        read -r previous < deploy.permit || fail 'missing original execution permit'
        [[ $previous =~ ^[1-9][0-9]*$ ]] || fail 'missing original execution permit'
    fi
    while (( (remaining = deadline - SECONDS) > 0 )); do
        if status=$(CLI_TIMEOUT=$remaining cnv "${service_scope[@]}" show "$service") &&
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
    jq -r '[.observed[]? | .state] | unique | .[:8] | map(select(type == "string" and test("^[a-z_]{1,96}$"))) | join(" ")' <<< "$status" >&2 || true
    fail "service $service did not report a fresh ready permit within ${budget}s"
}

if [[ $app == trio ]]; then
    # shellcheck source=tools/canaveral-os/workload/trio/place.sh
    source "$(dirname "$0")/trio/place.sh"
    deploy_trio
    publish_app
    exit 0
fi
if [[ $1 == withdraw ]]; then
    read -r original < deploy.claim || fail 'missing original publication claim'
    [[ $original =~ ^[1-9][0-9]*$ ]] || fail 'invalid original publication claim'
    status=$(publication_status) || fail 'could not read publication for withdrawal'
    if [[ $(jq -r '.state' <<< "$status") == inert ]]; then exit 0; fi
    claim=$(jq -er '.claimGeneration | select(type == "number" and . > 0)' <<< "$status") || fail 'missing claim generation for withdrawal'
    [[ $claim == "$original" ]] || fail 'publication claim changed before withdrawal'
    cnv "${ingress_scope[@]}" withdraw "$route" --generation "$claim" >/dev/null || fail 'could not withdraw publication'
    wait_publication inert "$claim"
    exit 0
fi
if [[ $1 == deploy ]]; then deploy; fi
wait_ready "$1"
if [[ $app == ntfy || $app == postgres ]]; then
    if [[ $1 == deploy ]]; then
        publish_app
    else
        read -r claim < deploy.claim || fail 'missing original publication claim'
        [[ $claim =~ ^[1-9][0-9]*$ ]] || fail 'invalid original publication claim'
        wait_publication serving "$claim"
    fi
fi
