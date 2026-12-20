// Offline tests for the phase1 lab loss profile composition. None starts Lima
// or a guest. The receipts come from the real clock and stop measurement
// code over simulated clocks and probe times, which are not measurements.
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { test } from 'node:test';
import { main as apply } from './loss-apply.mjs';
import { main as measureClocks } from './loss-clock-measure.mjs';
import { main, renewalWindowMs } from './loss-profile-compose.mjs';
import { main as measureStop, runKind } from './loss-stop.mjs';
import {
  canonicalProfile, parseLossTimingProfile, planLossTiming, profileCoverage, proof6Candidate, timingSummary,
} from './loss-timing.mjs';
import { digest } from './phase1-transfer.mjs';

const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const installation = '30000000-0000-0000-0000-000000000001';
const e1 = '40000000-0000-0000-0000-000000000001';
const e2 = '40000000-0000-0000-0000-000000000002';
const workload = '50000000-0000-0000-0000-000000000001';
const pin = 'a'.repeat(64);
const commit = 'b'.repeat(40);
const ms = 1_000_000n;
const second = 1000n * ms;
const supervisorTest = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::' +
  'separate_supervisor_confirms_real_kvm_watchdog_halt';
const endpoints = [1, 2, 3, 5, 6];
const receipt = {
  status: 'deployed', build_sha256: pin, commit, installation_id: installation, voters: 3,
  lab_controls: { raftCuts: false, lossTimingProfile: true },
  bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
  guests: ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-h1', 'cvl-lab-h2'].map((guest, i) => ({
    guest, expected_role: i < 3 ? 'control' : 'host', node_id: node(endpoints[i]), boot_id: boot(endpoints[i]),
    management_ipv4: `192.168.104.${endpoints[i] + 1}`, mesh: { endpoint: `198.18.124.${endpoints[i]}` },
  })),
};

// Simulated guest samplers against one Mac clock. Each guest runs at its own
// rate, so the slowest and fastest subjects differ.
function clockIo() {
  const mac = { now: 1_000n * second };
  const wallMs = () => Number((1_797_000_000_000n * ms + mac.now) / ms);
  return {
    hrtime: () => mac.now, wallMs, utc: () => '2026-12-20T00:00:00.000Z', signals: new EventEmitter(),
    async sleepUntil(target) { if (target > mac.now) mac.now = target; },
    open(slot) {
      const n = Number(slot.node_id.at(-1));
      const rate = 999_900n + 40n * BigInt(n);
      const start = mac.now;
      const mono = at => 50n * second + (rate * (at - start)) / 1_000_000n;
      let nextTimer = start + 5n * second;
      const reply = value => {
        mac.now += 1n * ms;
        return Promise.resolve({ value, received_ns: mac.now, wall_ms: wallMs() });
      };
      return {
        next: () => Promise.resolve({ value: { kind: 'hello', guest: slot.guest, boot_id: slot.boot_id,
          identity: { installation_id: installation, node_id: slot.node_id }, timer_ms: 5000 } }),
        request(text) {
          if (text === 'd') return reply({ discipline: {} });
          mac.now += 1n * ms;
          const monotonic = mono(mac.now);
          const timers = [];
          for (; mac.now >= nextTimer; nextTimer += 5n * second) {
            const from = mono(nextTimer - 5n * second);
            timers.push([String(from), String(from + 5n * second + BigInt(n) * ms)]);
          }
          return reply({ seq: Number(text.slice(2)), boot: slot.boot_id, monotonic_ns: String(monotonic),
            monotonic_after_ns: String(monotonic + 3000n),
            boottime_ns: String(((monotonic + 20n * second) / (10n * ms)) * 10n * ms),
            realtime_ns: '1797000000000000000', steal_ticks: '0', timers, timers_dropped: 0 });
        },
        close() {},
      };
    },
  };
}

function stopRecords(directory, host, endpoint, stops) {
  mkdirSync(directory);
  const status = { service_state: 'active', boot_id: boot(endpoint),
    identity: { installation_id: installation, node_id: node(endpoint) } };
  stops.forEach((stop, i) => {
    const index = i + 1;
    const base = BigInt(index) * 1_000n * second;
    const due = base + 102n * second;
    const halt = due + BigInt(stop);
    const probe = {
      guest: host, run_id: String(index).padStart(32, '0'), build_sha256: pin, commit,
      kernel_sha256: 'c'.repeat(64), initrd_sha256: 'd'.repeat(64), base_sha256: 'e'.repeat(64), marker: 'marker',
      helper_sha256: '1'.repeat(64), supervisor_sha256: '2'.repeat(64), result: `${supervisorTest} passed`,
      generation: `60000000-0000-0000-0000-00000000000${index}`,
      boot_clock_ns: Object.fromEntries(Object.entries({
        boot: base + second, first_due: base + 90n * second, renewed_sent: base + 12n * second, renewed_due: due,
        running: base + 90n * second + 1n, halt_record: halt, complete_by: due + 2_200n * ms, stopped: halt + 3n * ms,
      }).map(([key, value]) => [key, String(value)])),
    };
    writeFileSync(join(directory, `run-00${index}.json`), JSON.stringify({
      kind: runKind, schema: 1, index, host, before: status, probe, after: status,
    }));
  });
}

// Every receipt the two measurement commands write for this deployment.
async function produceReceipts(directory, receiptPath) {
  const quiet = { log: () => {} };
  const clock = join(directory, 'clock');
  assert.equal(await measureClocks(['measure', receiptPath, clock, '300'], { ...quiet, io: clockIo() }), 0);
  const paths = readdirSync(join(clock, 'receipts')).map(name => join(clock, 'receipts', name));
  for (const [host, endpoint, stops] of [['cvl-lab-h1', 5, [310n * ms, 920n * ms]], ['cvl-lab-h2', 6, [450n * ms]]]) {
    const runs = join(directory, host);
    stopRecords(runs, host, endpoint, stops);
    assert.equal(await measureStop(['assess', receiptPath, host, runs, join(clock, `receipts/${host}.slowHostPpm.json`),
      join(clock, `receipts/${host}.lostHostNs.json`)], quiet), 0);
    paths.push(join(runs, `stopHostNs-${host}.json`), join(runs, `initiationRealNs-${host}.json`));
  }
  return paths;
}

// A healthy deployment running e1 on h1 and e2 on h2, renewing both while
// the composer waits.
function guests(scenario = {}) {
  let renewed = 0;
  const calls = [];
  return {
    calls,
    async sleep(duration) { calls.push(['sleep', duration]); renewed += 3; },
    async deploy(slot, operation) {
      calls.push([operation, slot.guest]);
      const peers = Array.from({ length: 4 }, () => ({ directPathVerified: true }));
      return {
        boot_id: slot.boot_id, service_state: 'active', daemonRunning: true, mesh: { gate: 'open', peers },
        ...(slot.role === 'control' ? {
          raftLeader: { status: 'known', nodeId: node(1), term: 4 }, bootstrapOptions: { labLossTiming: true },
          storePresent: true, raftRunning: true, lossTiming: scenario.committed ?? { status: 'absent' },
          renewalRosterPin: { membershipChanged: false },
        } : { memberRunning: true }),
      };
    },
    async inspect({ slot }) {
      calls.push(['inspect', slot.guest]);
      return { guest: slot.guest, invocation: '1'.repeat(32), directory: 'absent', file: 'absent',
        loaded: { state: 'absent' } };
    },
    // The first change: reaching it means every preflight check passed.
    async place() { throw new Error('preflight passed'); },
    now: () => calls.length,
    async observe(slot) {
      calls.push(['observe', slot.guest]);
      const host = slot.role === 'host';
      const row = (execution, n, grants, hostBoot = boot(n)) =>
        ({ execution, node: node(n), host_boot: hostBoot, workload, grants });
      const running = (execution, stopped) => [{ execution, deadline: true, stopped }];
      return {
        guest: slot.guest, boot_id: scenario.rebooted === slot.guest ? boot(9) : slot.boot_id,
        identity: { installation_id: installation, node_id: slot.node_id },
        unit: { active: 'active', managed_fragment: true, drop_ins: false, managed_executable: true,
          profile_configured: { process_environment: false, manager_environment: false, config_field: false } },
        renewals: host ? null : [
          row(e1, 5, 4 + renewed), row(e2, 6, 4 + (scenario.stale || scenario.h2Idle ? 0 : renewed)),
          // History from a boot before the deployment does not grow.
          row('40000000-0000-0000-0000-000000000009', 5, 2, boot(8)),
          ...(scenario.foreign ? [row(e1, 9, 1 + renewed)] : []),
        ],
        conditions: host ? null : [],
        executions: !host ? null : slot.guest === 'cvl-lab-h1'
          ? [...running(e1, scenario.idle ?? false),
            ...(scenario.ungranted ? running('40000000-0000-0000-0000-000000000003', false) : [])]
          : running(e2, Boolean(scenario.idle || scenario.h2Idle)),
      };
    },
  };
}

async function workspace(t) {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-profile.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const receiptPath = join(directory, 'receipt.json');
  writeFileSync(receiptPath, JSON.stringify(receipt));
  const paths = await produceReceipts(directory, receiptPath);
  let output;
  const run = async (scenario, { name = 'profile.json', list = paths, version = '2' } = {}) => {
    const io = guests(scenario);
    const profilePath = join(directory, name);
    const code = await main([receiptPath, version, profilePath, ...list], { io, log: text => { output = text; } });
    return { code, io, profilePath, result: JSON.parse(output) };
  };
  return { directory, receiptPath, paths, run };
}

test('phase1 loss profile composes the conservative edges of real clock and stop receipts once', async t => {
  const { paths, run } = await workspace(t);
  const measured = paths.map(path => JSON.parse(readFileSync(path, 'utf8')));
  const values = (bound, ...subjects) => measured
    .filter(m => m.bound === bound && (!subjects.length || subjects.includes(Number(m.subject.node_id.at(-1)))))
    .map(m => Number(m.conservative_value));
  const { code, result, profilePath, io } = await run();
  assert.equal(code, 0, JSON.stringify(result));
  const bytes = readFileSync(profilePath);
  const profile = parseLossTimingProfile(bytes, 2);
  assert.equal(statSync(profilePath).mode & 0o777, 0o600);
  // The file is the daemon's compact serialization, so both digests agree.
  assert.equal(bytes.toString('utf8'), JSON.stringify(canonicalProfile(profile)));
  assert.equal(result.sha256, digest(bytes));
  assert.equal(result.sha256, timingSummary(profile).sha256);
  assert.equal(result.evidence, `lab composition from running executions lab-measurements:sha256:${digest(Buffer.from(
    paths.map(path => `sha256:${digest(readFileSync(path))}\n`).sort().join('')))}`);
  assert.equal(profile.evidence, result.evidence);
  assert.deepEqual(result.executions, [{ execution: e1, host: 'cvl-lab-h1' }, { execution: e2, host: 'cvl-lab-h2' }]);
  assert.equal(result.applied, false);
  assert.deepEqual(result.unused_measurements, []);
  assert.deepEqual(result.apply_receipts, paths);
  for (const [execution, n] of [[e1, 5], [e2, 6]]) {
    assert.deepEqual(profile.executions[execution], {
      slowHostPpm: values('slowHostPpm', n)[0], fastControllerPpm: Math.max(...values('fastControllerPpm')),
      stopHostNs: values('stopHostNs', n)[0], lostHostNs: values('lostHostNs', n)[0],
      initiationRealNs: values('initiationRealNs', n)[0],
      controllerErrorNs: Math.max(...values('controllerErrorNs')),
    });
  }
  assert.equal(profile.executions[e1].stopHostNs, 920_000_000);
  assert.deepEqual(profile.meshDrain, {
    slowSurvivorPpm: Math.min(...values('slowSurvivorPpm')), fastObserverPpm: Math.max(...values('fastObserverPpm')),
    survivorClockLossNs: Math.max(...values('survivorClockLossNs')),
    observerErrorNs: Math.max(...values('observerErrorNs')),
  });
  assert.equal(new Set(values('controllerErrorNs')).size, 3, 'the voters differ');
  assert.deepEqual(io.calls.filter(call => call[0] === 'sleep'), [['sleep', renewalWindowMs]]);
  assert.deepEqual([...new Set(io.calls.map(call => call[0]))].sort(), ['observe', 'sleep', 'status']);

  await assert.rejects(run(), /must not exist/);
  assert.deepEqual(readFileSync(profilePath), bytes);
});

test('phase1 loss profile leaves out an idle host\'s receipts and passes the application preflight', async t => {
  const { directory, receiptPath, paths, run } = await workspace(t);
  const measurements = join(directory, 'measurements');
  mkdirSync(measurements);
  for (const path of paths) copyFileSync(path, join(measurements, basename(path)));
  const { code, result, profilePath } = await run({ h2Idle: true }, { list: [measurements] });
  assert.equal(code, 0, JSON.stringify(result));
  assert.deepEqual(result.executions, [{ execution: e1, host: 'cvl-lab-h1' }]);
  const unused = ['initiationRealNs', 'lostHostNs', 'slowHostPpm', 'stopHostNs'];
  assert.deepEqual(result.unused_measurements.map(m => [m.bound, m.guest]).sort(),
    unused.map(bound => [bound, 'cvl-lab-h2']));
  assert.deepEqual([...result.apply_receipts, ...result.unused_measurements.map(m => m.path)].sort(),
    readdirSync(measurements).map(name => join(measurements, name)).sort());

  const input = list => ({
    receipt, profileBytes: readFileSync(profilePath), version: 2, measurementBytes: list.map(path => readFileSync(path)),
  });
  const plan = await planLossTiming(input(result.apply_receipts), guests({ h2Idle: true }));
  assert.equal(plan.status, 'qualified', JSON.stringify(plan.missing));
  assert.deepEqual(plan.unused_measurements, []);
  assert.equal(plan.profile.sha256, result.sha256);
  assert.equal(plan.profile.mesh_drain, true);
  // The whole directory is not the set the evidence names.
  await assert.rejects(planLossTiming(input(readdirSync(measurements).map(name => join(measurements, name))),
    guests({ h2Idle: true })), /evidence must contain/);

  const io = guests({ h2Idle: true });
  await assert.rejects(apply(['apply', receiptPath, profilePath, '2', ...result.apply_receipts],
    { io, log: () => {} }), /preflight passed/);
  assert.equal(io.calls.filter(call => call[0] === 'inspect').length, 4, 'three voters, then the first again');
});

test('phase1 loss profile starts again at version one unless a voter holds that version', async t => {
  const { directory, run } = await workspace(t);
  const fresh = await run({}, { version: '1' });
  assert.equal(fresh.code, 0, JSON.stringify(fresh.result));
  assert.equal(parseLossTimingProfile(readFileSync(fresh.profilePath), 1).version, 1);

  const committed = { status: 'applied', version: '1', provenance: 'measured-lab', sha256: 'c'.repeat(64), meshDrain: true };
  await assert.rejects(run({ committed }, { name: 'held.json', version: '1' }), /different profile with version 1/);
  assert.equal(existsSync(join(directory, 'held.json')), false);
  assert.equal((await run({ committed }, { name: 'next.json' })).code, 0);
});

test('phase1 loss profile writes nothing without complete, matching and current evidence', async t => {
  const { directory, receiptPath, paths, run } = await workspace(t);
  const refused = async (expected, scenario, options = {}) => {
    const name = `refused-${Math.random()}.json`;
    if (expected instanceof RegExp) await assert.rejects(run(scenario, { ...options, name }), expected);
    else {
      const { code, result } = await run(scenario, { ...options, name });
      assert.equal(code, 3);
      assert.equal(result.status, 'missing_evidence');
      assert.deepEqual(result.missing, expected);
    }
    assert.equal(existsSync(join(directory, name)), false);
  };
  const without = suffix => paths.filter(path => !path.endsWith(suffix));
  await refused([`stopHostNs for cvl-lab-h2 (execution ${e2}).`], {}, { list: without('stopHostNs-cvl-lab-h2.json') });
  await refused(['survivorClockLossNs for cvl-lab-c3 (meshDrain).'], {},
    { list: without('c3.survivorClockLossNs.json') });
  await refused([`A recent granted renewal for running execution ${e2} on cvl-lab-h2.`], { stale: true });
  await refused(['A granted renewal for running execution 40000000-0000-0000-0000-000000000003 on cvl-lab-h1.'],
    { ungranted: true });
  await refused(/No execution is running/, { idle: true });
  await refused(/outside this deployment/, { foreign: true });
  await refused(/cvl-lab-c2: the guest boot or identity differs/, { rebooted: 'cvl-lab-c2' });

  const other = join(directory, 'other.json');
  writeFileSync(other, JSON.stringify({ ...JSON.parse(readFileSync(paths[0], 'utf8')), build_sha256: 'f'.repeat(64) }));
  await refused(/another installation or build/, {}, { list: [other, ...paths.slice(1)] });
  await refused(/given twice/, {}, { list: [...paths, paths[0]] });
  const empty = join(directory, 'empty');
  mkdirSync(empty);
  await refused(/holds no .json measurement receipts/, {}, { list: [empty] });
  await assert.rejects(main([receiptPath, '2', join(directory, 'none.json')], { io: guests() }), /usage/);
  await assert.rejects(main([receiptPath, '0', join(directory, 'none.json'), ...paths], { io: guests() }), /usage/);
});

// Proof 6 stages cvl-lab-c4 as a caught-up learner on the same three-voter
// deployment. Its simulated clock (node 4) runs faster than c1 to c3.
const spareReceipt = { ...receipt, roster: { membership: { voterSets: [[node(1), node(2), node(3)]] } } };
const spareInspection = {
  build_sha256: pin, address: '192.168.104.5', boot_id: boot(4), active: true,
  identity: { installation_id: installation, node_id: node(4), epoch: 1, replicated: true }, replicated: true,
  pending: false, replacing_build: false, mesh_endpoints: null,
  lab_settings: { lab_raft_cuts: false, lab_loss_timing_profile: true }, lab_guest: true,
};
function spareGuests(scenario = {}) {
  const io = guests(scenario);
  const deploy = io.deploy;
  io.deploy = async (slot, operation) => {
    const state = await deploy(slot, operation);
    state.lastApplied = 815;
    if (slot.guest !== 'cvl-lab-c4') return state;
    return { ...state, identity: { installation_id: installation, node_id: node(4) }, controlJoinRole: 'learner',
      daemonRunning: true, storePresent: true, raftRunning: true,
      raftLeader: { status: 'unknown', reason: 'quorum_unavailable' }, ...scenario.spare };
  };
  io.inspectSpare = async () => { io.calls.push(['inspectSpare']); return scenario.inspection ?? spareInspection; };
  return io;
}

test('phase1 loss profile with a spare learner covers it in every voter bound through the apply preflight', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-profile-spare.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const receiptPath = join(directory, 'receipt.json');
  writeFileSync(receiptPath, JSON.stringify(spareReceipt));
  const quiet = { log: () => {} };
  const clock = join(directory, 'clock');
  assert.equal(await measureClocks(['measure', '--spare=cvl-lab-c4', receiptPath, clock, '300'],
    { ...quiet, io: { ...clockIo(), inspectSpare: async () => spareInspection } }), 0);
  const paths = readdirSync(join(clock, 'receipts')).map(name => join(clock, 'receipts', name));
  for (const [host, endpoint, stops] of [['cvl-lab-h1', 5, [310n * ms]], ['cvl-lab-h2', 6, [450n * ms]]]) {
    const runs = join(directory, host);
    stopRecords(runs, host, endpoint, stops);
    assert.equal(await measureStop(['assess', receiptPath, host, runs, join(clock, `receipts/${host}.slowHostPpm.json`),
      join(clock, `receipts/${host}.lostHostNs.json`)], quiet), 0);
    paths.push(join(runs, `stopHostNs-${host}.json`), join(runs, `initiationRealNs-${host}.json`));
  }
  const measured = paths.map(path => JSON.parse(readFileSync(path, 'utf8')));
  const c4 = bound => Number(measured.find(m => m.bound === bound && m.subject.node_id === node(4)).conservative_value);
  const largest = bound => Math.max(...measured.filter(m => m.bound === bound).map(m => Number(m.conservative_value)));

  let output;
  const compose = (args, io) => main(args, { io, log: text => { output = JSON.parse(text); } });
  const profilePath = join(directory, 'profile.json');
  const io = spareGuests();
  assert.equal(await compose(['--spare=cvl-lab-c4', receiptPath, '3', profilePath, ...paths], io), 0, JSON.stringify(output));
  const composed = output;
  assert.deepEqual(io.calls[0], ['inspectSpare']);
  assert.deepEqual(output.candidate, { guest: 'cvl-lab-c4', role: 'learner', node_id: node(4), boot_id: boot(4),
    management_ipv4: '192.168.104.5' });
  assert.deepEqual(output.measured_voters, ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.deepEqual(output.apply_receipts, paths);
  assert.deepEqual(output.unused_measurements, []);
  assert.match(output.evidence, /^lab composition from running executions and learner cvl-lab-c4 lab-measurements:sha256:/);
  const bytes = readFileSync(profilePath);
  const profile = parseLossTimingProfile(bytes, 3);
  // c4's clock is the fastest, so it sets every rate bound it takes part in.
  assert.equal(profile.executions[e1].fastControllerPpm, c4('fastControllerPpm'));
  assert.equal(profile.executions[e1].fastControllerPpm, largest('fastControllerPpm'));
  assert.equal(profile.meshDrain.fastObserverPpm, c4('fastObserverPpm'));
  assert.equal(profile.executions[e2].controllerErrorNs, largest('controllerErrorNs'));
  assert.ok(profile.executions[e2].controllerErrorNs >= c4('controllerErrorNs'));
  assert.ok(profile.meshDrain.observerErrorNs >= c4('observerErrorNs'));

  // Without opt-in the spare's receipts are refused, as before, and nothing is written.
  const plain = spareGuests();
  await assert.rejects(compose([receiptPath, '3', join(directory, 'plain.json'), ...paths], plain), /outside this deployment/);
  assert.ok(!plain.calls.some(([verb]) => verb === 'inspectSpare'));
  assert.equal(existsSync(join(directory, 'plain.json')), false);
  // Without c4's receipts the opted-in profile is missing evidence.
  const missing = await compose(['--spare=cvl-lab-c4', receiptPath, '3', join(directory, 'gap.json'),
    ...paths.filter(path => !path.endsWith('c4.controllerErrorNs.json'))], spareGuests());
  assert.equal(missing, 3);
  assert.deepEqual(output.missing, [e1, e2].map(execution => `controllerErrorNs for cvl-lab-c4 (execution ${execution}).`));
  // A learner that was promoted, or a spare on another boot, refuses.
  await assert.rejects(compose(['--spare=cvl-lab-c4', receiptPath, '3', join(directory, 'voter.json'), ...paths],
    spareGuests({ spare: { controlJoinRole: 'voter' } })), /not learner/);
  await assert.rejects(compose(['--spare=cvl-lab-c4', receiptPath, '3', join(directory, 'boot.json'), ...paths],
    spareGuests({ inspection: { ...spareInspection, boot_id: boot(9) } })), /outside this deployment/);

  // The offline coverage the lead checks against proof 6's evidence.
  const covered = profileCoverage({ receipt: spareReceipt, profileBytes: bytes, version: 3,
    measurementBytes: paths.map(path => readFileSync(path)), executions: { [e1]: 'cvl-lab-h1', [e2]: 'cvl-lab-h2' },
    candidate: proof6Candidate(spareReceipt, spareInspection) });
  assert.equal(covered.status, 'covered');
  assert.equal(covered.sha256, composed.sha256);
  assert.deepEqual(covered.measured_voters, composed.measured_voters);

  // The apply preflight confirms the candidate and reaches the first change.
  const applying = spareGuests();
  await assert.rejects(apply(['apply', '--spare=cvl-lab-c4', receiptPath, profilePath, '3', ...paths],
    { io: applying, log: () => {} }), /preflight passed/);
  assert.equal(applying.calls.filter(([verb]) => verb === 'inspectSpare').length, 2);
  assert.ok(applying.calls.some(call => call.join(' ') === 'status cvl-lab-c4'));
  assert.ok(!applying.calls.some(([verb, guest]) => verb === 'inspect' && guest === 'cvl-lab-c4'));
  await assert.rejects(apply(['apply', receiptPath, profilePath, '3', ...paths], { io: spareGuests(), log: () => {} }),
    /outside this deployment/);
});
