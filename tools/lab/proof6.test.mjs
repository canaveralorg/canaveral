// Offline tests for phase1 proof 6. None starts Lima, a guest, a fault or a
// VM: the lab commands and guest verbs are simulated.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { digest } from './phase1-transfer.mjs';
import { boundRules, measurementKind, measurementSetReference, timingSummary } from './loss-timing.mjs';
import { assessProof6, defaultIo, eligibilityGap, endpointOperation, harnessRevision, parseProof6Args, proof6LabControls,
  proof6Limits, proof6Plan, runProof6, stagedOptions } from './proof6.mjs';

const names = ['c1', 'c2', 'c3', 'h1', 'h2'].map(slot => 'cvl-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const execution = '40000000-0000-0000-0000-000000000001';
const workload = '50000000-0000-0000-0000-000000000001';
const installation = '30000000-0000-0000-0000-000000000001';
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;
const n4 = node(7);

function receipt(options = {}) {
  return {
    status: 'deployed', voters: 3, build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40), installation_id: installation,
    raft_leader: { status: 'known', nodeId: node(1), term: 3 },
    roster: { membership: { voterSets: [[node(1), node(2), node(3)]] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true, ...options },
    lab_controls: { raftCuts: false, lossTimingProfile: true },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 3 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 2}`, raft_port: i < 3 ? 7101 : null,
      mesh: { endpoint: `198.18.124.${i < 3 ? i + 1 : i + 2}` },
      ...(i >= 3 && { placement: { roster_loaded: true } }),
    })),
  };
}

const bounds = { slowHostPpm: 999_000, fastControllerPpm: 1_001_000, stopHostNs: 2_000_000_000,
  lostHostNs: 1_000_000_000, initiationRealNs: 1_000_000_000, controllerErrorNs: 1_000_000_000 };
const profile = (extra = {}) => ({ version: 2, provenance: 'measured-lab', evidence: 'lab timing run 8',
  meshDrain: { slowSurvivorPpm: 998_000, fastObserverPpm: 1_002_000, survivorClockLossNs: 500_000_000,
    observerErrorNs: 100_000_000 },
  executions: { [execution]: { ...bounds } }, ...extra });
const lossRun = (extra = {}) => ({ label: 'linux-arm64-vm', proof: 1, variant: 'power-off', run_id: 'f'.repeat(32),
  status: 'passed', installation_id: installation, build_sha256: 'a'.repeat(64), finished_utc: '2026-12-19T23:00:00Z',
  timing_profile: { version: 1, provenance: 'measured-lab', sha256: 'c'.repeat(64) },
  result: { verdict: 'passed', loss: { recorded: ['cvl-lab-c2'] } }, ...extra });

function plan(overrides = {}, deployed = receipt()) {
  return proof6Plan(deployed, { workload, witness: 'cvl-lab-c3', profile: profile(), profileSha256: 'e'.repeat(64),
    receiptPath: '/lab/receipt.json', lossEvidence: lossRun(), lossEvidenceSha256: 'd'.repeat(64), ...overrides });
}

test('phase1 proof 6 arguments name the receipt, workload, profile, witness and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`, '--timing-profile=p.json', '--witness=cvl-lab-c3'];
  const parsed = parseProof6Args([...base, '--loss-evidence=l.json', '--pause-s=15', '/tmp/run']);
  assert.deepEqual(parsed, { receiptPath: 'r.json', workload, profilePath: 'p.json', witness: 'cvl-lab-c3',
    lossEvidencePath: 'l.json', pauseS: 15, output: '/tmp/run' });
  assert.equal(parseProof6Args([...base, '/tmp/run']).lossEvidencePath, undefined);
  assert.throws(() => parseProof6Args(base), /one new evidence directory/);
  assert.throws(() => parseProof6Args([...base, '--witness=cvl-lab-h1', '/tmp/run']), /repeated/);
  assert.throws(() => parseProof6Args([...base, '--target=cvl-lab-h1', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof6Args([...base.slice(1), '/tmp/run']), /--receipt is required/);
  assert.throws(() => parseProof6Args([...base, '--pause-s=1m', '/tmp/run']), /whole seconds/);
});

test('phase1 proof 6 plan requires the three-voter deployment with failover, a spare c4 and a matching loss reference', () => {
  const planned = plan();
  assert.deepEqual(planned.voters.map(slot => slot.guest), ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3']);
  assert.equal(planned.pauseS, 20);
  assert.equal(planned.lossReference.proof, 1);
  assert.deepEqual(planned.lossReference.recorded_by, ['cvl-lab-c2']);
  assert.equal(plan({ lossEvidence: undefined }).lossReference, null);
  assert.equal(plan({}, { ...receipt(), raft_leader: { status: 'known', nodeId: node(2), term: 4 } }).seed.guest, 'cvl-lab-c1',
    'the live leader, not the receipt, decides');
  const four = receipt();
  four.voters = 4;
  assert.throws(() => plan({}, four), /three-voter/);
  const extra = receipt();
  extra.guests.splice(3, 0, { ...extra.guests[2], guest: 'cvl-lab-c4', node_id: n4, management_ipv4: '192.168.104.20' });
  assert.throws(() => plan({}, extra), /three-voter/);
  const roster = receipt();
  roster.roster.membership.voterSets = [[node(1), node(2), n4]];
  assert.throws(() => plan({}, roster), /roster/);
  assert.throws(() => plan({}, receipt({ protectedHostFailover: false })), /failover/);
  assert.throws(() => plan({}, receipt({ ordinaryRenewal: false })), /renewal/);
  const unplaced = receipt();
  delete unplaced.guests[3].placement;
  assert.throws(() => plan({}, unplaced), /placement/);
  assert.throws(() => plan({ witness: 'cvl-lab-c1' }), /witness/);
  assert.throws(() => plan({ witness: 'cvl-lab-c4' }), /witness/);
  assert.throws(() => plan({ pauseS: 5 }), /--pause-s/);
  assert.throws(() => plan({ pauseS: 60 }), /--pause-s/);
  assert.throws(() => plan({ workload: 'vm' }), /reservation UUID from workloadId/);
  assert.throws(() => plan({ receiptPath: 'receipt.json' }), /absolute/);
  assert.throws(() => plan({ profile: profile({ provenance: 'measured-native' }) }), /cannot claim measured-native/);
  assert.throws(() => plan({ profile: profile({ meshDrain: undefined }) }), /mesh drain bounds/);
  assert.throws(() => plan({}, receipt({ labLossTiming: false })), /--lab-loss-timing/);
  assert.deepEqual(planned.profile.applied, timingSummary(profile()));
  // user-v2 shares eth0: a guest may hold .1 while the gateway takes .2.
  const shared = receipt();
  shared.guests[0].management_ipv4 = '192.168.104.1';
  assert.equal(plan({}, shared).guests[0].management_ipv4, '192.168.104.1');
  shared.guests[1].management_ipv4 = '192.168.104.2';
  assert.throws(() => plan({}, shared), /three-voter/);
  // lab_controls as lab deploy records them; an older receipt installed neither.
  assert.deepEqual(planned.labControls, { raftCuts: false, lossTimingProfile: true });
  const legacy = receipt();
  delete legacy.lab_controls;
  assert.deepEqual(plan({}, legacy).labControls, { raftCuts: false, lossTimingProfile: false });
  for (const invalid of [null, [], { raftCuts: true }, { raftCuts: 1, lossTimingProfile: false },
    { raftCuts: true, lossTimingProfile: false, extra: true }]) {
    assert.throws(() => proof6LabControls(invalid), /lab_controls/);
    assert.throws(() => plan({}, { ...receipt(), lab_controls: invalid }), /lab_controls/);
  }
  assert.deepEqual(stagedOptions({ raftCuts: false, lossTimingProfile: false }), ['--ordinary-renewal']);
  assert.deepEqual(stagedOptions({ raftCuts: true, lossTimingProfile: true }),
    ['--ordinary-renewal', '--lab-raft-cuts', '--lab-loss-profile']);
  for (const reference of [lossRun({ installation_id: node(9) }), lossRun({ build_sha256: 'f'.repeat(64) }),
    lossRun({ status: 'inconclusive' }), lossRun({ proof: 4 }), lossRun({ result: { verdict: 'passed', loss: { recorded: [] } } }),
    lossRun({ timing_profile: { version: 3, provenance: 'measured-lab' } }),
    lossRun({ timing_profile: { version: 1, provenance: 'measured-native' } })]) {
    assert.throws(() => plan({ lossEvidence: reference }), /loss evidence/);
  }
  assert.match(endpointOperation(n4), /^[0-9a-f]{8}-[0-9a-f]{4}-8[0-9a-f]{3}-a[0-9a-f]{3}-[0-9a-f]{12}$/);
  assert.equal(endpointOperation(n4), endpointOperation(n4));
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
  const c4 = { identity: null, active: false, replicated: false, learner: false, endpoints: false, staged: false,
    ...(scenario.learner && { identity: { installation_id: installation, node_id: n4, replicated: true }, active: true, replicated: true,
      learner: true, endpoints: true, staged: true }) };
  const plannedLab = scenario.labSettings ?? { lab_raft_cuts: false, lab_loss_timing_profile: true };
  const noLab = { lab_raft_cuts: false, lab_loss_timing_profile: false };
  // Each control reports its applied profile; a scenario can change one
  // guest's report from a given point.
  const lossTiming = guest => {
    const changed = scenario.timing?.guest === guest && (scenario.timing.from ?? (() => true))(state);
    return changed ? scenario.timing.value : planned.profile.applied;
  };
  const roleOf = guest => guest === 'cvl-lab-c4'
    ? (membership.voterSets[0].includes(n4) ? 'voter' : c4.learner ? 'learner' : 'unverified')
    : guest === 'cvl-lab-c1' ? undefined : 'voter';
  const membership = { voterSets: [[node(1), node(2), node(3)]], index: 40, pending: null, kinds: [] };
  if (scenario.pending) {
    Object.assign(c4, { identity: { installation_id: installation, node_id: n4 }, staged: true });
    membership.pending = { operationId: '70000000-0000-0000-0000-000000000001', kind: scenario.pending,
      nodes: scenario.pendingNodes ?? [n4], change: scenario.pending === 'add_learner' ? { AddLearner: { node: n4 } }
        : { Transition: { voters: [node(1), node(2), node(3), n4], departing: {} } } };
  }
  const state = { pauseFrom: null, pauseUntil: null, electedAt: null, rounds: 0, confirmations: 0 };
  const advance = ns => {
    clock += ns;
    for (const timer of timers.splice(0)) {
      if (clock >= timer.at) timer.resolve();
      else timers.push(timer);
    }
  };
  const after = ns => new Promise(resolve => timers.push({ at: clock + ns, resolve }));
  const rounded = () => String(clock - clock % 10_000_000n);
  const successor = scenario.successor ?? node(2);
  const leaderAt = at => (state.electedAt !== null && at >= state.electedAt && !scenario.noElection
    ? { status: 'known', nodeId: successor, term: 4 } : { status: 'known', nodeId: scenario.leader ?? node(1), term: 3 });
  const guestOf = id => ({ [node(1)]: 'cvl-lab-c1', [node(2)]: 'cvl-lab-c2', [node(3)]: 'cvl-lab-c3', [n4]: 'cvl-lab-c4' })[id];
  const bootOf = guest => guest === 'cvl-lab-c4' ? boot(7) : boot(names.indexOf(guest) + 1);
  const paused = () => state.pauseFrom !== null && clock >= state.pauseFrom && clock < state.pauseUntil;
  const target = planned.guests[3];
  const stopAt = scenario.stopAfterElection ? () => state.electedAt && state.electedAt + 30n * second : () => null;
  // Each voter logs the receipts it decided: c1 before the pause, the
  // successor after the election, nobody while the leader is frozen.
  const receipts = guest => {
    const rows = [];
    for (let at = t0 - 60n * second; at <= clock; at += 5n * second) {
      const frozen = state.pauseFrom !== null && at >= state.pauseFrom && (state.electedAt === null || at < state.electedAt);
      if (frozen || (scenario.noRenewAfter && state.electedAt !== null && at >= state.electedAt)) continue;
      if (guestOf(leaderAt(at).nodeId) !== guest) continue;
      if (stopAt() && at >= stopAt()) continue;
      rows.push({ workloadId: workload, executionId: execution, sender: { nodeId: target.node_id }, hostBootId: target.boot_id,
        stage: 'renewal', outcome: 'granted', received: { boot_id: bootOf(guest), boot_ns: String(at) },
        grantDeadlineHostBootNs: String(at + 90n * second) });
    }
    if (scenario.secondExecution && guest === 'cvl-lab-c2' && state.electedAt !== null) {
      rows.push({ ...rows.at(-1), executionId: '40000000-0000-0000-0000-000000000009', stage: 'initial_authority' });
    }
    return rows;
  };
  const kindOf = change => change.Transition ? 'transition_voters' : change.UpdateEndpoints ? 'update_endpoints' : 'add_learner';
  const io = {
    calls, signals, written, files, state, membership,
    hrtime: () => (clock += 1000n),
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    async sleep(ms, signal) {
      if (!signal?.aborted) advance(BigInt(Math.round(ms * 1e6)));
      await new Promise(resolve => setImmediate(resolve));
    },
    mkdir: path => calls.push(['mkdir', path]),
    write: (path, text) => { calls.push(['write', path]); written[path] = JSON.parse(text); },
    id: () => 'f'.repeat(32),
    harness: () => scenario.harness ?? { revision: 'c'.repeat(40), dirty: false },
    uuid: () => '60000000-0000-0000-0000-00000000000' + (membership.kinds.length + 1),
    readText: path => files.get(path) ?? '',
    async deploy(slot, operation, args = [], input) {
      calls.push(['deploy', slot.guest, operation, ...args]);
      advance(20_000_000n);
      if (scenario.failOn === operation) throw new Error(`Guest ${operation} failed.`);
      const control = /^cvl-lab-c/.test(slot.guest);
      switch (operation) {
        case 'inspect':
          if (slot.guest === 'cvl-lab-c4') {
            return { build_sha256: scenario.c4Build ?? 'a'.repeat(64), address: scenario.c4Address ?? '192.168.104.20',
              boot_id: boot(7), active: c4.active, pending: false, replacing_build: false, identity: c4.identity,
              replicated: c4.replicated, mesh_endpoints: scenario.c4Mesh ?? null,
              lab_settings: scenario.c4Settings !== undefined ? scenario.c4Settings : c4.staged ? plannedLab : null,
              lab_guest: scenario.c4Guest ?? true, ...(state.electedAt !== null && scenario.afterSpare) };
          }
          return { build_sha256: 'a'.repeat(64), address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: slot.boot_id, identity: { installation_id: installation, node_id: slot.node_id },
            lab_settings: control ? plannedLab : noLab, lab_guest: true };
        case 'lab-controls':
          assert.ok(control && (slot.guest !== 'cvl-lab-c4' || c4.active), 'lab-controls needs an active control service');
          return slot.guest === 'cvl-lab-c4' && scenario.c4Running ? scenario.c4Running : plannedLab;
        case 'status':
          if (slot.guest === 'cvl-lab-c1' && paused()) throw new Error('Guest transfer or verification failed.');
          if (slot.guest === 'cvl-lab-c2' && state.electedAt !== null) {
            state.rounds++;
            if (state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
          }
          // Between the promotion and the pause, a scenario may replace one
          // voter's answer: a leader, an Error or undefined for the usual one.
          let confirming;
          if (state.pauseFrom === null && membership.voterSets[0].includes(n4) && slot.guest === scenario.confirm?.guest) {
            confirming = scenario.confirm.answer(++state.confirmations, signals, advance);
            if (confirming instanceof Error) throw confirming;
          }
          // c3 may report c4 as leader in one status read only.
          const glimpse = scenario.c4Seen && slot.guest === 'cvl-lab-c3' && state.rounds === scenario.c4Seen;
          return { boot_id: slot.guest === 'cvl-lab-c4' ? boot(7) : slot.boot_id, service_state: 'active', mesh: { gate: 'open' },
            ...(control && { raftLeader: confirming ?? (glimpse ? { status: 'known', nodeId: n4, term: 4 } : leaderAt(clock)), controlJoinRole: roleOf(slot.guest),
              bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
              ...(lossTiming(slot.guest) !== undefined && { lossTiming: lossTiming(slot.guest) }) }) };
        case 'host-loss-units': {
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer: slot.guest === 'cvl-lab-c1' && paused() ? 'frozen' : 'running', started_monotonic_us: '1000' });
          const index = slot.guest === 'cvl-lab-c4' ? 7 : names.indexOf(slot.guest) + 1;
          return { boot_id: slot.guest === 'cvl-lab-c4' ? boot(7) : slot.boot_id, realtime_ns: String(real0 + clock),
            core: unit(String(index).repeat(32)), supervisor: slot.role === 'host' ? unit('a'.repeat(31) + index) : null };
        }
        case 'roster':
          return { controlSet: { current: { voterSets: membership.voterSets, term: 3, index: membership.index, leader: node(1) },
            pending: membership.pending, progress: c4.learner ? [{ nodeId: n4, promotionBlocker: null }] : [] },
          nodes: [...planned.guests.map(row => ({ id: row.node_id, state: 'active' })),
            ...(c4.identity ? [{ id: n4, state: 'active' }] : [])] };
        case 'stage': c4.staged = true; return {};
        case 'offer': return { joinString: 'cnv1.offer' };
        case 'join': assert.equal(input.joinString, 'cnv1.offer'); c4.identity = { installation_id: installation, node_id: n4 }; return {};
        case 'grant-control': return {};
        case 'request-control': return { AddLearner: { node: n4 } };
        case 'install': c4.active = true; return {};
        case 'endpoints': return { UpdateEndpoints: { node: n4 } };
        case 'membership-receipt': return c4.endpoints ? { position: { index: 1 } } : { missing: true };
        case 'membership': {
          assert.equal(slot.guest, 'cvl-lab-c1');
          if (input.action === 'prepare') {
            membership.pending = { operationId: args[0], kind: kindOf(input.change), nodes: [n4], change: input.change };
          } else if (input.action === 'apply') {
            const { kind } = membership.pending;
            membership.kinds.push(kind);
            if (kind === 'add_learner') Object.assign(c4, { learner: true, replicated: true });
            if (kind === 'update_endpoints') c4.endpoints = true;
            if (kind === 'transition_voters' && !scenario.noTransition) membership.voterSets = [membership.pending.change.Transition.voters];
            membership.pending = null;
            membership.index++;
            if (kind === 'transition_voters' && scenario.slowTransition) advance(BigInt(scenario.slowTransition) * second);
          }
          return { position: { index: membership.index } };
        }
        case 'proof4-clock':
          return { boot: bootOf(slot.guest), boottime_ns: rounded(), monotonic_ns: String(clock), monotonic_after_ns: String(clock + 1n),
            realtime_ns: String(real0 + clock), discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        case 'proof4-receipts': return scenario.noGrant ? [] : receipts(slot.guest);
        case 'proof4-supervisor':
          return [{ execution: args[0], boot: slot.boot_id, deadline_ns: String(t0 + 90n * second) },
            ...(stopAt() && clock >= stopAt() ? [{ execution: args[0], boot: slot.boot_id, stopped_ns: String(stopAt()) }] : [])];
        case 'proof4-scope':
          return { populated: slot === target && args[0] === execution && !(stopAt() && clock >= stopAt()) };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async conditions(slot, since) {
      calls.push(['conditions', slot.guest, since]);
      advance(20_000_000n);
      const at = String((real0 + clock) / 1000n);
      const core = [];
      if (slot.guest === 'cvl-lab-c2' && scenario.lossRecorded) core.push({ condition: 'protected_host_loss_recorded', node: target.node_id, realtime_us: at });
      if (slot.guest === 'cvl-lab-c2' && scenario.disabled) core.push({ condition: 'no_qualified_timing_profile', node: target.node_id, realtime_us: at });
      if (slot.guest === 'cvl-lab-c2' && scenario.suspect) core.push({ condition: 'protected_host_suspect', node: target.node_id, realtime_us: at });
      if (slot.guest === 'cvl-lab-c2' && scenario.admission) core.push({ condition: 'loss_raft_admission_refused', node: target.node_id, realtime_us: at });
      return { core, supervisor: null };
    },
    lab(args, base) {
      calls.push(['lab', ...args]);
      let resolve;
      const done = new Promise(r => { resolve = r; });
      assert.deepEqual(args.slice(0, 4), ['fault', 'cvl-lab-c1', planned.witness.guest, 'daemon-pause']);
      state.pauseFrom = clock + second;
      state.pauseUntil = state.pauseFrom + BigInt(args[5]) * second;
      state.electedAt = state.pauseFrom + 3n * second;
      files.set(join(args[4], 'run.log'), `id=${'2'.repeat(32)}\nmode=daemon-pause\nactor=${args[1]}\npeer=${args[2]}\nstatus=${scenario.pauseFails ? 1 : 0}\n`);
      after(BigInt(args[5]) * second + 2n * second).then(() => resolve({ code: scenario.pauseFails ? 1 : 0 }));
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
  try { evidence = await runProof6(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
  return { planned, io, evidence: evidence ?? io.written['/evidence/run/proof6.json'], error };
}

const labCalls = io => io.calls.filter(call => call[0] === 'lab').map(call => call.slice(1));
const changing = io => io.calls.filter(call => call[0] === 'deploy' &&
  ['stage', 'offer', 'join', 'grant-control', 'install', 'membership'].includes(call[2]));

test('phase1 proof 6 refuses before any membership change or fault without c1 leading, a spare c4 or a live execution', async () => {
  for (const [scenario, pattern] of [
    [{ leader: node(2) }, /agree that cvl-lab-c1 leads/],
    [{ c4Build: 'f'.repeat(64) }, /cvl-lab-c4 must hold the staged build/],
    [{ c4Mesh: ['198.18.124.1'] }, /cvl-lab-c4 must hold the staged build, no mesh/],
    [{ noGrant: true }, /no renewal grant/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error.message, pattern);
    assert.deepEqual(labCalls(io), []);
    assert.deepEqual(changing(io), []);
    assert.equal(evidence.status, 'refused');
    assert.equal(evidence.cleanup, 'none');
  }
  const { error } = await run({ profile: profile({ executions: { [node(9)]: bounds } }) });
  assert.match(error.message, /no bounds for the running execution/);
});

test('phase1 proof 6 refuses before any change unless every voter shows the exact applied profile and loss settings', async () => {
  const expected = timingSummary(profile());
  assert.equal(eligibilityGap({ bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
    lossTiming: expected }, expected), null);
  assert.match(eligibilityGap({ lossTiming: expected }, expected), /no bootstrapOptions/);
  assert.match(eligibilityGap(undefined, expected), /no local status/);
  for (const [value, pattern] of [
    [undefined, /no lossTiming in local status/], [{ status: 'absent' }, /no applied loss timing profile/],
    [{ ...expected, version: '1' }, /different applied/], [{ ...expected, sha256: 'f'.repeat(64) }, /different applied/],
    [{ ...expected, meshDrain: false }, /different applied/], [{ ...expected, provenance: 'unqualified' }, /different applied/],
  ]) {
    const { io, evidence, error } = await run({}, { timing: { guest: 'cvl-lab-c2', value } });
    assert.match(error.message, /cvl-lab-c2: the loss path is not eligible for --timing-profile/);
    assert.match(error.message, pattern);
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(labCalls(io), []);
    assert.deepEqual(changing(io), []);
  }
});

test('phase1 proof 6 checks the c4 descriptor and lab controls before any change, also after an interruption', async () => {
  const other = { lab_raft_cuts: true, lab_loss_timing_profile: true };
  for (const [overrides, scenario, pattern] of [
    [{}, { c4Settings: other }, /cvl-lab-c4 must report an installed configuration with the receipt's lab_controls/],
    [{}, { c4Settings: null, learner: true }, /cvl-lab-c4 must report an installed configuration/],
    [{}, { c4Settings: undefined, c4Guest: false }, /lab guest marker/],
    [{}, { learner: true, c4Running: other }, /cvl-lab-c4: the running service's lab control settings differ/],
    [{}, { labSettings: other }, /cvl-lab-c1: the installed lab control settings differ/],
    [{}, { c4Address: '192.168.104.2' }, /cvl-lab-c4 must hold the staged build/],
    [{}, { pending: 'transition_voters' }, /nothing pending but c4's own staging/],
    [{}, { pending: 'add_learner', pendingNodes: [node(9)] }, /nothing pending but c4's own staging/],
  ]) {
    const { io, evidence, error } = await run(overrides, scenario);
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(changing(io), []);
    assert.deepEqual(labCalls(io), []);
  }
  // .1 is a guest only while .2 is the gateway; c4 may not take .2 then.
  const shared = receipt();
  shared.guests[0].management_ipv4 = '192.168.104.1';
  const planned = plan({}, shared);
  const refused = world(planned, { c4Address: '192.168.104.2' });
  await assert.rejects(runProof6(planned, refused, '/evidence/run'), /cvl-lab-c4 must hold the staged build/);
  // An interrupted add_learner for c4 resumes; nothing is enrolled twice.
  const resumed = await run({}, { pending: 'add_learner' });
  assert.equal(resumed.evidence.status, 'passed', JSON.stringify(resumed.evidence.result?.missing ?? resumed.error));
  assert.deepEqual(resumed.evidence.staging.steps.map(step => step.step),
    ['resume add_learner', 'install', 'update_endpoints', 'caught_up']);
  assert.ok(!resumed.io.calls.some(call => call[0] === 'deploy' && ['stage', 'offer', 'join'].includes(call[2])));
  assert.deepEqual(resumed.io.membership.kinds, ['add_learner', 'update_endpoints', 'transition_voters']);
  // An installed c4 that does not run with the receipt's settings stops staging before the window.
  const drifted = await run({}, { c4Running: other });
  assert.equal(drifted.evidence.status, 'inconclusive');
  assert.match(drifted.evidence.result.missing.join(' '), /stage: cvl-lab-c4: the running service's lab control settings differ/);
  assert.deepEqual(labCalls(drifted.io), []);
  assert.ok(!drifted.io.membership.kinds.includes('transition_voters'));
});

test('phase1 proof 6 can stop at a verified learner without promoting or pausing', async () => {
  const argv = ['--receipt=r.json', `--workload=${workload}`, '--timing-profile=p.json',
    '--witness=cvl-lab-c3', '--stage-only', '/tmp/learner'];
  assert.equal(parseProof6Args(argv).stageOnly, true);
  assert.throws(() => parseProof6Args([...argv, '--stage-only']), /epeated/);
  assert.throws(() => parseProof6Args([...argv, '--pause-s=15']), /pause-s/);
  assert.throws(() => parseProof6Args([...argv, '--stage-only=false']), /Unknown/);
  for (const learner of [false, true]) {
    const { io, evidence, error } = await run({ stageOnly: true }, { learner });
    assert.equal(error, undefined);
    assert.equal(evidence.status, 'staged', JSON.stringify(evidence.errors));
    assert.equal(evidence.cleanup, 'none');
    assert.equal(evidence.result, undefined);
    assert.equal(evidence.staged.status.controlJoinRole, 'learner');
    assert.equal(evidence.staged.node_id, n4);
    assert.equal(evidence.staging.resumed, learner);
    assert.deepEqual(io.membership.voterSets, [[node(1), node(2), node(3)]]);
    assert.deepEqual(io.membership.kinds, learner ? [] : ['add_learner', 'update_endpoints']);
    assert.deepEqual(labCalls(io), []);
    assert.deepEqual(evidence.activation, {});
    assert.deepEqual(evidence.faults, {});
    assert.deepEqual(evidence.clocks, {});
    assert.equal(evidence.started_utc, undefined);
    assert.equal(evidence.membership_after.current.voterSets[0].length, 3);
    assert.ok(io.written['/evidence/run/restore.json']);
    assert.equal(io.signals.listenerCount('SIGTERM'), 0);
  }
  const drift = await run({ stageOnly: true }, { c4Running: {} });
  assert.equal(drift.evidence.status, 'staging_failed');
  assert.equal(drift.evidence.stage_only, true);
  assert.equal(drift.evidence.pause_s, null);
  assert.equal(drift.evidence.result, undefined);
  assert.match(drift.evidence.errors.join(' '), /stage: .*running service's lab control settings differ/);
  assert.equal(drift.evidence.cleanup, 'none');
  assert.ok(!drift.io.membership.kinds.includes('transition_voters'));
  assert.ok(drift.io.written['/evidence/run/restore.json']);
  assert.deepEqual(labCalls(drift.io), []);
  const rejected = await run({ stageOnly: true }, { c4Build: 'f'.repeat(64) });
  assert.equal(rejected.evidence.status, 'refused');
  assert.deepEqual(rejected.io.membership.kinds, []);
  assert.deepEqual(labCalls(rejected.io), []);
});

test('phase1 proof 6 stages c4 as a learner, promotes it and pauses the leader inside one lease', async () => {
  const { io, evidence, error, planned } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  assert.deepEqual(io.membership.kinds, ['add_learner', 'update_endpoints', 'transition_voters']);
  assert.deepEqual(io.membership.voterSets, [[node(1), node(2), node(3), n4]]);
  assert.deepEqual(labCalls(io), [['fault', 'cvl-lab-c1', 'cvl-lab-c3', 'daemon-pause', '/evidence/run/pause', '20']]);
  assert.deepEqual(evidence.staging.steps.map(step => step.step),
    ['stage', 'join', 'add_learner', 'install', 'update_endpoints', 'caught_up']);
  const { activation, election, window, loss_path: lossPath, renewals } = evidence.result;
  assert.ok(BigInt(activation.latest_ns) <= BigInt(election.earliest_ns), 'activation and election stay distinct');
  assert.equal(election.successor_guest, 'cvl-lab-c2');
  assert.equal(window.within_one_lease, true);
  assert.ok(BigInt(window.observed_until_ns) >= BigInt(window.required_until_ns));
  assert.equal(lossPath.status, 'enabled');
  assert.equal(lossPath.commitment, 'applied');
  assert.deepEqual(lossPath.profile.applied, planned.profile.applied);
  assert.equal(evidence.lab_controls.recorded, true);
  assert.deepEqual(evidence.lab_controls.installed['cvl-lab-c4'], { lab_raft_cuts: false, lab_loss_timing_profile: true });
  assert.equal(evidence.staged_descriptor.lab_settings, null);
  assert.equal(evidence.staged.status.controlJoinRole, 'learner');
  assert.equal(evidence.activation.statuses['cvl-lab-c4'].controlJoinRole, 'voter');
  assert.deepEqual(evidence.applied_profiles.before['cvl-lab-c2'].lossTiming, planned.profile.applied);
  assert.ok(renewals.after_both_from_successor > 0);
  assert.equal(evidence.cleanup, 'confirmed');
  assert.match(evidence.restore, /lab reset --confirm/);
  // The membership change precedes the pause, which precedes collection.
  const order = io.calls.filter(call => (call[0] === 'deploy' && call[2] === 'membership') || call[0] === 'lab');
  assert.equal(order.at(-1)[0], 'lab');
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
});

test('phase1 proof 6 waits for all four voters to confirm the initial leader and term before the pause', async () => {
  const unknown = { status: 'unknown', reason: 'quorum_unavailable' };
  const leader = (n, term) => ({ status: 'known', nodeId: node(n), term });
  // Each voter's successive answers; after them it answers as usual.
  const answers = (guest, ...list) => ({ guest, answer: read => list[read - 1] });
  const forever = (guest, answer) => ({ guest, answer });

  // c4 confirms a moment after c1 to c3: the same run goes on to pass.
  const slow = await run({}, { confirm: answers('cvl-lab-c4', unknown, unknown, unknown) });
  assert.equal(slow.evidence.status, 'passed', JSON.stringify(slow.evidence.result.missing));
  const { polls } = slow.evidence.activation;
  assert.deepEqual(polls.map(poll => poll.statuses['cvl-lab-c4'].leader.status), ['unknown', 'unknown', 'unknown', 'known']);
  assert.ok(polls.every(poll => poll.statuses['cvl-lab-c1'].leader.term === 3 && poll.mac_sent_ns && poll.mac_received_ns));
  assert.deepEqual(slow.evidence.activation.statuses, polls.at(-1).statuses);
  assert.equal(labCalls(slow.io).length, 1);
  assert.ok(BigInt(polls.at(-1).mac_received_ns) <= BigInt(slow.evidence.faults.pause.mac_spawned_ns));

  // A voter that never confirms ends the wait inside its bound, without a pause.
  const never = await run({}, { confirm: forever('cvl-lab-c4', () => unknown) });
  assert.equal(never.evidence.status, 'inconclusive');
  assert.deepEqual(labCalls(never.io), []);
  assert.match(never.evidence.result.missing.join(' '), /did not all confirm cvl-lab-c1 leading in term 3/);
  const waited = never.evidence.activation.polls;
  assert.ok(waited.length > 1);
  assert.ok(BigInt(waited.at(-1).mac_sent_ns) - BigInt(waited[0].mac_sent_ns) <= BigInt(proof6Limits.confirm_s) * second);
  assert.equal(never.evidence.activation.leader_after, null);

  // Another known leader or term ends it at once, also after unknown polls.
  for (const [confirm, count] of [
    [answers('cvl-lab-c3', leader(2, 3)), 1],
    [answers('cvl-lab-c2', leader(1, 4)), 1],
    [answers('cvl-lab-c4', unknown, leader(1, 4)), 2],
  ]) {
    const changed = await run({}, { confirm });
    assert.equal(changed.evidence.status, 'inconclusive');
    assert.deepEqual(labCalls(changed.io), []);
    assert.match(changed.evidence.result.missing.join(' '), /leader changed during the membership change/);
    assert.equal(changed.evidence.activation.polls.length, count);
  }

  // A leader or term seen only while confirming still counts for coverage.
  const unmeasured = await run({}, { confirm: answers('cvl-lab-c3', { status: 'known', nodeId: n4, term: 4 }) });
  assert.equal(unmeasured.evidence.result.loss_path.coverage, 'unmeasured_leader');
  assert.ok(unmeasured.evidence.result.loss_path.unmeasured_leadership.some(seen => seen.where === 'confirmation poll 0'));
  const skipped = await run({}, { confirm: answers('cvl-lab-c3', leader(2, 5)) });
  assert.equal(skipped.evidence.result.loss_path.first_unobserved_term, 4);

  // An unreadable status or a signal during the wait ends it without a pause.
  for (const [confirm, pattern] of [
    [answers('cvl-lab-c4', unknown, new Error('Guest transfer failed.')), /activate: Guest transfer failed/],
    [{ guest: 'cvl-lab-c4', answer: (read, signals) => { if (read === 2) signals.emit('SIGTERM'); return unknown; } },
      /Interrupted before the leader pause/],
  ]) {
    const stopped = await run({}, { confirm });
    assert.equal(stopped.evidence.status, 'inconclusive');
    assert.deepEqual(labCalls(stopped.io), []);
    assert.match(stopped.evidence.result.missing.join(' '), pattern);
    assert.equal(stopped.evidence.activation.polls.length, 2);
  }

  // The assessment reads every kept poll, not only the last one.
  const reassess = change => {
    const copy = structuredClone(slow.evidence);
    change(copy.activation.polls[0].statuses['cvl-lab-c4']);
    return assessProof6(slow.planned, copy);
  };
  assert.equal(reassess(() => {}).verdict, 'passed');
  const gap = reassess(status => { status.lossTiming = null; });
  assert.equal(gap.loss_path.status, 'unshown');
  assert.match(gap.missing.join(' '), /cvl-lab-c4 \(confirmation poll 0: no lossTiming/);
  const other = reassess(status => { status.leader = leader(2, 3); });
  assert.equal(other.verdict, 'inconclusive');
  assert.match(other.missing.join(' '), /not observed settled with cvl-lab-c1 still leading/);
});

test('phase1 proof 6 pauses c1 only inside the confirmation budget and the lease', async () => {
  const unknown = { status: 'unknown', reason: 'quorum_unavailable' };
  const noPause = ({ io, evidence }) => {
    assert.equal(evidence.status, 'inconclusive');
    assert.deepEqual(labCalls(io), []);
    assert.deepEqual(evidence.faults, {});
    assert.equal(evidence.cleanup, 'none');
    assert.match(evidence.result.missing.join(' '), /did not all confirm cvl-lab-c1 leading in term 3 .*in time to pause/);
    assert.equal(evidence.result.activation, null);
  };
  // A slow transition that used up the lease starts no poll and no fault.
  const spent = await run({}, { slowTransition: 95 });
  noPause(spent);
  assert.deepEqual(spent.evidence.activation.polls, []);

  // All four agree, but the poll ends after the budget, or inside the budget
  // and after the lease.
  for (const [slowTransition, slow] of [[0, 16n], [80, 11n]]) {
    const late = await run({}, { slowTransition,
      confirm: { guest: 'cvl-lab-c4', answer: (read, signals, advance) => { advance(slow * second); } } });
    noPause(late);
    assert.equal(late.evidence.activation.polls.length, 1);
    assert.equal(late.evidence.activation.leader_after.term, 3, 'the late agreement is kept');
  }

  // A wait that overruns the budget starts no further poll.
  const planned = plan();
  const io = world(planned, { confirm: { guest: 'cvl-lab-c4', answer: () => unknown } });
  const wait = io.sleep;
  io.sleep = (ms, signal) => wait(io.state.confirmations && ms === 500 ? 20_000 : ms, signal);
  const overrun = await runProof6(planned, io, '/evidence/run');
  noPause({ io, evidence: overrun });
  assert.equal(overrun.activation.polls.length, 1);
});

test('phase1 proof 6 rederives the confirmation from the raw polls and rejects evidence that disagrees', async () => {
  const unknown = { status: 'unknown', reason: 'quorum_unavailable' };
  const { planned, evidence } = await run({},
    { confirm: { guest: 'cvl-lab-c4', answer: read => (read < 3 ? unknown : undefined) } });
  // As read back from proof6.json: the summary is a copy of the last poll.
  const reassess = change => {
    const copy = JSON.parse(JSON.stringify(evidence));
    change(copy, copy.activation, copy.activation.polls.at(-1));
    return assessProof6(planned, copy);
  };
  assert.equal(reassess(() => {}).verdict, 'passed');
  const settled = BigInt(evidence.activation.confirmed_mac_ns);
  const budget = String(settled + BigInt(proof6Limits.confirm_s) * second);
  const mirror = (act, last) => { act.statuses = structuredClone(last.statuses); };
  for (const [change, reason] of [
    [(copy, act) => { delete act.polls; }, /no confirmation poll/],
    [(copy, act) => { act.polls = []; }, /no confirmation poll/],
    [(copy, act) => { act.polls[0].mac_sent_ns = String(settled - 1n); }, /poll 0 is out of order/],
    [(copy, act) => { act.polls[1].mac_sent_ns = String(BigInt(act.polls[0].mac_received_ns) - 1n); }, /poll 1 is out of order/],
    [(copy, act) => { delete act.polls[1].mac_received_ns; }, /poll 1 is out of order/],
    [(copy, act, last) => { last.mac_received_ns = budget; }, /poll 2 ended after the time allowed/],
    [(copy, act, last) => { act.requested_mac_ns = String(BigInt(last.mac_received_ns) - 90n * second); },
      /poll 2 ended after the time allowed/],
    [copy => { copy.faults.pause.mac_spawned_ns = budget; }, /pause began after the time allowed/],
    [(copy, act, last) => { copy.faults.pause.mac_spawned_ns = last.mac_sent_ns; }, /no leader pause after the last poll/],
    [copy => { delete copy.faults.pause.mac_spawned_ns; }, /no leader pause after the last poll/],
    [(copy, act, last) => { delete last.statuses['cvl-lab-c4']; mirror(act, last); }, /does not show all four voters/],
    [(copy, act, last) => { last.statuses['cvl-lab-c2'].leader = unknown; mirror(act, last); }, /does not show all four voters/],
    [(copy, act, last) => { last.statuses['cvl-lab-c3'] = { error: 'unavailable' }; mirror(act, last); },
      /does not show all four voters/],
    [(copy, act, last) => { last.statuses['cvl-lab-c2'].leader = unknown; }, /does not show all four voters/],
    [(copy, act) => { act.statuses['cvl-lab-c2'].leader = unknown; }, /summary does not match the last poll/],
    [(copy, act) => { delete act.statuses; }, /summary does not match the last poll/],
    [(copy, act) => { act.leader_after.term = 4; }, /summary does not match the last poll/],
    [(copy, act) => { act.membership.voterSets = [[node(1), node(2), node(3)]]; }, /settled roster is not the four voters/],
    [(copy, act) => { act.voters_after = [node(1), node(2), node(3)]; }, /settled roster is not the four voters/],
    [copy => { copy.leader_before.nodeId = node(2); }, /cvl-lab-c1 was not the recorded leader/],
    [copy => { copy.leader_before.term = 2; }, /a poll names another leader or term/],
    [copy => { delete copy.leader_before; }, /a poll names another leader or term/],
  ]) {
    const result = reassess(change);
    assert.equal(result.verdict, 'inconclusive', String(reason));
    assert.equal(result.activation, null, String(reason));
    assert.match(result.missing.join(' '), reason);
  }
  // Loss eligibility reads the raw last poll, whatever the summary says.
  const gap = reassess((copy, act, last) => { last.statuses['cvl-lab-c2'].lossTiming = null; });
  assert.equal(gap.loss_path.status, 'unshown');
  assert.match(gap.missing.join(' '), /cvl-lab-c2 \(after the promotion: no lossTiming/);
  // A definite failure still outranks a rejected confirmation.
  const lost = reassess((copy, act, last) => {
    last.mac_received_ns = budget;
    copy.conditions['cvl-lab-c2'].core.push({ condition: 'protected_host_loss_recorded', node: node(4),
      realtime_us: String((real0 + settled) / 1000n) });
  });
  assert.equal(lost.verdict, 'failed');
});

test('phase1 proof 6 resumes from a caught-up c4 learner without enrolling it again', async () => {
  const { io, evidence } = await run({}, { learner: true });
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
  assert.equal(evidence.staging.resumed, true);
  assert.deepEqual(io.membership.kinds, ['transition_voters']);
  assert.ok(!io.calls.some(call => call[0] === 'deploy' && ['stage', 'offer', 'join', 'install'].includes(call[2])));
});

test('phase1 proof 6 is never positive when the loss path is disabled or unshown', async () => {
  // Eligibility comes from the voters' applied status over the window; an
  // earlier destructive proof 1 is an optional reference, not a requirement.
  const unreferenced = await run({ lossEvidence: undefined });
  assert.equal(unreferenced.evidence.status, 'passed', JSON.stringify(unreferenced.evidence.result.missing));
  assert.equal(unreferenced.evidence.result.loss_path.status, 'enabled');
  assert.equal(unreferenced.evidence.result.loss_path.reference, null);
  const changed = { ...timingSummary(profile()), version: '3' };
  for (const [value, pattern] of [[changed, /round [0-9]+: a different applied loss timing profile/],
    [undefined, /no lossTiming in local status/], [{ status: 'absent' }, /no applied loss timing profile/]]) {
    const unshown = await run({}, { timing: { guest: 'cvl-lab-c3', value, from: state => state.electedAt !== null && state.rounds > 2 } });
    assert.equal(unshown.evidence.status, 'inconclusive');
    assert.equal(unshown.evidence.result.loss_path.status, 'unshown');
    assert.equal(unshown.evidence.result.loss_path.commitment, 'unconfirmed');
    assert.match(unshown.evidence.result.missing.join(' '), /not shown eligible throughout.*cvl-lab-c3/);
    assert.match(unshown.evidence.result.missing.join(' '), pattern);
  }
  // A frozen c1 is not asked; an unreadable status from an asked voter is a gap.
  const { planned, evidence } = unreferenced;
  const gap = structuredClone(evidence);
  gap.rounds[2].status['cvl-lab-c4'] = { error: 'Guest transfer or verification failed.' };
  assert.match(assessProof6(planned, gap).missing.join(' '), /cvl-lab-c4 \(round 2: an unreadable local status/);
  const silent = structuredClone(evidence);
  for (const round of silent.rounds) delete round.status['cvl-lab-c1'];
  assert.match(assessProof6(planned, silent).missing.join(' '), /cvl-lab-c1 \(after the pause: never answered/);
  const learnerGap = structuredClone(evidence);
  learnerGap.staged.status.lossTiming = null;
  assert.match(assessProof6(planned, learnerGap).missing.join(' '), /cvl-lab-c4 \(as a learner: no lossTiming/);
  const flags = structuredClone(evidence);
  flags.election.statuses['cvl-lab-c2'].bootstrapOptions = { ordinaryRenewal: true, protectedHostFailover: false, labLossTiming: true };
  assert.match(assessProof6(planned, flags).missing.join(' '), /cvl-lab-c2 \(at the election: bootstrap options/);
  const disabled = await run({}, { disabled: true });
  assert.equal(disabled.evidence.status, 'inconclusive');
  assert.equal(disabled.evidence.result.loss_path.status, 'disabled');
  assert.match(disabled.evidence.result.missing.join(' '), /Losses are disabled.*no_qualified_timing_profile/);
  const suspect = await run({}, { suspect: true });
  assert.equal(suspect.evidence.status, 'passed');
  assert.match(suspect.evidence.result.notes.join(' '), /Suspicion without a record: .*protected_host_suspect/);
  // Raft refuses admission while the loss wait runs: normal during suspicion.
  const admission = await run({}, { admission: true });
  assert.equal(admission.evidence.status, 'passed', JSON.stringify(admission.evidence.result.missing));
  assert.equal(admission.evidence.result.loss_path.status, 'enabled');
  assert.match(admission.evidence.result.loss_path.blocked.join(' '), /cvl-lab-c2: loss_raft_admission_refused/);
  assert.match(admission.evidence.result.notes.join(' '), /Raft refused loss admission while the wait was still running/);
});

test('phase1 proof 6 fails an early loss, a stopped execution or a second execution', async () => {
  for (const [scenario, pattern] of [
    [{ lossRecorded: true }, /recorded lost while renewals continued/],
    [{ stopAfterElection: true }, /supervisor stopped the protected execution/],
    [{ secondExecution: true }, /another execution/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', JSON.stringify(evidence.result.missing));
    assert.match(evidence.result.failures.join(' '), pattern);
  }
});

test('phase1 proof 6 is inconclusive without a distinct election, activation, renewal or full observation', async () => {
  for (const [scenario, pattern] of [
    [{ noElection: true }, /did not agree on a successor/],
    [{ noTransition: true }, /four-voter roster did not settle/],
    [{ noRenewAfter: true }, /No renewal grant from the successor/],
    [{ slowTransition: 87 }, /do not fit in one 90 s lease/],
    [{ pauseFails: true }, /leader pause was not observed and completed/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'inconclusive', JSON.stringify(evidence.result.failures));
    assert.match(evidence.result.missing.join(' '), pattern);
  }
  const interrupted = await run({}, { interruptAtRound: 4 });
  assert.equal(interrupted.evidence.status, 'inconclusive');
  assert.match(interrupted.evidence.result.missing.join(' '), /Interrupted by SIGTERM/);
  assert.equal(interrupted.evidence.faults.pause.exit_code, 0, 'the pause is awaited until it thaws');
  assert.equal(interrupted.io.signals.listenerCount('SIGTERM'), 0);

  const { planned, evidence } = await run();
  const reassess = change => {
    const copy = structuredClone(evidence);
    change(copy);
    return assessProof6(planned, copy);
  };
  assert.equal(reassess(() => {}).verdict, 'passed');
  assert.equal(reassess(copy => { delete copy.receipts['cvl-lab-c4']; }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.clocks['cvl-lab-c2'].after = undefined; }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.identities.after['cvl-lab-c1'].core.invocation = '9'.repeat(32); }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.election.successor = { ...copy.election.successor, nodeId: node(1) }; }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.activation.leader_after = { ...copy.activation.leader_after, term: 4 }; }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { copy.rounds = copy.rounds.slice(0, 5); }).verdict, 'inconclusive');
  assert.equal(reassess(copy => { delete copy.conditions['cvl-lab-c3']; }).verdict, 'inconclusive');
  const discipline = reassess(copy => { copy.clocks['cvl-lab-c4'].after.discipline = { ...copy.clocks['cvl-lab-c4'].after.discipline, tick_us: 9_999 }; });
  assert.match(discipline.missing.join(' '), /cvl-lab-c4: clock calibration discipline changed/);
  const otherBoot = reassess(copy => { copy.clocks['cvl-lab-c3'].before.boot = boot(9); });
  assert.match(otherBoot.missing.join(' '), /cvl-lab-c3: clock calibration on another boot/);
  const partial = reassess(copy => { copy.calibrated = copy.calibrated.filter(name => name !== 'cvl-lab-c4'); });
  assert.match(partial.missing.join(' '), /calibrated guests are not the voters/);
  const removed = reassess(copy => { copy.membership_after.current.voterSets = [[node(1), node(2), n4]]; });
  assert.equal(removed.verdict, 'failed');
  assert.match(removed.failures.join(' '), /original voter is missing/);
  const unread = reassess(copy => { copy.membership_after = { error: 'unavailable' }; });
  assert.match(unread.missing.join(' '), /control set after the run was not read/);
  const role = reassess(copy => {
    copy.activation.statuses['cvl-lab-c4'].controlJoinRole = 'learner';
    for (const round of copy.rounds) if (round.status['cvl-lab-c4']) round.status['cvl-lab-c4'].controlJoinRole = null;
  });
  assert.match(role.missing.join(' '), /never reported controlJoinRole voter/);
  const undated = reassess(copy => { delete copy.identities.before['cvl-lab-c3'].realtime_ns; });
  assert.match(undated.missing.join(' '), /cvl-lab-c3: no start time bounds its loss conditions/);
  const early = reassess(copy => { copy.election.not_before_mac_ns = String(BigInt(copy.activation.confirmed_mac_ns) - second); });
  assert.match(early.missing.join(' '), /not shown after the membership change/);
});

// One measured execution on h1. The controller and observer bounds include
// the learner. Only the original five mesh guests supply survivor samples.
function measured(options = {}) {
  const values = { ...bounds, ...profile().meshDrain };
  const measurementBytes = [];
  for (const [bound, rule] of Object.entries(boundRules)) {
    const subjects = rule.subjects === 'host' ? [4] : rule.subjects === 'voters' ? [1, 2, 3, 7] : [1, 2, 3, 4, 5];
    for (const n of subjects) {
      if (n === 7 && options.skip === bound) continue;
      const subject = { node_id: node(n), boot_id: boot(n) };
      if (n === 7) Object.assign(subject, options.subject);
      measurementBytes.push(Buffer.from(JSON.stringify({
        kind: measurementKind, schema: 1, provenance: 'measured-lab', installation_id: installation,
        build_sha256: receipt().build_sha256, commit: receipt().commit, bound, subject,
        conservative_value: String(values[bound] + (n === 7 && options.tighter === bound ? 1 : 0)),
        samples: 40, method: 'Simulated guest clocks.',
      })));
    }
  }
  const evidence = measurementSetReference(measurementBytes.map(bytes => ({ sha256: digest(bytes) })));
  const input = profile({ evidence });
  return { measurementBytes, profile: input, profileSha256: digest(Buffer.from(JSON.stringify(input))) };
}

test('phase1 proof 6 credits a measured learner elected on its original boot only with the bound receipts', async () => {
  const args = ['--receipt=r', '--workload=' + workload, '--witness=cvl-lab-c3', '--timing-profile=p', 'out'];
  const samples = ['--measurement=a', '--measurement=b'];
  assert.deepEqual(parseProof6Args([...args, ...samples]).measurementPaths, ['a', 'b']);
  for (const bad of [['--measurement='], ['--measurement=a', '--stage-only'], Array(65).fill('--measurement=a')]) {
    assert.throws(() => parseProof6Args([...args, ...bad]));
  }
  const input = measured();
  const { planned, evidence, error } = await run(input, { learner: true, successor: n4 });
  assert.equal(evidence.status, 'passed', error?.message ?? JSON.stringify(evidence.result?.missing));
  assert.equal(evidence.result.election.successor_guest, 'cvl-lab-c4');
  const path = evidence.result.loss_path;
  assert.equal(path.status, 'enabled');
  assert.deepEqual(path.measured_voters, [...names.slice(0, 3), 'cvl-lab-c4']);
  assert.deepEqual(path.unmeasured_voters, []);
  assert.equal(evidence.loss_coverage.measurement_set, input.profile.evidence);
  assert.equal(evidence.loss_coverage.before.boot_id, boot(7));
  assert.deepEqual(evidence.loss_coverage.after, evidence.loss_coverage.before);
  const saved = JSON.parse(JSON.stringify(evidence));
  assert.equal(assessProof6(planned, saved).verdict, 'passed');
  // Neither a derived list nor the text in the report is a substitute for
  // the receipt bytes at reassessment.
  const unbound = plan({ ...input, measurementBytes: undefined });
  unbound.measuredVoters = path.measured_voters;
  const rejected = assessProof6(unbound, saved);
  assert.equal(rejected.verdict, 'inconclusive');
  assert.equal(rejected.loss_path.coverage, 'unmeasured_leader');
  for (const change of [
    e => { e.loss_coverage.before.identity.node_id = node(9); },
    e => { e.loss_coverage.after.boot_id = boot(9); },
    e => { e.loss_coverage.after.build_sha256 = 'f'.repeat(64); },
    e => { delete e.loss_coverage.after; },
    e => { e.loss_coverage.measurement_set += '0'; },
    e => { e.staged.management_ipv4 = '192.168.104.40'; },
  ]) {
    const copy = structuredClone(saved);
    change(copy);
    const grade = assessProof6(planned, copy);
    assert.equal(grade.verdict, 'inconclusive');
    assert.equal(grade.loss_path.coverage, 'unmeasured_leader');
  }
  // Opting in binds the whole run even if an original voter wins.
  const second = await run(measured(), { learner: true, successor: node(2) });
  assert.equal(second.evidence.status, 'passed');
  assert.equal(second.evidence.result.election.successor_guest, 'cvl-lab-c2');
  assert.equal(assessProof6(unbound, second.evidence).verdict, 'inconclusive');
  input.measurementBytes.pop();
  assert.equal(assessProof6(plan(input), saved).verdict, 'inconclusive');
});

test('phase1 proof 6 refuses incomplete or mismatched learner measurements before a promotion or a pause', async () => {
  const multiple = measured();
  multiple.profile.executions[node(9)] = bounds;
  const changed = measured();
  changed.measurementBytes[0] = Buffer.concat([changed.measurementBytes[0], Buffer.from(' ')]);
  for (const [input, learner, reason] of [
    [measured(), false, /inspection/],
    [multiple, true, /exactly one execution/],
    [changed, true, /profile evidence/],
    [measured({ subject: { boot_id: boot(9) } }), true, /outside this deployment/],
    [measured({ subject: { node_id: node(9) } }), true, /outside this deployment/],
    [measured({ skip: 'controllerErrorNs' }), true, /missing.*measurement/i],
    [measured({ skip: 'fastObserverPpm' }), true, /missing.*measurement/i],
    [measured({ tighter: 'observerErrorNs' }), true, /observerErrorNs/],
  ]) {
    const { io, error, evidence } = await run(input, { learner, successor: n4 });
    assert.equal(evidence.status, 'refused');
    assert.match(error.message, reason);
    assert.equal(evidence.result, undefined);
    assert.deepEqual(changing(io), []);
    assert.deepEqual(labCalls(io), []);
  }
  const drift = await run(measured(), { learner: true, successor: n4, afterSpare: { boot_id: boot(9) } });
  assert.equal(drift.evidence.status, 'inconclusive');
  assert.equal(drift.evidence.result.loss_path.coverage, 'unmeasured_leader');
  assert.equal(drift.evidence.cleanup, 'confirmed');
});

test('phase1 proof 6 is inconclusive with the loss path unshown when the unmeasured c4 is elected or seen leading', async () => {
  // Measured voters lead throughout: covered, and both lists are recorded.
  const { planned, evidence } = await run();
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
  assert.deepEqual(evidence.loss_coverage.measured_voters, ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3']);
  assert.deepEqual(evidence.loss_coverage.unmeasured_voters, ['cvl-lab-c4']);
  const covered = evidence.result.loss_path;
  assert.deepEqual([covered.status, covered.coverage, covered.unmeasured_leadership], ['enabled', 'measured_leaders', []]);
  assert.deepEqual(covered.measured_voters, ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3']);
  assert.deepEqual(covered.unmeasured_voters, ['cvl-lab-c4']);
  assert.ok(evidence.election.polls.length > 0 && evidence.election.polls.every(poll => poll.leaders));

  // c4 elected: it applied the exact digest, but its controller error was never measured.
  const elected = await run({}, { successor: n4 });
  const lossPath = elected.evidence.result.loss_path;
  assert.equal(elected.evidence.status, 'inconclusive');
  assert.deepEqual([lossPath.status, lossPath.commitment, lossPath.coverage], ['unshown', 'applied', 'unmeasured_leader']);
  assert.equal(elected.evidence.result.election.successor_guest, 'cvl-lab-c4', 'the observed election is kept');
  assert.ok(lossPath.unmeasured_leadership.some(seen => seen.where === 'elected' && seen.guest === 'cvl-lab-c4'));
  assert.match(elected.evidence.result.missing.join(' '),
    /cvl-lab-c4 was elected .*controller error only on cvl-lab-c1, cvl-lab-c2, cvl-lab-c3; the loss path is unshown/);
  assert.deepEqual(elected.evidence.result.failures, []);

  // c4 seen leading by one voter in one observation round only.
  const glimpsed = await run({}, { c4Seen: 10 });
  const seen = glimpsed.evidence.result.loss_path.unmeasured_leadership;
  assert.equal(glimpsed.evidence.status, 'inconclusive');
  assert.equal(glimpsed.evidence.result.loss_path.status, 'unshown');
  assert.equal(glimpsed.evidence.result.election.successor_guest, 'cvl-lab-c2');
  assert.equal(seen.length, 1);
  assert.match(seen[0].where, /^round [0-9]+$/);
  assert.equal(seen[0].reported_by, 'cvl-lab-c3');
  const round = glimpsed.evidence.rounds.find(other => `round ${other.index}` === seen[0].where);
  assert.equal(round.status['cvl-lab-c3'].leader.nodeId, n4, 'the direct observation is preserved');
  assert.match(glimpsed.evidence.result.missing.join(' '), /cvl-lab-c4 was seen leading \(round [0-9]+\)/);

  // Any single report counts: an election poll, a host, a status after the promotion.
  const reassess = change => {
    const copy = structuredClone(evidence);
    change(copy);
    return assessProof6(planned, copy);
  };
  const leader4 = { status: 'known', nodeId: n4, term: 4 };
  for (const [change, where] of [
    [copy => { copy.election.polls[0].leaders['cvl-lab-c3'] = leader4; }, 'election poll 0'],
    [copy => { copy.rounds[3].status['cvl-lab-h1'].leader = leader4; }, 'round 3'],
    [copy => { copy.activation.statuses['cvl-lab-c4'].leader = leader4; }, 'after the promotion'],
  ]) {
    const result = reassess(change);
    assert.equal(result.verdict, 'inconclusive', where);
    assert.equal(result.loss_path.status, 'unshown', where);
    assert.ok(result.loss_path.unmeasured_leadership.some(other => other.where === where), where);
  }
  // A brief c4 term can fit between polls. Its own grant still proves it
  // led, even when the term sampled after the decision names a later term.
  const grant = reassess(copy => {
    copy.receipts['cvl-lab-c4'].push({ ...copy.receipts['cvl-lab-c2'].at(-1),
      raftTermSampledAfterDecision: 6 });
  });
  assert.equal(grant.verdict, 'inconclusive');
  assert.equal(grant.loss_path.coverage, 'unmeasured_leader');
  assert.equal(grant.loss_path.unmeasured_leadership[0].where, 'grant receipt');
  const sampled = reassess(copy => {
    copy.receipts['cvl-lab-c4'].push({ ...copy.receipts['cvl-lab-c2'].at(-1),
      outcome: 'refused', raftRoleSampledAfterDecision: 'leader', raftTermSampledAfterDecision: 4 });
  });
  assert.equal(sampled.verdict, 'inconclusive');
  assert.equal(sampled.loss_path.unmeasured_leadership[0].where, 'sampled leader');
  for (const change of [
    copy => { copy.rounds.at(-1).status['cvl-lab-c3'].leader = { ...leader4, nodeId: node(2), term: 6 }; },
    copy => { copy.receipts['cvl-lab-c2'].at(-1).raftTermSampledAfterDecision = 5; },
  ]) {
    const gap = reassess(change);
    assert.equal(gap.verdict, 'inconclusive');
    assert.equal(gap.loss_path.status, 'unshown');
    assert.equal(gap.loss_path.coverage, 'unobserved_term');
    assert.equal(gap.loss_path.first_unobserved_term, 5);
  }
  // A measured voter elected is not an unmeasured leader.
  assert.equal(reassess(copy => { copy.election.polls[0].leaders['cvl-lab-c3'] = { ...leader4, nodeId: node(3) }; })
    .loss_path.coverage, 'measured_leaders');

  // Stronger verdicts stay: an early loss still fails, a disabled path stays disabled.
  const lost = await run({}, { successor: n4, lossRecorded: true });
  assert.equal(lost.evidence.status, 'failed');
  assert.match(lost.evidence.result.failures.join(' '), /recorded lost while renewals continued/);
  const disabled = await run({}, { successor: n4, disabled: true });
  assert.equal(disabled.evidence.status, 'inconclusive');
  assert.equal(disabled.evidence.result.loss_path.status, 'disabled');
  assert.equal(disabled.evidence.result.loss_path.coverage, 'unmeasured_leader');
});

test('phase1 proof 6 records the harness revision and marks the reset hint before the first staging change, also when it fails', async () => {
  const restore = '/evidence/run/restore.json';
  const { io, evidence } = await run();
  assert.deepEqual(evidence.harness, { revision: 'c'.repeat(40), dirty: false });
  assert.equal(evidence.staging.first_change, 'stage');
  assert.match(evidence.restore, /lab reset --confirm/);
  assert.deepEqual(io.written[restore].first_change, 'stage');
  const index = call => io.calls.findIndex(call);
  assert.ok(index(call => call[0] === 'write' && call[1] === restore) <
    index(call => call[0] === 'deploy' && call[2] === 'stage'), 'the hint is on disk before the first change');
  assert.deepEqual(evidence.staging.attempts.slice(0, 3).map(attempt => attempt.step), ['stage', 'offer', 'join']);

  // A failed first change still leaves the hint, in the evidence and on disk.
  for (const failOn of ['stage', 'join', 'install']) {
    const failed = await run({}, { failOn });
    assert.equal(failed.evidence.status, 'inconclusive', failOn);
    assert.match(failed.evidence.result.missing.join(' '), new RegExp(`stage: Guest ${failOn} failed`));
    assert.match(failed.evidence.restore, /lab reset --confirm.*--voters=3/);
    assert.equal(failed.evidence.staging.first_change, 'stage');
    assert.equal(failed.evidence.staging.attempts.at(-1).step, failOn);
    assert.ok(!failed.evidence.staging.steps.some(step => step.step === failOn), 'the failed step never completed');
    assert.equal(failed.io.written[restore].first_change, 'stage');
    assert.deepEqual(labCalls(failed.io), []);
  }
  // A refusal before any change leaves no hint.
  const refused = await run({}, { leader: node(2) });
  assert.equal(refused.evidence.status, 'refused');
  assert.equal(refused.evidence.restore, undefined);
  assert.equal(refused.io.written[restore], undefined);
  assert.deepEqual(refused.evidence.staging.attempts, []);
  // An enrolled c4 from an interrupted run already needs the reset.
  const resumed = await run({}, { learner: true });
  assert.equal(resumed.evidence.staging.first_change, 'resume');
  assert.match(resumed.evidence.restore, /lab reset --confirm/);

  // The revision comes from local git; anything unreadable is an error, not a guess.
  const sha = '1'.repeat(40);
  const fake = (head, status) => (cmd, args) => {
    assert.equal(cmd, 'git');
    return args.includes('rev-parse') ? head : status;
  };
  assert.deepEqual(harnessRevision(fake({ status: 0, stdout: sha + '\n' }, { status: 0, stdout: ' M tools/lab/proof6.mjs\n' })),
    { revision: sha, dirty: true });
  assert.deepEqual(harnessRevision(fake({ status: 0, stdout: sha }, { status: 0, stdout: '' })), { revision: sha, dirty: false });
  assert.deepEqual(harnessRevision(fake({ status: 0, stdout: sha }, { status: 128, stdout: '' })), { revision: sha, dirty: null });
  assert.equal(harnessRevision(fake({ status: 128, stdout: '' })).revision, null);
  assert.equal(harnessRevision(fake({ status: 0, stdout: 'not a sha' })).revision, null);
  assert.equal(harnessRevision(() => { throw new Error('no git'); }).error, 'no git');
});

test('phase1 proof 6 leaves no pause or child drain timer pending once the child work settles', async () => {
  const real = defaultIo(receipt()).sleep;
  const bound = (plan().pauseS + proof6Limits.child_margin_s) * 1000;
  // A completed run drains its children. A failed freeze check also collects
  // while the pause is still running.
  for (const [failFreezeCheck, status, races] of [[false, 'passed', 1], [true, 'inconclusive', 2]]) {
    const planned = plan();
    const io = world(planned);
    const { deploy, sleep: simulated } = io;
    let failed = false;
    io.deploy = async (slot, operation, ...rest) => {
      if (failFreezeCheck && !failed && io.state.pauseFrom !== null && operation === 'host-loss-units') {
        failed = true;
        throw new Error('Guest host-loss-units failed.');
      }
      return deploy(slot, operation, ...rest);
    };
    let started = 0;
    let pending = 0;
    // Only the bounds that race a lab child also run on real timers.
    io.sleep = (ms, signal) => {
      const advanced = simulated(ms, signal);
      if (ms !== bound) return advanced;
      started++;
      pending++;
      return real(ms, signal).finally(() => { pending--; });
    };
    const evidence = await runProof6(planned, io, '/evidence/run');
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(evidence.status, status, JSON.stringify(evidence.result, null, 2));
    assert.equal(evidence.cleanup, 'confirmed');
    assert.equal(started, races);
    assert.equal(pending, 0);
  }
});

test('phase1 proof 6 entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'proof6-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./proof6.mjs', import.meta.url));
  const args = ['--receipt=r.json', `--workload=${workload}`, '--timing-profile=p.json', '--witness=cvl-lab-c3', join(root, 'run')];
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
  assert.equal(unprofiled.status, 1);
  assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
  const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
  assert.equal(empty.status, 1);
  assert.match(empty.stderr, /lab proof6: Unexpected lab list output/);
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
