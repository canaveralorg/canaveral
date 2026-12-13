#!/bin/bash
# Sourced by deploy.sh in the private builder network namespace.
# shellcheck disable=SC2154
deploy_trio() {
    local n node version attempt code status deadline
    cnv org create trio-lab --id "$org" --self-owner >/dev/null
    cnv project --organisation "$org" create trio --id "$project" --first-owner "$publisher" >/dev/null
    set_project_policy "$PWD/policy.json"
    jq -n --arg org "$org" '{kind:"dedicated",organisationId:$org}' > tenancy.json
    # Each node has the budget for exactly one pair. This also prevents a
    # missing host from being hidden by two co-located replicas.
    jq -n '{cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
        {permanent:($zero + {cpuMillicores:600,memoryBytes:134217728,diskBytes:67108864}),
         ephemeral:$zero,headroom:$zero,failoverReserve:null}' > budgets.json
    for n in 1 2 3; do
        read -r node < "id$n"
        jq -n --argjson control "$([[ $n == 1 ]] && echo true || echo false)" \
            '{control:$control,host:(if $control then ["container","ingress"] else ["container"] end)}' > roles.json
        for attempt in 1 2 3 4 5; do
            version=$(cnv node show "$node" | jq -er .version)
            if cnv node update "$node" --version "$version" --roles-file "$PWD/roles.json" \
                --tenancy-file "$PWD/tenancy.json" --budgets-file "$PWD/budgets.json" >/dev/null; then
                break
            else
                code=$?
                [[ $code == 5 && $attempt -lt 5 ]] || fail "could not configure node $n"
            fi
        done
    done
    cp id1 deploy.node
    cnv ingress operator set-addresses "$(cat id1)" --address "$ingress_address" >/dev/null
    cnv ingress operator set-delegation --organisation "$org" --project "$project" --range 9000-9000 >/dev/null
    cnv "${ingress_scope[@]}" grant "$publisher" >/dev/null
    jq -n --arg image "$image" '
        [{name:"web",port:"http",number:8080},{name:"render",port:"render",number:8081}]
        | map({name,image:{id:$image},args:[.name],
             resources:{cpuMillicores:300,memoryBytes:67108864,diskBytes:33554432,gpuMemoryBytes:0},
             ports:[{name:.port,port:.number}],healthCheck:{port:.port,intervalSeconds:5,
             timeoutSeconds:2,successThreshold:1,failureThreshold:1},
             restartPolicy:"never",volumes:[],secrets:[]})
        | {schemaVersion:1,name:"trio",workload:{kind:"service",config:{
         architecture:"aarch64",replicas:3,containers:.}}}
    ' > service.json
    cnv "${service_scope[@]}" create "$service" --spec "$PWD/service.json" >/dev/null
    echo 'Requested three web and render pairs'
    deadline=$((SECONDS + 300))
    while (( SECONDS < deadline )); do
        if status=$(cnv "${service_scope[@]}" show "$service") &&
            jq -e --arg service "$service" --arg a "$(cat id1)" --arg b "$(cat id2)" --arg c "$(cat id3)" '
                .generation as $g | .id == $service and .state == "desired" and ($g > 0) and
                ([.observed[]? | select(.generation == $g and .state == "ready") | .replica] | sort == [0,1,2]) and
                ([.replicaSteps[]? | select(.remotePlacement.state == "placed")] |
                    (map(.replica) | sort == [0,1,2]) and
                    (map(.remotePlacement.nodeId) | unique == ([$a,$b,$c] | sort)))
            ' <<< "$status" >/dev/null; then
            echo 'Three ready replicas on three distinct nodes'
            return
        fi
        sleep 3
    done
    fail 'three distinct hosts did not report ready replicas'
}
