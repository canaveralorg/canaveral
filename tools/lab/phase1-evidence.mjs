const rounds = 5;
const bootQuantum = 10_000_000n;
const ratePpm = 2000n;
const defaultTickUs = 10_000;
const maxScaledFrequency = 500 * 65_536;
const million = 1_000_000n;
const min = (a, b) => a < b ? a : b;
const max = (a, b) => a > b ? a : b;
const abs = n => max(n, -n);
const decimalNs = n => typeof n === 'string' && /^(?:0|[1-9]\d{0,19})$/.test(n);
const roundedUp = (n, d) => (n + d - 1n) / d;

function requireClock(ok, why) {
  if (!ok) throw new Error('Invalid phase 1 clock evidence: ' + why);
}

// Stamp immediately before each request and when its reply is dispatched.
// A slower round cannot improve the chosen bracket, but its boot ID still counts.
export function phase1ClockCapture(boot, now = process.hrtime.bigint) {
  requireClock(typeof boot === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(boot), 'missing guest boot ID');
  let sent;
  let tightest;
  let remaining = rounds;
  return {
    request(send) {
      requireClock(remaining > 0 && sent === undefined, 'unexpected clock request');
      sent = now();
      send();
    },
    receive(sample) {
      const received = now();
      requireClock(sent !== undefined && received >= sent, 'unexpected clock reply');
      requireClock(sample?.boot === boot, 'guest boot ID changed');
      const { boottime_ns, monotonic_ns, monotonic_after_ns, realtime_ns, discipline } = sample;
      requireClock(Array.isArray(discipline?.time_daemons) &&
        discipline.time_daemons.every(daemon => daemon === 'systemd-timesyncd'), 'unsupported guest time daemon');
      requireClock(discipline.tick_us === defaultTickUs, 'non-default guest clock tick');
      requireClock(Number.isInteger(discipline.frequency_scaled_ppm) &&
        Math.abs(discipline.frequency_scaled_ppm) <= maxScaledFrequency, 'guest clock frequency exceeds 500 ppm');
      requireClock([boottime_ns, monotonic_ns, monotonic_after_ns, realtime_ns].every(decimalNs), 'malformed sample');
      const boottime = BigInt(boottime_ns);
      requireClock(boottime % bootQuantum === 0n && BigInt(monotonic_after_ns) >= BigInt(monotonic_ns), 'malformed clock bracket');
      if (!tightest || received - sent < BigInt(tightest.round_trip_ns)) {
        const earliest = sent - boottime - bootQuantum;
        const latest = received - boottime;
        tightest = {
          boot, boottime_ns, monotonic_ns, monotonic_after_ns, realtime_ns, discipline,
          mac_sent_ns: String(sent), mac_received_ns: String(received), round_trip_ns: String(received - sent),
          offset_ns: String(earliest + (latest - earliest) / 2n),
          uncertainty_ns: String(roundedUp(latest - earliest, 2n)),
        };
      }
      sent = undefined;
      return --remaining === 0 ? tightest : undefined;
    },
  };
}

function intersect(a, b) {
  return { earliest: max(a.earliest, b.earliest), latest: min(a.latest, b.latest) };
}

function project(anchor, timestamp, clock) {
  const base = BigInt(anchor[clock]);
  const quantum = clock === 'boottime_ns' ? bootQuantum : 0n;
  const elapsed = timestamp - base;
  const drift = roundedUp(max(abs(elapsed), abs(elapsed - quantum)) * ratePpm, million);
  return {
    earliest: BigInt(anchor.mac_sent_ns) + elapsed - quantum - drift,
    latest: BigInt(anchor.mac_received_ns) + elapsed + drift,
  };
}

function bootMinusMonotonic(anchor) {
  const boot = BigInt(anchor.boottime_ns);
  return { earliest: boot - BigInt(anchor.monotonic_after_ns), latest: boot + bootQuantum - BigInt(anchor.monotonic_ns) };
}

function checkClockAnchors(before, after) {
  requireClock(before.boot === after.boot, 'guest boot ID changed');
  requireClock(BigInt(before.mac_received_ns) <= BigInt(after.mac_sent_ns), 'reversed Mac samples');
  const sleep = intersect(bootMinusMonotonic(before), bootMinusMonotonic(after));
  requireClock(sleep.earliest <= sleep.latest, 'guest suspend or clock discontinuity');
  for (const clock of ['boottime_ns', 'monotonic_ns']) {
    const projected = project(before, BigInt(after[clock]), clock);
    const extra = clock === 'boottime_ns'
      ? bootQuantum + roundedUp(bootQuantum * ratePpm, million) : 0n;
    requireClock(BigInt(after[clock]) > BigInt(before[clock]) &&
      projected.earliest <= BigInt(after.mac_received_ns) &&
      projected.latest + extra >= BigInt(after.mac_sent_ns), 'clock drift exceeds bound');
  }
}

export function phase1ClockMapping({ before, permit, after }) {
  checkClockAnchors(before, after);
  if (permit) {
    checkClockAnchors(before, permit);
    checkClockAnchors(permit, after);
  }
  return {
    map(boot, eventNs, clock = 'boottime_ns') {
      requireClock(boot === before.boot, 'event boot ID changed');
      requireClock(['boottime_ns', 'monotonic_ns'].includes(clock) && decimalNs(eventNs), 'malformed event timestamp');
      const timestamp = BigInt(eventNs);
      const beforeEnd = BigInt(clock === 'boottime_ns' ? before.boottime_ns : before.monotonic_after_ns) +
        (clock === 'boottime_ns' ? bootQuantum : 0n);
      requireClock(timestamp >= beforeEnd && timestamp <= BigInt(after[clock]), 'event outside calibration');
      const endpoints = intersect(project(before, timestamp, clock), project(after, timestamp, clock));
      const { earliest, latest } = permit ? intersect(endpoints, project(permit, timestamp, clock)) : endpoints;
      requireClock(earliest <= latest, 'event clock bounds disagree');
      return { earliest_ns: String(earliest), latest_ns: String(latest) };
    },
  };
}

export function phase1Ordering(source, destination) {
  const gap = BigInt(destination.earliest_ns) - BigInt(source.latest_ns);
  return { status: gap > 0n ? 'pass' : 'inconclusive', minimum_gap_ns: String(gap) };
}

export function phase1MoveOrdering(calibrations, { source, destination }) {
  requireClock(calibrations.destination.permit, 'missing destination permit calibration');
  const clocks = Object.fromEntries(Object.entries(calibrations).map(([role, anchors]) => [role, phase1ClockMapping(anchors)]));
  const sourceLast = String(max(BigInt(source.confirmed_ns), BigInt(source.native_halt.stopped_ns)));
  const sourceInterval = clocks.source.map(source.boot, sourceLast);
  // The destination's initial lease request precedes launch, so this is a
  // conservative lower bound on first execution. The marker arrives later.
  const destinationInterval = clocks.destination.map(destination.boot, destination.first_sent_ns);
  return {
    ...phase1Ordering(sourceInterval, destinationInterval),
    max_relative_rate_ppm: Number(ratePpm), calibrations,
    source_last_execution_by: { boottime_ns: sourceLast, ...sourceInterval },
    destination_start_not_before: { boottime_ns: destination.first_sent_ns, ...destinationInterval },
  };
}
