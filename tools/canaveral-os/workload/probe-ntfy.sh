#!/usr/bin/env bash
# Run inside the lab workload's network namespace. Never log response bodies.
set -euo pipefail
set +x
stage=health
trap 'if (( $? != 0 )); then echo "ntfy probe failed at $stage" >&2; fi' EXIT

base=http://127.0.0.1:8080
curl_local() {
  curl -q --silent --fail --noproxy '*' --proxy '' \
    --connect-timeout 2 --max-time 4 "$@"
}

health=$(curl_local "$base/v1/health")
jq -e '.healthy == true' <<<"$health" >/dev/null 2>&1
stage=page
page=$(curl_local "$base/")
[[ ${page,,} == *'<html'* && ${page,,} == *ntfy* ]]

stage=publish
read -r nonce </proc/sys/kernel/random/uuid
topic="canaveral-lab-$nonce"
message="Canaveral lab probe $nonce"
published=$(curl_local --data-binary "$message" "$base/$topic")
jq -e --arg topic "$topic" --arg message "$message" '
  .event == "message" and .topic == $topic and .message == $message
  and (.id | type == "string" and length > 0)
' <<<"$published" >/dev/null 2>&1
id=$(jq -r '.id' <<<"$published")

# Bound the complete polling phase, including HTTP waits, to eight seconds.
stage=delivery
deadline=$((SECONDS + 8))
while (( (remaining = deadline - SECONDS) > 0 )); do
  if messages=$(curl_local --max-time "$remaining" "$base/$topic/json?poll=1"); then
    if jq -se --arg id "$id" --arg topic "$topic" --arg message "$message" '
      any(.[]; .event == "message" and .id == $id
        and .topic == $topic and .message == $message)
    ' <<<"$messages" >/dev/null 2>&1; then
      exit 0
    fi
  fi
  (( SECONDS < deadline )) && sleep 0.2
done
exit 1
