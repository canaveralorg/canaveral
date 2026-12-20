#!/bin/bash
# Streamed to an owned phase1 guest by tools/lab/loss-clock-measure.mjs. See
# docs/lab.md#lab-loss-clock-measurement. Read-only: it checks the slot,
# reads the daemon identity and then, as an unprivileged user, answers clock
# sample requests on stdin until EOF, q or the end of its lifetime. It
# changes no file, unit, clock setting or process other than its own.
# shellcheck disable=SC2016 # jq and the sampler expand their own variables.
set -euo pipefail
export LC_ALL=C
umask 077

owner=/opt/canaveral-lab-managed/owner
marker=/etc/canaveral-lab-guest
state=/var/lib/canaveral-core
account=canaveral-core
sampler_user=nobody
proc=/proc
sys=/sys
adjtimex=/usr/sbin/adjtimex
ps=/usr/bin/ps
# The loss detector's five-second silence interval.
timer_ms=5000
max_seconds=14400

die() { printf 'lab loss-clock: %s\n' "$1" >&2; exit 1; }

verify_owner() {
  local pin=$1 name=$2 address=$3
  [[ -f $marker && -f $owner && ! -L $owner ]] ||
    die 'expected a managed, provisioned phase1 lab guest'
  jq -e --arg pin "$pin" --arg name "$name" --arg address "$address" \
    '.build_sha256 == $pin and .guest == $name and .address == $address' "$owner" >/dev/null ||
    die 'the guest is not the deployed slot, address or build'
}

# Control slots hold the replica identity; host-only slots hold enrolment.
identity() {
  local name=$1
  if [[ $name == cvl-lab-c* ]]; then
    runuser -u "$account" -- jq -ce '{installation_id:.installationId, node_id:.nodeId}' "$state/identity.json"
  else
    runuser -u "$account" -- jq -ce '{installation_id, node_id}' "$state/node-enrolment.json"
  fi || die 'cannot read the daemon identity'
}

# One JSON line per request. "s N" reads boot ID, CLOCK_MONOTONIC (ns),
# /proc/uptime (CLOCK_BOOTTIME, cs), CLOCK_MONOTONIC again, the wall clock
# and steal ticks, and returns the timer events since the last reply. "d"
# returns the clock discipline. The timer loop measures how far a
# userspace timer of the loss detector's period strays on this guest.
sampler='
const { readFileSync } = require("node:fs");
const { execFileSync } = require("node:child_process");
const readline = require("node:readline");
const [proc, sys, adjtimex, ps, timerMs, lifetime, context] = process.argv.slice(1);
const read = path => readFileSync(path, "utf8");
const bootId = () => read(proc + "/sys/kernel/random/boot_id").trim();
const reply = value => process.stdout.write(JSON.stringify(value) + "\n");
const known = new Set(["systemd-timesyn", "systemd-timesyncd", "chronyd", "chrony", "ntpd", "ntpsec",
  "openntpd", "ptp4l", "phc2sys", "timemaster", "ts2phc"]);
function discipline() {
  const options = { encoding: "utf8", env: { LC_ALL: "C" }, timeout: 2000 };
  const settings = execFileSync(adjtimex, ["--print"], options);
  const field = name => {
    const match = new RegExp("^[ \\t]*" + name + ":[ \\t]+(-?\\d+)[ \\t]*$", "m").exec(settings);
    return match ? Number(match[1]) : null;
  };
  const names = execFileSync(ps, ["-e", "-o", "comm="], options).trim().split(/\s+/);
  const time_daemons = [...new Set(names.filter(name => known.has(name))
    .map(name => name === "systemd-timesyn" ? "systemd-timesyncd" : name))].sort();
  return { tick_us: field("tick"), frequency_scaled_ppm: field("frequency"), status: field("status"),
    time_daemons };
}
const timers = [];
let dropped = 0;
const arm = () => {
  const start = process.hrtime.bigint();
  setTimeout(() => {
    const end = process.hrtime.bigint();
    if (timers.length < 64) timers.push([String(start), String(end)]);
    else dropped += 1;
    arm();
  }, Number(timerMs));
};
setTimeout(() => process.exit(0), Number(lifetime) * 1000);
reply({ kind: "hello", ...JSON.parse(context), boot_id: bootId(), timer_ms: Number(timerMs),
  clocksource: read(sys + "/devices/system/clocksource/clocksource0/current_clocksource").trim(),
  discipline: discipline() });
arm();
const lines = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
lines.on("line", line => {
  const request = /^s ([1-9][0-9]{0,8})$/.exec(line);
  if (request) {
    const boot = bootId();
    const monotonic = process.hrtime.bigint();
    const uptime = /^(\d+)\.(\d{2}) /.exec(read(proc + "/uptime"));
    const after = process.hrtime.bigint();
    const realtime = BigInt(Date.now()) * 1000000n;
    const steal = /^cpu +(?:\d+ +){7}(\d+)/.exec(read(proc + "/stat"));
    if (!uptime) process.exit(3);
    reply({ seq: Number(request[1]), boot, monotonic_ns: String(monotonic),
      boottime_ns: String(BigInt(uptime[1] + uptime[2]) * 10000000n), monotonic_after_ns: String(after),
      realtime_ns: String(realtime), steal_ticks: steal ? steal[1] : null, timers: timers.splice(0),
      timers_dropped: dropped });
  } else if (line === "d") reply({ kind: "discipline", discipline: discipline() });
  else if (line === "q") process.exit(0);
  else process.exit(2);
});
lines.on("close", () => process.exit(0));
'

sample() {
  local pin=$1 name=$2 address=$3 seconds=$4 id context node_bin
  verify_owner "$pin" "$name" "$address"
  id=$(identity "$name")
  context=$(jq -cn --arg guest "$name" --argjson identity "$id" '{guest:$guest, identity:$identity}') ||
    die 'invalid daemon identity'
  node_bin=$(command -v node) || die 'node is not installed'
  # The sampler outlives the run by the hello and closing margins only.
  exec runuser -u "$sampler_user" -- "$node_bin" -e "$sampler" \
    "$proc" "$sys" "$adjtimex" "$ps" "$timer_ms" "$((seconds + 300))" "$context"
}

loss_clock_main() {
  local pin=$1 name=$2 address=$3 seconds=$4
  [[ $pin =~ ^[0-9a-f]{64}$ && $name =~ ^cvl-lab-(c[1-4]|h[12])$ ]] || die 'expected a build digest and phase1 slot'
  [[ $address =~ ^192\.168\.104\.[0-9]{1,3}$ ]] || die 'expected the management address'
  [[ $seconds =~ ^[1-9][0-9]{0,4}$ && $seconds -le $max_seconds ]] || die 'expected a bounded duration'
  sample "$pin" "$name" "$address" "$seconds"
}

# Streamed with bash -c: elevate once to read the owner record and identity.
# Sourcing the file permits offline tests of its functions.
if [[ -z ${BASH_SOURCE[0]:-} ]]; then
  if [[ ${1:-} == --privileged && $EUID == 0 ]]; then
    shift
    [[ $(uname -s) == Linux && -d /run/systemd/system ]] || die 'expected a systemd Linux guest'
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    [[ $# == 4 ]] || die 'usage: loss-clock-guest PIN GUEST ADDRESS SECONDS'
    loss_clock_main "$@"
  else
    exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" loss-clock-guest --privileged "$@"
  fi
fi
