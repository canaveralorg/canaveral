// Offline tests for the phase1 host-loss proofs. None starts Lima, a guest,
// a fault or a VM: the lab commands and guest verbs are simulated.
import assert from 'node:assert/strict';
import { timingSummary } from './loss-timing.mjs';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  assessHostLoss, defaultIo, hostLossLimits, hostLossPlan, hostLossProfile, labSlotsReady, parseHostLossArgs, parseRunLog,
  runHostLoss,
} from './host-loss.mjs';

const names = ['c1', 'c2', 'c3', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const original = '40000000-0000-0000-0000-000000000001';
const replacementId = '40000000-0000-0000-0000-000000000002';
const workload = '50000000-0000-0000-0000-000000000001';
const cutId = 'd'.repeat(32);
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;

function receipt(options = {}) {
  return {
    status: 'deployed', voters: 3, build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40),
    installation_id: '30000000-0000-0000-0000-000000000001',
    raft_leader: { status: 'known', nodeId: node(1), term: 3 },
    roster: { membership: { voterSets: [[node(1), node(2), node(3)]] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true, ...options },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 3 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 2}`, raft_port: i < 3 ? 7101 : null,
      mesh: { namespace: 'cnv-mesh', host_link: 'cnv-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${i < 3 ? i + 1 : i + 2}`, port: 51820 },
      ...(i >= 3 && { placement: { roster_loaded: true } }),
    })),
  };
}

const bounds = { slowHostPpm: 999_000, fastControllerPpm: 1_001_000, stopHostNs: 2_000_000_000,
  lostHostNs: 1_000_000_000, initiationRealNs: 1_000_000_000, controllerErrorNs: 1_000_000_000 };
const profile = (extra = {}) => ({ version: 1, provenance: 'measured-lab', evidence: 'lab timing run 7',
  meshDrain: { slowSurvivorPpm: 998_000, fastObserverPpm: 1_002_000,
    survivorClockLossNs: 500_000_000, observerErrorNs: 100_000_000 },
  executions: { [original]: { ...bounds } }, ...extra });

function plan(overrides = {}, deployed = receipt()) {
  return hostLossPlan(deployed, { proof: '2', variant: 'cut', target: 'cnv-lab-h1', witness: 'cnv-lab-c3', workload,
    profile: profile(), profileSha256: 'e'.repeat(64), receiptPath: '/lab/receipt.json', ...overrides });
}

test('phase1 host loss arguments name a proof, variant, slots, witness, profile and new evidence directory', () => {
  const base = ['--proof=1', '--variant=power-off', '--target=cnv-lab-h1', '--witness=cnv-lab-c2', '--receipt=r.json',
    `--workload=${workload}`, '--timing-profile=p.json', '--within-s=120'];
  const parsed = parseHostLossArgs([...base, '/tmp/run']);
  assert.equal(parsed.output, '/tmp/run');
  assert.equal(parsed.withinS, 120);
  assert.equal(parsed.cutS, undefined);
  assert.throws(() => parseHostLossArgs(base), /one new evidence directory/);
  assert.throws(() => parseHostLossArgs([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parseHostLossArgs([...base, '--proof=2', '/tmp/run']), /repeated/);
  assert.throws(() => parseHostLossArgs([...base, '--host=cnv-lab-h1', '/tmp/run']), /Unknown/);
  assert.throws(() => parseHostLossArgs([...base.filter(arg => !arg.startsWith('--witness')), '/tmp/run']), /--witness is required/);
  assert.throws(() => parseHostLossArgs([...base.slice(0, -1), '--within-s=2m', '/tmp/run']), /whole seconds/);
});

test('phase1 host loss plan requires the three-voter deployment, placed hosts, a witness and a qualified profile', () => {
  const cut = plan();
  assert.equal(cut.target.guest, 'cnv-lab-h1');
  assert.equal(cut.survivor.guest, 'cnv-lab-h2');
  assert.equal(cut.cutS, 300);
  assert.deepEqual(cut.voters.map(slot => slot.endpoint), ['198.18.124.1', '198.18.124.2', '198.18.124.3']);
  assert.deepEqual(cut.profile.executions, [original]);
  assert.equal(plan({ proof: '1', variant: 'power-off', withinS: 120 }).withinS, 120);
  assert.throws(() => plan({ proof: '1', variant: 'power-off' }), /stated replacement bound/);
  assert.throws(() => plan({ proof: '1', variant: 'cut', withinS: 120 }), /--variant/);
  assert.throws(() => plan({ proof: '2', variant: 'power-off' }), /--variant/);
  assert.throws(() => plan({ cutS: 60 }), /--cut-s/);
  assert.throws(() => plan({ target: 'cnv-lab-c1' }), /target must be/);
  assert.throws(() => plan({ witness: 'cnv-lab-h1' }), /witness/);
  assert.throws(() => plan({ witness: 'cnv-lab-c4' }), /witness/);
  assert.throws(() => plan({ workload: 'vm' }), /UUID/);
  assert.throws(() => plan({ receiptPath: 'receipt.json' }), /absolute/);
  const four = receipt();
  four.voters = 4;
  assert.throws(() => plan({}, four), /three-voter/);
  const extra = receipt();
  extra.guests.splice(3, 0, { ...extra.guests[2], guest: 'cnv-lab-c4', node_id: node(9), management_ipv4: '192.168.104.20' });
  assert.throws(() => plan({}, extra), /three-voter/);
  const mesh = receipt();
  delete mesh.guests[1].mesh.interface;
  assert.throws(() => plan({}, mesh), /three-voter/);
  const roster = receipt();
  roster.roster.membership.voterSets = [[node(1), node(2), node(4)]];
  assert.throws(() => plan({}, roster), /roster/);
  const unplaced = receipt();
  delete unplaced.guests[4].placement;
  assert.throws(() => plan({}, unplaced), /both hosts/);
  assert.throws(() => plan({}, receipt({ protectedHostFailover: false })), /failover/);
  assert.throws(() => plan({ profile: profile({ provenance: 'measured-native' }) }), /cannot claim measured-native/);
  assert.throws(() => plan({}, receipt({ labLossTiming: false })), /--lab-loss-timing/);
  const shared = receipt();
  shared.guests[0].management_ipv4 = '192.168.104.1';
  assert.equal(plan({}, shared).guests[0].management_ipv4, '192.168.104.1');
  shared.guests[1].management_ipv4 = '192.168.104.2';
  assert.throws(() => plan({}, shared), /three-voter/);
  assert.throws(() => plan({ profile: profile({ meshDrain: undefined }) }), /mesh drain bounds/);
  assert.throws(() => hostLossProfile(profile({ provenance: 'measured-native' }), false), /--lab-loss-timing/);
  for (const invalid of [profile({ provenance: 'unqualified' }), profile({ executions: {} }), profile({ evidence: ' ' }),
    profile({ extra: true }), profile({ executions: { [original]: { ...bounds, stopHostNs: 0 } } }),
    profile({ executions: { [original]: { ...bounds, fastControllerPpm: 999_999 } } })]) {
    assert.throws(() => hostLossProfile(invalid, true), /profile|measured-lab|Profile|execution|Execution/);
  }
});

test('phase1 host loss checks harness ownership of all five slots and parses fault run logs', () => {
  const header = 'NAME\tOWNER\tSTATE\tSTATUS\n';
  const rows = names.map(name => `${name}\tlab\tready\tRunning`).join('\n');
  labSlotsReady(header + rows + '\ncnv-lab-c4\tlab\tready\tStopped\n');
  assert.throws(() => labSlotsReady(rows), /Unexpected lab list/);
  assert.throws(() => labSlotsReady(header + rows.replace('cnv-lab-h2\tlab', 'cnv-lab-h2\tforeign')), /cnv-lab-h2/);
  assert.throws(() => labSlotsReady(header + rows.replace('cnv-lab-c2\tlab\tready\tRunning', 'cnv-lab-c2\tlab\tready\tStopped')), /cnv-lab-c2/);
  assert.throws(() => labSlotsReady(header + rows.split('\n').slice(1).join('\n')), /cnv-lab-c1/);
  assert.deepEqual(parseRunLog('id=abc\nmode=paths\nlab: note\nstatus=1\nstatus=0\n'), { id: 'abc', mode: 'paths', status: '0' });
});

// One simulated Mac clock. Each guest's boot clock equals it, rounded like
// /proc/uptime in clock samples. Guest calls take 20 ms.
function world(planned, scenario = {}) {
  const signals = new EventEmitter();
  const files = new Map();
  const calls = [];
  const written = {};
  const timers = [];
  let clock = 200n * second;
  const t0 = clock;
  const state = { lostAt: null, poweredAt: null, pausedFrom: null, pausedUntil: null, killedAt: null, rounds: 0 };
  const replaceAfter = BigInt(scenario.replaceAfter ?? 60) * second;
  const stopAfter = BigInt(scenario.stopAfter ?? 40) * second;
  const advance = ns => {
    clock += ns;
    for (const timer of timers.splice(0)) {
      if (clock >= timer.at) timer.resolve();
      else timers.push(timer);
    }
  };
  const after = ns => new Promise(resolve => timers.push({ at: clock + ns, resolve }));
  const rounded = () => String(clock - clock % 10_000_000n);
  const repAt = () => state.lostAt === null ? null : state.lostAt + replaceAfter;
  const stopAt = () => state.lostAt === null ? null : state.lostAt + stopAfter;
  const target = planned.target;
  const survivor = planned.survivor;
  const invocation = guest => {
    let base = { 'cnv-lab-c1': '1', 'cnv-lab-c2': '2', 'cnv-lab-c3': '3', 'cnv-lab-h1': '4', 'cnv-lab-h2': '5' }[guest];
    if (guest === target.guest && state.killedAt !== null && clock > state.killedAt && scenario.killRestarts !== false) base = '6';
    if (guest === target.guest && scenario.restartAfterFault && state.lostAt !== null && clock > state.lostAt) base = '7';
    if (guest === survivor.guest && scenario.survivorRestart && state.lostAt !== null && clock > state.lostAt) base = '8';
    return base.repeat(32);
  };
  const row = (at, extra = {}) => ({ workloadId: workload, executionId: original, sender: { nodeId: target.node_id },
    hostBootId: target.boot_id, stage: 'renewal', outcome: 'granted', received: { boot_id: boot(1), boot_ns: String(at) },
    grantDeadlineHostBootNs: String(at + 90n * second), ...extra });
  const receipts = guest => {
    if (guest !== 'cnv-lab-c1' || scenario.noGrant) return [];
    const rows = [];
    const until = state.lostAt === null ? clock : (state.poweredAt ?? state.lostAt);
    for (let at = t0 - 60n * second; at <= until && at <= clock; at += 5n * second) rows.push(row(at));
    const rep = repAt();
    if (rep !== null && clock >= rep && !scenario.noReplacement) {
      const sender = { nodeId: scenario.replacementOnTarget ? target.node_id : survivor.node_id };
      const hostBootId = scenario.replacementOnTarget ? target.boot_id : survivor.boot_id;
      rows.push(row(rep, { executionId: replacementId, sender, hostBootId, stage: 'initial_authority' }));
      for (let at = rep + 5n * second; at <= clock; at += 5n * second) {
        rows.push(row(at, { executionId: replacementId, sender, hostBootId }));
      }
      if (scenario.secondReplacement) {
        rows.push(row(rep + second, { executionId: '40000000-0000-0000-0000-000000000003', sender, hostBootId, stage: 'initial_authority' }));
      }
    }
    return rows.sort((a, b) => (BigInt(a.received.boot_ns) < BigInt(b.received.boot_ns) ? -1 : 1));
  };
  const io = {
    calls, signals, written, files, state,
    hrtime: () => (clock += 1000n),
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    async sleep(ms, signal) {
      if (!signal?.aborted) advance(BigInt(Math.round(ms * 1e6)));
      await new Promise(resolve => setImmediate(resolve));
    },
    mkdir: path => calls.push(['mkdir', path]),
    write: (path, text) => { written[path] = JSON.parse(text); },
    id: () => 'f'.repeat(32),
    readText: path => files.get(path) ?? '',
    async deploy(slot, operation, ...args) {
      calls.push(['deploy', slot.guest, operation, ...args]);
      advance(20_000_000n);
      if (slot === target && state.poweredAt !== null && clock >= state.poweredAt) {
        throw new Error('Guest transfer or verification failed.');
      }
      switch (operation) {
        case 'inspect':
          return { build_sha256: 'a'.repeat(64), address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: scenario.rebooted === slot.guest ? boot(9) : slot.boot_id,
            identity: { installation_id: '30000000-0000-0000-0000-000000000001', node_id: slot.node_id } };
        case 'status':
          if (slot.guest === 'cnv-lab-c1' && state.lostAt !== null) {
            state.rounds++;
            if (state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
          }
          return { boot_id: slot.boot_id, service_state: 'active',
            ...(slot.role === 'control' && { raftLeader: { status: 'known', nodeId: node(1), term: 3 },
              bootstrapOptions: receipt().bootstrap_options,
              lossTiming: scenario.mismatch === slot.guest ? scenario.applied : planned.profile.applied }) };
        case 'host-loss-units': {
          const frozen = slot === target && state.pausedFrom !== null && clock >= state.pausedFrom && clock < state.pausedUntil;
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer: frozen ? 'frozen' : 'running', started_monotonic_us: '1000' });
          return { boot_id: slot.boot_id, realtime_ns: String(real0 + clock), core: unit(invocation(slot.guest)),
            supervisor: slot.role === 'host' ? unit(slot === target ? 'a'.repeat(32) : 'b'.repeat(32)) : null };
        }
        case 'proof4-clock':
          return { boot: slot.boot_id, boottime_ns: rounded(), monotonic_ns: String(clock), monotonic_after_ns: String(clock + 1n),
            realtime_ns: String(real0 + clock), discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        case 'proof4-receipts':
          return receipts(slot.guest);
        case 'proof4-supervisor': {
          if (slot === survivor) {
            const rep = repAt();
            return rep !== null && clock >= rep + second && !scenario.unarmed
              ? [{ execution: args[0], boot: slot.boot_id, deadline_ns: String(rep + 90n * second) }] : [];
          }
          const stop = stopAt();
          return [{ execution: args[0], boot: slot.boot_id, deadline_ns: String(t0 + 90n * second) },
            ...(stop !== null && clock >= stop && !scenario.noStopRecord ? [{ execution: args[0], boot: slot.boot_id, stopped_ns: String(stop) }] : [])];
        }
        case 'proof4-scope': {
          if (slot === survivor) {
            const rep = repAt();
            return { populated: args[0] === replacementId && rep !== null && clock >= rep + second };
          }
          const stop = stopAt();
          return { populated: args[0] === original && (stop === null || clock < stop) };
        }
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async conditions(slot, since) {
      calls.push(['conditions', slot.guest, since]);
      advance(20_000_000n);
      const core = [];
      if (slot.guest === 'cnv-lab-c1' && state.lostAt !== null) {
        const at = (real0 + state.lostAt + 50n * second) / 1000n;
        core.push({ condition: 'protected_host_suspect', node: target.node_id, realtime_us: String(at - 10_000_000n) });
        if (!scenario.noReplacement) core.push({ condition: 'protected_host_loss_recorded', node: target.node_id, realtime_us: String(at) });
        else core.push({ condition: 'no_qualified_timing_profile', node: target.node_id, realtime_us: String(at) });
        if (scenario.falseLoss) core.push({ condition: 'protected_host_loss_recorded', node: survivor.node_id, realtime_us: String(at) });
      }
      return { core, supervisor: slot.role === 'host' ? [] : null };
    },
    lab(args, base) {
      calls.push(['lab', ...args]);
      const [verb] = args;
      let resolve;
      const done = new Promise(r => { resolve = r; });
      if (verb === 'fault-group') {
        const dir = args[5];
        if (scenario.cutFails) {
          files.set(join(dir, 'run.log'), `id=${cutId}\nmode=paths\nstatus=1\n`);
          resolve({ code: 1 });
          return { done };
        }
        state.lostAt = clock + second;
        files.set(join(dir, 'run.log'), `id=${cutId}\nmode=paths\nfrom=${args[1]}\nto=${args[2]}\nseconds=${args[6]}\nstarted=x\n`);
        files.set(join(dir, args[1] + '.log'), `2026-12-20T00:00:00Z uptime=1.00 id=${cutId} ready\n`);
        state.cut = { dir, resolve };
      } else if (verb === 'fault-heal') {
        const { dir, resolve: ended } = state.cut;
        files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + 'heal_requested=x\nfinished=x\ncleanup_status=0\nstatus=0\n');
        ended({ code: 0 });
        resolve({ code: 0 });
      } else if (args[3] === 'guest-power-off') {
        state.lostAt = clock;
        state.poweredAt = clock + 3n * second;
        files.set(join(args[4], 'run.log'), `id=${'1'.repeat(32)}\nmode=guest-power-off\nactor=${args[1]}\npeer=${args[2]}\n` +
          `seconds=0\nstarted=x\n${scenario.unconfirmedPower ? '' : 'stopped=x\n'}finished=x\nstatus=${scenario.unconfirmedPower ? 1 : 0}\n`);
        advance(6n * second);
        resolve({ code: scenario.unconfirmedPower ? 1 : 0 });
      } else if (args[3] === 'daemon-pause') {
        state.pausedFrom = clock + second;
        state.pausedUntil = state.pausedFrom + BigInt(args[5]) * second;
        files.set(join(args[4], 'run.log'), `id=${'2'.repeat(32)}\nmode=daemon-pause\nactor=${args[1]}\nstatus=0\n`);
        after(BigInt(args[5]) * second + 2n * second).then(() => resolve({ code: 0 }));
      } else if (args[3] === 'daemon-kill') {
        state.killedAt = clock;
        files.set(join(args[4], 'run.log'), `id=${'3'.repeat(32)}\nmode=daemon-kill\nactor=${args[1]}\nstatus=0\n`);
        resolve({ code: 0 });
      } else {
        throw new Error('unexpected lab command ' + args.join(' '));
      }
      calls.push(['lab-base', base]);
      return { done };
    },
  };
  return io;
}

async function run(overrides = {}, scenario = {}) {
  const planned = plan(overrides);
  const io = world(planned, scenario);
  let evidence;
  let error;
  try { evidence = await runHostLoss(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
  return { planned, io, evidence: evidence ?? io.written['/evidence/run/host-loss.json'], error };
}

const labCalls = io => io.calls.filter(call => call[0] === 'lab').map(call => call.slice(1));

test('phase1 host loss refuses before any fault without an owned live deployment, execution or profile coverage', async () => {
  for (const [scenario, overrides, pattern] of [
    [{ noGrant: true }, {}, /no renewal grant/],
    [{ rebooted: 'cnv-lab-c2' }, {}, /cnv-lab-c2 is not the receipt's active, owned deployment/],
    [{}, { profile: profile({ executions: { [replacementId]: bounds } }) }, /no bounds for the running execution/],
  ]) {
    const { io, evidence, error } = await run(overrides, scenario);
    assert.match(error.message, pattern);
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.equal(evidence.cleanup, 'none');
    assert.ok(!io.calls.some(call => call[0] === 'conditions'));
  }
});

test('phase1 host loss requires matching applied timing on every voter throughout the fault', async () => {
  // Same input and canonical digest as the daemon's durable status test.
  assert.equal(timingSummary({
    meshDrain: { observerErrorNs: 7, survivorClockLossNs: 6, fastObserverPpm: 1000002, slowSurvivorPpm: 999998 },
    executions: {}, evidence: 'durable local status fixture', provenance: 'unqualified', version: 12,
  }).sha256, 'adf9223c5f7962900c3253f54c7441686fe0cbdb2c14b2f3c012b1c8eda062b9');
  const expected = timingSummary(profile());
  for (const applied of [undefined, { status: 'absent' }, { ...expected, version: '2' },
    { ...expected, sha256: 'f'.repeat(64) }, { ...expected, meshDrain: false },
    { ...expected, provenance: 'measured-native' }]) {
    const { io, error, evidence } = await run({}, { mismatch: 'cnv-lab-c2', applied });
    assert.match(error.message, /cnv-lab-c2: the applied loss profile/);
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
  }
  const { planned, evidence } = await run();
  assert.equal(evidence.status, 'passed');
  assert.deepEqual(evidence.applied_profiles['cnv-lab-c3'], expected);
  evidence.rounds[1].status['cnv-lab-c3'].lossTiming = { ...expected, version: '4' };
  const changed = assessHostLoss(planned, evidence);
  assert.equal(changed.verdict, 'inconclusive');
  assert.match(changed.missing.join(' '), /cnv-lab-c3: applied timing profile unconfirmed during/);
});

test('phase1 host loss proof 1 powers off the target through lab fault and passes only within the stated bound', async () => {
  const { io, evidence, error } = await run({ proof: '1', variant: 'power-off', withinS: 120 });
  assert.equal(error, undefined);
  assert.deepEqual(labCalls(io), [['fault', 'cnv-lab-h1', 'cnv-lab-c3', 'guest-power-off', '/evidence/run/power']]);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  assert.equal(evidence.execution, original);
  assert.equal(evidence.result.replacement.execution, replacementId);
  assert.equal(evidence.result.separation.status, 'pass');
  assert.equal(evidence.result.separation.original_last_execution_by.source, 'lab fault guest-power-off');
  assert.ok(BigInt(evidence.result.elapsed.max_ns) <= 120n * second);
  assert.ok(BigInt(evidence.result.elapsed.min_ns) > 50n * second);
  assert.equal(evidence.faults.power.id, '1'.repeat(32));
  assert.equal(evidence.stated_bound.source, 'operator --within-s');
  assert.ok(evidence.clocks['cnv-lab-c1'].before && evidence.clocks['cnv-lab-c1'].after);
  assert.equal(evidence.clocks['cnv-lab-h1'], undefined, 'a powered-off guest cannot supply a second anchor');
  assert.equal(evidence.identities.after['cnv-lab-h1'], undefined);
  assert.ok(evidence.identities.after['cnv-lab-h2'].supervisor.invocation);

  const late = await run({ proof: '1', variant: 'power-off', withinS: 30 });
  assert.equal(late.evidence.status, 'failed');
  assert.match(late.evidence.result.failures.join(' '), /later than the stated bound|No replacement within/);
  const never = await run({ proof: '1', variant: 'power-off', withinS: 30 }, { replaceAfter: 400 });
  assert.equal(never.evidence.status, 'failed');
  assert.match(never.evidence.result.failures.join(' '), /No replacement within the stated bound/);
  const unconfirmed = await run({ proof: '1', variant: 'power-off', withinS: 120 }, { unconfirmedPower: true });
  assert.equal(unconfirmed.evidence.status, 'inconclusive');
  assert.match(unconfirmed.evidence.result.missing.join(' '), /did not confirm the requested power-off/);
});

test('phase1 host loss proof 2 cuts the target with lab fault-group and needs its supervisor stop before the replacement', async () => {
  const { io, evidence } = await run();
  assert.deepEqual(labCalls(io), [
    ['fault-group', 'cnv-lab-h1', 'cnv-lab-c1,cnv-lab-c2,cnv-lab-c3,cnv-lab-h2', 'paths', '/lab/receipt.json', '/evidence/run/cut', '300'],
    ['fault-heal', cutId],
  ]);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  assert.equal(evidence.cleanup, 'confirmed');
  assert.equal(evidence.faults.cut.id, cutId);
  assert.ok(evidence.faults.cut.mac_heal_requested_ns);
  assert.equal(evidence.result.separation.original_last_execution_by.source, 'target supervisor scope confirmed empty');
  assert.ok(BigInt(evidence.result.separation.minimum_gap_ns) > 15n * second);
  assert.ok(evidence.clocks['cnv-lab-h1'].after, 'the cut target stays reachable for its second anchor');
  assert.deepEqual(evidence.result.loss.recorded, ['cnv-lab-c1']);
  assert.ok(io.calls.some(call => call[0] === 'conditions' && call[1] === 'cnv-lab-h1'));

  const overlap = await run({}, { stopAfter: 90 });
  assert.equal(overlap.evidence.status, 'failed');
  assert.match(overlap.evidence.result.failures.join(' '), /observed running together|stopped only after/);
  const restarted = await run({}, { restartAfterFault: true });
  assert.equal(restarted.evidence.status, 'inconclusive');
  assert.match(restarted.evidence.result.missing.join(' '), /target daemon restarted during a cut/);
  const noRecord = await run({}, { noStopRecord: true });
  assert.equal(noRecord.evidence.status, 'inconclusive');
  assert.match(noRecord.evidence.result.missing.join(' '), /no stop of the original execution/);
  const failedCut = await run({}, { cutFails: true });
  assert.equal(failedCut.evidence.status, 'inconclusive');
  assert.match(failedCut.evidence.result.missing.join(' '), /cut was not confirmed/);
  assert.equal(failedCut.evidence.cleanup, 'unconfirmed');
});

test('phase1 host loss pause and kill variants pass only with the daemon fault observed', async () => {
  const paused = await run({ variant: 'pause' });
  assert.equal(paused.evidence.status, 'passed', JSON.stringify(paused.evidence.result, null, 2));
  assert.deepEqual(labCalls(paused.io)[1], ['fault', 'cnv-lab-h1', 'cnv-lab-c3', 'daemon-pause', '/evidence/run/daemon', '280']);
  assert.ok(paused.evidence.rounds.some(round => round.units['cnv-lab-h1'].core.freezer === 'frozen'));
  assert.equal(paused.evidence.faults.daemon.exit_code, 0);

  const killed = await run({ variant: 'kill' });
  assert.equal(killed.evidence.status, 'passed', JSON.stringify(killed.evidence.result, null, 2));
  assert.deepEqual(labCalls(killed.io)[1], ['fault', 'cnv-lab-h1', 'cnv-lab-c3', 'daemon-kill', '/evidence/run/daemon']);
  assert.notEqual(killed.evidence.identities.before['cnv-lab-h1'].core.invocation,
    killed.evidence.identities.after['cnv-lab-h1'].core.invocation);
  const unseen = await run({ variant: 'kill' }, { killRestarts: false });
  assert.equal(unseen.evidence.status, 'inconclusive');
  assert.match(unseen.evidence.result.missing.join(' '), /No new daemon invocation/);
  const survivor = await run({ variant: 'kill' }, { survivorRestart: true });
  assert.equal(survivor.evidence.status, 'inconclusive');
  assert.match(survivor.evidence.result.missing.join(' '), /cnv-lab-h2: daemon restarted/);
});

test('phase1 host loss checks the guest boot independently during daemon auto-restart', async () => {
  const { planned, evidence } = await run({ variant: 'kill' });
  assert.equal(evidence.status, 'passed');
  const guest = planned.target.guest;
  const round = evidence.rounds[0];
  const unit = round.units[guest];
  // The guest status command intentionally returns only service_state while
  // systemd restarts the killed daemon. The unit reader still samples the boot.
  round.status[guest] = { service_state: 'activating', leader: null };
  unit.core = { ...unit.core, active: 'activating', sub: 'auto-restart' };
  const assess = () => assessHostLoss(planned, evidence);
  assert.equal(assess().verdict, 'passed');
  const sent = round.mac_sent_ns;
  round.mac_sent_ns = String(BigInt(evidence.faults.daemon.mac_spawned_ns) - 1n);
  assert.equal(assess().verdict, 'inconclusive');
  round.mac_sent_ns = sent;
  const exact = structuredClone(unit);
  for (const change of [
    { boot_id: undefined },
    { boot_id: boot(9) },
    { supervisor: { ...exact.supervisor, invocation: '9'.repeat(32) } },
    { core: { ...exact.core, sub: 'running' } },
    { error: 'guest unavailable' },
  ]) {
    round.units[guest] = { ...exact, ...change };
    assert.equal(assess().verdict, 'inconclusive');
  }
  round.units[guest] = exact;
  round.status[guest].service_state = 'active';
  assert.equal(assess().verdict, 'inconclusive');
  round.status[guest] = { service_state: 'activating', boot_id: boot(9) };
  assert.equal(assess().verdict, 'inconclusive');
  round.status[guest].boot_id = planned.target.boot_id;
  round.units[guest].boot_id = boot(9);
  assert.equal(assess().verdict, 'inconclusive');
});

test('phase1 host loss fails a second or misplaced replacement or a false loss and never passes on missing evidence', async () => {
  for (const [scenario, pattern] of [
    [{ secondReplacement: true }, /More than one replacement execution/],
    [{ replacementOnTarget: true }, /unexpected host/],
    [{ falseLoss: true }, /loss recorded for node .*not the target/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', JSON.stringify(evidence.result.missing));
    assert.match(evidence.result.failures.join(' '), pattern);
  }
  const refused = await run({}, { noReplacement: true });
  assert.equal(refused.evidence.status, 'inconclusive');
  assert.match(refused.evidence.result.missing.join(' '), /refused the loss: cnv-lab-c1: no_qualified_timing_profile/);
  const unarmed = await run({}, { unarmed: true });
  assert.equal(unarmed.evidence.status, 'inconclusive');

  // Re-assess saved evidence with one piece removed or changed.
  const { planned, evidence } = await run();
  const reassess = change => {
    const copy = structuredClone(evidence);
    change(copy);
    return assessHostLoss(planned, copy);
  };
  assert.equal(reassess(() => {}).verdict, 'passed');
  assert.equal(reassess(copy => { delete copy.receipts['cnv-lab-c2']; }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.clocks['cnv-lab-h1'].after = undefined; }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.identities.after['cnv-lab-c3'].boot_id = boot(9); }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.identities.after['cnv-lab-h1'].supervisor.invocation = '9'.repeat(32); }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { delete copy.conditions['cnv-lab-c1']; }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.rounds.forEach(round => { delete round.replacement_scope; }); }).verdict, 'inconclusive');
  // Move the replacement's first receipt before the original stop.
  const early = reassess(copy => {
    const row = copy.receipts['cnv-lab-c1'].find(row => row.stage === 'initial_authority');
    row.received.boot_ns = String(BigInt(copy.supervisor.target.find(row => row.stopped_ns).stopped_ns) - second);
  });
  assert.equal(early.verdict, 'inconclusive');
  assert.match(early.missing.join(' '), /touch or overlap/);
  assert.equal(reassess(copy => { copy.errors.push('observe: Guest transfer or verification failed.'); }).verdict, 'inconclusive');
});

test('phase1 host loss heals the cut and records an interruption as inconclusive', async () => {
  const { io, evidence } = await run({ variant: 'pause' }, { interruptAtRound: 3 });
  assert.equal(evidence.status, 'inconclusive');
  assert.equal(evidence.interrupted.signal, 'SIGTERM');
  assert.match(evidence.result.missing.join(' '), /Interrupted by SIGTERM/);
  assert.deepEqual(labCalls(io).at(-1), ['fault-heal', cutId]);
  assert.equal(evidence.faults.daemon.exit_code, 0, 'the pause is awaited until it thaws');
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
});

test('phase1 host loss leaves no heal or child drain timer pending after success', async () => {
  const planned = plan();
  const io = world(planned);
  const real = defaultIo(receipt()).sleep;
  const bounds = [hostLossLimits.heal_wait_s * 1000, hostLossLimits.child_margin_s * 1000];
  const simulated = io.sleep;
  const started = [];
  let pending = 0;
  // Only the two bounds that race a lab child run on real timers.
  io.sleep = (ms, signal) => {
    if (!bounds.includes(ms)) return simulated(ms, signal);
    started.push(ms);
    pending++;
    return real(ms, signal).finally(() => { pending--; });
  };
  const evidence = await runHostLoss(planned, io, '/evidence/run');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  assert.deepEqual(started, [90_000, 30_000]);
  assert.equal(pending, 0);
});

test('phase1 guest reports only validated daemon and supervisor unit identities', t => {
  const root = mkdtempSync(join(tmpdir(), 'host-loss-guest-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const guest = join(root, 'guest');
  const bin = join(root, 'bin');
  const pin = 'a'.repeat(64);
  for (const dir of [bin, join(guest, 'opt/canaveral-lab-managed'), join(guest, 'proc/sys/kernel/random')]) mkdirSync(dir, { recursive: true });
  writeFileSync(join(guest, 'proc/sys/kernel/random/boot_id'), boot(4) + '\n');
  const owner = slot => JSON.stringify({ build_sha256: pin, guest: 'cnv-lab-' + slot, address: '192.168.104.11' });
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  stub('ip', '#!/bin/sh\necho \'[{"addr_info":[{"local":"192.168.104.11"}]}]\'\n');
  stub('stat', '#!/bin/sh\necho 0:755\n');
  stub('date', '#!/bin/sh\necho 1766000000123456789\n');
  stub('systemctl', `#!/bin/bash
[[ $1 == show && $2 == --property=* && $3 == -- ]] || exit 2
case $4 in
  canaveral-core.service) printf 'MainPID=812\\nActiveState=active\\nSubState=running\\nInvocationID=%s\\nNRestarts=%s\\nFreezerState=frozen\\nExecMainStartTimestampMonotonic=4123456\\nEnvironment=TOKEN=secret\\n' "\${LAB_INVOCATION-${'c'.repeat(32)}}" "\${LAB_RESTARTS:-1}" ;;
  canaveral-supervisor.service) printf 'ActiveState=active\\nSubState=running\\nInvocationID=${'d'.repeat(32)}\\nMainPID=640\\nNRestarts=0\\nFreezerState=running\\nExecMainStartTimestampMonotonic=3000000\\n' ;;
  *) exit 2 ;;
esac
`);
  const script = readFileSync(fileURLToPath(new URL('./phase1-deploy-guest.sh', import.meta.url)), 'utf8')
    .replaceAll('$EUID == 0', '1 == 1')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc)\//g, match => '$LAB_GUEST' + match);
  const call = (slot, endpoint, env = {}, args = []) => {
    writeFileSync(join(guest, 'opt/canaveral-lab-managed/owner'), owner(slot));
    return spawnSync('/bin/bash', ['-c', script, 'phase1-deploy-guest', '--privileged', pin, 'cnv-lab-' + slot, endpoint,
      'host-loss-units', ...args], { cwd: guest, encoding: 'utf8',
      env: { ...process.env, PATH: bin + ':' + process.env.PATH, LAB_GUEST: guest, ...env } });
  };
  const host = call('h1', '198.18.124.5');
  assert.equal(host.status, 0, host.stderr);
  assert.deepEqual(JSON.parse(host.stdout), {
    boot_id: boot(4), realtime_ns: '1766000000123456789',
    core: { active: 'active', sub: 'running', invocation: 'c'.repeat(32), main_pid: 812, restarts: 1, freezer: 'frozen', started_monotonic_us: '4123456' },
    supervisor: { active: 'active', sub: 'running', invocation: 'd'.repeat(32), main_pid: 640, restarts: 0, freezer: 'running', started_monotonic_us: '3000000' },
  });
  assert.doesNotMatch(host.stdout, /secret/);
  const control = call('c2', '198.18.124.2');
  assert.equal(control.status, 0, control.stderr);
  assert.equal(JSON.parse(control.stdout).supervisor, null);
  assert.equal(JSON.parse(call('c2', '198.18.124.2', { LAB_INVOCATION: '' }).stdout).core.invocation, null);
  assert.match(call('c2', '198.18.124.2', { LAB_INVOCATION: 'x; rm -rf /' }).stderr, /unexpected daemon unit properties/);
  assert.match(call('c2', '198.18.124.2', { LAB_RESTARTS: '-1' }).stderr, /unexpected daemon unit properties/);
  assert.match(call('c2', '198.18.124.2', {}, ['extra']).stderr, /takes no arguments/);
});

test('phase1 host loss entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'host-loss-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./host-loss.mjs', import.meta.url));
  const args = ['--proof=2', '--variant=cut', '--target=cnv-lab-h1', '--witness=cnv-lab-c3', '--receipt=r.json',
    `--workload=${workload}`, '--timing-profile=p.json', join(root, 'run')];
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
  assert.equal(unprofiled.status, 1);
  assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
  const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
  assert.equal(empty.status, 1);
  assert.match(empty.stderr, /lab host-loss: Unexpected lab list output/);
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
