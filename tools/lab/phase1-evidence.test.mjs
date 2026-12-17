import assert from 'node:assert/strict';
import { test } from 'node:test';
import { phase1ClockCapture, phase1ClockMapping, phase1MoveOrdering, phase1Ordering } from './phase1-evidence.mjs';
import { destinationPermitBoundary } from './phase1-evidence-permit.mjs';

const boot = '00000000-0000-0000-0000-000000000001';
const second = 1_000_000_000n;
const ms = 1_000_000n;
const base = 1000n * second;
const discipline = { time_daemons: [], tick_us: 10_000, frequency_scaled_ppm: 0 };

function sample(boottime, id = boot) {
  return {
    boot: id, boottime_ns: String(boottime), monotonic_ns: String(boottime - second),
    monotonic_after_ns: String(boottime - second + 100n), realtime_ns: '1797437218000000000',
  };
}

function capture(sent, boottime, widths = [30n, 2n, 4n, 20n, 10n], bootFor = () => boot) {
  let now;
  const clock = phase1ClockCapture(boot, discipline, () => now);
  let result;
  for (const [i, width] of widths.entries()) {
    now = sent + BigInt(i) * second;
    clock.request(() => {});
    now += width * ms;
    result = clock.receive(sample(boottime + BigInt(i) * second, bootFor(i)));
  }
  return result;
}

function mapping(boottime, widths, elapsed = 150n * second) {
  return phase1ClockMapping({
    before: capture(base, boottime, widths),
    after: capture(base + 150n * second, boottime + elapsed, widths),
  });
}

test('phase1 clocks keep the tightest bracket and compare different guest origins', () => {
  const tight = capture(base, 100n * second);
  assert.equal(tight.round_trip_ns, String(2n * ms));
  assert.equal(tight.offset_ns, String(900n * second - 4n * ms));
  assert.equal(tight.uncertainty_ns, String(6n * ms));
  const source = mapping(100n * second).map(boot, String(170n * second));
  const destination = mapping(400n * second).map(boot, String(471n * second));
  assert.equal(phase1Ordering(source, destination).status, 'pass');
  const monotonic = mapping(100n * second).map(boot, String(169n * second), 'monotonic_ns');
  assert.ok(BigInt(monotonic.earliest_ns) <= 1070n * second);
  assert.ok(BigInt(monotonic.latest_ns) >= 1070n * second);
});

test('phase1 clocks return inconclusive when wider round trips erase the gap', () => {
  const wide = [800n, 900n, 850n, 1000n, 950n];
  const source = mapping(100n * second, wide).map(boot, String(170n * second));
  const destination = mapping(400n * second, wide).map(boot, String(471n * second));
  assert.equal(phase1Ordering(source, destination).status, 'inconclusive');
});

test('phase1 clocks keep a five millisecond gap inconclusive across boot clock rounding', () => {
  const widths = Array(5).fill(1n);
  const event = (origin, elapsed) => phase1ClockMapping({
    before: capture(base, origin, widths),
    after: capture(base + 40n * ms, origin + 40n * ms, widths),
  }).map(boot, String(origin + elapsed));
  const source = event(100n * second, 20n * ms);
  const destination = event(400n * second, 25n * ms);
  assert.equal(phase1Ordering(source, destination).status, 'inconclusive');
});

test('phase1 clocks reject a suspend between otherwise compatible anchors', () => {
  const before = capture(base, 100n * second);
  const after = capture(base + 150n * second, 250n * second);
  after.monotonic_ns = String(BigInt(after.monotonic_ns) - 100n * ms);
  after.monotonic_after_ns = String(BigInt(after.monotonic_after_ns) - 100n * ms);
  assert.throws(() => phase1ClockMapping({ before, after }), /guest suspend or clock discontinuity/);
});

test('phase1 clocks tighten the destination bound with a near-permit anchor', () => {
  const before = capture(base, 100n * second);
  const permit = capture(base + 100n * second, 200n * second);
  const after = capture(base + 220n * second, 320n * second);
  const timestamp = String(201n * second + 30n * ms);
  const source = { latest_ns: String(base + 101n * second - 50n * ms) };
  const endpoints = phase1ClockMapping({ before, after }).map(boot, timestamp);
  assert.equal(phase1Ordering(source, endpoints).status, 'inconclusive');
  const refined = phase1ClockMapping({ before, permit, after }).map(boot, timestamp);
  assert.equal(phase1Ordering(source, refined).status, 'pass');
  assert.ok(BigInt(refined.latest_ns) <= BigInt(endpoints.latest_ns));
  const inconsistent = { ...permit, mac_sent_ns: String(base + 102n * second), mac_received_ns: String(base + 102n * second) };
  assert.throws(() => phase1ClockMapping({ before, permit: inconsistent, after }), /drift exceeds bound/);
});

test('phase1 move ordering falls back to endpoint bounds without a permit sample', () => {
  const anchors = origin => ({
    before: capture(base, origin),
    after: capture(base + 220n * second, origin + 220n * second),
  });
  const calibrations = { source: anchors(400n * second), destination: anchors(100n * second) };
  const start = String(201n * second + 30n * ms);
  const destination = { boot, first_sent_ns: start };
  const source = { boot, confirmed_ns: String(501n * second), native_halt: { stopped_ns: String(500n * second) } };
  const report = phase1MoveOrdering(calibrations, { source, destination });
  assert.equal(report.status, 'inconclusive');
  assert.deepEqual(report.destination_start_not_before,
    { boottime_ns: start, ...phase1ClockMapping(calibrations.destination).map(boot, start) });
  source.confirmed_ns = String(500n * second);
  assert.equal(phase1MoveOrdering(calibrations, { source, destination }).status, 'pass');
});

test('phase1 permit detection handles a split header and coalesced frames', () => {
  const echo = Buffer.from([0, 0, 0, 4, 1, 2, 3, 4]);
  const permit = Buffer.from([0, 0, 0, 1, 5]);
  const starts = destinationPermitBoundary();
  assert.equal(starts(echo.subarray(0, 2).toString('base64')), false);
  assert.equal(starts(echo.subarray(2, 7).toString('base64')), false);
  assert.equal(starts(Buffer.concat([echo.subarray(7), permit]).toString('base64')), true);
  const next = destinationPermitBoundary();
  assert.equal(next(echo.toString('base64')), false);
  assert.equal(next(permit.subarray(0, 1).toString('base64')), false);
  assert.equal(next(permit.subarray(1, 4).toString('base64')), false);
  assert.equal(next(permit.subarray(4).toString('base64')), true);
});

test('phase1 clocks bound drift from both anchors and reject a discontinuity', () => {
  const timestamp = String(175n * second);
  // The guest advances 150 ms more than the Mac over 150 seconds.
  const interval = mapping(100n * second, undefined, 150n * second + 150n * ms).map(boot, timestamp);
  const actual = 1075n * second - 75n * ms;
  assert.ok(BigInt(interval.earliest_ns) <= actual);
  assert.ok(BigInt(interval.latest_ns) >= actual);
  assert.ok(BigInt(interval.latest_ns) < 1075n * second + 20n * ms);
  assert.throws(() => mapping(100n * second, undefined, 151n * second), /drift exceeds bound/);
  assert.throws(() => mapping(100n * second).map(boot, String(100n * second)), /outside calibration/);
});

test('phase1 clocks reject a changed boot even on a discarded round', () => {
  const changed = '00000000-0000-0000-0000-000000000002';
  assert.throws(() => capture(base, second, undefined, i => i === 4 ? changed : boot), /boot ID changed/);
  const before = capture(base, 100n * second);
  const after = { ...capture(base + 150n * second, 250n * second), boot: changed };
  assert.throws(() => phase1ClockMapping({ before, after }), /boot ID changed/);
});

test('phase1 clocks refuse reverse ordering and touching intervals', () => {
  const source = mapping(100n * second).map(boot, String(172n * second));
  const destination = mapping(400n * second).map(boot, String(471n * second));
  assert.equal(phase1Ordering(source, destination).status, 'inconclusive');
  assert.equal(phase1Ordering({ earliest_ns: '4', latest_ns: '8' }, { earliest_ns: '8', latest_ns: '12' }).status,
    'inconclusive');
});
