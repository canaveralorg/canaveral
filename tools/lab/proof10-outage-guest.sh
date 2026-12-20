#!/bin/bash
# Streamed to an owned phase1 VM host by tools/lab/proof10-outage.mjs. It
# only reads. `sleep-records` returns this boot's lab sleep rehearsal records
# (`canaveral::lab_sleep_evidence`) for one execution from the supervisor
# journal, each with its journal clocks. The `armed` record carries the
# deadline the watchdog enforces, which the placement `deadline` and `stop`
# records do not: they name the later grant deadline. A record with a missing
# or malformed field is counted, never returned. See
# docs/vm-dispatch.md#lab-sleep-rehearsal and tools/lab/cluster.md.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab proof10-outage: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
supervisor_unit=canaveral-supervisor.service
record_limit=20000
uuid_re='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'

endpoint_of() {
  case $1 in
    cvl-lab-h1) echo 198.18.124.5 ;;
    cvl-lab-h2) echo 198.18.124.6 ;;
    *) return 1 ;;
  esac
}

[[ $# -ge 4 && $1 =~ ^[0-9a-f]{64}$ && $2 =~ ^cvl-lab-h[12]$ && $3 == "$(endpoint_of "$2")" ]] ||
  die 'expected a build digest and a VM host slot with its mesh endpoint'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
if [[ $EUID != 0 ]]; then
  exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" proof10-outage-guest "$@"
fi
pin=$1 name=$2 operation=$4
shift 4

# Only a disposable lab guest whose managed deployment this build owns.
[[ -f /etc/canaveral-lab-guest && -f $base/owner && ! -L $base/owner ]] || die 'expected an owned managed lab deployment'
jq -e --arg pin "$pin" --arg name "$name" '.build_sha256 == $pin and .guest == $name' "$base/owner" >/dev/null ||
  die 'the deployment owner differs from this build and slot'

# This boot's lab sleep records for one execution. The journal names the
# boot without dashes; nanoseconds are CLOCK_BOOTTIME on the record's boot.
sleep_records() {
  local execution=$1 since=$2 boot
  [[ $execution =~ $uuid_re ]] || die 'invalid execution selector'
  [[ $since =~ ^[0-9]{10}$ ]] || die 'invalid journal lower bound'
  boot=$(cat /proc/sys/kernel/random/boot_id)
  [[ $boot =~ $uuid_re ]] || die 'could not read the guest boot'
  journalctl -b -u "$supervisor_unit" --since="@$since" -o json --no-pager |
    jq -sc --arg boot "$boot" --arg execution "$execution" --argjson limit "$record_limit" '
      def dec: type == "string" and test("^(0|[1-9][0-9]{0,19})$");
      def id: type == "string" and test("^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$");
      def valid: (.event | type == "string" and test("^(armed|refused|paused|empty|woke|failed)$")) and
        (.permit | dec) and (.boot | id) and (.boot_ns | . == null or dec) and (.deadline_ns | . == null or dec) and
        (.event != "armed" or ((.boot_ns | dec) and (.deadline_ns | dec))) and
        (.reason | . == null or (type == "string" and test("^[a-z_]{1,32}$"))) and (.monotonic_us | dec);
      [.[] | select(._BOOT_ID == ($boot | gsub("-"; ""))) | . as $entry |
        (.MESSAGE | strings | fromjson? | objects) as $line |
        select($line.target == "canaveral::lab_sleep_evidence") | ($line.fields | objects) as $fields |
        select($fields.execution == $execution) |
        $fields + {journal_boot:$boot, monotonic_us:$entry.__MONOTONIC_TIMESTAMP, realtime_us:$entry.__REALTIME_TIMESTAMP}] |
      map(select(valid) | {event, execution, permit, boot, boot_ns, deadline_ns, reason, journal_boot, monotonic_us,
        realtime_us}) as $valid |
      {boot:$boot, records:$valid[:$limit], rejected:(length - ($valid | length)), truncated:(($valid | length) > $limit)}'
}

case $operation in
  sleep-records)
    [[ $# == 2 ]] || die 'sleep-records takes an execution and a journal lower bound'
    sleep_records "$1" "$2"
    ;;
  *) die 'unknown proof 10 outage operation' ;;
esac
