#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/proof7-split.mjs. Every
# operation only reads. `status` reads a voter's local control status, with
# lossPins, between two samples of the guest realtime. It refuses a clock that
# went backwards and reports the later sample, so the Mac measures a report's
# age at the end of the read. `promises` reads this boot's
# reserved_promise_signed records on a voter, and `continuations` this boot's
# supervisor continuation records on a host, for one workload. A record with
# a missing or malformed field is counted, never returned. See
# docs/vm-dispatch.md#continuation-evidence and tools/lab/cluster.md.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab proof7-split: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
account=canaveral-core
unit=canaveral-core.service
supervisor_unit=canaveral-supervisor.service
daemon=/usr/lib/canaveral-core/canaverald
record_limit=20000
uuid_re='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'

endpoint_of() {
  case $1 in
    cvl-lab-c1) echo 198.18.124.1 ;;
    cvl-lab-c2) echo 198.18.124.2 ;;
    cvl-lab-h1) echo 198.18.124.5 ;;
    cvl-lab-h2) echo 198.18.124.6 ;;
    *) return 1 ;;
  esac
}

[[ $# -ge 4 && $1 =~ ^[0-9a-f]{64}$ && $2 =~ ^cvl-lab-(c[12]|h[12])$ && $3 == "$(endpoint_of "$2")" ]] ||
  die 'expected a build digest and a proof 7 slot with its mesh endpoint'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
if [[ $EUID != 0 ]]; then
  exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" proof7-split-guest "$@"
fi
pin=$1 name=$2 operation=$4
shift 4

# Only a disposable lab guest whose managed deployment this build owns.
[[ -f /etc/canaveral-lab-guest && -f $base/owner && ! -L $base/owner ]] || die 'expected an owned managed lab deployment'
jq -e --arg pin "$pin" --arg name "$name" '.build_sha256 == $pin and .guest == $name' "$base/owner" >/dev/null ||
  die 'the deployment owner differs from this build and slot'

# A daemon report can change during the command. Test its age at the end of
# the read, including the time spent reading it, and reject a clock rollback.
local_status() {
  local before realtime service boot status='{}'
  before=$(date +%s%N)
  [[ $before =~ ^[1-9][0-9]{18}$ ]] || die 'could not read the guest realtime'
  boot=$(cat /proc/sys/kernel/random/boot_id)
  service=$(systemctl is-active "$unit" 2>/dev/null) || true
  if [[ $service == active ]]; then
    [[ -f $daemon && -x $daemon && ! -L $daemon ]] || die 'managed daemon binary missing'
    status=$(runuser -u "$account" -- "$daemon" --output json status --local --system) ||
      die 'could not read the local control status'
  fi
  realtime=$(date +%s%N)
  [[ $realtime =~ ^[1-9][0-9]{18}$ ]] || die 'could not read the guest realtime'
  [[ $realtime < $before ]] && die 'the guest realtime went backwards during a status read'
  jq -ce --arg service "$service" --arg boot "$boot" --arg realtime "$realtime" \
    'objects | . + {service_state:$service, boot_id:$boot, sampled_realtime_ns:$realtime}' <<< "$status" ||
    die 'could not read the local control status'
}

# This boot's records of one target and event for one workload, each with
# its journal clocks. The journal names the boot without dashes.
records() {
  local service=$1 target=$2 event=$3 workload=$4 since=$5 shape=$6 boot
  [[ $workload =~ $uuid_re ]] || die 'invalid workload selector'
  [[ $since =~ ^[0-9]{10}$ ]] || die 'invalid journal lower bound'
  boot=$(cat /proc/sys/kernel/random/boot_id)
  [[ $boot =~ $uuid_re ]] || die 'could not read the guest boot'
  journalctl -b -u "$service" --since="@$since" -o json --no-pager |
    jq -sc --arg boot "$boot" --arg target "$target" --arg event "$event" --arg workload "$workload" \
      --arg shape "$shape" --argjson limit "$record_limit" '
      def dec: type == "string" and test("^(0|[1-9][0-9]{0,19})$");
      def id: type == "string" and test("^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$");
      def placed: (.installation | id) and (.host | id) and (.workload | id) and (.execution | id) and
        (.epoch | dec) and (.incarnation | dec) and (.generation | dec) and (.supervisor | dec) and
        (.challenge | dec) and (.sent_ns | dec) and (.duration_ns | dec) and (.deadline_ns | dec) and
        (.monotonic_us | dec);
      def common: {installation, host, workload, execution, epoch, incarnation, generation, supervisor, challenge,
        sent_ns, duration_ns, deadline_ns, journal_boot, monotonic_us, realtime_us};
      def promise: placed and (.issuer | id) and (.host_boot | id) and
        (.list | type == "number" and . >= 0 and . <= 255 and floor == .) and
        (.activation_index | dec) and (.activation_term | dec) and (.activation_leader | id) and
        (.boot | . == null or id) and (.boot_ns | . == null or dec) and ((.boot == null) == (.boot_ns == null));
      def continuation: placed and (.boot | id) and (.permit | dec) and (.due_ns | dec) and
        (.issuers | type == "string" and test("^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}(,[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12})*$")) and
        (.installed_ns | . == null or dec);
      [.[] | select(._BOOT_ID == ($boot | gsub("-"; ""))) | . as $entry |
        (.MESSAGE | strings | fromjson? | objects) as $line |
        select($line.target == $target) | ($line.fields | objects) as $fields |
        select($fields.event == $event and $fields.workload == $workload) |
        $fields + {journal_boot:$boot, monotonic_us:$entry.__MONOTONIC_TIMESTAMP, realtime_us:$entry.__REALTIME_TIMESTAMP}] |
      (if $shape == "promise" then map(select(promise) | common + {issuer, host_boot, list, activation_index,
          activation_term, activation_leader, boot, boot_ns})
       else map(select(continuation) | common + {boot, permit, due_ns, issuers, installed_ns}) end) as $valid |
      {boot:$boot, records:$valid[:$limit], rejected:(length - ($valid | length)), truncated:(($valid | length) > $limit)}'
}

case $operation in
  status)
    [[ $# == 0 ]] || die 'status takes no arguments'
    [[ $name == cvl-lab-c[12] ]] || die 'status applies only to a control voter'
    local_status
    ;;
  promises)
    [[ $# == 2 ]] || die 'promises takes a workload and a journal lower bound'
    [[ $name == cvl-lab-c[12] ]] || die 'promise records exist only on a control voter'
    records "$unit" canaveral::vm_promise_evidence reserved_promise_signed "$1" "$2" promise
    ;;
  continuations)
    [[ $# == 2 ]] || die 'continuations takes a workload and a journal lower bound'
    [[ $name == cvl-lab-h[12] ]] || die 'continuation records exist only on a VM host'
    records "$supervisor_unit" canaveral::vm_placement_evidence continuation "$1" "$2" continuation
    ;;
  *) die 'unknown proof 7 split operation' ;;
esac
