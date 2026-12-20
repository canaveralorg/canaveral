// Offline tests for the lab loss clock measurement. None starts Lima or a
// guest. Every clock below is simulated test input, not a measurement.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { EventEmitter, once } from 'node:events';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { ceilDiv, fastBound, floorDiv, guestClockBounds, slowBound } from './loss-clock-bounds.mjs';
import {
  boundSources, labHome, lossClockDeployment, main, measurementKind, notMeasuredHere, openSession,
} from './loss-clock-measure.mjs';
import { lossTimingDeployment as timingDeployment, parseMeasurement } from './loss-timing.mjs';
import { digest } from './phase1-transfer.mjs';

const guestScript = fileURLToPath(new URL('./loss-clock-guest.sh', import.meta.url));
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const installation = '30000000-0000-0000-0000-000000000001';
const pin = 'a'.repeat(64);
const commit = 'b'.repeat(40);
const second = 1_000_000_000n;
const ms = 1_000_000n;
const receiptKeys = ['kind', 'schema', 'provenance', 'installation_id', 'build_sha256', 'commit', 'bound', 'subject',
  'conservative_value', 'samples', 'method'];

function receipt({ voters = 4, ...options } = {}) {
  const names = [...Array.from({ length: voters }, (_, i) => `cvl-lab-c${i + 1}`), 'cvl-lab-h1', 'cvl-lab-h2'];
  const endpoints = [...Array.from({ length: voters }, (_, i) => i + 1), 5, 6];
  return {
    status: 'deployed', build_sha256: pin, commit, installation_id: installation, voters,
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: false, labLossTiming: true, ...options },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < voters ? 'control' : 'host', node_id: node(endpoints[i]), boot_id: boot(endpoints[i]),
      management_ipv4: `192.168.104.${endpoints[i] + 1}`, mesh: { endpoint: `198.18.124.${endpoints[i]}` },
    })),
  };
}

// A simulated Mac: one monotonic clock and a wall clock that can jump.
function macClock() {
  const mac = { now: 1_000n * second, wallJumps: [] };
  mac.hrtime = () => mac.now;
  mac.wallMs = () => Number((1_797_000_000_000n * ms + mac.now +
    mac.wallJumps.filter(j => mac.now >= j.at).reduce((sum, j) => sum + j.ns, 0n)) / ms);
  return mac;
}

// A simulated guest clock against the Mac's: a rate, pauses during which it
// stops, forward jumps, and suspend gains that move boot time only.
function guestClock(mac, { ratePpm = 1_000_000n, pauses = [], jumps = [], suspends = [], wakeNs = 1_500_000n,
  bootAt = () => undefined, dropAt = Infinity } = {}) {
  const t0 = mac.now;
  const at = offset => t0 + offset;
  const missing = t => pauses.reduce((sum, p) => {
    const start = at(p.at);
    return sum + (t <= start ? 0n : t >= start + p.ns ? p.ns : t - start);
  }, 0n);
  const extra = (list, t) => list.filter(j => t >= at(j.at)).reduce((sum, j) => sum + j.ns, 0n);
  const mono = t => 50n * second + (ratePpm * (t - t0 - missing(t))) / 1_000_000n + extra(jumps, t);
  let nextTimer = t0 + 5n * second;
  let count = 0;
  return {
    read(seq) {
      const t = mac.now;
      const m = mono(t);
      const after = m + 3_000n;
      const bootNs = m + 1_000n + 20n * second + extra(suspends, t);
      const timers = [];
      while (t >= nextTimer) {
        const start = mono(nextTimer - 5n * second);
        timers.push([String(start), String(start + 5n * second + wakeNs)]);
        nextTimer += 5n * second;
      }
      count += 1;
      return {
        seq, boot: bootAt(count) ?? 'g', monotonic_ns: String(m), monotonic_after_ns: String(after),
        boottime_ns: String((bootNs / 10_000_000n) * 10_000_000n), realtime_ns: '1797000000000000000',
        steal_ticks: '0', timers, timers_dropped: count >= dropAt ? 1 : 0,
      };
    },
  };
}

// Sample one simulated guest the way the runner does.
function sampleGuest(options = {}, { seconds = 1800n, interval = second, rtt = 2n * ms, macSetup } = {}) {
  const mac = macClock();
  macSetup?.(mac);
  const guest = guestClock(mac, options);
  const samples = [];
  const start = mac.now;
  for (let seq = 1; ; seq++) {
    const mac_sent_ns = String(mac.now);
    const mac_wall_sent_ms = mac.wallMs();
    mac.now += rtt / 2n;
    const reply = guest.read(seq);
    mac.now += rtt / 2n;
    samples.push({ seq, mac_sent_ns, mac_received_ns: String(mac.now), mac_wall_sent_ms,
      mac_wall_received_ms: mac.wallMs(), reply });
    const next = start + BigInt(seq) * interval;
    if (next - start > seconds * second) break;
    mac.now = next;
  }
  return samples;
}

const rows = samples => samples.map(({ mac_sent_ns, mac_received_ns, reply }) =>
  ({ s: BigInt(mac_sent_ns), r: BigInt(mac_received_ns), m: BigInt(reply.monotonic_ns) }));

test('phase1 loss clock bounds derive a coupled rate and allowance from brackets', () => {
  assert.deepEqual([floorDiv(-7n, 2n), ceilDiv(-7n, 2n), floorDiv(7n, 2n), ceilDiv(7n, 2n)], [-4n, -3n, 3n, 4n]);
  const minimumNs = 270n * second;
  const slow = guestClockBounds(sampleGuest({ ratePpm: 999_900n, pauses: [{ at: 600n * second, ns: 300n * ms }] }),
    { boot: 'g', minimumNs });
  assert.equal(slow.samples, 1801);
  assert.ok(BigInt(slow.bounds.slow_ppm) <= 999_900n && BigInt(slow.bounds.slow_ppm) >= 999_700n, slow.bounds.slow_ppm);
  assert.ok(BigInt(slow.bounds.lost_ns) >= 299n * ms && BigInt(slow.bounds.lost_ns) <= 400n * ms, slow.bounds.lost_ns);
  assert.equal(slow.bounds.fast_ppm, '1000000');
  assert.equal(slow.derivation.fast_rate.clamped, true);

  const fast = guestClockBounds(sampleGuest({ ratePpm: 1_000_150n, jumps: [{ at: 900n * second, ns: 50n * ms }] }),
    { boot: 'g', minimumNs });
  assert.ok(BigInt(fast.bounds.fast_ppm) >= 1_000_150n && BigInt(fast.bounds.fast_ppm) <= 1_000_200n);
  // Centisecond boot readings leave up to two quanta of offset growth.
  const growth = BigInt(fast.derivation.largest_undetectable_boot_offset_growth_ns);
  const monotonic = BigInt(fast.derivation.monotonic_gain_over_fast_rate_ns);
  assert.ok(growth > 0n && growth <= 20n * ms, String(growth));
  assert.ok(monotonic >= 49n * ms && monotonic <= 60n * ms, String(monotonic));
  assert.equal(fast.bounds.observer_error_ns, fast.derivation.boot_gain_over_fast_rate_ns);
  assert.ok(BigInt(fast.bounds.observer_error_ns) >= monotonic &&
    BigInt(fast.bounds.observer_error_ns) <= monotonic + growth);
  assert.equal(BigInt(fast.bounds.controller_error_ns), BigInt(fast.bounds.observer_error_ns) + 1_500_000n);
  assert.equal(fast.derivation.timer.events, 360);
  assert.equal(fast.bounds.slow_ppm, '1000000');

  // The linear scans equal the exact maximum over every pair of samples,
  // and the reported pair covers every pair, also for looser rates.
  for (const options of [{ ratePpm: 999_000n, pauses: [{ at: 20n * second, ns: 700n * ms }] },
    { ratePpm: 1_002_000n, jumps: [{ at: 40n * second, ns: 90n * ms }] }]) {
    const list = rows(sampleGuest(options, { seconds: 120n, interval: 500n * ms, rtt: 7n * ms }));
    const s = slowBound(list);
    const f = fastBound(list);
    let lost = 0n; let gain = 0n;
    for (let i = 0; i < list.length; i++) {
      for (let j = i + 1; j < list.length; j++) {
        const g = list[j].m - list[i].m;
        const missing = ceilDiv(s.ppm * (list[j].r - list[i].s), 1_000_000n) - g;
        const excess = g - floorDiv(f.ppm * (list[j].s - list[i].r), 1_000_000n);
        if (missing > lost) lost = missing;
        if (excess > gain) gain = excess;
        assert.ok(ceilDiv((s.ppm - 10n) * (list[j].r - list[i].s), 1_000_000n) - g <= s.lost_ns);
        assert.ok(g - floorDiv((f.ppm + 10n) * (list[j].s - list[i].r), 1_000_000n) <= f.gain_ns);
      }
    }
    assert.equal(s.lost_ns, lost);
    assert.equal(f.gain_ns, gain);
  }

  // The boot-charged error equals the exact pairwise maximum with each
  // pair's own bound on boot offset growth.
  const samples = sampleGuest({ ratePpm: 1_000_090n }, { seconds: 300n, rtt: 5n * ms });
  const result = guestClockBounds(samples, { boot: 'g', minimumNs });
  const list = samples.map(({ mac_sent_ns, mac_received_ns, reply }) => ({
    s: BigInt(mac_sent_ns), r: BigInt(mac_received_ns), m: BigInt(reply.monotonic_ns),
    lo: BigInt(reply.boottime_ns) - BigInt(reply.monotonic_after_ns),
    hi: BigInt(reply.boottime_ns) + 10n * ms - BigInt(reply.monotonic_ns),
  }));
  const b = BigInt(result.bounds.fast_ppm);
  let worst = 0n;
  for (let i = 0; i < list.length; i++) {
    const p = list.slice(0, i + 1).reduce((most, row) => (row.lo > most ? row.lo : most), list[0].lo);
    for (let j = i + 1; j < list.length; j++) {
      const q = list.slice(j).reduce((least, row) => (row.hi < least ? row.hi : least), list[j].hi);
      const excess = list[j].m + q - list[i].m - p - floorDiv(b * (list[j].s - list[i].r), 1_000_000n);
      if (excess > worst) worst = excess;
    }
  }
  assert.equal(result.bounds.observer_error_ns, String(worst));
});

test('phase1 loss clock bounds refuse reboots, suspend, Mac sleep, overlapping brackets and short windows', () => {
  const opts = { boot: 'g', minimumNs: 270n * second };
  const short = { seconds: 300n };
  assert.throws(() => guestClockBounds(sampleGuest({ bootAt: n => (n > 40 ? 'other' : undefined) }, short), opts),
    /boot changed/);
  assert.throws(() => guestClockBounds(sampleGuest({ suspends: [{ at: 100n * second, ns: 2n * second }] }, short), opts),
    /suspend or discontinuity/);
  assert.throws(() => guestClockBounds(sampleGuest({}, {
    ...short, macSetup: mac => mac.wallJumps.push({ at: mac.now + 50n * second, ns: 30n * second }),
  }), opts), /Mac sleep or clock step/);
  assert.throws(() => guestClockBounds(sampleGuest({}, { seconds: 200n }), opts), /shorter than the minimum/);
  const overlapping = sampleGuest({}, short);
  overlapping[5].mac_received_ns = String(BigInt(overlapping[6].mac_sent_ns) + 1n);
  assert.throws(() => guestClockBounds(overlapping, opts), /overlapping Mac brackets/);
  const malformed = sampleGuest({}, short);
  malformed[3].reply.monotonic_ns = '-1';
  assert.throws(() => guestClockBounds(malformed, opts), /malformed sample/);
  assert.throws(() => guestClockBounds(sampleGuest({}, short).slice(0, 2), opts), /fewer than three/);

  const dropped = guestClockBounds(sampleGuest({ dropAt: 10 }, short), opts);
  assert.equal(dropped.bounds.controller_error_ns, null);
  assert.equal(dropped.derivation.timer.refused, 'the guest dropped timer events');
  assert.ok(dropped.bounds.observer_error_ns);
  const silent = guestClockBounds(sampleGuest({}, { seconds: 300n }).map(sample =>
    ({ ...sample, reply: { ...sample.reply, timers: [] } })), opts);
  assert.equal(silent.derivation.timer.refused, 'no guest timer events');
});

// A runner io over simulated guests. `guests` maps a slot to its options.
function fakeIo(deployment, guests = {}, { hello = {}, interruptAt } = {}) {
  const mac = macClock();
  const signals = new EventEmitter();
  const calls = [];
  let rounds = 0;
  return {
    calls, signals, hrtime: mac.hrtime, wallMs: mac.wallMs, utc: () => '2026-12-20T00:00:00.000Z',
    async sleepUntil(target) {
      rounds += 1;
      if (rounds === interruptAt) signals.emit('SIGINT');
      if (target > mac.now) mac.now = target;
    },
    open(slot, seconds) {
      calls.push(['open', slot.guest, seconds]);
      const options = guests[slot.guest] ?? {};
      const clock = guestClock(mac, { ...options, bootAt: n => (options.bootAt?.(n) ?? slot.boot_id) });
      let first = true;
      const reply = value => {
        mac.now += 1n * ms;
        return Promise.resolve({ value, received_ns: mac.now, wall_ms: mac.wallMs() });
      };
      return {
        next() {
          assert.ok(first);
          first = false;
          return Promise.resolve({ value: { kind: 'hello', guest: slot.guest, boot_id: slot.boot_id,
            identity: { installation_id: deployment.installation_id, node_id: slot.node_id }, timer_ms: 5000,
            clocksource: 'arch_sys_counter', discipline: { tick_us: 10000, frequency_scaled_ppm: 0, status: 8193,
              time_daemons: ['systemd-timesyncd'] }, ...(hello[slot.guest] ?? {}) } });
        },
        request(text) {
          calls.push(['request', slot.guest, text]);
          if (text === 'd') return reply({ kind: 'discipline', discipline: { tick_us: 10000 } });
          mac.now += 1n * ms;
          return reply(clock.read(Number(text.slice(2))));
        },
        close() { calls.push(['close', slot.guest]); },
      };
    },
  };
}

function workspace(t) {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-clock.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const receiptPath = join(directory, 'receipt.json');
  writeFileSync(receiptPath, JSON.stringify(receipt()));
  return { directory, receiptPath, deployment: lossClockDeployment(receipt()) };
}

const slowHosts = { 'cvl-lab-h1': { ratePpm: 999_950n }, 'cvl-lab-h2': { ratePpm: 999_980n,
  pauses: [{ at: 100n * second, ns: 120n * ms }] } };

test('phase1 loss clock run emits matching receipts per role with auditable evidence', async t => {
  const { directory, receiptPath, deployment } = workspace(t);
  const output = join(directory, 'run');
  const io = fakeIo(deployment, { ...slowHosts, 'cvl-lab-c2': { ratePpm: 1_000_040n } });
  let printed;
  const code = await main(['measure', receiptPath, output, '300', '1000', 'idle'], { io, log: text => { printed = text; } });
  assert.equal(code, 0);
  const index = JSON.parse(readFileSync(join(output, 'index.json'), 'utf8'));
  assert.deepEqual(JSON.parse(printed), index);
  assert.equal(index.status, 'measured');
  assert.deepEqual(index.missing, []);
  assert.match(index.certification, /never qualify a measured-native/);
  assert.deepEqual(index.not_measured_here, notMeasuredHere);
  const evidenceBytes = readFileSync(join(output, 'evidence.json'));
  assert.equal(index.evidence.sha256, `sha256:${digest(evidenceBytes)}`);
  const evidence = JSON.parse(evidenceBytes);
  assert.equal(evidence.provenance, 'measured-lab');
  assert.equal(evidence.condition, 'idle');
  assert.ok(evidence.assumptions.length >= 6);
  assert.equal(index.receipts.length, 4 * 6 + 2 * 4);
  assert.deepEqual(readdirSync(join(output, 'receipts')).length, index.receipts.length);
  for (const entry of index.receipts) {
    const bytes = readFileSync(join(output, entry.path));
    assert.equal(entry.sha256, `sha256:${digest(bytes)}`);
    const parsed = JSON.parse(bytes);
    assert.deepEqual(Object.keys(parsed).sort(), [...receiptKeys].sort());
    assert.equal(parsed.kind, measurementKind);
    assert.equal(parsed.schema, 1);
    assert.equal(parsed.provenance, 'measured-lab');
    assert.deepEqual([parsed.installation_id, parsed.build_sha256, parsed.commit], [installation, pin, commit]);
    const slot = deployment.guests.find(guest => guest.guest === entry.guest);
    assert.deepEqual(parsed.subject, { node_id: slot.node_id, boot_id: slot.boot_id });
    assert.ok(Object.hasOwn(boundSources[slot.role], parsed.bound));
    assert.ok(!Object.hasOwn(notMeasuredHere, parsed.bound));
    assert.match(parsed.conservative_value, /^(0|[1-9][0-9]*)$/);
    assert.ok(Buffer.byteLength(parsed.method) <= 512 && parsed.method.includes(digest(evidenceBytes)));
    // An auditor recomputes the value from the raw evidence alone.
    const raw = evidence.guests.find(guest => guest.guest === entry.guest);
    const again = guestClockBounds(raw.samples, { boot: raw.boot_id,
      minimumNs: BigInt(evidence.parameters.minimum_window_s) * second });
    assert.equal(again.bounds[boundSources[slot.role][parsed.bound]], parsed.conservative_value);
    assert.equal(parsed.samples, again.samples);
  }
  const value = (guest, bound) => BigInt(index.receipts.find(r => r.guest === guest && r.bound === bound).conservative_value);
  assert.ok(value('cvl-lab-h2', 'lostHostNs') >= 119n * ms);
  assert.equal(value('cvl-lab-h2', 'lostHostNs'), value('cvl-lab-h2', 'survivorClockLossNs'));
  assert.ok(value('cvl-lab-h1', 'slowHostPpm') <= 999_950n);
  assert.ok(value('cvl-lab-c2', 'fastControllerPpm') >= 1_000_040n);
  assert.ok(value('cvl-lab-c1', 'controllerErrorNs') > value('cvl-lab-c1', 'observerErrorNs'));
  // Sampling is bounded and every session is closed.
  assert.equal(io.calls.filter(call => call[0] === 'request' && call[1] === 'cvl-lab-c1' && call[2] !== 'd').length, 301);
  assert.equal(io.calls.filter(call => call[0] === 'close').length, 6);
  assert.ok(io.calls.filter(call => call[0] === 'open').every(call => call[2] === 300));
});

test('phase1 loss clock run withholds receipts for refused, rebooted or interrupted windows', async t => {
  const { directory, receiptPath, deployment } = workspace(t);
  const io = fakeIo(deployment, { ...slowHosts, 'cvl-lab-c3': { bootAt: n => (n > 50 ? boot(9) : undefined) },
    'cvl-lab-c2': { dropAt: 5 }, 'cvl-lab-c4': { suspends: [{ at: 60n * second, ns: 1n * second }] } },
  { hello: { 'cvl-lab-h2': { boot_id: boot(8) } } });
  const output = join(directory, 'partial');
  assert.equal(await main(['measure', receiptPath, output, '300'], { io, log: () => {} }), 3);
  const index = JSON.parse(readFileSync(join(output, 'index.json'), 'utf8'));
  assert.equal(index.status, 'partial');
  const guests = new Set(index.receipts.map(r => r.guest));
  for (const refused of ['cvl-lab-h2', 'cvl-lab-c3', 'cvl-lab-c4']) assert.ok(!guests.has(refused), refused);
  assert.deepEqual(index.receipts.filter(r => r.guest === 'cvl-lab-c2').map(r => r.bound).sort(),
    ['fastControllerPpm', 'fastObserverPpm', 'observerErrorNs', 'slowSurvivorPpm', 'survivorClockLossNs']);
  const text = index.missing.join('\n');
  assert.match(text, /slowHostPpm for cvl-lab-h2: hello: the guest boot differs/);
  assert.match(text, /fastControllerPpm for cvl-lab-c3: sample 51: the guest rebooted/);
  assert.match(text, /controllerErrorNs for cvl-lab-c2: the guest dropped timer events/);
  assert.match(text, /observerErrorNs for cvl-lab-c4: guest boot clock moved/);
  assert.ok(!io.calls.some(call => call[0] === 'request' && call[1] === 'cvl-lab-h2'));
  const evidence = JSON.parse(readFileSync(join(output, 'evidence.json'), 'utf8'));
  assert.equal(evidence.guests.find(g => g.guest === 'cvl-lab-c3').samples.at(-1).reply.boot, boot(9));

  const stopped = fakeIo(deployment, slowHosts, { interruptAt: 30 });
  const interrupted = join(directory, 'interrupted');
  assert.equal(await main(['measure', receiptPath, interrupted, '300'], { io: stopped, log: () => {} }), 1);
  assert.equal(JSON.parse(readFileSync(join(interrupted, 'index.json'), 'utf8')).status, 'interrupted');
  assert.ok(!existsSync(join(interrupted, 'receipts')));
  assert.equal(JSON.parse(readFileSync(join(interrupted, 'evidence.json'), 'utf8')).interrupted, true);
  assert.equal(stopped.calls.filter(call => call[0] === 'close').length, 6);
  assert.equal(stopped.signals.listenerCount('SIGINT'), 0);
});

test('phase1 loss clock command validates its arguments, output and lab home before any guest call', async t => {
  const { directory, receiptPath, deployment } = workspace(t);
  const io = fakeIo(deployment);
  const out = join(directory, 'out');
  for (const args of [['plan', receiptPath, out], ['measure', receiptPath], ['measure', receiptPath, out, '299'],
    ['measure', receiptPath, out, '14401'], ['measure', receiptPath, out, '300.5'], ['measure', receiptPath, out, '300', '249'],
    ['measure', receiptPath, out, '14400', '250'], ['measure', receiptPath, out, '300', '1000', 'Loaded run'],
    ['measure', receiptPath, out, '300', '1000', 'idle', 'extra']]) {
    await assert.rejects(main(args, { io, log: () => {} }), /usage/, args.join(' '));
  }
  const ordinary = join(directory, 'ordinary.json');
  writeFileSync(ordinary, JSON.stringify(receipt({ labLossTiming: false })));
  await assert.rejects(main(['measure', ordinary, out], { io, log: () => {} }), /--lab-loss-timing/);
  const shifted = receipt();
  shifted.guests[4].guest = 'cvl-lab-h2';
  writeFileSync(ordinary, JSON.stringify(shifted));
  await assert.rejects(main(['measure', ordinary, out], { io, log: () => {} }), /slots in order/);
  mkdirSync(join(directory, 'exists'));
  await assert.rejects(main(['measure', receiptPath, join(directory, 'exists')], { io, log: () => {} }), /must not exist/);
  await assert.rejects(main(['measure', receiptPath, join(directory, 'no/parent')], { io, log: () => {} }), /parent/);
  assert.deepEqual(io.calls, []);

  const home = join(directory, 'home');
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: 'relative' }), /absolute/);
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: home }), /Not a phase1 lab home/);
  mkdirSync(home, { mode: 0o700 });
  writeFileSync(join(home, '.canaveral-lab-home'), 'ubuntu\n');
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: home }), /Not a phase1 lab home/);
  writeFileSync(join(home, '.canaveral-lab-home'), 'phase1\n');
  assert.equal(labHome({ CANAVERAL_LAB_HOME: home }), home);
  // D125: a guest of the previous prefix belongs to the older checkout.
  mkdirSync(join(home, 'cnv-lab-c2'));
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: home }),
    /previous cnv-lab- guest prefix: cnv-lab-c2\. Finish[\s\S]*separate empty CANAVERAL_LAB_HOME/);
  rmSync(join(home, 'cnv-lab-c2'), { recursive: true });
  assert.equal(labHome({ CANAVERAL_LAB_HOME: home }), home);
  const env = { CANAVERAL_LAB_HOME: join(directory, 'missing'), LIMA_INSTANCE: 'x' };
  await assert.rejects(main(['measure', receiptPath, out], { env, log: () => {} }), /Not a phase1 lab home/);
  assert.ok(!existsSync(out));
});

// Run a stub limactl that answers like the sampler, to check the session's
// arguments, line framing, arrival stamps, timeout and process group kill.
test('phase1 loss clock session frames replies, stamps arrival and times out a silent guest', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-clock-session.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const stub = join(directory, 'limactl');
  writeFileSync(stub, `#!/usr/bin/env node
require('node:fs').writeFileSync(${JSON.stringify(join(directory, 'args.json'))}, JSON.stringify(process.argv.slice(2)));
process.stdout.write(JSON.stringify({ kind: 'hello' }) + '\\n');
require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
  if (line.startsWith('s ')) process.stdout.write(JSON.stringify({ seq: Number(line.slice(2)) }) + '\\n');
});
setInterval(() => {}, 1000);
`);
  chmodSync(stub, 0o755);
  let stamp = 0n;
  const clock = { hrtime: () => (stamp += 10n), wallMs: () => 42 };
  const session = openSession('cvl-lab-c1', [pin, 'cvl-lab-c1', '192.168.104.2', '300'], clock, { command: stub });
  t.after(() => session.close());
  assert.deepEqual((await session.next(10_000)).value, { kind: 'hello' });
  const reply = await session.request('s 7', 10_000);
  assert.deepEqual(reply, { value: { seq: 7 }, received_ns: 20n, wall_ms: 42 });
  const args = JSON.parse(readFileSync(join(directory, 'args.json'), 'utf8'));
  assert.deepEqual(args.slice(0, 9), ['--tty=false', 'shell', '--start=false', '--reconnect=false', '--workdir',
    '/opt/canaveral-lab', 'cvl-lab-c1', '/bin/bash', '-c']);
  assert.equal(args[9], readFileSync(guestScript, 'utf8'));
  assert.deepEqual(args.slice(10), ['loss-clock-guest', pin, 'cvl-lab-c1', '192.168.104.2', '300']);
  await assert.rejects(session.request('x', 200), /did not reply in time/);
  await assert.rejects(session.request('s 8', 200), /did not reply in time|session ended/);
});

// Source the guest script with stub executables for runuser, adjtimex and
// ps, a fake /proc and /sys, and the real node sampler.
async function guest(t, args, lines = [], { owner = { build_sha256: pin, guest: 'cvl-lab-c1', address: '192.168.104.2' } } = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-clock-guest.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const bin = join(directory, 'bin');
  mkdirSync(bin);
  mkdirSync(join(directory, 'proc/sys/kernel/random'), { recursive: true });
  mkdirSync(join(directory, 'sys/devices/system/clocksource/clocksource0'), { recursive: true });
  writeFileSync(join(directory, 'proc/sys/kernel/random/boot_id'), `${boot(1)}\n`);
  writeFileSync(join(directory, 'proc/uptime'), '1234.56 100.00\n');
  writeFileSync(join(directory, 'proc/stat'), 'cpu  1 2 3 4 5 6 7 8 9 10\ncpu0 1 2 3 4 5 6 7 8 9 10\n');
  writeFileSync(join(directory, 'sys/devices/system/clocksource/clocksource0/current_clocksource'), 'arch_sys_counter\n');
  writeFileSync(join(directory, 'marker'), '');
  writeFileSync(join(directory, 'owner'), JSON.stringify(owner));
  writeFileSync(join(directory, 'identity.json'), JSON.stringify({ installationId: installation, nodeId: node(1), epoch: 1 }));
  const stubs = {
    // Let startup take longer than the interval between requests.
    runuser: `#!/bin/bash\nprintf 'runuser %s\\n' "$2" >> "${directory}/log"\nif [[ $2 == nobody ]]; then sleep 0.25; fi\nshift 3\nexec "$@"\n`,
    adjtimex: '#!/bin/bash\nprintf \'    mode: 0\\n  offset: 0\\nfrequency: -1234\\n  status: 8193\\n    tick: 10000\\n\'\n',
    ps: '#!/bin/bash\nprintf \'systemd\\nsystemd-timesyn\\nbash\\n\'\n',
  };
  for (const [name, body] of Object.entries(stubs)) {
    writeFileSync(join(bin, name), body);
    chmodSync(join(bin, name), 0o755);
  }
  const child = spawn('bash', ['-c', `
    source "$1"
    dir=$2
    proc=$dir/proc sys=$dir/sys marker=$dir/marker owner=$dir/owner state=$dir
    adjtimex=$dir/bin/adjtimex ps=$dir/bin/ps timer_ms=20
    shift 2
    loss_clock_main "$@"
  `, 'bash', guestScript, directory, ...args], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}` }, stdio: ['pipe', 'pipe', 'pipe'],
  });
  let stdout = '';
  let stderr = '';
  const hello = new Promise(resolve => {
    child.stdout.on('data', chunk => {
      stdout += chunk;
      if (stdout.includes('\n')) resolve();
    });
  });
  child.stderr.on('data', chunk => { stderr += chunk; });
  const closed = once(child, 'close');
  child.stdin.on('error', () => {});
  // The sampler arms the timer at hello. Time the first request from that
  // reply, after the shell, identity lookup and discipline probes have run.
  const timeout = setTimeout(() => child.kill('SIGKILL'), 10_000);
  let status;
  try {
    if (lines.length) await Promise.race([hello, closed]);
    for (const line of lines) {
      await new Promise(done => setTimeout(done, 150));
      child.stdin.write(`${line}\n`);
    }
    child.stdin.end();
    [status] = await closed;
  } finally {
    clearTimeout(timeout);
  }
  let log = '';
  try { log = readFileSync(join(directory, 'log'), 'utf8'); } catch {}
  return { status, stdout, stderr, log, lines: stdout.trim().split('\n').filter(Boolean).map(line => JSON.parse(line)) };
}

test('phase1 loss clock guest checks its slot and answers read-only clock samples as nobody', async t => {
  const result = await guest(t, [pin, 'cvl-lab-c1', '192.168.104.2', '300'], ['s 1', 'd', 's 2', 'q']);
  assert.equal(result.status, 0, result.stderr);
  const [hello, first, discipline, second] = result.lines;
  assert.deepEqual(hello, { kind: 'hello', guest: 'cvl-lab-c1', identity: { installation_id: installation, node_id: node(1) },
    boot_id: boot(1), timer_ms: 20, clocksource: 'arch_sys_counter',
    discipline: { tick_us: 10000, frequency_scaled_ppm: -1234, status: 8193, time_daemons: ['systemd-timesyncd'] } });
  assert.equal(first.seq, 1);
  assert.equal(first.boot, boot(1));
  assert.equal(first.boottime_ns, '1234560000000');
  assert.equal(first.steal_ticks, '8');
  assert.ok(BigInt(first.monotonic_after_ns) >= BigInt(first.monotonic_ns));
  assert.ok(first.timers.length >= 1 && first.timers.every(([start, end]) => BigInt(end) - BigInt(start) >= 15_000_000n));
  assert.equal(first.timers_dropped, 0);
  assert.equal(discipline.kind, 'discipline');
  assert.equal(second.seq, 2);
  assert.ok(BigInt(second.monotonic_ns) > BigInt(first.monotonic_after_ns));
  assert.equal(result.log, 'runuser canaveral-core\nrunuser nobody\n');

  const unknown = await guest(t, [pin, 'cvl-lab-c1', '192.168.104.2', '300'], ['s 1', 'rm -rf /']);
  assert.equal(unknown.status, 2);
  for (const [args, owner, message] of [
    [['f'.repeat(64), 'cvl-lab-c1', '192.168.104.2', '300'], undefined, /not the deployed slot/],
    [[pin, 'cvl-lab-c1', '192.168.104.9', '300'], undefined, /not the deployed slot/],
    [[pin, 'cvl-lab-c9', '192.168.104.2', '300'], undefined, /phase1 slot/],
    [[pin, 'cvl-lab-c1', '192.168.104.2', '14401'], undefined, /bounded duration/],
    [[pin, 'cvl-lab-h1', '192.168.104.2', '300'], undefined, /not the deployed slot/],
  ]) {
    const refused = await guest(t, args, [], owner ? { owner } : undefined);
    assert.equal(refused.status, 1);
    assert.match(refused.stderr, message);
    assert.equal(refused.stdout, '');
    assert.equal(refused.log, '');
  }
});

// Proof 6's three-voter deployment with its spare cvl-lab-c4 staged as a
// learner (node 4, boot 4). The candidate is read from c4's inspect reply.
const receipt3 = () => ({ ...receipt({ voters: 3 }), lab_controls: { raftCuts: false, lossTimingProfile: true },
  roster: { membership: { voterSets: [[node(1), node(2), node(3)]] } } });
const spareInspection = (fields = {}) => ({
  build_sha256: pin, address: '192.168.104.5', boot_id: boot(4), active: true,
  identity: { installation_id: installation, node_id: node(4), epoch: 1, replicated: true }, replicated: true,
  pending: false, replacing_build: false, mesh_endpoints: null,
  lab_settings: { lab_raft_cuts: false, lab_loss_timing_profile: true }, lab_guest: true, ...fields,
});
const voterBounds = ['controllerErrorNs', 'fastControllerPpm', 'fastObserverPpm', 'observerErrorNs'];

test('phase1 loss clock run samples an opted-in spare learner for the voter bounds only', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-clock-spare.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const receiptPath = join(directory, 'receipt.json');
  writeFileSync(receiptPath, JSON.stringify(receipt3()));
  const candidate = { guest: 'cvl-lab-c4', role: 'control', node_id: node(4), boot_id: boot(4),
    management_ipv4: '192.168.104.5' };
  const spareIo = (inspection = spareInspection(), guests = {}) => {
    const io = fakeIo(lossClockDeployment(receipt3(), { candidate }), { ...slowHosts, ...guests });
    io.inspectSpare = async () => { io.calls.push(['inspectSpare']); return inspection; };
    return io;
  };

  const io = spareIo(undefined, { 'cvl-lab-c4': { ratePpm: 1_000_070n } });
  const output = join(directory, 'spare');
  assert.equal(await main(['measure', '--spare=cvl-lab-c4', receiptPath, output, '300'], { io, log: () => {} }), 0);
  // The spare is read before any guest session opens.
  assert.deepEqual(io.calls[0], ['inspectSpare']);
  assert.deepEqual(io.calls.filter(call => call[0] === 'open').map(call => call[1]),
    ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-h1', 'cvl-lab-h2', 'cvl-lab-c4']);
  const index = JSON.parse(readFileSync(join(output, 'index.json'), 'utf8'));
  assert.equal(index.status, 'measured');
  assert.equal(index.candidate.guest, 'cvl-lab-c4');
  assert.equal(index.candidate.role, 'learner');
  assert.deepEqual(index.candidate.supplies, Object.keys(boundSources.candidate));
  assert.equal(index.receipts.length, 3 * 6 + 2 * 4 + 4);
  const spare = index.receipts.filter(entry => entry.guest === 'cvl-lab-c4');
  assert.deepEqual(spare.map(entry => entry.bound).sort(), voterBounds);
  const evidenceBytes = readFileSync(join(output, 'evidence.json'));
  const evidence = JSON.parse(evidenceBytes);
  assert.equal(evidence.guests.at(-1).guest, 'cvl-lab-c4');
  assert.equal(evidence.guests.at(-1).candidate, true);
  assert.equal(evidence.guests.filter(guest => guest.candidate).length, 1);
  const opted = timingDeployment(receipt3(), { candidate });
  for (const entry of spare) {
    const bytes = readFileSync(join(output, entry.path));
    const parsed = JSON.parse(bytes);
    assert.deepEqual(parsed.subject, { node_id: node(4), boot_id: boot(4) });
    assert.ok(parsed.method.includes(digest(evidenceBytes)));
    // The plan reads it only for an opted-in candidate.
    assert.equal(parseMeasurement(bytes, opted).guest, 'cvl-lab-c4');
    assert.throws(() => parseMeasurement(bytes, timingDeployment(receipt3())), /outside this deployment/);
  }
  assert.ok(BigInt(spare.find(entry => entry.bound === 'fastControllerPpm').conservative_value) >= 1_000_070n);

  // Without opt-in nothing reads or samples the spare.
  const plain = spareIo();
  const ordinary = join(directory, 'ordinary');
  assert.equal(await main(['measure', receiptPath, ordinary, '300'], { io: plain, log: () => {} }), 0);
  assert.ok(!plain.calls.some(call => call[0] === 'inspectSpare' || call[1] === 'cvl-lab-c4'));
  const plainIndex = JSON.parse(readFileSync(join(ordinary, 'index.json'), 'utf8'));
  assert.equal(plainIndex.candidate, undefined);
  assert.equal(plainIndex.receipts.length, 3 * 6 + 2 * 4);

  // A refused flag or spare changes nothing and opens no session.
  for (const [args, inspection, error] of [
    [['--spare=cvl-lab-c3'], undefined, /takes only cvl-lab-c4/],
    [['--spare=cvl-lab-c4', '--spare=cvl-lab-c4'], undefined, /more than once/],
    [['--spare=cvl-lab-c4'], spareInspection({ build_sha256: 'c'.repeat(64) }), /staged build/],
    [['--spare=cvl-lab-c4'], spareInspection({ replicated: false }), /replicated control store/],
  ]) {
    const refused = spareIo(inspection);
    const out = join(directory, `refused-${refused.calls.length}-${Math.random()}`);
    await assert.rejects(main(['measure', ...args, receiptPath, out, '300'], { io: refused, log: () => {} }), error);
    assert.ok(!refused.calls.some(call => call[0] === 'open'));
    assert.ok(!existsSync(out));
  }
  const four = join(directory, 'four.json');
  writeFileSync(four, JSON.stringify({ ...receipt(), roster: receipt3().roster }));
  await assert.rejects(main(['measure', '--spare=cvl-lab-c4', four, join(directory, 'none'), '300'],
    { io: spareIo(), log: () => {} }), /three-voter receipt/);
});
