// Offline tests for the phase1 planned drain move. None starts Lima, a guest,
// the CLI or a VM.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { assessDrainMove, drainPlan, moveLimits, runDrainMove, undrainDecision } from './drain-move.mjs';
import { vmWorkloadId } from './phase1-workload-id.mjs';

const guestScript = fileURLToPath(new URL('./drain-move-guest.sh', import.meta.url));
const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const installation = '30000000-0000-0000-0000-000000000001';
const oldExecution = '40000000-0000-0000-0000-000000000001';
const newExecution = '40000000-0000-0000-0000-000000000002';
const org = '60000000-0000-0000-0000-000000000001';
const project = '60000000-0000-0000-0000-000000000002';
const image = '60000000-0000-0000-0000-000000000003';
const vmId = '60000000-0000-0000-0000-000000000004';
const descriptor = { project: { organisationId: org, projectId: project }, image };
const workload = vmWorkloadId(org, project, vmId);
const resources = { cpuMillicores: 500, memoryBytes: 268435456, diskBytes: 268435456, gpuMemoryBytes: 0 };
const none = { cpuMillicores: 0, memoryBytes: 0, diskBytes: 0, gpuMemoryBytes: 0 };
const room = { cpuMillicores: 4000, memoryBytes: 4 * 2 ** 30, diskBytes: 8 * 2 ** 30, gpuMemoryBytes: 0 };

function receipt(options = {}) {
  return {
    status: 'deployed', build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40), installation_id: installation,
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: false, ...options },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 4 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 2}`, mesh: { endpoint: `198.18.124.${i + 1}` },
      ...(i >= 4 && { placement: { host: { nodeId: node(i + 1), incarnation: 1 }, image_pins: 1, roster_loaded: true } }),
    })),
  };
}

test('phase1 drain move plan requires default timings, both placed hosts and the descriptor', () => {
  const plan = drainPlan(receipt(), 'cnv-lab-h1', descriptor, vmId);
  assert.equal(plan.source.guest, 'cnv-lab-h1');
  assert.equal(plan.destination.guest, 'cnv-lab-h2');
  assert.equal(plan.workload, workload);
  assert.notEqual(plan.workload, vmId);
  assert.equal(drainPlan(receipt(), 'cnv-lab-h2', descriptor, vmId).destination.guest, 'cnv-lab-h1');
  assert.throws(() => drainPlan(receipt({ labLossTiming: true }), 'cnv-lab-h1', descriptor, vmId), /default timings/);
  assert.throws(() => drainPlan(receipt({ ordinaryRenewal: false }), 'cnv-lab-h1', descriptor, vmId), /ordinary renewal/);
  for (const host of ['cnv-lab-c1', 'cnv-lab-h3']) {
    assert.throws(() => drainPlan(receipt(), host, descriptor, vmId), /source/);
  }
  const unplaced = receipt();
  delete unplaced.guests[5].placement;
  assert.throws(() => drainPlan(unplaced, 'cnv-lab-h1', descriptor, vmId), /other VM host/);
  const elsewhere = receipt();
  elsewhere.guests[4].placement.host.nodeId = node(6);
  assert.throws(() => drainPlan(elsewhere, 'cnv-lab-h1', descriptor, vmId), /source/);
  assert.throws(() => drainPlan(receipt(), 'cnv-lab-h1', { project: { organisationId: org } }, vmId), /Descriptor/);
  assert.throws(() => drainPlan(receipt(), 'cnv-lab-h1', descriptor, 'vm'), /UUID/);
  const foreign = receipt();
  foreign.guests[2].guest = 'cnv-lab-x1';
  assert.throws(() => drainPlan(foreign, 'cnv-lab-h1', descriptor, vmId), /six-guest/);
});

test('phase1 drain move undoes only its own drain on the same incarnation without other changes', () => {
  const snapshot = { id: node(5), version: 9, name: 'h1', state: 'active', incarnation: 1, roles: { control: false, host: ['vm'] },
    budgets: { permanent: room }, tenancy: { kind: 'shared' }, placement: { draining: true, fenced: false } };
  const drain = { applied: true, node: node(5), incarnation: 1, snapshot };
  assert.deepEqual(undrainDecision(drain, { ...snapshot, version: 12 }), { undrain: true, version: 12 });
  const refused = [
    [{ ...drain, applied: false }, snapshot, /did not apply/],
    [drain, null, /could not be read/],
    [drain, { ...snapshot, incarnation: 2 }, /incarnation changed/],
    [drain, { ...snapshot, placement: { draining: false, fenced: false } }, /no longer draining/],
    [drain, { ...snapshot, placement: { draining: true, fenced: true } }, /fenced/],
    [drain, { ...snapshot, roles: { control: false, host: [] } }, /administrative change since the drain: roles/],
    [drain, { ...snapshot, name: 'renamed', budgets: {} }, /name, budgets/],
  ];
  for (const [owned, current, reason] of refused) {
    const decision = undrainDecision(owned, current);
    assert.equal(decision.undrain, false);
    assert.match(decision.reason, reason);
  }
});

// A synthetic cluster: every guest's boot clock equals the Mac's monotonic
// clock, rounded like /proc/uptime. Each guest call takes 20 ms. The drain
// stops the source one second later and the destination asks for authority
// four seconds after the drain.
function harness(scenario = {}) {
  const calls = [];
  const signals = new EventEmitter();
  const written = {};
  let clock = 5_000_000_000n;
  let now = 0;
  let uuids = 0;
  const rounded = (at = clock) => String(at - at % 10_000_000n);
  const step = () => { clock += 20_000_000n; now += 20; };
  const versions = { [node(5)]: 9, [node(6)]: 4 };
  const hold = { [node(5)]: { draining: Boolean(scenario.alreadyDrained), fenced: false }, [node(6)]: { draining: false, fenced: false } };
  let move = null;
  let attempts = 0;
  let conflicts = 0;
  const at = key => move && clock >= move[key];
  const nodeRow = i => ({
    id: node(i), name: names[i - 1], version: versions[node(i)] ?? 3, state: 'active',
    incarnation: i === 5 && scenario.reincarnated && move && clock > move.stop ? 2 : 1,
    roles: { control: i <= 4, host: i >= 5 ? ['vm'] : [] }, budgets: { permanent: room }, tenancy: { kind: 'shared' },
    placement: hold[node(i)] ?? { draining: false, fenced: false }, ledgerRevision: 2,
  });
  const vm = () => ({
    id: vmId, generation: 3, version: 5, state: 'ready', spec_sha256: 'c'.repeat(64),
    spec: { workload: { kind: 'vm', config: { boot: { platform: 'linux', image: { id: image } }, volumes: scenario.volumes ?? [],
      secrets: [], resources } } },
    observed: at('auth') ? [{ replica: 0, generation: 3, permitId: 8, sequence: 1, state: 'ready', stopEvidence: null }]
      : at('stop') ? [{ replica: 0, generation: 3, permitId: 7, sequence: 9, state: 'stopped', stopEvidence: 'exit_confirmed' }]
        : [{ replica: 0, generation: 3, permitId: 7, sequence: 8, state: 'ready', stopEvidence: null }],
    before: { boot: boot(1), boottime_ns: rounded() }, after: { boot: boot(1), boottime_ns: rounded() },
  });
  const receipt5 = (atNs, extra = {}) => ({ workloadId: workload, executionId: oldExecution, placementGeneration: 3,
    sender: { nodeId: node(5) }, hostBootId: boot(5), stage: 'renewal', outcome: 'granted',
    received: { boot_id: boot(1), boot_ns: rounded(atNs) },
    grantDeadlineHostBootNs: String(scenario.lateStop && move ? BigInt(rounded(move.stop)) - 1n : atNs + 90_000_000_000n), ...extra });
  const io = {
    calls, signals, written,
    hrtime: () => (clock += 1000n),
    now: () => now,
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    sleep: async (ms, signal) => {
      if (signal?.aborted) return;
      now += ms;
      clock += BigInt(Math.round(ms * 1e6));
      if (move && scenario.interruptAfterDrain && clock > move.auth) signals.emit('SIGINT');
    },
    mkdir: path => { calls.push(['mkdir', path]); },
    write: (path, text) => { written[path] = JSON.parse(text); },
    uuid: () => `70000000-0000-0000-0000-00000000000${++uuids}`,
    async deploy(slot, operation) {
      calls.push(['deploy', slot.guest, operation]);
      step();
      if (operation === 'status') {
        return { boot_id: slot.boot_id, service_state: 'active',
          ...(slot.role === 'control' && { raftLeader: { status: 'known', nodeId: node(1), term: 3 },
            bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: false } }) };
      }
      assert.equal(operation, 'proof4-clock');
      return { boot: slot.boot_id, boottime_ns: rounded(), monotonic_ns: String(clock), monotonic_after_ns: String(clock + 1n),
        realtime_ns: String(1_766_000_000_000_000_000n + clock),
        discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
    },
    async guest(slot, operation, ...args) {
      calls.push(['guest', slot.guest, operation, ...args]);
      step();
      switch (operation) {
        case 'cli-check': return { cli_sha256: 'd'.repeat(64), drain: !scenario.noDrainCli, undrain: true };
        case 'nodes': return { nodes: [1, 2, 3, 4, 5, 6].map(nodeRow), usage: {
          [node(5)]: { ledgerRevision: 2, permanent: { reserved: scenario.extraReservation ? { ...resources, cpuMillicores: 750 } : resources, free: room },
            ephemeral: { reserved: none, free: room } },
          [node(6)]: { ledgerRevision: 2, permanent: { reserved: none, free: room }, ephemeral: { reserved: none, free: room } } } };
        case 'vm': return vm();
        case 'host': {
          const sourceSide = slot.guest === 'cnv-lab-h1';
          // A slow source read lands after the destination read of the same round.
          if (sourceSide && scenario.slowSource && at('auth')) {
            await new Promise(resolve => setImmediate(resolve));
            clock += 1_000_000_000n;
          }
          const lingering = move && scenario.lingering ? clock < move.auth + BigInt(scenario.lingering) : false;
          const scopes = sourceSide ? [{ execution: oldExecution, populated: !at('stop') || lingering }]
            : scenario.busyDestination ? [{ execution: '40000000-0000-0000-0000-000000000009', populated: true }]
              : at('auth') ? [{ execution: newExecution, populated: true }] : [];
          return { scopes, placement: { host: { nodeId: slot.node_id, incarnation: 1 }, roster_loaded: true },
            supervisor: { state: 'active', pid: '77' }, before: { boot: slot.boot_id, boottime_ns: rounded() },
            after: { boot: slot.boot_id, boottime_ns: rounded() } };
        }
        case 'drain': case 'undrain': {
          const [id, version, operationId] = args;
          // The CLI's own shapes: an API refusal names its code in code, an
          // unknown outcome in apiCode, as cli_problem reduces them.
          if (operation === 'drain' && scenario.refuse) {
            return { ok: false, exit: 5, error: { exit: 5, code: 'version_conflict', apiCode: null, status: 412,
              operationId: null, etag: '"10"', title: 'Version conflict' } };
          }
          if (operation === 'drain' && scenario.unavailable) {
            return { ok: false, exit: 8, error: { exit: 8, code: 'outcome_unknown', apiCode: 'unavailable', status: 503,
              operationId, etag: null, title: 'Canaveral answered unavailable before it confirmed the change' } };
          }
          if (operation === 'undrain' && conflicts < (scenario.undrainConflicts ?? 0)) {
            conflicts++;
            versions[id]++;
            if (scenario.conflictRename) hold.renamed = true;
            return { ok: false, exit: 5, error: { exit: 5, code: 'version_conflict', apiCode: null, status: 412,
              operationId: null, etag: `"${versions[id]}"`, title: 'Version conflict' } };
          }
          if (operation === 'drain' && scenario.unknownOnce && attempts++ === 0) {
            return { ok: false, exit: 8, error: { exit: 8, code: 'outcome_unknown', apiCode: null, status: 503, operationId } };
          }
          assert.equal(String(versions[id]), version);
          hold[id] = { draining: operation === 'drain', fenced: false };
          versions[id]++;
          if (operation === 'drain') {
            move = { stop: clock + 1_000_000_000n, permit: clock + 2_000_000_000n, auth: clock + 4_000_000_000n,
              deadline: clock + 4_100_000_000n };
            if (scenario.adminChange) hold.renamed = true;
          }
          return { ok: true, exit: 0, result: nodeRow(5) };
        }
        case 'receipts': {
          if (slot.guest !== 'cnv-lab-c1') return [];
          // An earlier execution inside the journal slack, before this run's calibration.
          const rows = [receipt5(clock - 1_000_000_000n), receipt5(clock - 60_000_000_000n, {
            executionId: '40000000-0000-0000-0000-000000000003', sender: { nodeId: node(6) }, hostBootId: boot(6),
            received: { boot_id: boot(1), boot_ns: '10000000', unix_ns: '1765999000000000000' } })];
          if (move) {
            rows.push(receipt5(move.stop - 500_000_000n));
            const fresh = { executionId: newExecution, sender: { nodeId: scenario.sameHost ? node(5) : node(6) },
              hostBootId: scenario.sameHost ? boot(5) : boot(6), placementGeneration: scenario.specChanged ? 4 : 3 };
            rows.push(receipt5(move.auth, { ...fresh, stage: 'initial_authority' }));
            rows.push(receipt5(move.auth + 5_000_000_000n, fresh));
          }
          return rows;
        }
        case 'permits':
          return scenario.permit && slot.guest === 'cnv-lab-c1' && move
            ? [{ event: 'permit_committed', workload, permit: '8', node: node(6), incarnation: '1', generation: '3',
              boot: boot(1), boot_ns: rounded(move.permit), committed_by_ns: rounded(move.permit + 100_000_000n), index: 42 }] : [];
        case 'withdrawals':
          return move ? [{ event: 'withdrawal', node: node(5), incarnation: '1', execution: oldExecution, permit: '7',
            boot: boot(5), asked_ns: rounded(move.stop - 600_000_000n), boot_ns: rounded(move.stop - 400_000_000n),
            state: 'running', refusal: 'permanent_report_authority' }] : [];
        case 'supervisor': {
          if (slot.guest === 'cnv-lab-h2') {
            return move ? [{ event: 'deadline', execution: newExecution, boot: boot(6), deadline_ns: String(move.deadline + 90_000_000_000n),
              monotonic_us: String((scenario.earlyDestination ? move.stop - 500_000_000n : move.deadline) / 1000n) },
            { event: 'launch', execution: newExecution, boot: boot(6), permit: '8', state: 'running',
              dispatched_ns: rounded(move.deadline + 100_000_000n), returned_ns: rounded(move.deadline + 200_000_000n) }] : [];
          }
          const deadline_ns = String(scenario.lateStop && move ? BigInt(rounded(move.stop)) - 1n : clock + 60_000_000_000n);
          const rows = [{ event: 'deadline', execution: oldExecution, boot: boot(5), deadline_ns }];
          const cause = 'cause' in scenario ? scenario.cause : 'requested';
          if (move) rows.push({ event: 'stop', execution: oldExecution, boot: boot(5), permit: '7', deadline_ns,
            requested_ns: rounded(move.stop - 300_000_000n), stopped_ns: rounded(move.stop), cause });
          // A cooperative stop of another execution on the same host.
          if (move && scenario.foreignCause) {
            rows.push({ execution: '40000000-0000-0000-0000-000000000003', boot: boot(5), stopped_ns: rounded(move.stop), cause: 'requested' });
          }
          return rows;
        }
        case 'conditions':
          return scenario.loss && move && slot.guest === 'cnv-lab-c2'
            ? [{ condition: 'protected_host_loss_recorded', node: node(5), realtime_us: String((1_766_000_000_000_000_000n + move.stop) / 1000n) }] : [];
        default: throw new Error('unexpected guest operation ' + operation);
      }
    },
  };
  if (scenario.adminChange || scenario.conflictRename) {
    const original = io.guest;
    io.guest = async (slot, operation, ...args) => {
      const value = await original(slot, operation, ...args);
      if (operation === 'nodes' && hold.renamed && move && clock > move.auth) {
        value.nodes.find(row => row.id === node(5)).name = 'renamed-by-operator';
      }
      return value;
    };
  }
  return io;
}

const run = (io, options = {}) => runDrainMove({ receipt: receipt(), hostName: 'cnv-lab-h1', descriptor, vmId,
  output: '/evidence', ...options }, io);
const evidenceOf = io => io.written['/evidence/drain-move.json'];
const mutations = io => io.calls.filter(call => call[2] === 'drain' || call[2] === 'undrain');

test('phase1 drain move drains once from c1, records both clocks and undoes its own drain', async () => {
  const io = harness();
  const evidence = await run(io);
  assert.equal(evidence.status, 'inconclusive');
  assert.deepEqual(evidence.result.missing, ['No unique proposal bracket for the exact destination permit.']);
  assert.equal(evidence.result.cooperative_stop, 'pass');
  assert.equal(evidence.result.stop_before_permit, 'inconclusive');
  assert.deepEqual(evidence.result.execution, { old: oldExecution, new: newExecution, generations: [3] });
  assert.equal(evidence.result.timeline.ordering.status, 'pass');
  assert.ok(BigInt(evidence.result.timeline.ordering.minimum_gap_ns) > 2_000_000_000n);
  assert.equal(evidence.result.timeline.destination_first_authority.stage, 'initial_authority');
  assert.ok(evidence.result.timeline.destination_first_deadline.applied_mac.earliest_ns);
  assert.equal(evidence.result.grants.new, 1);
  // Only c1 runs the CLI, and only the source hold changes.
  assert.deepEqual(mutations(io).map(call => call.slice(1, 5)), [
    ['cnv-lab-c1', 'drain', node(5), '9'], ['cnv-lab-c1', 'undrain', node(5), '10']]);
  assert.ok(io.calls.filter(call => ['cli-check', 'nodes', 'vm'].includes(call[2])).every(call => call[1] === 'cnv-lab-c1'));
  assert.equal(evidence.drain.applied, true);
  assert.equal(evidence.undrain.status, 'undrained');
  assert.ok(evidence.rounds.length >= moveLimits.settle_s);
  const round = evidence.rounds[0];
  assert.ok(round.vm.mac_sent_ns && round.source.before.boottime_ns && round.destination.mac_received_ns);
  // The received stamp follows the 20 ms guest call.
  assert.ok(BigInt(round.source.mac_received_ns) - BigInt(round.source.mac_sent_ns) >= 20_000_000n);
  assert.deepEqual(evidence.result.timeline.double_populated_rounds, []);
  assert.deepEqual(Object.keys(evidence.clocks).sort(), ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-c3', 'cnv-lab-c4', 'cnv-lab-h1', 'cnv-lab-h2']);
  assert.equal(evidence.result.timeline.destination_launch.permit, '8');
  const finalReceipt = io.calls.findLastIndex(call => call[2] === 'receipts');
  const finalClock = io.calls.findLastIndex(call => call[2] === 'proof4-clock');
  assert.ok(finalReceipt > 0 && finalClock > finalReceipt, 'journal reads must finish before the closing clock sample');
  assert.deepEqual(evidenceOf(io).result, JSON.parse(JSON.stringify(evidence.result)));
});

test('phase1 drain move passes only with a permit record after the cooperative stop', async () => {
  const evidence = await run(harness({ permit: true }));
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
  assert.equal(evidence.result.stop_before_permit, 'pass');
});

test('phase1 drain move binds withdrawal, stop, permit bracket and launch to one move', async () => {
  const evidence = await run(harness({ permit: true }));
  assert.equal(evidence.status, 'passed');
  const plan = drainPlan(receipt(), 'cnv-lab-h1', descriptor, vmId);
  const old = 'cnv-lab-h1', next = 'cnv-lab-h2', leader = 'cnv-lab-c1';
  const reassess = change => {
    const sample = structuredClone(evidence);
    change(sample, sample.permits[leader][0], sample.supervisor[old][1], sample.supervisor[next][1]);
    return assessDrainMove(plan, sample);
  };
  for (const change of [
    sample => { sample.receipts[leader] = sample.receipts[leader].filter(row => row.stage !== 'initial_authority'); },
    sample => { sample.drain.mac_sent_ns = sample.result.timeline.source_withdrawal.asked_mac.earliest_ns; },
    sample => { sample.withdrawals[old][0].permit = '17'; },
    sample => { sample.withdrawals[old][0].refusal = 'not_found'; },
    (_, permit) => { permit.incarnation = '2'; },
    (_, permit) => { permit.permit = '9'; },
    (_, permit) => { permit.generation = '4'; },
    (_, permit) => { permit.workload = vmId; },
    (_, permit) => { delete permit.index; },
    (_, permit) => { delete permit.committed_by_ns; },
    (_, permit) => { permit.committed_by_ns = '1'; },
    (_, permit, stop) => { permit.boot_ns = String(BigInt(stop.stopped_ns) - 100_000_000n); },
    (_, permit, stop) => { stop.requested_ns = stop.stopped_ns; },
    (_, permit, stop) => { delete stop.deadline_ns; },
    (_, permit, stop) => { stop.permit = '6'; },
    (_, permit, stop, launch) => { launch.permit = '9'; },
    (_, permit, stop, launch) => { launch.dispatched_ns = stop.stopped_ns; },
  ]) assert.equal(reassess(change).verdict, 'inconclusive', String(change));
  const early = reassess((_, permit, stop) => {
    permit.boot_ns = String(BigInt(stop.stopped_ns) - 600_000_000n);
    permit.committed_by_ns = String(BigInt(stop.stopped_ns) - 300_000_000n);
  });
  assert.equal(early.stop_before_permit, 'failed');
  assert.equal(early.verdict, 'failed');
  const late = reassess((_, permit, stop) => { stop.deadline_ns = stop.stopped_ns; });
  assert.equal(late.cooperative_stop, 'failed', 'a longer grant does not change the applied deadline');
});

test('phase1 drain move reports overlap, deadline stops, loss, spec changes and the same host as failures', async () => {
  const cases = [
    [{ earlyDestination: true }, 'overlap', /deadline before the source scope was empty/],
    [{ lateStop: true }, 'not_cooperative', /at or after its authority deadline/],
    [{ loss: true }, 'loss', /protected_host_loss_recorded/],
    [{ specChanged: true }, 'spec_changed', /placement generations 3, 4/],
    [{ sameHost: true }, 'not_new_execution', /from node 10000000-0000-0000-0000-000000000005/],
    [{ reincarnated: true }, 'disruption', /incarnation changed/],
  ];
  for (const [scenario, key, message] of cases) {
    const evidence = await run(harness(scenario));
    assert.equal(evidence.status, 'failed', key);
    assert.match(evidence.result[key].join('\n'), message, key);
  }
});

test('phase1 drain move refuses before any change without support, a free destination or a lone workload', async () => {
  const unsupported = harness({ noDrainCli: true });
  const evidence = await run(unsupported);
  assert.equal(evidence.status, 'unsupported');
  assert.match(evidence.error, /node drain and node undrain/);
  assert.deepEqual(mutations(unsupported), []);
  assert.equal(evidenceOf(unsupported).status, 'unsupported');
  const cases = [
    [{ alreadyDrained: true }, {}, /existing drain or fence hold/],
    [{ busyDestination: true }, {}, /destination already runs a VM/],
    [{ extraReservation: true }, {}, /reservations other than the VM/],
    [{ volumes: [{ id: 'v' }] }, {}, /stateless Linux VM/],
    [{}, { receipt: receipt({ labLossTiming: true }) }, /default timings/],
  ];
  for (const [scenario, options, message] of cases) {
    const io = harness(scenario);
    await assert.rejects(run(io, options), message);
    assert.deepEqual(mutations(io), []);
  }
});

test('phase1 drain move keeps a refused drain error and retries an unknown outcome with one operation ID', async () => {
  const refused = harness({ refuse: true });
  const evidence = await run(refused);
  assert.equal(evidence.status, 'failed');
  assert.match(evidence.result.drain[0], /version_conflict/);
  assert.deepEqual(evidence.drain.attempts[0].error, { exit: 5, code: 'version_conflict', apiCode: null, status: 412,
    operationId: null, etag: '"10"', title: 'Version conflict' });
  assert.equal(evidence.undrain.status, 'not-owned');
  assert.deepEqual(mutations(refused).map(call => call[2]), ['drain']);

  const unknown = harness({ unknownOnce: true });
  const retried = await run(unknown);
  const drains = mutations(unknown).filter(call => call[2] === 'drain');
  assert.equal(drains.length, 2);
  assert.equal(drains[0][5], drains[1][5]);
  assert.equal(retried.drain.applied, true);
  assert.equal(retried.undrain.status, 'undrained');
});

test('phase1 drain move keeps the hold after another change and undoes it when interrupted', async () => {
  const changed = harness({ adminChange: true });
  const kept = await run(changed);
  assert.equal(kept.undrain.status, 'kept');
  assert.match(kept.undrain.decision.reason, /administrative change since the drain: name/);
  assert.deepEqual(mutations(changed).map(call => call[2]), ['drain']);

  const interrupted = harness({ interruptAfterDrain: true });
  const evidence = await run(interrupted);
  assert.equal(evidence.status, 'inconclusive');
  assert.ok(evidence.interrupted);
  assert.ok(evidence.result.missing.includes('The drain move was interrupted.'));
  assert.equal(evidence.undrain.status, 'undrained');
});

test('phase1 drain move fails a definite scope overlap and is inconclusive on an uncertain double-populated round', async () => {
  // The source read lands a second after the destination read: the
  // destination ran while the old execution was still populated.
  const definite = await run(harness({ permit: true, lingering: 5_000_000_000, slowSource: true }));
  assert.equal(definite.status, 'failed');
  assert.match(definite.result.overlap.join('\n'), /destination scope was populated before the source scope was last seen populated/);
  const overlapping = definite.result.timeline.double_populated_rounds.filter(round => round.status === 'overlap');
  assert.ok(overlapping.length);
  for (const round of overlapping) {
    assert.ok(BigInt(round.destination.latest_ns) < BigInt(round.source.earliest_ns));
  }

  // Reads 20 ms apart cannot be ordered within the clock bounds.
  const uncertain = await run(harness({ permit: true, lingering: 5_000_000_000 }));
  assert.equal(uncertain.status, 'inconclusive');
  assert.deepEqual(uncertain.result.overlap, []);
  assert.ok(uncertain.result.timeline.double_populated_rounds.length);
  assert.ok(uncertain.result.timeline.double_populated_rounds.every(round => round.status === 'inconclusive'));
  assert.ok(uncertain.result.missing.length && uncertain.result.missing.every(item => /cannot exclude an overlap/.test(item)),
    JSON.stringify(uncertain.result.missing));

  // A round whose reads cannot be mapped onto the Mac clock stays inconclusive.
  const plan = drainPlan(receipt(), 'cnv-lab-h1', descriptor, vmId);
  const unmapped = JSON.parse(JSON.stringify(uncertain));
  for (const round of unmapped.rounds) round.source.before.boot = boot(9);
  const reassessed = assessDrainMove(plan, unmapped);
  assert.equal(reassessed.verdict, 'inconclusive');
  assert.ok(reassessed.timeline.double_populated_rounds.every(round => round.source === null && round.status === 'inconclusive'));
});

test('phase1 drain move requires an explicit cooperative stop cause on the old execution', async () => {
  for (const cause of ['deadline', 'revoked', 'released', 'unrequested']) {
    const evidence = await run(harness({ permit: true, cause }));
    assert.equal(evidence.status, 'failed', cause);
    assert.equal(evidence.result.cooperative_stop, 'failed');
    assert.match(evidence.result.not_cooperative.join('\n'), new RegExp(`stop cause ${cause} for the old execution`));
  }
  for (const scenario of [{ cause: null }, { cause: 'unknown' }, { cause: null, foreignCause: true }]) {
    const evidence = await run(harness({ permit: true, ...scenario }));
    assert.equal(evidence.status, 'inconclusive', JSON.stringify(scenario));
    assert.equal(evidence.result.cooperative_stop, 'inconclusive');
    assert.deepEqual(evidence.result.missing, [
      `The source stop record for the old execution carries no cooperative cause (${scenario.cause ?? 'none'}).`]);
  }
});

test('phase1 drain move treats an unavailable VM dispatch gate as unsupported, not a refused drain', async () => {
  const io = harness({ unavailable: true });
  const evidence = await run(io);
  assert.equal(evidence.status, 'unsupported');
  assert.match(evidence.error, /VM dispatch is not active/);
  // The unknown outcome is retried once under the same operation ID, and
  // nothing else changes or is collected.
  const drains = mutations(io);
  assert.deepEqual(drains.map(call => call[2]), ['drain', 'drain']);
  assert.equal(drains[0][5], drains[1][5]);
  assert.equal(evidence.undrain.status, 'not-owned');
  assert.equal(evidence.result, undefined);
  assert.ok(!io.calls.some(call => call[2] === 'receipts' && io.calls.indexOf(call) > io.calls.indexOf(drains[0])));
  assert.equal(evidenceOf(io).status, 'unsupported');
  const assessed = assessDrainMove(drainPlan(receipt(), 'cnv-lab-h1', descriptor, vmId), evidence);
  assert.deepEqual(assessed.drain, []);
  assert.equal(assessed.verdict, 'inconclusive');
  assert.ok(assessed.missing.includes('Control answered the drain with unavailable: VM dispatch is not active on this installation.'));
});

test('phase1 drain move rereads and retries the undrain once after a version conflict', async () => {
  const io = harness({ permit: true, undrainConflicts: 1 });
  const evidence = await run(io);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
  assert.equal(evidence.undrain.status, 'undrained');
  const undrains = mutations(io).filter(call => call[2] === 'undrain');
  assert.deepEqual(undrains.map(call => call[4]), ['10', '11']);
  assert.notEqual(undrains[0][5], undrains[1][5]);
  assert.equal(evidence.undrain.attempts[0].error.code, 'version_conflict');
  assert.deepEqual(evidence.undrain.retry.decision, { undrain: true, version: 11 });
  assert.equal(evidence.undrain.retry.ok, true);

  // Another administrative change since the drain: keep the hold.
  const renamed = harness({ permit: true, undrainConflicts: 1, conflictRename: true });
  const kept = await run(renamed);
  assert.equal(kept.undrain.status, 'kept');
  assert.match(kept.undrain.retry.decision.reason, /administrative change since the drain: name/);
  assert.equal(kept.undrain.retry.attempts, undefined);
  assert.deepEqual(mutations(renamed).map(call => call[2]), ['drain', 'undrain']);

  // A second conflict is not retried again.
  const twice = harness({ permit: true, undrainConflicts: 2 });
  const failed = await run(twice);
  assert.equal(failed.undrain.status, 'failed');
  assert.deepEqual(mutations(twice).map(call => call[2]), ['drain', 'undrain', 'undrain']);
});

// Source the guest script with stubbed system tools and a fake managed CLI.
function guest(t, body, { env = {}, owner = {}, identity = {} } = {}) {
  const directory = mkdtempSync('/tmp/cnv-drain-guest.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  for (const path of ['proc/sys/kernel/random', 'base', 'state/lab-operator', 'runtimes', 'supervisor',
    `cgroup/canaveral-vm-${oldExecution}.scope`, `cgroup/canaveral-vm-${newExecution}.scope`]) {
    mkdirSync(join(directory, path), { recursive: true });
  }
  writeFileSync(join(directory, 'proc/uptime'), '1234.56 9.00\n');
  writeFileSync(join(directory, 'proc/sys/kernel/random/boot_id'), `${boot(1)}\n`);
  writeFileSync(join(directory, 'marker'), '');
  writeFileSync(join(directory, 'state/lab-operator/session.json'), '{}');
  writeFileSync(join(directory, 'state/identity.json'), JSON.stringify({ installationId: installation, nodeId: node(1), ...identity }));
  writeFileSync(join(directory, `cgroup/canaveral-vm-${oldExecution}.scope/cgroup.events`), 'populated 1\nfrozen 0\n');
  writeFileSync(join(directory, `cgroup/canaveral-vm-${newExecution}.scope/cgroup.events`), 'populated 0\nfrozen 0\n');
  writeFileSync(join(directory, 'supervisor/placement-status.json'), JSON.stringify({ host: { nodeId: node(5), incarnation: 1 }, image_pins: 1, roster_loaded: true }));
  const cli = `#!/bin/bash
    printf '%s\\n' "$*" >> "${directory}/cli.log"
    while [[ $1 == --* ]]; do shift 2; done
    case "$*" in
      'node drain --help') [[ \${NO_DRAIN:-} != 1 ]] || { echo "error: unrecognized subcommand 'drain'" >&2; exit 2; } ;;
      'node undrain --help') ;;
      node\\ drain\\ *) if [[ \${REFUSE:-} == 1 ]]; then echo 'warning: noise' >&2
          echo '{"type":"urn:canaveral:problem:version_conflict","title":"Version conflict","status":412,"code":"version_conflict","etag":"\\"10\\"","detail":"secret path"}' >&2; exit 5; fi
        if [[ \${UNAVAILABLE:-} == 1 ]]; then
          echo '{"code":"outcome_unknown","title":"Canaveral answered unavailable","operationId":"${oldExecution}","status":503,"apiCode":"unavailable"}' >&2; exit 8; fi
        echo '{"id":"${node(5)}","version":10,"cluster":{"placement":{"fenced":false,"draining":true}}}' ;;
      'node list --limit 100') echo '{"items":[{"id":"${node(5)}","name":"h1","version":9,"cluster":{"state":"active","incarnation":1,"roles":{"control":false,"host":["vm"]},"budgets":{},"tenancy":{"kind":"shared"},"placement":{"draining":false,"fenced":false},"ledgerRevision":2}}],"nextCursor":null}' ;;
      'node usage ${node(5)}') echo '{"ledgerRevision":2,"permanent":{"reserved":{"cpuMillicores":500}}}' ;;
      *) echo '{"code":"not_found","apiCode":"not_found","status":404}' >&2; exit 4 ;;
    esac
  `;
  writeFileSync(join(directory, 'base/canaveral'), cli);
  chmodSync(join(directory, 'base/canaveral'), 0o755);
  const cliDigest = createHash('sha256').update(cli).digest('hex');
  const manifest = JSON.stringify({ binaries: [{ name: 'canaveral', sha256: cliDigest }] });
  const pin = createHash('sha256').update(manifest).digest('hex');
  mkdirSync(join(directory, 'runtimes', pin));
  writeFileSync(join(directory, 'runtimes', pin, 'phase1.json'), manifest);
  writeFileSync(join(directory, 'base/owner'), JSON.stringify({ build_sha256: pin, guest: 'cnv-lab-c1', address: '192.168.104.2', ...owner }));
  const result = spawnSync('bash', ['-c', `
    source "$1"
    dir=$2
    proc=$dir/proc marker=$dir/marker base=$dir/base owner=$dir/base/owner state=$dir/state
    operator=$dir/state/lab-operator runtimes=$dir/runtimes cgroup=$dir/cgroup supervisor_state=$dir/supervisor
    command -v sha256sum >/dev/null || sha256sum() { shasum -a 256 "$@"; }
    date() { echo 1766000000123456789; }
    stat() { case "$*" in *'%s'*) wc -c < "\${@: -1}" | tr -d ' ' ;; *) echo 0:755 ;; esac; }
    readlink() { echo /usr/lib/canaveral-core/canaverald; }
    runuser() { shift 3; "$@"; }
    systemctl() {
      case "$*" in
        *ActiveState*canaveral-core*) echo "\${DAEMON_STATE:-active}" ;;
        *FragmentPath*) echo /etc/systemd/system/canaveral-core.service ;;
        *MainPID*) echo 42 ;;
        *ActiveState*) echo active ;;
      esac
    }
    pin=$3
    ${body}
  `, 'bash', guestScript, directory, pin], { encoding: 'utf8', env: { ...process.env, ...env } });
  let log = '';
  try { log = spawnSync('cat', [join(directory, 'cli.log')], { encoding: 'utf8' }).stdout; } catch {}
  return { ...result, log, pin };
}

const c1 = `"$pin" cnv-lab-c1 192.168.104.2 ${installation} ${node(1)}`;

test('phase1 drain move guest refuses another deployment, an inactive daemon and the CLI off c1', t => {
  const cases = [
    [`drain_main ${c1} nodes`, { owner: { guest: 'cnv-lab-c2' } }, /not the deployed slot/],
    [`drain_main ${c1} nodes`, { identity: { installationId: node(9) } }, /another installation/],
    [`drain_main ${c1} nodes`, { env: { DAEMON_STATE: 'inactive' } }, /daemon is not active/],
    [`rm "$marker"; drain_main ${c1} nodes`, {}, /managed, provisioned/],
    [`drain_main "$pin" cnv-lab-c1 192.168.104.2 ${installation} ${node(1)} drain ${node(5)} 0 ${oldExecution}`, {}, /invalid drain arguments/],
    [`echo x >> "$base/canaveral"; drain_main ${c1} cli-check`, {}, /CLI digest differs/],
  ];
  for (const [body, options, message] of cases) {
    const result = guest(t, body, options);
    assert.notEqual(result.status, 0, body);
    assert.match(result.stderr, message, body);
    assert.doesNotMatch(result.log, /drain [0-9a-f]/, body);
  }
  const offC1 = guest(t, `drain_main "$pin" cnv-lab-h1 192.168.104.6 ${installation} ${node(1)} drain ${node(5)} 9 ${oldExecution}`,
    { owner: { guest: 'cnv-lab-h1', address: '192.168.104.6' } });
  assert.notEqual(offC1.status, 0);
  assert.match(offC1.stderr, /CLI session stays on c1/);
  assert.equal(offC1.log, '');
});

test('phase1 drain move guest detects drain support and keeps typed CLI errors without raw output', t => {
  const supported = guest(t, `drain_main ${c1} cli-check`);
  assert.equal(supported.status, 0, supported.stderr);
  assert.deepEqual(JSON.parse(supported.stdout), { cli_sha256: JSON.parse(supported.stdout).cli_sha256, drain: true, undrain: true });
  const missing = guest(t, `drain_main ${c1} cli-check`, { env: { NO_DRAIN: '1' } });
  assert.equal(JSON.parse(missing.stdout).drain, false);

  const applied = guest(t, `drain_main ${c1} drain ${node(5)} 9 ${oldExecution}`);
  assert.equal(applied.status, 0, applied.stderr);
  const ok = JSON.parse(applied.stdout);
  assert.equal(ok.ok, true);
  assert.equal(ok.result.version, 10);
  assert.deepEqual(ok.result.cluster.placement, { fenced: false, draining: true });
  assert.equal(ok.before.boot, boot(1));
  assert.match(applied.log, new RegExp(`--operation-id ${oldExecution} node drain ${node(5)} --version 9`));
  assert.match(applied.log, /--api http:\/\/127\.0\.0\.1:7401/);

  const refused = guest(t, `drain_main ${c1} drain ${node(5)} 9 ${oldExecution}`, { env: { REFUSE: '1' } });
  assert.equal(refused.status, 0, refused.stderr);
  const error = JSON.parse(refused.stdout);
  assert.deepEqual(error.error, { exit: 5, code: 'version_conflict', apiCode: null, status: 412,
    operationId: null, etag: '"10"', title: 'Version conflict' });
  assert.doesNotMatch(refused.stdout, /secret path|warning/);

  const unavailable = guest(t, `drain_main ${c1} drain ${node(5)} 9 ${oldExecution}`, { env: { UNAVAILABLE: '1' } });
  assert.equal(unavailable.status, 0, unavailable.stderr);
  assert.deepEqual(JSON.parse(unavailable.stdout).error, { exit: 8, code: 'outcome_unknown', apiCode: 'unavailable',
    status: 503, operationId: oldExecution, etag: null, title: 'Canaveral answered unavailable' });

  const read = guest(t, `drain_main ${c1} vm ${org} ${project} ${vmId}`);
  assert.notEqual(read.status, 0);
  assert.match(read.stderr, /the CLI refused a read: not_found/);

  const nodes = guest(t, `drain_main ${c1} nodes`);
  assert.equal(nodes.status, 0, nodes.stderr);
  const listed = JSON.parse(nodes.stdout);
  assert.deepEqual(listed.nodes[0].placement, { draining: false, fenced: false });
  assert.equal(listed.usage[node(5)].permanent.reserved.cpuMillicores, 500);
});

test('phase1 drain move guest reads host scopes, supervisor records and workload receipts', t => {
  const hostOwner = { owner: { guest: 'cnv-lab-h1', address: '192.168.104.6' }, identity: { nodeId: node(5) } };
  const h1 = `"$pin" cnv-lab-h1 192.168.104.6 ${installation} ${node(5)}`;
  const host = guest(t, `drain_main ${h1} host`, hostOwner);
  assert.equal(host.status, 0, host.stderr);
  const seen = JSON.parse(host.stdout);
  assert.deepEqual(seen.scopes, [{ execution: oldExecution, populated: true }, { execution: newExecution, populated: false }]);
  assert.deepEqual(seen.placement, { host: { nodeId: node(5), incarnation: 1 }, roster_loaded: true });
  assert.equal(seen.before.boottime_ns, '1234560000000');

  const entry = fields => JSON.stringify({ MESSAGE: JSON.stringify({ target: 'canaveral::vm_placement_evidence', fields }),
    _BOOT_ID: 'b', __REALTIME_TIMESTAMP: '1766000000000001', __MONOTONIC_TIMESTAMP: '9000' });
  const journal = [entry({ execution: oldExecution, boot: boot(5), deadline_ns: '5' }),
    entry({ event: 'stop', execution: oldExecution, boot: boot(5), stopped_ns: '4', cause: 'requested', permit: '7', requested_ns: '3' }), JSON.stringify({ MESSAGE: 'noise' })].join('\n');
  const supervised = guest(t, `journalctl() { printf '%s\\n' "$JOURNAL"; }
    drain_main ${h1} supervisor 1766000000`, { ...hostOwner, env: { JOURNAL: journal } });
  assert.equal(supervised.status, 0, supervised.stderr);
  const rows = JSON.parse(supervised.stdout);
  assert.equal(rows.length, 2);
  assert.equal(rows[1].stopped_ns, '4');
  assert.equal(rows[1].requested_ns, '3');
  assert.equal(rows[1].cause, 'requested');
  assert.equal(rows[1].permit, '7');
  assert.equal(rows[1].monotonic_us, '9000');

  const receipt = (workloadId, extra = {}) => JSON.stringify({ target: 'canaveral::heartbeat_receipt',
    fields: { receipt: JSON.stringify({ workloadId, executionId: newExecution, placementGeneration: 3, stage: 'initial_authority',
      sender: { nodeId: node(6), certificate: 'x' }, hostBootId: boot(6), outcome: 'granted', ...extra }) } });
  const permit = { event: 'permit_committed', workload, permit: '8', node: node(6), incarnation: '1', generation: '3',
    boot: boot(1), boot_ns: '123', committed_by_ns: '456', index: 42 };
  const lines = [receipt(workload), receipt(vmId), 'noise',
    JSON.stringify({ target: 'canaveral::vm_permit_evidence', fields: permit }),
    JSON.stringify({ target: 'canaveral::vm_permit_evidence', fields: { ...permit, workload: vmId } })].join('\n');
  const receipts = guest(t, `journalctl() { printf '%s\\n' "$JOURNAL"; }
    drain_main ${c1} receipts ${workload} 1766000000
    drain_main ${c1} permits ${workload} 1766000000
    ! (drain_main ${h1} receipts ${workload} 1766000000)`, { env: { JOURNAL: lines } });
  assert.equal(receipts.status, 0, receipts.stderr);
  const [found, permits] = receipts.stdout.trim().split('\n').map(line => JSON.parse(line));
  assert.equal(found.length, 1);
  assert.equal(found[0].placementGeneration, 3);
  assert.deepEqual(found[0].sender, { nodeId: node(6) });
  assert.deepEqual(permits, [permit]);
});
