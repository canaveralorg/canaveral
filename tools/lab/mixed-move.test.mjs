// Offline grading of a move between an Apple and a KVM owner, from synthetic
// receipts. No host, VM or helper runs here.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mixedMoveEvidence, mixedMoveOrdering, moveEvidence } from './move-evidence.mjs';

const media = 'ab'.repeat(32);
const uuid = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const run = uuid(1);
const second = 1_000_000_000n;
const kvm = 2_200_000_000n;
const apple = 3_200_000_000n;
// u64 values are written as bare tokens, as the Rust receipts write them.
const json = value => JSON.stringify(value, (_k, v) => (typeof v === 'bigint' ? `@${v}@` : v))
  .replace(/"@(\d+)@"/g, '$1');
const bytes = Array.from({ length: 32 }, () => 0xab);
const position = (index, leader = uuid(50)) => ({ term: 1n, leader, index });

function control() {
  return {
    media: bytes, run, workload: uuid(2), source: uuid(3), destination: uuid(4),
    source_boot: uuid(5), destination_boot: uuid(6), source_run: uuid(7), destination_run: uuid(8),
    source_permit: 11n, destination_permit: 12n,
    source_grant: position(10n), after_source_retirement: position(20n),
    after_destination_permit: position(30n), destination_grant: position(40n),
    after_destination_release: position(50n),
  };
}

// grace is the distance of complete_by_ns beyond renewed_due_ns.
function owner(role, start, grace, change = {}) {
  const sent = start + 13n * second;
  const due = sent + 90n * second;
  const bound = due + grace;
  return {
    session: { run, slot: role, media: bytes },
    host: uuid(role === 'source' ? 3 : 4), boot: uuid(role === 'source' ? 5 : 6),
    workload: uuid(2), execution: uuid(role === 'source' ? 7 : 8),
    permit: role === 'source' ? 11n : 12n,
    first_sent_ns: start, first_due_ns: start + 90n * second, marker_ns: start + 5n * second,
    renewed_sent_ns: sent, renewed_due_ns: due, complete_by_ns: bound, confirmed_ns: due + second,
    native_halt: { running_ns: start + 91n * second, halt_record_ns: due + second / 2n, stopped_ns: due + second },
    ...change,
  };
}

function receipts({ source = kvm, destination = kvm, change = {}, ctl = control() } = {}) {
  const base = 10_000n * second;
  return {
    control: json(ctl),
    source: json(owner('source', base, source, change.source)),
    destination: json(owner('destination', base + 400n * second, destination, change.destination)),
  };
}

const grade = (appleSide, parts = {}, extra = {}) =>
  mixedMoveEvidence({ run, media, receipts: receipts(parts), apple: appleSide, ...extra });
const refuse = (call, pattern) => assert.throws(call, pattern);

function clocks(side, offset, { start = 9800n, middle, end = 10600n } = {}) {
  const macBoot = side === 'source' ? uuid(5) : uuid(6);
  const boot = side === 'source' ? uuid(6) : uuid(5);
  const anchor = seconds => {
    const time = seconds * second;
    return {
      boot, boottime_ns: String(time), monotonic_ns: String(time), monotonic_after_ns: String(time + 1n),
      mac_sent_ns: String(time + offset), mac_received_ns: String(time + offset + 1_000_000n),
    };
  };
  const before = anchor(start);
  const after = anchor(end);
  return {
    mac: {
      before: { boot: macBoot, ns: before.mac_sent_ns },
      after: { boot: macBoot, ns: after.mac_received_ns },
    },
    linux: { before, permit: anchor(middle ?? (side === 'source' ? 10400n : 10104n)), after },
  };
}

const trial = (side, change) => ({ apple: side, run, media, receipts: receipts({ [side]: apple, change }) });

test('mixed move ordering projects only the KVM owner onto the continuous Mac clock', () => {
  for (const side of ['source', 'destination']) {
    const times = clocks(side, (side === 'source' ? -295n : 295n) * second);
    const result = mixedMoveOrdering(trial(side), times);
    assert.equal(result.status, 'pass');
    assert.ok(BigInt(result.minimum_gap_ns) > 980_000_000n && BigInt(result.minimum_gap_ns) < second);
    const native = side === 'source' ? result.source_last_execution_by : result.destination_start_not_before;
    assert.equal(native.earliest_ns, native.latest_ns);
    assert.equal(native.earliest_ns, String((side === 'source' ? 10104n : 10400n) * second));
    // The local timestamps look far apart. The measured intervals now overlap.
    const overlap = clocks(side, (side === 'source' ? -296n : 296n) * second);
    assert.equal(mixedMoveOrdering(trial(side), overlap).status, 'inconclusive');
  }
});

test('mixed move ordering rejects changes of either boot and unbracketed stops', () => {
  for (const side of ['source', 'destination']) {
    for (const point of ['before', 'after']) {
      const changed = clocks(side, 0n);
      changed.mac[point].boot = uuid(99);
      refuse(() => mixedMoveOrdering(trial(side), changed), /Apple clock sample/);
    }
    const changed = clocks(side, 0n);
    changed.linux.permit.boot = uuid(98);
    refuse(() => mixedMoveOrdering(trial(side), changed), /guest boot ID changed/);
    const shortened = clocks(side, 0n);
    shortened.mac.after.ns = String(10100n * second);
    refuse(() => mixedMoveOrdering(trial(side), shortened), /Apple clock window/);
  }
});

test('mixed move ordering charges any sampler offset and refuses distant or reversed brackets', () => {
  for (const side of ['source', 'destination']) {
    const direction = side === 'source' ? -1n : 1n;
    const input = trial(side);
    // At first the two clocks appear to leave about 100 ms of separation.
    const times = clocks(side, direction * 295_900_000_000n);
    const initial = mixedMoveOrdering(input, times);
    assert.equal(initial.status, 'pass');
    const outer = times.mac[side === 'source' ? 'before' : 'after'];
    const base = BigInt(outer.ns);
    outer.ns = String(base + direction * 200_000_000n);
    const padded = mixedMoveOrdering(input, times);
    assert.equal(padded.status, 'inconclusive');
    assert.equal(BigInt(initial.minimum_gap_ns) - BigInt(padded.minimum_gap_ns), 200_000_000n);
    for (const delta of [-1n, second + 1n]) {
      outer.ns = String(base + direction * delta);
      refuse(() => mixedMoveOrdering(input, times), /closely bracket/);
    }
  }
});

test('mixed move ordering checks the complete Apple run and takes the later source bound', () => {
  const times = clocks('source', 0n);
  const start = 10_000n * second;
  const last = start + 104n * second;
  const later = last + 2_000_000n;
  const halt = owner('source', start, apple).native_halt;
  for (const source of [
    { confirmed_ns: later },
    { native_halt: { ...halt, stopped_ns: later } },
  ]) {
    const input = trial('source', { source });
    const result = mixedMoveOrdering(input, times);
    assert.equal(result.source_last_execution_by.latest_ns, String(later));
    // The Mac sample falls between confirmation and the stopped observation.
    const clipped = clocks('source', 0n, { middle: 10103n, end: 10104n });
    refuse(() => mixedMoveOrdering(input, clipped), /Apple clock window/);
  }
  const clipped = clocks('source', 0n, { start: 10001n });
  refuse(() => mixedMoveOrdering(trial('source'), clipped), /Apple clock window/);
});

test('mixed move ordering requires canonical samples and the actual calibrated KVM event', () => {
  const input = trial('source');
  for (const ns of ['0', '01', '100000000000000000000', '18446744073709551616', 123, undefined]) {
    const t = clocks('source', 0n);
    t.mac.before.ns = ns;
    refuse(() => mixedMoveOrdering(input, t), /Apple clock sample/);
  }
  const missing = clocks('source', 0n);
  delete missing.mac.after;
  refuse(() => mixedMoveOrdering(input, missing), /Apple clock sample/);
  const wrongBoot = clocks('source', 0n);
  for (const point of Object.values(wrongBoot.linux)) point.boot = uuid(99);
  refuse(() => mixedMoveOrdering(input, wrongBoot), /event boot ID changed/);
  // The KVM first request is one second beyond the end of the calibration.
  const outside = clocks('source', 0n, { middle: 10104n, end: 10399n });
  refuse(() => mixedMoveOrdering(input, outside), /event outside calibration/);
  const invalid = clocks('source', 0n);
  delete invalid.linux.permit;
  refuse(() => mixedMoveOrdering(input, invalid), /Linux clock bracket/);
});

test('mixed move grade accepts an Apple source and a KVM destination', () => {
  const result = grade('source', { source: apple });
  assert.equal(BigInt(result.source.complete_by_ns) - BigInt(result.source.renewed_due_ns), apple);
  assert.equal(BigInt(result.destination.complete_by_ns) - BigInt(result.destination.renewed_due_ns), kvm);
  assert.deepEqual(Object.keys(result), ['control', 'source', 'destination']);
  assert.equal(result.control.source_permit, '11');
  assert.equal(result.source.permit, '11');
  assert.deepEqual(result.source.session.media, bytes);
});

test('mixed move grade accepts a KVM source and an Apple destination', () => {
  const result = grade('destination', { destination: apple });
  assert.equal(BigInt(result.source.complete_by_ns) - BigInt(result.source.renewed_due_ns), kvm);
  assert.equal(BigInt(result.destination.complete_by_ns) - BigInt(result.destination.renewed_due_ns), apple);
});

test('mixed move grade refuses swapped roles in both directions', () => {
  refuse(() => grade('destination', { source: apple }), /source timing/);
  refuse(() => grade('source', { destination: apple }), /source timing/);
  refuse(() => grade('source', { source: kvm, destination: apple }), /source timing/);
  refuse(() => grade('destination', { source: apple, destination: kvm }), /source timing/);
});

test('mixed move grade refuses a bound that is not exact for either side', () => {
  for (const [side, field] of [['source', 'source'], ['destination', 'destination']]) {
    for (const wrong of [kvm, apple - 1n, apple + 1n, apple + second, 4n * second]) {
      refuse(() => grade(side, { source: kvm, destination: kvm, [field]: wrong }), /timing/);
    }
  }
  // The other owner keeps the KVM bound, with no slack either way.
  for (const wrong of [kvm - 1n, kvm + 1n, apple]) {
    refuse(() => grade('source', { source: apple, destination: wrong }), /destination timing/);
    refuse(() => grade('destination', { source: wrong, destination: apple }), /source timing/);
  }
});

test('mixed move grade refuses a missing or bogus Apple role', () => {
  const parts = receipts({ source: apple });
  for (const bad of [undefined, null, '', 'Source', 'both', 'control', 'kvm', 0, 1, true, ['source'], { toString: () => 'source' }]) {
    refuse(() => mixedMoveEvidence({ run, media, receipts: parts, apple: bad }), /apple role/);
  }
  refuse(() => mixedMoveEvidence({ run, media, receipts: parts }), /apple role/);
  refuse(() => mixedMoveEvidence(), /apple role/);
  refuse(() => mixedMoveEvidence(null), /apple role/);
});

test('mixed move grade shares the identity, position, timing and media checks', () => {
  grade('source', { source: apple });
  const ctl = (mutate) => { const c = control(); mutate(c); return { source: apple, ctl: c }; };
  const cases = [
    [{ source: apple, change: { source: { host: uuid(99) } } }, /source identity/],
    [{ source: apple, change: { destination: { workload: uuid(99) } } }, /destination identity/],
    [{ source: apple, change: { source: { permit: 13n } } }, /source identity/],
    [{ source: apple, change: { source: { session: { run: uuid(99), slot: 'source', media: bytes } } } }, /source session/],
    [{ source: apple, change: { destination: { session: { run, slot: 'source', media: bytes } } } }, /destination session/],
    [{ source: apple, change: { source: { session: { run, slot: 'source', media: bytes.map(() => 0) } } } }, /source media/],
    [{ source: apple, change: { source: { native_halt: null } } }, /source timestamps/],
    [{ source: apple, change: { source: { first_due_ns: 1n } } }, /source timing/],
    [{ source: apple, change: { source: { renewed_due_ns: 1n } } }, /source timing/],
    [{ source: apple, change: { source: { confirmed_ns: 1n } } }, /source timing/],
    [{ source: apple, change: { destination: { marker_ns: 1n } } }, /destination timing/],
    [ctl(c => { c.after_destination_release.index = 5n; }), /after_destination_release/],
    [ctl(c => { c.destination_grant.leader = uuid(51); }), /destination_grant/],
    [ctl(c => { c.media = bytes.map(() => 0); }), /control media/],
    [ctl(c => { c.destination = c.source; }), /control identities/],
    [ctl(c => { c.destination_permit = c.source_permit; }), /control permits/],
  ];
  for (const [parts, pattern] of cases) refuse(() => grade('source', parts), pattern);
  refuse(() => mixedMoveEvidence({ run: uuid(9), media, receipts: receipts({ source: apple }), apple: 'source' }), /control identities/);
  refuse(() => mixedMoveEvidence({ run, media: 'cd'.repeat(32), receipts: receipts({ source: apple }), apple: 'source' }), /control media/);
  refuse(() => mixedMoveEvidence({ run, media: 'xyz', receipts: receipts({ source: apple }), apple: 'source' }), /media pin/);
  refuse(() => mixedMoveEvidence({ run: 'nope', media, receipts: receipts({ source: apple }), apple: 'source' }), /run/);
  const { control: c, source } = receipts({ source: apple });
  refuse(() => mixedMoveEvidence({ run, media, receipts: { control: c, source }, apple: 'source' }), /receipts/);
  const u64 = receipts({ source: apple });
  u64.source = u64.source.replace(/"permit":11/, '"permit":18446744073709551616');
  refuse(() => mixedMoveEvidence({ run, media, receipts: u64, apple: 'source' }), /source JSON/);
});

test('plain move grade stays KVM on both sides whatever else it is given', () => {
  const plain = moveEvidence({ run, media, receipts: receipts() });
  assert.equal(BigInt(plain.source.complete_by_ns) - BigInt(plain.source.renewed_due_ns), kvm);
  for (const extra of [{ apple: 'source' }, { apple: 'destination' }, { apple: 'bogus' }, { apple: true }]) {
    moveEvidence({ run, media, receipts: receipts(), ...extra });
    refuse(() => moveEvidence({ run, media, receipts: receipts({ source: apple }), ...extra }), /source timing/);
    refuse(() => moveEvidence({ run, media, receipts: receipts({ destination: apple }), ...extra }), /destination timing/);
  }
  refuse(() => moveEvidence({ run, media, receipts: receipts({ source: apple, destination: apple }), apple: 'source' }), /timing/);
  refuse(() => moveEvidence(), /run/);
});

test('mixed and plain grades return evidence of the same shape', () => {
  const kvmKvm = moveEvidence({ run, media, receipts: receipts() });
  const mixed = grade('source', { source: apple });
  assert.deepEqual(Object.keys(mixed.control), Object.keys(kvmKvm.control));
  assert.deepEqual(Object.keys(mixed.source), Object.keys(kvmKvm.source));
});
