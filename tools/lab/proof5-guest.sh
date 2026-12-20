#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/proof5.mjs. It changes
# nothing in the guest except through `write`, which creates one marker
# organisation through c1's own operator session; the session never leaves
# the guest. `raft-events` reads this boot's lab Raft fault events from the
# daemon journal. `status` reads the daemon's local status with the guest
# realtime sampled before it, so the Mac can tell a report made after an
# earlier sample. See tools/lab/cluster.md.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab proof5: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
state=/var/lib/canaveral-core
operator="$state/lab-operator"
account=canaveral-core
unit=canaveral-core.service
daemon=/usr/lib/canaveral-core/canaverald
event_limit=50000

[[ $# -ge 4 && $1 =~ ^[0-9a-f]{64}$ && $2 =~ ^cnv-lab-c[1-4]$ && $3 == "198.18.124.${2#cnv-lab-c}" ]] ||
  die 'expected a build digest and a phase1 control slot'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
if [[ $EUID != 0 ]]; then
  exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" proof5-guest "$@"
fi
pin=$1 name=$2 operation=$4
shift 4

# Only a disposable lab guest whose managed deployment this build owns.
[[ -f /etc/canaveral-lab-guest && -f $base/owner && ! -L $base/owner ]] || die 'expected an owned managed lab deployment'
jq -e --arg pin "$pin" --arg name "$name" '.build_sha256 == $pin and .guest == $name' "$base/owner" >/dev/null ||
  die 'the deployment owner differs from this build and slot'

raft_events() {
  local since=$1 boot
  [[ $since =~ ^[0-9]{10}$ ]] || die 'invalid journal lower bound'
  boot=$(cat /proc/sys/kernel/random/boot_id)
  journalctl -b -u "$unit" --since="@$since" -o json --no-pager |
    jq -sc --arg boot "$boot" --argjson limit "$event_limit" '
      def text: select(type == "string" and test("^[A-Za-z0-9_-]{1,64}$"));
      def id: select(type == "string" and test("^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$"));
      [.[] | select(._BOOT_ID == ($boot | gsub("-"; ""))) | . as $entry |
        (.MESSAGE | strings | fromjson? | objects | .fields | objects) as $fields |
        select($fields.message | IN("lab dropped outbound Raft request", "lab sent permitted Raft frame",
          "lab received a Raft AppendEntries suffix reply")) |
        {message: $fields.message,
         cut: ($fields.cut | if . == null then null else select(type == "string" and test("^[0-9a-f]{32}$")) end),
         local: ($fields.local | id), peer: ($fields.peer | id),
         frame_class: ($fields.frame_class | if . == null then null else text end),
         frame_type: ($fields.frame_type | if . == null then null else text end),
         monotonic_us: ($entry.__MONOTONIC_TIMESTAMP | select(type == "string" and test("^[0-9]{1,20}$")))}] |
      {boot: $boot, truncated: (length > $limit), events: .[:$limit]}'
}

# The guest realtime is read first: any report the daemon wrote in a later
# second was written after this sample.
local_status() {
  local realtime service boot
  realtime=$(date +%s%N)
  [[ $realtime =~ ^[1-9][0-9]{9,19}$ ]] || die 'could not read the guest realtime'
  boot=$(cat /proc/sys/kernel/random/boot_id)
  service=$(systemctl is-active "$unit" 2>/dev/null) || true
  if [[ $service != active ]]; then
    jq -cn --arg service "$service" --arg boot "$boot" --arg realtime "$realtime" \
      '{service_state:$service, boot_id:$boot, sampled_realtime_ns:$realtime}'
    return
  fi
  [[ -f $daemon && -x $daemon && ! -L $daemon ]] || die 'managed daemon binary missing'
  runuser -u "$account" -- "$daemon" --output json status --local --system |
    jq -ce --arg service "$service" --arg boot "$boot" --arg realtime "$realtime" \
      'objects | . + {service_state:$service, boot_id:$boot, sampled_realtime_ns:$realtime}' ||
    die 'could not read the local control status'
}

api_code() {
  jq -Rrse 'split("\n") | map(fromjson? | objects | (.apiCode // .code) | strings) | last // empty'
}

marker_write() (
  local id=$1 scratch code
  [[ $name == cnv-lab-c1 ]] || die 'the operator session is on cnv-lab-c1 only'
  [[ $id =~ ^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$ ]] || die 'invalid marker organisation ID'
  [[ -f $operator/session.json && ! -L $operator/session.json ]] || die 'operator session missing'
  [[ -f $base/canaveral && -x $base/canaveral && ! -L $base/canaveral ]] || die 'managed CLI binary missing'
  cli() {
    runuser -u "$account" -- "$base/canaveral" --output json --api 'http://127.0.0.1:7401' \
      --session-file "$operator/session.json" "$@"
  }
  scratch=$(mktemp -d /tmp/.canaveral-lab-proof5.XXXXXXXX)
  trap 'rm -rf -- "${scratch:?}"' EXIT
  if cli org create 'Phase 1 proof 5 write' --id "$id" --self-owner > "$scratch/out" 2> "$scratch/err"; then
    jq -cn --arg id "$id" '{status:"created", id:$id}'
    return
  fi
  code=$(api_code < "$scratch/err") || code=
  case $code in
    control_leader_required)
      jq -Rsc --arg id "$id" 'split("\n") | map(fromjson? | objects | select(.code == "control_leader_required") |
        .leader | strings) | {status:"not_leader", id:$id, leader:(last // null)}' < "$scratch/err"
      ;;
    outcome_unknown|network_error|unavailable)
      # The ID is fresh, so its existence shows that this write committed.
      if cli org show "$id" >/dev/null 2>&1; then
        jq -cn --arg id "$id" '{status:"created", id:$id, uncertain_response:true}'
      else
        jq -cn --arg id "$id" --arg code "$code" '{status:"unknown", id:$id, code:$code}'
      fi
      ;;
    *) die "the marker write was refused (${code:-no error code})" ;;
  esac
)

case $operation in
  raft-events) [[ $# == 1 ]] || die 'raft-events takes a journal lower bound'; raft_events "$1" ;;
  status) [[ $# == 0 ]] || die 'status takes no arguments'; local_status ;;
  write) [[ $# == 1 ]] || die 'write takes one marker organisation ID'; marker_write "$1" ;;
  *) die 'unknown proof 5 operation' ;;
esac
