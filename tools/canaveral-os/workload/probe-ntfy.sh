#!/bin/bash
# Client side of the private Ethernet link, outside QEMU and the workload.
set -euo pipefail
set +x
umask 077
[[ $# == 1 && ( $1 == deploy || $1 == verify || $1 == withdrawn ) ]] || exit 2
stage=network
trap 'if (( $? != 0 )); then echo "ntfy probe failed at $stage" >&2; fi' EXIT
base=http://192.168.76.2:9000
curl_lan() {
    curl -q --silent --fail --noproxy '*' --interface 192.168.76.1 \
        --connect-timeout 2 --max-time 4 "$@"
}
if [[ $1 == withdrawn ]]; then
    # A non-2xx response or a timeout is not proof of listener removal.
    stage=withdrawal
    if diagnostic=$(LC_ALL=C socat -T 3 - TCP4:192.168.76.2:9000,bind=192.168.76.1,connect-timeout=3 </dev/null 2>&1); then
        exit 1
    fi
    [[ $diagnostic == *"Connection refused"* ]] || exit 1
    echo 'LAN listener refused a new connection after withdrawal'
    exit 0
fi

stage=health
# A serving claim can briefly precede the listener becoming reachable.
# Retry the read only. The publish below is always a single request.
deadline=$((SECONDS + 20))
until curl_lan "$base/v1/health" | jq -e '.healthy == true' >/dev/null; do
    (( SECONDS < deadline )) || exit 1
    sleep 0.5
done
stage=page
page=$(curl_lan "$base/")
grep -qi '<html' <<< "$page"
grep -qi 'ntfy' <<< "$page"

check_delivery() {
    local receipt=$1 topic deadline remaining messages
    topic=$(jq -er '.topic | select(test("^canaveral-lab-[0-9a-f-]{36}$"))' "$receipt")
    deadline=$((SECONDS + 10))
    while (( (remaining = deadline - SECONDS) > 0 )); do
        if messages=$(curl_lan --max-time "$remaining" "$base/$topic/json?poll=1&since=all") &&
           jq -se --slurpfile receipt "$receipt" '
               any(.[]; .event == "message" and .id == $receipt[0].id and
                   .topic == $receipt[0].topic and .message == $receipt[0].message)
           ' <<< "$messages" >/dev/null 2>&1; then
            return 0
        fi
        sleep 0.2
    done
    return 1
}

if [[ $1 == verify ]]; then
    stage=recovery
    check_delivery deploy.receipt
    echo 'Recovered the original notification ID, topic and body over the LAN before publishing'
fi
stage=publish
read -r nonce </proc/sys/kernel/random/uuid
topic="canaveral-lab-$nonce"
message="Canaveral lab probe $nonce"
curl_lan --data-binary "$message" "$base/$topic" |
    jq -ce --arg topic "$topic" --arg message "$message" '
        select(.event == "message" and .topic == $topic and .message == $message and
               (.id | type == "string" and length > 0)) | {id, topic, message}
    ' > "$1.receipt"
stage=delivery
check_delivery "$1.receipt"
