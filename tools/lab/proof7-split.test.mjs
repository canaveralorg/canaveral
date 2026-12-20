// Offline tests for the phase 1 proof 7 two-voter split rehearsal. None
// starts Lima, a guest, a fault or a VM: the lab commands, guest verbs,
// receipts, supervisor records and clocks are simulated in the formats the
// guest helpers return.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  assessProof7Split, authorityChange, parseProof7SplitArgs, proof7SplitCleanup, proof7SplitPlan, proof7SplitPremise,
  runProof7Split,
} from './proof7-split.mjs';

const names = ['c1', 'c2', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const execution = '40000000-0000-0000-0000-000000000001';
const replacement = '40000000-0000-0000-0000-000000000002';
const workload = '50000000-0000-0000-0000-000000000001';
const installation = '30000000-0000-0000-0000-000000000001';
const cutId = 'd'.repeat(32);
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;
const revision = { term: 2, index: 41, leader: node(1) };

function receipt(changes = {}) {
  const deployed = {
    status: 'deployed', voters: 2, build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40), installation_id: installation,
    roster: { membership: { voterSets: [[node(1), node(2)]] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
    renewal_pins: { revision, prepared: ['cnv-lab-c2'], voters: [0, 1].map(i =>
      ({ guest: names[i], node_id: node(i + 1), revision, membership_changed: false })) },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 2 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 3}`, raft_port: i < 2 ? 7101 : null,
      mesh: { namespace: 'cnv-mesh', host_link: 'cnv-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${i < 2 ? i + 1 : i + 3}`, port: 51820 },
      ...(i >= 2 && { placement: { roster_loaded: true } }),
    })),
  };
  return { ...deployed, ...changes };
}

const plan = (overrides = {}, deployed = receipt()) =>
  proof7SplitPlan(deployed, { workload, receiptPath: '/lab/receipt.json', ...overrides });

test('phase1 proof 7 split arguments name the receipt, workload reservation and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`];
  assert.deepEqual(parseProof7SplitArgs([...base, '--cut-s=200', '/tmp/run']),
    { receiptPath: 'r.json', workload, cutS: 200, output: '/tmp/run' });
  assert.equal(parseProof7SplitArgs([...base, '/tmp/run']).cutS, undefined);
  assert.throws(() => parseProof7SplitArgs(base), /one new evidence directory/);
  assert.throws(() => parseProof7SplitArgs([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parseProof7SplitArgs([...base, '--receipt=s.json', '/tmp/run']), /repeated/);
  assert.throws(() => parseProof7SplitArgs([...base, '--pin=yes', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof7SplitArgs([...base, '--cut-s=4m', '/tmp/run']), /whole seconds/);
  assert.throws(() => parseProof7SplitArgs(['--receipt=r.json', '/tmp/run']), /--workload is required/);
});

test('phase1 proof 7 split plan requires the two-voter deployment with ordinary renewal, protected failover and renewal pins', () => {
  const planned = plan();
  assert.deepEqual(planned.voters.map(slot => slot.guest), ['cnv-lab-c1', 'cnv-lab-c2']);
  assert.deepEqual(planned.hosts.map(slot => slot.endpoint), ['198.18.124.5', '198.18.124.6']);
  assert.equal(planned.cutS, 240);
  assert.deepEqual(planned.rosterRevision, revision);
  assert.equal(plan({ cutS: 150 }).cutS, 150);
  assert.throws(() => plan({ cutS: 149 }), /--cut-s/);
  assert.throws(() => plan({ cutS: 301 }), /--cut-s/);
  assert.throws(() => plan({ workload: 'lab-vm' }), /reservation UUID/);
  assert.throws(() => plan({ receiptPath: 'receipt.json' }), /absolute/);
  assert.throws(() => plan({}, receipt({ voters: 3 })), /two voters/);
  assert.throws(() => plan({}, receipt({ bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: false } })),
    /--protected-host-failover/);
  assert.throws(() => plan({}, receipt({ renewal_pins: undefined })), /renewal roster pins/);
  const latched = receipt();
  latched.renewal_pins.voters[1].membership_changed = true;
  assert.throws(() => plan({}, latched), /renewal roster pins/);
  const roster = receipt();
  roster.roster.membership.voterSets = [[node(1), node(3)]];
  assert.throws(() => plan({}, roster), /roster is not exactly/);
  const endpoint = receipt();
  endpoint.guests[2].mesh.endpoint = '198.18.124.3';
  assert.throws(() => plan({}, endpoint), /exactly cnv-lab-c1, c2, h1 and h2/);
  const extra = receipt();
  extra.guests.push({ ...extra.guests[3], guest: 'cnv-lab-c3' });
  assert.throws(() => plan({}, extra), /exactly cnv-lab-c1/);
});

// One simulated Mac clock; every guest clock equals it, and uptime stamps
// round down to 10 ms. The VM's host heartbeats every five seconds. A
// healthy pair grants it from c1; under the split each voter refuses and
// the host's promises extend the supervisor deadline.
function world(planned, scenario = {}) {
  const signals = new EventEmitter();
  const files = new Map();
  const calls = [];
  const written = {};
  const timers = [];
  let clock = 400n * second;
  const t0 = clock;
  const state = { cutAt: null, healedAt: null, rounds: 0 };
  const [c1, c2] = planned.voters;
  const [h1, h2] = planned.hosts;
  const target = h1;
  const advance = ns => {
    clock += ns;
    for (const timer of timers.splice(0)) {
      if (clock >= timer.at) timer.resolve();
      else timers.push(timer);
    }
  };
  const after = ns => new Promise(resolve => timers.push({ at: clock + ns, resolve }));
  const round10 = value => value - value % 10_000_000n;
  const cutActive = (at = clock) => state.cutAt !== null && at >= state.cutAt && (state.healedAt === null || at < state.healedAt);
  // The pair elects a leader again five seconds after the heal.
  const healthy = at => !cutActive(at) && !(state.healedAt !== null && at >= state.healedAt && at < state.healedAt + 5n * second);
  const term = at => (state.healedAt !== null && at >= state.healedAt ? 4 : 3);
  const beats = () => {
    const rows = [];
    for (let at = t0 - 60n * second; at <= clock; at += 5n * second) rows.push(at);
    return rows;
  };
  // Deadlines the target supervisor applied, from grants and continuations.
  const deadlines = () => {
    const rows = [];
    for (const at of beats()) {
      if (healthy(at) || (scenario.grantDuringSplit && cutActive(at))) {
        rows.push({ deadline: at + 90n * second, applied: at + 20_000_000n, grant: true });
      } else if (!scenario.noContinuation && !(scenario.continuationUnlogged && cutActive(at))) {
        rows.push({ deadline: at + 90n * second, applied: at + 50_000_000n, grant: false });
      }
    }
    return rows;
  };
  const haltAt = () => {
    let armed = null;
    for (const row of deadlines()) {
      if (armed !== null && row.applied > armed) return armed + 100_000_000n;
      armed = armed === null || row.deadline > armed ? row.deadline : armed;
    }
    return armed !== null && clock > armed ? armed + 100_000_000n : null;
  };
  const halted = () => !scenario.continuationUnlogged && haltAt() !== null && clock >= haltAt();
  const replaced = () => scenario.replacement && state.cutAt !== null && clock >= state.cutAt + 100n * second;
  const invocation = slot => String(names.indexOf(slot.guest) + 1).repeat(32);
  const overlayOf = slot => `fd00::${names.indexOf(slot.guest) + 1}`;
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
    async deploy(slot, operation) {
      calls.push(['deploy', slot.guest, operation]);
      advance(20_000_000n);
      switch (operation) {
        case 'inspect':
          return { build_sha256: 'a'.repeat(64), address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: slot.boot_id, identity: { installation_id: installation, node_id: slot.node_id } };
        case 'status': {
          if (slot === c1 && cutActive() && ++state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
          const known = healthy(clock) || (scenario.leaderDuringSplit && cutActive());
          let leader = known ? { status: 'known', nodeId: node(1), term: term(clock) }
            : { status: 'unknown', reason: 'quorum_unavailable' };
          if (scenario.leadersDisagree && slot === c2 && state.cutAt === null) leader = { status: 'known', nodeId: node(2), term: 3 };
          const pinned = scenario.pinMismatch && slot === c2 ? { ...revision, index: 40 } : revision;
          const changed = scenario.authorityChanged && slot === c2 && cutActive();
          const peers = planned.guests.filter(other => other !== slot &&
            !(scenario.noOverlay && slot === c1 && other === c2)).map(other => ({ nodeId: other.node_id, overlayAddress: overlayOf(other) }));
          return { boot_id: slot.boot_id, service_state: scenario.stopped === slot.guest && cutActive() ? 'failed' : 'active',
            daemonRunning: true, raftRunning: true, observedAt: 1,
            ...(slot.role === 'control' && { raftLeader: leader, renewalRosterPin: { revision: pinned, membershipChanged: changed },
              bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true } }),
            mesh: { gate: 'open', peers } };
        }
        case 'host-loss-units': {
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer: 'running', started_monotonic_us: '1000' });
          const core = scenario.restart === slot.guest && state.cutAt !== null ? '9'.repeat(32) : invocation(slot);
          return { boot_id: slot.boot_id, realtime_ns: String(real0 + clock), core: unit(core),
            supervisor: slot.role === 'host' ? unit(slot === h1 ? 'a'.repeat(32) : 'b'.repeat(32)) : null };
        }
        case 'proof4-clock':
          return { boot: slot.boot_id, boottime_ns: String(round10(clock)), monotonic_ns: String(clock),
            monotonic_after_ns: String(clock + 1n), realtime_ns: String(real0 + clock),
            discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async guest(slot, operation, ...args) {
      calls.push(['guest', slot.guest, operation, ...args]);
      advance(20_000_000n);
      const stamp = () => ({ boot: slot.boot_id, boottime_ns: String(round10(clock)), realtime_ns: String(real0 + clock) });
      switch (operation) {
        case 'host': {
          const before = stamp();
          const scopes = [];
          if (slot === target) scopes.push({ execution, populated: !halted() });
          if (slot === h2 && replaced()) scopes.push({ execution: replacement, populated: true });
          return { scopes, placement: { host: slot.node_id, roster_loaded: true }, supervisor: { state: 'active', pid: '200' },
            before, after: stamp() };
        }
        case 'supervisor': {
          if (slot !== target) return [];
          if (scenario.noSupervisor) return [];
          const rows = deadlines().filter(row => row.applied <= clock).map(row => ({
            event: 'deadline', execution, boot: slot.boot_id, deadline_ns: String(row.deadline), journal_boot: slot.boot_id,
            monotonic_us: String(row.applied / 1000n), realtime_us: String((real0 + row.applied) / 1000n) }));
          if (halted()) {
            rows.push({ event: 'stop', execution, boot: slot.boot_id, stopped_ns: String(haltAt()), cause: 'deadline',
              journal_boot: slot.boot_id, monotonic_us: String(haltAt() / 1000n) });
          }
          return rows;
        }
        case 'receipts': {
          if (scenario.noGrant) return [];
          const rows = [];
          const receiptAt = (at, outcome, extra = {}) => ({
            received: { boot_id: slot.boot_id, boot_ns: String(at + 10_000_000n), unix_ns: String(real0 + at) },
            decided: { boot_id: slot.boot_id, boot_ns: String(at + 15_000_000n), unix_ns: String(real0 + at) },
            stage: 'renewal', sender: { nodeId: target.node_id }, workloadId: workload, executionId: execution,
            hostBootId: target.boot_id, challenge: '7', outcome, reason: null, cause: null, grantDeadlineHostBootNs: null, ...extra });
          for (const at of beats()) {
            if (healthy(at) || (scenario.grantDuringSplit && cutActive(at))) {
              if (slot === c1) {
                rows.push(receiptAt(at, 'granted', { raftRoleSampledAfterDecision: 'leader', raftTermSampledAfterDecision: term(at),
                  grantDeadlineHostBootNs: scenario.noRenewalAfterHeal && state.healedAt !== null && at >= state.healedAt ? null
                    : String(at + 90n * second),
                  ...(scenario.noRenewalAfterHeal && state.healedAt !== null && at >= state.healedAt && { outcome: 'refused', reason: 'not_leader' }) }));
              }
            } else if (cutActive(at)) {
              rows.push(receiptAt(at, 'refused', { reason: 'not_leader', raftRoleSampledAfterDecision: 'candidate',
                raftTermSampledAfterDecision: 3 }));
            }
          }
          if (slot === c2 && replaced()) {
            rows.push(receiptAt(state.cutAt + 100n * second, 'granted', { stage: 'initial_authority', executionId: replacement,
              sender: { nodeId: h2.node_id }, hostBootId: h2.boot_id, grantDeadlineHostBootNs: String(clock + 90n * second) }));
          }
          return rows;
        }
        case 'conditions': {
          if (scenario.conditionsFail) throw new Error('Guest transfer or verification failed.');
          const rows = [];
          const row = condition => ({ condition, node: target.node_id, incarnation: 1, step: null, boot: slot.boot_id,
            realtime_us: String((real0 + clock) / 1000n), monotonic_us: String(clock / 1000n) });
          if (scenario.loss && slot === c2) rows.push(row('protected_host_loss_recorded'));
          if (scenario.suspect && slot === c1) rows.push(row('protected_host_suspect'));
          return rows;
        }
        default: throw new Error('unexpected guest operation ' + operation);
      }
    },
    async ping(slot, kind, address, count) {
      calls.push(['ping', slot.guest, kind, address, count]);
      const started = String(round10(clock));
      advance(second);
      const to = planned.guests.find(other => other.management_ipv4 === address || overlayOf(other) === address);
      let ok = true;
      const pair = [slot, to].every(guest => guest === c1 || guest === c2);
      if (pair && cutActive()) ok = Boolean(scenario.cutLeak);
      if (!pair && kind === 'underlay' && cutActive() && scenario.hostPathDown) ok = slot !== h2;
      if (scenario.prePingFails && state.cutAt === null && kind === 'overlay') ok = false;
      return { boot: slot.boot_id, kind, address, count, sent: count, received: ok ? count : 0, error: ok ? null : 'send_errors',
        started_boottime_ns: started, finished_boottime_ns: String(round10(clock)) };
    },
    lab(args) {
      calls.push(['lab', ...args]);
      const [verb] = args;
      let resolve;
      const done = new Promise(r => { resolve = r; });
      if (verb === 'fault-group') {
        const dir = args[5];
        state.cutAt = clock;
        files.set(join(dir, 'run.log'), `id=${cutId}\nmode=paths\nfrom=${args[1]}\nto=${args[2]}\nseconds=${args[6]}\nstarted=x\n`);
        files.set(join(dir, args[1] + '.log'), `2026-12-20T00:00:00Z uptime=1.00 id=${cutId} ready\n`);
        state.cut = { dir, resolve };
        after(BigInt(args[6]) * second).then(() => {
          if (state.healedAt === null) state.healedAt = clock;
          files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + 'finished=x\ncleanup_status=0\nstatus=0\n');
          resolve({ code: 0 });
        });
      } else if (verb === 'fault-heal') {
        state.healedAt = clock;
        const { dir, resolve: ended } = state.cut;
        const code = scenario.healFails ? 1 : 0;
        files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + `heal_requested=x\nfinished=x\ncleanup_status=${code}\nstatus=${code}\n`);
        ended({ code });
        resolve({ code });
      } else {
        throw new Error('unexpected lab command ' + args.join(' '));
      }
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
  try { evidence = await runProof7Split(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
  return { planned, io, evidence: evidence ?? io.written['/evidence/run/proof7-split.json'], error };
}

const labCalls = io => io.calls.filter(call => call[0] === 'lab').map(call => call.slice(1));

test('phase1 proof 7 split refuses before any cut without an agreed leader, settled pins, a live execution or open paths', async () => {
  for (const [scenario, pattern] of [
    [{ noGrant: true }, /no renewal grant/],
    [{ noSupervisor: true }, /no live deadline/],
    [{ pinMismatch: true }, /cnv-lab-c2: the renewal roster pin is not the receipt's settled revision/],
    [{ leadersDisagree: true }, /do not agree on one known leader/],
    [{ noOverlay: true }, /overlay addresses/],
    [{ prePingFails: true }, /pre-test ping failed/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(evidence.cleanup, { cut: 'none', status: 'confirmed' });
  }
});

test('phase1 proof 7 split passes only with signed continuation past the lease, both controls running and renewed grants after the heal', async () => {
  const { io, evidence, error } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 1));
  assert.deepEqual(labCalls(io), [
    ['fault-group', 'cnv-lab-c1', 'cnv-lab-c2', 'paths', '/lab/receipt.json', '/evidence/run/cut', '240'],
    ['fault-heal', cutId],
  ]);
  // Only read-only verbs reach the guests.
  const verbs = new Set(io.calls.filter(call => ['deploy', 'guest'].includes(call[0])).map(call => call[2]));
  assert.deepEqual([...verbs].sort(), ['conditions', 'host', 'host-loss-units', 'inspect', 'proof4-clock', 'receipts', 'status',
    'supervisor']);
  assert.equal(evidence.target, 'cnv-lab-h1');
  assert.equal(evidence.execution, execution);
  const { continuation, premise, renewal_after_heal: renewed } = evidence.result;
  assert.equal(continuation.status, 'shown');
  assert.equal(continuation.past_lease, true);
  assert.ok(continuation.deadlines.length > 10);
  assert.ok(continuation.deadlines.every(row => BigInt(row.deadline_ns) > BigInt(continuation.last_grant_deadline_host_boot_ns)));
  assert.equal(premise.status, 'indirect');
  assert.ok(renewed.length > 0 && renewed.every(row => row.voter === 'cnv-lab-c1' && row.term === 4));
  assert.deepEqual(evidence.result.leader_after_heal, { status: 'known', nodeId: node(1), term: 4 });
  assert.ok(evidence.result.notes.includes('Both voters reported no known leader in every round of the split.'));
  assert.equal(evidence.result.claim.length, 3);
  assert.ok(evidence.result.does_not_prove.some(line => /durable loss pin/.test(line)));
  assert.equal(evidence.result.instrumentation_needed.length, 3);
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', status: 'confirmed' });
  // The split pings come after the lease and the loss margin, and before the heal.
  const confirmed = BigInt(evidence.faults.cut.mac_confirmed_ns);
  const split = evidence.pings.filter(row => row.stage === 'split');
  assert.ok(split.length === 10 && split.every(row => BigInt(row.mac_sent_ns) > confirmed + 105n * second));
  assert.ok(split.every(row => BigInt(row.mac_received_ns) < BigInt(evidence.faults.cut.mac_heal_requested_ns)));
  assert.deepEqual(split.filter(row => row.received === 0).map(row => `${row.from}>${row.to} ${row.kind}`),
    ['cnv-lab-c1>cnv-lab-c2 underlay', 'cnv-lab-c2>cnv-lab-c1 underlay', 'cnv-lab-c1>cnv-lab-c2 overlay',
      'cnv-lab-c2>cnv-lab-c1 overlay']);
  // Observation reached the end of the cut, well past one lease.
  const lastRound = evidence.rounds.at(-1);
  assert.ok(BigInt(lastRound.mac_sent_ns) > confirmed + 200n * second);
});

test('phase1 proof 7 split fails a stopped execution, a replacement, a loss, a changed authority or a grant during the split', async () => {
  for (const [scenario, pattern] of [
    [{ noContinuation: true }, /target supervisor stopped the protected execution \(deadline\)/],
    [{ noContinuation: true }, /protected execution was not running during the split/],
    [{ replacement: true }, /Another execution of the workload was authorized/],
    [{ replacement: true }, /new protected execution ran: cnv-lab-h2\/40000000-0000-0000-0000-000000000002/],
    [{ loss: true }, /cnv-lab-c2 recorded node .* lost/],
    [{ authorityChanged: true }, /cnv-lab-c2 reported a latched membership change round/],
    [{ grantDuringSplit: true }, /granted the execution while the voters were split/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', JSON.stringify(scenario));
    assert.ok(evidence.result.failures.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
    assert.equal(evidence.result.claim.length, 0);
    assert.equal(evidence.cleanup.status, 'confirmed');
  }
  const { evidence } = await run({}, { noContinuation: true });
  assert.equal(evidence.result.continuation.status, 'unshown');
});

test('phase1 proof 7 split is inconclusive without continuation evidence, a held cut, both hosts\' paths or renewal after the heal', async () => {
  for (const [scenario, pattern] of [
    [{ continuationUnlogged: true }, /No signed continuation is shown/],
    [{ cutLeak: true }, /underlay ping cnv-lab-c1 to cnv-lab-c2 succeeded during the split/],
    [{ cutLeak: true }, /grant|cut did not hold/],
    [{ hostPathDown: true }, /direct path cnv-lab-h2 to cnv-lab-c1 is not shown available inside the split/],
    [{ noRenewalAfterHeal: true }, /No leader is shown granting the execution an ordinary renewal after the heal/],
    [{ restart: 'cnv-lab-c2' }, /cnv-lab-c2: daemon restarted/],
    [{ stopped: 'cnv-lab-c1' }, /cnv-lab-c1 was not shown running/],
    [{ healFails: true }, /recovery was not confirmed/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'inconclusive', `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
    assert.ok(evidence.result.missing.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.missing}`);
    assert.equal(evidence.result.claim.length, 0);
  }
  const { evidence } = await run({}, { healFails: true });
  assert.deepEqual(evidence.cleanup, { cut: 'unconfirmed', status: 'unconfirmed' });
  // A known leader under the split is recorded, not graded.
  const known = await run({}, { leaderDuringSplit: true });
  assert.ok(known.evidence.result.notes.includes('A voter reported a known leader during the split.'));
});

test('phase1 proof 7 split reports the missing-pin premise as indirect at best and never as shown', async () => {
  const planned = plan();
  const before = { realtime_ns: String(real0) };
  const evidence = conditions => ({ identities: { before: { 'cnv-lab-c1': before, 'cnv-lab-c2': before } }, conditions });
  assert.equal(proof7SplitPremise(planned, evidence({ 'cnv-lab-c1': [], 'cnv-lab-c2': [] })).status, 'indirect');
  assert.match(proof7SplitPremise(planned, evidence({ 'cnv-lab-c1': [], 'cnv-lab-c2': [] })).reason, /not excluded/);
  assert.equal(proof7SplitPremise(planned, evidence({ 'cnv-lab-c1': [], 'cnv-lab-c2': { error: 'x' } })).status, 'unshown');
  for (const condition of ['protected_host_suspect', 'loss_raft_admission_refused', 'protected_host_loss_recorded']) {
    const premise = proof7SplitPremise(planned, evidence({ 'cnv-lab-c1': [{ condition, node: node(3) }], 'cnv-lab-c2': [] }));
    assert.equal(premise.status, 'doubtful', condition);
    assert.deepEqual(premise.activity, [`cnv-lab-c1: ${condition} for ${node(3)}`]);
  }
  assert.equal(proof7SplitPremise(planned, evidence({ 'cnv-lab-c1': [{ condition: 'mesh_endpoint_invalid' }], 'cnv-lab-c2': [] })).status,
    'indirect');
  for (const [scenario, status] of [[{ suspect: true }, 'doubtful'], [{ conditionsFail: true }, 'unshown']]) {
    const { evidence: run7 } = await run({}, scenario);
    assert.equal(run7.result.premise.status, status);
    assert.equal(run7.status, 'inconclusive');
    assert.ok(run7.result.missing.some(line => line.startsWith(`The no-pin premise is ${status}`)));
  }
  // Authority changes are read from the pin alone.
  assert.equal(authorityChange({ renewalRosterPin: { revision, membershipChanged: false } }, revision), null);
  assert.equal(authorityChange({}, revision), null);
  assert.match(authorityChange({ renewalRosterPin: { revision: { ...revision, term: 3 }, membershipChanged: false } }, revision),
    /different renewal roster pin/);
});

test('phase1 proof 7 split heals the cut on interruption and reports unconfirmed cleanup', async () => {
  const { io, evidence } = await run({}, { interruptAtRound: 5 });
  assert.equal(evidence.status, 'inconclusive');
  assert.ok(evidence.result.missing.includes('Interrupted by SIGTERM.'));
  assert.deepEqual(labCalls(io).map(call => call[0]), ['fault-group', 'fault-heal']);
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', status: 'confirmed' });
  assert.deepEqual(evidence.heal_rounds, []);
  assert.equal(proof7SplitCleanup({ faults: { cut: { exit_code: 1, run_log: { status: '1' } } } }).status, 'unconfirmed');
  assert.equal(proof7SplitCleanup({ faults: {} }).status, 'confirmed');
  // The assessment never passes a record without the observation.
  const empty = assessProof7Split(plan(), { faults: {}, execution, target: 'cnv-lab-h1' });
  assert.equal(empty.verdict, 'inconclusive');
  assert.ok(empty.missing.includes('No observation round ran during the split.'));
});

test('phase1 proof 7 split entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'proof7-split-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./proof7-split.mjs', import.meta.url));
  const args = ['--receipt=r.json', `--workload=${workload}`, join(root, 'run')];
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
  assert.equal(unprofiled.status, 1);
  assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
  const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
  assert.equal(empty.status, 1);
  assert.match(empty.stderr, /lab proof7-split: Unexpected lab list output/);
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
