// Offline tests for the phase 1 proof 7 two-voter split rehearsal. None
// starts Lima, a guest, a fault or a VM: the lab commands, guest verbs,
// receipts, supervisor records and clocks are simulated in the formats the
// guest helpers return.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { parseLossTimingProfile, timingSummary } from './loss-timing.mjs';
import { digest } from './phase1-transfer.mjs';
import {
  assessProof7Split, authorityChange, defaultIo, parseProof7SplitArgs, proof7SplitBaseline, proof7SplitCleanup, proof7SplitLimits,
  proof7SplitLossPins, proof7SplitCutWindow, proof7SplitPinWindow, proof7SplitPlan, proof7SplitPremise, proof7SplitRunPlan,
  proof7SplitStatusFresh, proof7SplitTiming, proof7SplitTimingShown, runProof7Split,
} from './proof7-split.mjs';

const names = ['c1', 'c2', 'h1', 'h2'].map(slot => 'cvl-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const execution = '40000000-0000-0000-0000-000000000001';
const replacement = '40000000-0000-0000-0000-000000000002';
// The second, known workload on h2 that the bound profile also covers.
const bystander = '40000000-0000-0000-0000-000000000003';
const stranger = '40000000-0000-0000-0000-000000000004';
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
    lab_controls: { raftCuts: false, lossTimingProfile: true },
    renewal_pins: { revision, prepared: ['cvl-lab-c2'], voters: [0, 1].map(i =>
      ({ guest: names[i], node_id: node(i + 1), revision, membership_changed: false })) },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 2 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 3}`, raft_port: i < 2 ? 7101 : null,
      mesh: { namespace: 'cvl-mesh', host_link: 'cvl-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${i < 2 ? i + 1 : i + 3}`, port: 51820 },
      ...(i >= 2 && { placement: { roster_loaded: true } }),
    })),
  };
  return { ...deployed, ...changes };
}

// The measured-lab profile lab apply-pair-timing applied, in its file bytes.
const bounds = {
  slowHostPpm: 999_000, fastControllerPpm: 1_001_000, stopHostNs: 2_000_000_000, lostHostNs: 100_000_000,
  initiationRealNs: 500_000_000, controllerErrorNs: 100_000_000,
};
const mesh = { slowSurvivorPpm: 999_000, fastObserverPpm: 1_001_000, survivorClockLossNs: 60_000_000, observerErrorNs: 90_000_000 };
const profileBytes = ({ executions = [execution, bystander], ...fields } = {}) => Buffer.from(JSON.stringify({
  version: 3, provenance: 'measured-lab', evidence: 'lab run 7 lab-measurements:sha256:' + 'e'.repeat(64),
  executions: Object.fromEntries(executions.map(id => [id, bounds])), meshDrain: mesh, ...fields }, null, 2));
const applied = timingSummary(parseLossTimingProfile(profileBytes()));

const basePlan = (overrides = {}, deployed = receipt()) =>
  proof7SplitPlan(deployed, { workload, receiptPath: '/lab/receipt.json', ...overrides });
const plan = (overrides = {}, deployed = receipt()) => proof7SplitRunPlan(deployed,
  { workload, receiptPath: '/lab/receipt.json', profileBytes: profileBytes(), profilePath: '/lab/profile.json', ...overrides });

test('phase1 proof 7 split arguments name the receipt, workload reservation and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`, '--timing-profile=p.json'];
  assert.deepEqual(parseProof7SplitArgs([...base, '--cut-s=200', '/tmp/run']),
    { receiptPath: 'r.json', workload, profilePath: 'p.json', cutS: 200, output: '/tmp/run' });
  assert.throws(() => parseProof7SplitArgs(['--receipt=r.json', `--workload=${workload}`, '/tmp/run']),
    /--timing-profile is required/);
  assert.equal(parseProof7SplitArgs([...base, '/tmp/run']).cutS, undefined);
  assert.throws(() => parseProof7SplitArgs(base), /one new evidence directory/);
  assert.throws(() => parseProof7SplitArgs([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parseProof7SplitArgs([...base, '--receipt=s.json', '/tmp/run']), /repeated/);
  assert.throws(() => parseProof7SplitArgs([...base, '--pin=yes', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof7SplitArgs([...base, '--cut-s=4m', '/tmp/run']), /whole seconds/);
  assert.throws(() => parseProof7SplitArgs(['--receipt=r.json', '--timing-profile=p.json', '/tmp/run']), /--workload is required/);
});

test('phase1 proof 7 split plan requires the two-voter deployment with ordinary renewal, protected failover and renewal pins', () => {
  const planned = plan();
  assert.deepEqual(planned.voters.map(slot => slot.guest), ['cvl-lab-c1', 'cvl-lab-c2']);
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
  assert.throws(() => plan({}, endpoint), /exactly cvl-lab-c1, c2, h1 and h2/);
  const extra = receipt();
  extra.guests.push({ ...extra.guests[3], guest: 'cvl-lab-c3' });
  assert.throws(() => plan({}, extra), /exactly cvl-lab-c1/);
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
  // Local status as phase1-deploy-guest returns it. The interruption counts
  // c1's voter reads inside the split.
  const statusOf = (slot, voterRead = false) => {
    if (voterRead && slot === c1 && cutActive() && ++state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
    const known = healthy(clock) || (scenario.leaderDuringSplit && cutActive());
    let leader = known ? { status: 'known', nodeId: node(1), term: term(clock) }
      : { status: 'unknown', reason: 'quorum_unavailable' };
    if (scenario.leadersDisagree && slot === c2 && state.cutAt === null) leader = { status: 'known', nodeId: node(2), term: 3 };
    const pinned = scenario.pinMismatch && slot === c2 ? { ...revision, index: 40 } : revision;
    const changed = scenario.authorityChanged && slot === c2 && cutActive();
    // The committed profile summary each voter reports: the bound one unless
    // a scenario withholds it, names another or replaces it inside the split.
    let lossTiming = applied;
    if (scenario.timingOther && slot === c2) lossTiming = { ...applied, sha256: 'c'.repeat(64) };
    if (scenario.timingNewerInSplit && slot === c2 && cutActive()) lossTiming = { ...applied, version: '4', sha256: 'c'.repeat(64) };
    if (scenario.timingAbsent && slot === c1) lossTiming = { status: 'absent' };
    const peers = planned.guests.filter(other => other !== slot &&
      !(scenario.noOverlay && slot === c1 && other === c2)).map(other => ({ nodeId: other.node_id, overlayAddress: overlayOf(other) }));
    return { boot_id: slot.boot_id, service_state: scenario.stopped === slot.guest && cutActive() ? 'failed' : 'active',
      daemonRunning: true, raftRunning: true, observedAt: 1,
      ...(slot.role === 'control' && { raftLeader: leader, renewalRosterPin: { revision: pinned, membershipChanged: changed },
        bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: !(scenario.noLabMode && slot === c1) },
        ...(!scenario.timingUnreported && { lossTiming }) }),
      mesh: { gate: 'open', peers } };
  };
  // proof7-split-guest status: the daemon reports every two seconds, and the
  // guest realtime is sampled before the read. c2 can report a pin at any
  // phase, c1 can omit lossPins inside the split, and c2 can go stale.
  const voterStatus = slot => {
    const report = clock - clock % (2n * second);
    const phase = state.cutAt === null ? 'before' : cutActive() ? 'split' : 'after';
    const pinned = slot === c2 && (scenario.pinned === 'always' || scenario.pinned === phase);
    const stale = scenario.staleInSplit && slot === c2 && phase === 'split';
    const absent = scenario.noLossPins || (scenario.pinsAbsentInSplit && slot === c1 && phase === 'split');
    return { ...statusOf(slot, true), observedAt: Number((real0 + report) / second) - (stale ? 30 : 0),
      sampled_realtime_ns: String(real0 + clock),
      ...(!absent && { lossPins: pinned ? { status: 'pinned', count: 1, oldest: [{ index: 38, nodeId: node(3), incarnation: 1 }] }
        : { status: 'none' } }) };
  };
  // A continuation per heartbeat that no grant answered, from both voters'
  // reserved promises unless one issuer is chosen.
  const continued = () => deadlines().filter(row => !row.grant && row.applied <= clock).map(row => row.deadline - 90n * second);
  const issuersOf = () => (scenario.oneIssuer ? [c1] : [c1, c2]);
  const heartbeat = at => ({ installation, host: target.node_id, workload, execution, epoch: '1', incarnation: '1',
    generation: '3', supervisor: '4', challenge: String(at / 1_000_000n), sent_ns: String(at),
    duration_ns: String(90n * second), deadline_ns: String(at + 90n * second) });
  const journalled = (slot, at) => ({ journal_boot: slot.boot_id, monotonic_us: String(at / 1000n),
    realtime_us: String((real0 + at) / 1000n) });
  const promiseRecord = (slot, at) => ({ ...heartbeat(at), issuer: slot.node_id, host_boot: target.boot_id, list: 0,
    activation_index: '41', activation_term: '2', activation_leader: node(1), boot: slot.boot_id,
    boot_ns: String(round10(at + 30_000_000n)), ...journalled(slot, at + 30_000_000n) });
  const continuationRecord = at => ({ ...heartbeat(at), boot: target.boot_id, permit: '9',
    due_ns: String(at + 89n * second), issuers: issuersOf().map(slot => slot.node_id).sort().join(','),
    installed_ns: String(at + 50_000_000n), ...journalled(target, at + 50_000_000n) });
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
        case 'status': return statusOf(slot);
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
          if (slot === h2 && scenario.h2ScopeFails && cutActive()) throw new Error('Guest transfer or verification failed.');
          if (slot === target) {
            scopes.push({ execution, populated: !halted() && !(scenario.goneAfterHeal && state.healedAt !== null) });
          }
          if (slot === h2 && !scenario.noBystander) {
            scopes.push({ execution: bystander,
              populated: !(scenario.bystanderStops && state.cutAt !== null && clock >= state.cutAt + 100n * second) });
          }
          if (slot === h2 && scenario.stranger) scopes.push({ execution: stranger, populated: true });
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
            hostBootId: target.boot_id, challenge: String(at / 1_000_000n), outcome, reason: null, cause: null, grantDeadlineHostBootNs: null, ...extra });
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
    async split(slot, operation, ...args) {
      calls.push(['split', slot.guest, operation, ...args]);
      advance(20_000_000n);
      const read = records => ({ boot: slot.boot_id, records, rejected: 0, truncated: false, ...scenario.journalRead?.[slot.guest] });
      switch (operation) {
        case 'status': return voterStatus(slot);
        case 'promises': {
          if (scenario.promisesFail === slot.guest) throw new Error('Guest transfer or verification failed.');
          const signs = issuersOf().includes(slot) && !(scenario.unsigned === slot.guest);
          return read(signs ? continued().map(at => promiseRecord(slot, at)) : []);
        }
        case 'continuations':
          return read(slot !== target || scenario.continuationUnlogged ? [] : continued().map(continuationRecord));
        default: throw new Error('unexpected proof7-split-guest operation ' + operation);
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

async function run(overrides = {}, scenario = {}, planned = plan(overrides)) {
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
    [{ pinMismatch: true }, /cvl-lab-c2: the renewal roster pin is not the receipt's settled revision/],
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

test('phase1 proof 7 split passes only with verified continuations past the lease, no pin in any window, both controls running and renewed grants after the heal', async () => {
  const { io, evidence, error } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 1));
  assert.deepEqual(labCalls(io), [
    ['fault-group', 'cvl-lab-c1', 'cvl-lab-c2', 'paths', '/lab/receipt.json', '/evidence/run/cut', '240'],
    ['fault-heal', cutId],
  ]);
  // Only read-only verbs reach the guests; voters report status only
  // through proof7-split-guest.
  const verbs = kind => [...new Set(io.calls.filter(call => call[0] === kind).map(call => call[2]))].sort();
  assert.deepEqual(verbs('deploy'), ['host-loss-units', 'inspect', 'proof4-clock', 'status']);
  assert.deepEqual(verbs('guest'), ['conditions', 'host', 'receipts', 'supervisor']);
  assert.deepEqual(verbs('split'), ['continuations', 'promises', 'status']);
  assert.ok(io.calls.every(call => !(call[0] === 'deploy' && call[2] === 'status' && /c[12]$/.test(call[1]))));
  assert.deepEqual(io.calls.filter(call => call[2] === 'continuations').map(call => call[1]), ['cvl-lab-h1']);
  assert.equal(evidence.target, 'cvl-lab-h1');
  assert.equal(evidence.execution, execution);
  const { continuation, premise, renewal_after_heal: renewed } = evidence.result;
  assert.equal(continuation.status, 'shown');
  assert.equal(continuation.past_lease, true);
  assert.equal(continuation.covered, true);
  assert.ok(continuation.verified.length > 10);
  for (const row of continuation.verified) {
    assert.ok(BigInt(row.deadline_ns) > BigInt(continuation.last_grant_deadline_host_boot_ns));
    assert.deepEqual(row.issuers, [node(1), node(2)]);
    assert.deepEqual(row.promises.map(promise => [promise.voter, promise.in_split, promise.list]),
      [['cvl-lab-c1', true, 0], ['cvl-lab-c2', true, 0]]);
    assert.ok(BigInt(row.promises[0].signed_mac.earliest_ns) <= BigInt(row.installed_mac.latest_ns));
  }
  assert.ok(evidence.result.notes.includes(`${continuation.verified.length} of ${continuation.verified.length} verified ` +
    'continuations match an ungranted heartbeat receipt with the same challenge at every issuer.'));
  // The premise is shown directly, from reports read inside each window.
  assert.equal(premise.status, 'shown', premise.reason);
  for (const guest of ['cvl-lab-c1', 'cvl-lab-c2']) {
    const { before, during, after } = premise.voters[guest];
    assert.equal(before.status, 'shown');
    assert.equal(during.status, 'shown');
    assert.ok(during.qualified > 10 && during.late_qualified > 0 && during.fresh === during.reads);
    assert.equal(after.status, 'shown');
    assert.ok(after.qualified > 0);
  }
  assert.equal(evidence.statuses.after.length, 2);
  assert.ok(renewed.length > 0 && renewed.every(row => row.voter === 'cvl-lab-c1' && row.term === 4));
  assert.deepEqual(evidence.result.leader_after_heal, { status: 'known', nodeId: node(1), term: 4 });
  assert.ok(evidence.result.notes.includes('Both voters reported no known leader in every round of the split.'));
  assert.equal(evidence.result.claim.length, 5);
  assert.ok(evidence.result.does_not_prove.some(line => /between two status samples/.test(line)));
  assert.ok(!Object.hasOwn(evidence, 'instrumentation_needed') && !Object.hasOwn(evidence.result, 'instrumentation_needed'));
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', status: 'confirmed' });
  // The split pings come after the lease and the loss margin, and before the heal.
  const confirmed = BigInt(evidence.faults.cut.mac_confirmed_ns);
  // A slow readiness response cannot extend the guest's fault timer.
  const cut = { ...evidence.faults.cut, mac_spawned_ns: String(confirmed - 15n * second) };
  const window = () => proof7SplitCutWindow(plan(), { faults: { cut } });
  assert.deepEqual(window(), { from: confirmed, end: confirmed + 225n * second });
  cut.mac_spawned_ns = String(confirmed + 1n);
  assert.equal(window(), null);
  cut.mac_spawned_ns = String(confirmed - 240n * second);
  assert.equal(window(), null);
  delete cut.mac_spawned_ns;
  assert.equal(window(), null);
  const split = evidence.pings.filter(row => row.stage === 'split');
  assert.ok(split.length === 10 && split.every(row => BigInt(row.mac_sent_ns) > confirmed + 105n * second));
  assert.ok(split.every(row => BigInt(row.mac_received_ns) < BigInt(evidence.faults.cut.mac_heal_requested_ns)));
  assert.deepEqual(split.filter(row => row.received === 0).map(row => `${row.from}>${row.to} ${row.kind}`),
    ['cvl-lab-c1>cvl-lab-c2 underlay', 'cvl-lab-c2>cvl-lab-c1 underlay', 'cvl-lab-c1>cvl-lab-c2 overlay',
      'cvl-lab-c2>cvl-lab-c1 overlay']);
  // Observation reached the end of the cut, well past one lease.
  const lastRound = evidence.rounds.at(-1);
  assert.ok(BigInt(lastRound.mac_sent_ns) > confirmed + 200n * second);
  // One promise from either voter is enough with two voters.
  const single = await run({}, { oneIssuer: true });
  assert.equal(single.evidence.status, 'passed', JSON.stringify(single.evidence.result.missing));
  assert.ok(single.evidence.result.continuation.verified.every(row => row.issuers.length === 1 && row.issuers[0] === node(1)));
});
test('phase1 proof 7 split fails a stopped execution, a replacement, a loss, a changed authority or a grant during the split', async () => {
  for (const [scenario, pattern] of [
    [{ noContinuation: true }, /target supervisor stopped the protected execution \(deadline\)/],
    [{ noContinuation: true }, /protected execution was not running during the split/],
    [{ replacement: true }, /Another execution of the workload was authorized/],
    [{ replacement: true }, /new protected execution ran: cvl-lab-h2\/40000000-0000-0000-0000-000000000002/],
    [{ loss: true }, /cvl-lab-c2 recorded node .* lost/],
    [{ authorityChanged: true }, /cvl-lab-c2 reported a latched membership change round/],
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
    [{ continuationUnlogged: true }, /No verified continuation is shown/],
    [{ cutLeak: true }, /underlay ping cvl-lab-c1 to cvl-lab-c2 succeeded during the split/],
    [{ cutLeak: true }, /grant|cut did not hold/],
    [{ hostPathDown: true }, /direct path cvl-lab-h2 to cvl-lab-c1 is not shown available inside the split/],
    [{ noRenewalAfterHeal: true }, /No leader is shown granting the execution an ordinary renewal after the heal/],
    [{ restart: 'cvl-lab-c2' }, /cvl-lab-c2: daemon restarted/],
    [{ stopped: 'cvl-lab-c1' }, /cvl-lab-c1 was not shown running/],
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

test('phase1 proof 7 split refuses before any cut when a voter reports a loss pin or no fresh lossPins none', async () => {
  for (const [scenario, pattern] of [
    [{ pinned: 'always' }, /cvl-lab-c2 reported 1 unresolved loss pins \(oldest: index 38 host 1.*3\/1\); the no-pin split needs none/],
    [{ pinned: 'before' }, /cvl-lab-c2 reported 1 unresolved loss pins/],
    [{ noLossPins: true }, /A voter gave no fresh status reporting lossPins none before the cut/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(evidence.cleanup, { cut: 'none', status: 'confirmed' });
  }
  // Without lossPins the last read is retried, boundedly, before refusing.
  const { io } = await run({}, { noLossPins: true });
  assert.equal(io.calls.filter(call => call[0] === 'split' && call[1] === 'cvl-lab-c1' && call[2] === 'status').length, 5);
});

test('phase1 proof 7 split binds the applied measured-lab profile and needs the lab loss timing and lab timing profile opt-ins', () => {
  const planned = plan();
  assert.deepEqual(planned.timing, { sha256: digest(profileBytes()), version: 3, provenance: 'measured-lab',
    evidence: 'lab run 7 lab-measurements:sha256:' + 'e'.repeat(64), executions: [execution, bystander], applied });
  assert.equal(planned.profilePath, '/lab/profile.json');
  // The summary digest is canonical; the file digest is of its exact bytes.
  const compact = Buffer.from(JSON.stringify(JSON.parse(profileBytes())));
  assert.equal(proof7SplitTiming(receipt(), compact).applied.sha256, applied.sha256);
  assert.notEqual(proof7SplitTiming(receipt(), compact).sha256, planned.timing.sha256);
  const without = (field, value) => receipt({ bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true,
    labLossTiming: true, [field]: value } });
  for (const [deployed, bytes, pattern] of [
    [without('labLossTiming', false), profileBytes(), /--lab-loss-timing --lab-loss-profile/],
    [receipt({ lab_controls: undefined }), profileBytes(), /--lab-loss-timing --lab-loss-profile/],
    [receipt({ lab_controls: { raftCuts: false, lossTimingProfile: false } }), profileBytes(), /--lab-loss-profile/],
    [receipt({ lab_controls: { lossTimingProfile: true } }), profileBytes(), /lab_controls with lossTimingProfile true/],
    [receipt(), undefined, /applied loss timing profile file/],
    [receipt(), Buffer.from('not json'), /not JSON/],
    [receipt(), profileBytes({ meshDrain: undefined }), /no meshDrain bounds/],
    [receipt(), profileBytes({ provenance: 'unqualified' }), /only measured-lab can/],
    [receipt(), profileBytes({ provenance: 'measured-native' }), /cannot claim measured-native/],
    [receipt(), profileBytes({ executions: [] }), /at least one execution/],
  ]) {
    assert.throws(() => proof7SplitTiming(deployed, bytes), pattern);
    assert.throws(() => plan({ profileBytes: bytes }, deployed), pattern);
  }
  assert.throws(() => plan({ profilePath: 'profile.json' }), /absolute loss timing profile path/);
  // proof7-pin.mjs builds on the shared split plan, which needs no profile.
  assert.equal(basePlan().timing, undefined);
  assert.deepEqual(basePlan(), (({ timing, profilePath, ...rest }) => rest)(planned));
  // The established lossTiming reading: exactly this summary, with lab mode.
  const state = { bootstrapOptions: { labLossTiming: true }, lossTiming: applied };
  assert.equal(proof7SplitTimingShown(state, planned.timing), true);
  for (const changed of [{ lossTiming: undefined }, { lossTiming: { status: 'absent' } }, { lossTiming: { ...applied, version: '2' } },
    { lossTiming: { ...applied, sha256: 'c'.repeat(64) } }, { lossTiming: { ...applied, meshDrain: false } },
    { lossTiming: { ...applied, extra: 1 } }, { bootstrapOptions: { labLossTiming: false } }, { bootstrapOptions: undefined }]) {
    assert.equal(proof7SplitTimingShown({ ...state, ...changed }, planned.timing), false, JSON.stringify(changed));
  }
  assert.equal(proof7SplitTimingShown(state, undefined), false);
});

test('phase1 proof 7 split refuses before any cut unless both voters report the bound profile covering the execution and every populated scope', async () => {
  for (const [overrides, scenario, pattern] of [
    [{}, { timingAbsent: true }, /cvl-lab-c1 reported loss timing \{"status":"absent"\}.*not the bound profile/],
    [{}, { timingUnreported: true }, /cvl-lab-c1 reported loss timing null/],
    [{}, { timingOther: true }, /cvl-lab-c2 reported loss timing .*cccc.*not the bound profile/],
    [{}, { noLabMode: true }, /cvl-lab-c1 reported loss timing .* with labLossTiming false/],
    [{ profileBytes: profileBytes({ executions: [bystander] }) }, {},
      /bound loss timing profile has no bounds for execution 40000000-0000-0000-0000-000000000001/],
    [{}, { stranger: true }, /Populated scopes the bound profile does not cover: cvl-lab-h2\/40000000-0000-0000-0000-000000000004/],
  ]) {
    const planned = plan(overrides);
    // A plan with another profile must still be the one both voters report.
    if (overrides.profileBytes) scenario.timingOther = false;
    const io = world(planned, scenario);
    if (overrides.profileBytes) {
      const status = io.split;
      io.split = async (slot, operation, ...args) => {
        const value = await status(slot, operation, ...args);
        return operation === 'status' ? { ...value, lossTiming: planned.timing.applied } : value;
      };
      const deploy = io.deploy;
      io.deploy = async (slot, operation, ...args) => {
        const value = await deploy(slot, operation, ...args);
        return operation === 'status' && slot.role === 'control' ? { ...value, lossTiming: planned.timing.applied } : value;
      };
    }
    let error;
    try { await runProof7Split(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
    const evidence = io.written['/evidence/run/proof7-split.json'];
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(evidence.cleanup, { cut: 'none', status: 'confirmed' });
  }
  // The shared split plan carries no profile, so the runner refuses before
  // any guest call.
  const { io, evidence, error } = await run({}, {}, basePlan());
  assert.match(error?.message ?? '', /needs the bound loss timing profile/);
  assert.deepEqual(io.calls, [['mkdir', '/evidence/run']]);
  assert.equal(evidence.status, 'refused');
  assert.equal(evidence.timing_profile, null);
  // A profile that changes just before the cut also refuses.
  const late = plan();
  const lateIo = world(late);
  const status = lateIo.split;
  let reads = 0;
  lateIo.split = async (slot, operation, ...args) => {
    const value = await status(slot, operation, ...args);
    return operation === 'status' && slot.guest === 'cvl-lab-c2' && ++reads > 1 ? { ...value, lossTiming: { status: 'absent' } } : value;
  };
  await assert.rejects(runProof7Split(late, lateIo, '/evidence/run'), /cvl-lab-c2 reported loss timing \{"status":"absent"\}.* before the cut/);
  assert.deepEqual(labCalls(lateIo), []);
});

test('phase1 proof 7 split keeps the bound profile on both voters throughout and watches every baseline scope', async () => {
  const { evidence } = await run();
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
  assert.deepEqual(evidence.baseline, [{ guest: 'cvl-lab-h1', execution }, { guest: 'cvl-lab-h2', execution: bystander }]);
  assert.deepEqual(evidence.timing_profile, plan().timing);
  assert.equal(evidence.timing_profile_path, '/lab/profile.json');
  assert.ok([evidence.statuses.before, evidence.statuses.before_cut, ...evidence.rounds.map(round => round.status),
    ...evidence.statuses.after.map(read => read.status)].every(status =>
    ['cvl-lab-c1', 'cvl-lab-c2'].every(guest => JSON.stringify(status[guest].lossTiming) === JSON.stringify(applied))));
  assert.deepEqual(proof7SplitBaseline(plan().hosts, evidence.scopes.before), evidence.baseline);
  // Without the second workload the split still passes.
  assert.equal((await run({}, { noBystander: true })).evidence.status, 'passed');
  for (const [scenario, verdict, pattern] of [
    [{ timingNewerInSplit: true }, 'inconclusive', /cvl-lab-c2 reported loss timing .*"version":"4".* round \d+, not the bound profile/],
    [{ bystanderStops: true }, 'failed',
      /cvl-lab-h2\/40000000-0000-0000-0000-000000000003, populated before the cut, was not running from round \d+/],
    [{ h2ScopeFails: true }, 'inconclusive', /Round \d+: no scope read from cvl-lab-h2/],
    [{ goneAfterHeal: true }, 'failed', /The protected execution was not running after the heal/],
  ]) {
    const { evidence: seen } = await run({}, scenario);
    assert.equal(seen.status, verdict, `${JSON.stringify(scenario)}: ${seen.result.failures} ${seen.result.missing}`);
    assert.ok([...seen.result.failures, ...seen.result.missing].some(line => pattern.test(line)),
      `${JSON.stringify(scenario)}: ${seen.result.failures} ${seen.result.missing}`);
    assert.equal(seen.result.claim.length, 0);
  }
  // The assessment fails closed on the profile and baseline it was given.
  const planned = plan();
  const assess = (change, using = planned) => {
    const copy = structuredClone(evidence);
    change(copy);
    return assessProof7Split(using, copy);
  };
  for (const [change, using, verdict, pattern] of [
    [() => {}, basePlan(), 'inconclusive', /No loss timing profile was bound to the run/],
    [() => {}, { ...planned, timing: { ...planned.timing, executions: [bystander] } }, 'inconclusive',
      /does not cover execution 40000000-0000-0000-0000-000000000001/],
    [() => {}, { ...planned, timing: { ...planned.timing, executions: [execution] } }, 'inconclusive',
      /cvl-lab-h2\/40000000-0000-0000-0000-000000000003 was populated before the cut but the bound profile does not cover it/],
    [copy => { delete copy.statuses.before_cut['cvl-lab-c1'].lossTiming; }, planned, 'inconclusive',
      /cvl-lab-c1 reported loss timing null with labLossTiming true before the cut/],
    [copy => { copy.statuses.before['cvl-lab-c2'].bootstrapOptions.labLossTiming = false; }, planned, 'inconclusive',
      /cvl-lab-c2 reported loss timing .* in preflight/],
    [copy => { copy.statuses.after[1].status['cvl-lab-c2'].lossTiming = { status: 'absent' }; }, planned, 'inconclusive',
      /cvl-lab-c2 reported loss timing \{"status":"absent"\} with labLossTiming true in final read 1/],
    [copy => { copy.heal_rounds.at(-1).status['cvl-lab-c1'].lossTiming = { ...applied, sha256: 'c'.repeat(64) }; }, planned,
      'inconclusive', /cvl-lab-c1 reported loss timing .* after the heal \d+, not the bound profile/],
    [copy => { copy.scopes.after['cvl-lab-h2'].scopes = []; }, planned, 'failed',
      /cvl-lab-h2\/40000000-0000-0000-0000-000000000003, populated before the cut, was not running after the heal/],
    [copy => { copy.scopes.after['cvl-lab-h1'] = { error: 'x' }; }, planned, 'inconclusive', /After the heal: no scope read from the target/],
    [copy => { copy.scopes.after['cvl-lab-h2'] = { error: 'x' }; }, planned, 'inconclusive', /After the heal: no scope read from cvl-lab-h2/],
  ]) {
    const result = assess(change, using);
    assert.equal(result.verdict, verdict, `${pattern}: ${result.failures} ${result.missing}`);
    assert.ok([...result.failures, ...result.missing].some(line => pattern.test(line)), `${pattern}: ${result.failures} ${result.missing}`);
  }
  // A stale status that omits lossTiming carries no authority on its own.
  const stale = assess(copy => {
    const state = copy.heal_rounds[0].status['cvl-lab-c1'];
    delete state.lossTiming;
    state.observedAt -= 60;
  });
  assert.ok(!stale.missing.some(line => /loss timing/.test(line)), stale.missing.join(' '));
});

test('phase1 proof 7 split shows the no-pin premise only from fresh lossPins none before, inside and after the split', async () => {
  for (const [scenario, status, pattern] of [
    [{ pinned: 'split' }, 'pinned', /cvl-lab-c2 reported 1 unresolved loss pins .* in round \d+\./],
    [{ pinned: 'after' }, 'pinned', /cvl-lab-c2 reported 1 unresolved loss pins .* after the heal/],
    [{ pinsAbsentInSplit: true }, 'unshown', /cvl-lab-c1: a fresh status in round \d+ did not report lossPins as none or pinned/],
    [{ staleInSplit: true }, 'unshown', /cvl-lab-c2: in round \d+ gave no fresh status/],
    [{ suspect: true }, 'doubtful', /loss activity/],
    [{ conditionsFail: true }, 'unshown', /No loss conditions were read from cvl-lab-c1, cvl-lab-c2/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.result.premise.status, status, JSON.stringify(scenario));
    assert.match(evidence.result.premise.reason, pattern, JSON.stringify(scenario));
    assert.equal(evidence.status, 'inconclusive', JSON.stringify(scenario));
    assert.ok(evidence.result.missing.some(line => line.startsWith(`The no-pin premise is ${status}`)));
    assert.equal(evidence.result.claim.length, 0);
  }

  // A report counts as read inside a window only after a distinct, earlier
  // fresh report was observed in a later second than the window's first
  // sample; every fresh report must show exactly none.
  const [c1] = plan().voters;
  const state = (sampledS, observedS, lossPins = { status: 'none' }) => ({ boot_id: c1.boot_id, service_state: 'active',
    daemonRunning: true, raftRunning: true, observedAt: 1_766_000_000 + observedS,
    sampled_realtime_ns: String(real0 + BigInt(sampledS) * second + 500_000_000n), ...(lossPins && { lossPins }) });
  const reads = rows => rows.map(([s, o, pins], i) => ({ when: `read ${i}`, state: state(s, o, pins),
    mac_sent_ns: String(BigInt(s) * second) }));
  const good = proof7SplitPinWindow(c1, reads([[10, 10], [13, 12], [16, 16]]));
  assert.deepEqual([good.status, good.qualified], ['shown', 1]);
  // The first report after the boundary may hold an older read.
  assert.match(proof7SplitPinWindow(c1, reads([[10, 10], [13, 12]])).reasons.join(), /no report with lossPins none was read after/);
  assert.equal(proof7SplitPinWindow(c1, reads([[10, 9], [11, 10], [12, 10]])).status, 'unshown');
  assert.equal(proof7SplitPinWindow(c1, reads([[10, 10], [13, 12], [16, 16], [19, 18, { status: 'pinned', count: 2 }]])).status,
    'pinned');
  assert.equal(proof7SplitPinWindow(c1, reads([[10, 10], [13, 12], [16, 16], [19, 18, null]])).status, 'unshown');
  assert.equal(proof7SplitPinWindow(c1, reads([[10, 10], [13, 12], [16, 16], [19, 18, { status: 'none', count: 0 }]])).status,
    'unshown');
  // Inside the split every read must be fresh, and one qualifying read must
  // follow the lease mark.
  const stale = reads([[10, 10], [13, 12], [16, 16], [30, 16]]);
  assert.match(proof7SplitPinWindow(c1, stale, { requireEveryFresh: true }).reasons.join(), /read 3 gave no fresh status/);
  assert.equal(proof7SplitPinWindow(c1, stale).status, 'shown');
  assert.match(proof7SplitPinWindow(c1, reads([[10, 10], [13, 12], [16, 16]]), { lateFromMac: 20n * second }).reasons.join(),
    /after the lease and loss margin/);
  assert.equal(proof7SplitPinWindow(c1, []).status, 'unshown');
  assert.equal(proof7SplitPinWindow(c1, [{ when: 'x', state: { ...state(10, 10), boot_id: boot(9) } }]).status, 'unshown');
  for (const [value, read] of [[{ status: 'none' }, 'none'], [{ status: 'none', count: 0 }, null], [{ status: 'pinned' }, 'pinned'],
    [{ status: 'pinned', count: 1, oldest: [] }, 'pinned'], [undefined, null], [null, null], ['none', null], [[], null],
    [{ status: 'unknown' }, null]]) {
    assert.equal(proof7SplitLossPins(value), read, JSON.stringify(value));
  }
  assert.equal(proof7SplitStatusFresh(state(10, 10), c1), true);
  for (const changed of [{ observedAt: 1_766_000_011 }, { observedAt: 1_765_999_990 }, { raftRunning: null },
    { daemonRunning: false }, { service_state: 'failed' }, { boot_id: boot(9) }, { sampled_realtime_ns: 'x' }, { error: 'x' }]) {
    assert.equal(proof7SplitStatusFresh({ ...state(10, 10), ...changed }, c1), false, JSON.stringify(changed));
  }
  // Authority changes are read from the pin alone.
  assert.equal(authorityChange({ renewalRosterPin: { revision, membershipChanged: false } }, revision), null);
  assert.equal(authorityChange({}, revision), null);
  assert.match(authorityChange({ renewalRosterPin: { revision: { ...revision, term: 3 }, membershipChanged: false } }, revision),
    /different renewal roster pin/);
  assert.equal(proof7SplitPremise(plan(), {}).status, 'unshown');
});

test('phase1 proof 7 split shows continuation only from supervisor records cross-checked with each issuer\'s promise inside the split', async () => {
  const { evidence: base } = await run();
  assert.equal(base.status, 'passed');
  const planned = plan();
  const assess = change => {
    const copy = structuredClone(base);
    change(copy);
    return assessProof7Split(planned, copy);
  };
  const each = (copy, guest, fn) => copy.promises[guest].records.forEach(fn);
  const cont = (copy, fn) => copy.continuations['cvl-lab-h1'].records.forEach(fn);
  for (const [change, verdict, pattern] of [
    [copy => { copy.continuations = {}; }, 'inconclusive', /cvl-lab-h1: no continuation records read from this boot/],
    [copy => { copy.continuations['cvl-lab-h1'].boot = boot(9); }, 'inconclusive', /cvl-lab-h1: no continuation records read/],
    [copy => { copy.continuations['cvl-lab-h1'].truncated = true; }, 'inconclusive', /continuation records were truncated/],
    [copy => { copy.continuations['cvl-lab-h1'].records = []; }, 'inconclusive', /No verified continuation is shown/],
    [copy => { copy.promises['cvl-lab-c1'] = { error: 'x' }; }, 'inconclusive', /cvl-lab-c1: no reserved promise records read/],
    [copy => { copy.promises['cvl-lab-c2'].records = []; }, 'inconclusive',
      /cvl-lab-c2 journalled no reserved promise for this heartbeat/],
    [copy => each(copy, 'cvl-lab-c1', row => { row.challenge = '1'; }), 'inconclusive',
      /cvl-lab-c1 journalled no reserved promise for this heartbeat/],
    [copy => each(copy, 'cvl-lab-c1', row => { row.deadline_ns = String(BigInt(row.deadline_ns) + 1n); }), 'inconclusive',
      /cvl-lab-c1 journalled no reserved promise/],
    [copy => each(copy, 'cvl-lab-c1', row => { row.host_boot = boot(9); }), 'inconclusive', /cvl-lab-c1 journalled no reserved/],
    [copy => each(copy, 'cvl-lab-c2', row => { row.issuer = node(1); }), 'inconclusive', /cvl-lab-c2 journalled no reserved/],
    [copy => each(copy, 'cvl-lab-c1', row => { row.boot = null; row.boot_ns = null; }), 'inconclusive',
      /cvl-lab-c1's reserved promise is not placed on the run's timeline/],
    [copy => each(copy, 'cvl-lab-c1', row => { row.boot_ns = String(BigInt(row.boot_ns) + 2n * second); }), 'inconclusive',
      /cvl-lab-c1's reserved promise was signed only after the installation/],
    [copy => { delete copy.clocks['cvl-lab-c2'].after; }, 'inconclusive', /cvl-lab-c2's reserved promise is not placed/],
    [copy => cont(copy, row => { delete row.installed_ns; }), 'inconclusive', /installation time is absent/],
    [copy => cont(copy, row => { row.deadline_ns = String(BigInt(row.deadline_ns) + 1n); }), 'inconclusive',
      /deadline is not its send time plus its duration/],
    [copy => cont(copy, row => { row.due_ns = row.sent_ns; }), 'inconclusive', /installed due is outside/],
    [copy => cont(copy, row => { row.host = node(4); }), 'inconclusive', /another installation, host or workload/],
    [copy => cont(copy, row => { row.issuers = ''; }), 'inconclusive', /issuer list is empty or malformed/],
    [copy => cont(copy, row => { row.due_ns = String(BigInt(row.sent_ns) + 1n); }), 'inconclusive',
      /No verified continuation installed before a round past the last grant plus the loss margin held a due/],
    [copy => { for (const key of ['before', 'cvl-lab-h1']) copy.supervisor[key] = copy.supervisor[key].filter(row => row.event !== 'deadline' ||
      base.receipts['cvl-lab-c1'].some(receipt => receipt.grantDeadlineHostBootNs === row.deadline_ns)); }, 'inconclusive',
    /no supervisor deadline record names its deadline/],
    [copy => cont(copy, row => { row.issuers = [node(1), node(3)].join(','); }), 'failed',
      /credited a promise from 10000000-0000-0000-0000-000000000003, which is not a deployed voter/],
    [copy => { copy.continuations['cvl-lab-h1'].records.push({ ...copy.continuations['cvl-lab-h1'].records[0], execution: replacement }); },
      'failed', /installed a continuation for another execution of the workload: 40000000-0000-0000-0000-000000000002/],
  ]) {
    const result = assess(change);
    assert.equal(result.verdict, verdict, `${pattern}: ${result.failures} ${result.missing}`);
    assert.ok([...result.failures, ...result.missing].some(line => pattern.test(line)), `${pattern}: ${result.failures} ${result.missing}`);
    assert.equal(result.continuation.status === 'shown' && result.verdict === 'passed', false);
  }
  // Malformed records the guest dropped are reported, not used.
  const dropped = assess(copy => { copy.promises['cvl-lab-c1'].rejected = 2; });
  assert.equal(dropped.verdict, 'passed');
  assert.ok(dropped.notes.includes('cvl-lab-c1: 2 malformed reserved promise records were not used.'));
  // A named issuer that signed nothing leaves the run inconclusive.
  const { evidence } = await run({}, { unsigned: 'cvl-lab-c2' });
  assert.equal(evidence.status, 'inconclusive');
  assert.equal(evidence.result.continuation.status, 'unshown');
  assert.ok(evidence.result.missing.some(line => /cvl-lab-c2 journalled no reserved promise/.test(line)));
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
  const empty = assessProof7Split(plan(), { faults: {}, execution, target: 'cvl-lab-h1' });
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
  const args = ['--receipt=r.json', `--workload=${workload}`, '--timing-profile=p.json', join(root, 'run')];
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

test('phase1 proof 7 split leaves no heal or child drain timer pending after success', async () => {
  const planned = plan();
  const io = world(planned);
  const real = defaultIo(receipt()).sleep;
  const bounds = [proof7SplitLimits.heal_wait_s * 1000, proof7SplitLimits.child_margin_s * 1000];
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
  const evidence = await runProof7Split(planned, io, '/evidence/run');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  assert.deepEqual(started, [90_000, 30_000]);
  assert.equal(pending, 0);
});

function guestFixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'proof7-split-guest-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const guest = join(root, 'guest');
  const bin = join(root, 'bin');
  const pin = 'a'.repeat(64);
  for (const dir of [bin, join(guest, 'opt/canaveral-lab-managed'), join(guest, 'proc/sys/kernel/random'), join(guest, 'etc'),
    join(guest, 'usr/lib/canaveral-core')]) mkdirSync(dir, { recursive: true });
  writeFileSync(join(guest, 'proc/sys/kernel/random/boot_id'), boot(1) + '\n');
  writeFileSync(join(guest, 'etc/canaveral-lab-guest'), '');
  writeFileSync(join(guest, 'usr/lib/canaveral-core/canaverald'), '', { mode: 0o755 });
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  stub('date', `#!/bin/sh
[ "$1" = +%s%N ] || exit 9
if [ -n "$LAB_BEFORE_NS" ] && [ ! -f "$LAB_GUEST/status-read" ]; then
  echo "$LAB_BEFORE_NS"
else
  echo 1766000100500000000
fi
`);
  stub('systemctl', '#!/bin/sh\n[ "$1 $2" = "is-active canaveral-core.service" ] || exit 9\necho "$LAB_SERVICE"\n[ "$LAB_SERVICE" = active ]\n');
  stub('runuser', `#!/bin/bash
[[ $1 == -u && $2 == canaveral-core && $3 == -- && "$*" == *'--output json status --local --system' ]] || exit 9
if [[ -n $LAB_BEFORE_NS ]]; then : > "$LAB_GUEST/status-read"; fi
case $LAB_STATUS in
  none) echo '{"observedAt":1766000100,"daemonRunning":true,"raftRunning":true,"lossPins":{"status":"none"}}' ;;
  pinned) echo '{"observedAt":1766000100,"daemonRunning":true,"raftRunning":true,"lossPins":{"status":"pinned","count":1,"oldest":[{"index":4,"nodeId":"${node(3)}","incarnation":1}]}}' ;;
  *) echo 'not json' ;;
esac
`);
  const journalBoot = boot(1).replaceAll('-', '');
  const heartbeat = { installation, host: node(3), workload, execution, epoch: '1', incarnation: '2', generation: '3',
    supervisor: '4', challenge: '987654321', sent_ns: '5000000000', duration_ns: '90000000000', deadline_ns: '95000000000' };
  const promise = { event: 'reserved_promise_signed', issuer: node(1), ...heartbeat, host_boot: boot(3), list: 0,
    activation_index: '41', activation_term: '2', activation_leader: node(1), boot: boot(1), boot_ns: '5030000000',
    message: 'reserved continuation promise signed' };
  const continuation = { event: 'continuation', ...heartbeat, boot: boot(3), permit: '9', due_ns: '94000000000',
    issuers: `${node(1)},${node(2)}`, installed_ns: '5050000000', message: 'protected VM continuation installed' };
  const line = (target, fields, bootId = journalBoot) => JSON.stringify({ _BOOT_ID: bootId, __MONOTONIC_TIMESTAMP: '5040000',
    __REALTIME_TIMESTAMP: '1766000005040000', MESSAGE: JSON.stringify({ target, fields }) });
  const promiseTarget = 'canaveral::vm_promise_evidence';
  const placement = 'canaveral::vm_placement_evidence';
  writeFileSync(join(root, 'journal'), [
    line(promiseTarget, promise),
    line(promiseTarget, { ...promise, boot: undefined, boot_ns: undefined }),
    line(promiseTarget, { ...promise, challenge: 'x' }),
    line(promiseTarget, { ...promise, boot_ns: undefined }),
    line(promiseTarget, { ...promise, workload: node(9) }),
    line(promiseTarget, { ...promise, event: 'refused' }),
    line(promiseTarget, promise, 'f'.repeat(32)),
    line('canaveral::other', promise),
    line(placement, continuation),
    line(placement, { ...continuation, installed_ns: undefined }),
    line(placement, { ...continuation, issuers: 'x' }),
    line(placement, { ...continuation, due_ns: undefined }),
    line(placement, { event: 'deadline', execution, boot: boot(3), deadline_ns: '95000000000' }),
  ].join('\n') + '\n');
  stub('journalctl', `#!/bin/sh\necho "$@" >> "${join(root, 'journal-args')}"\ncat "${join(root, 'journal')}"\n`);
  const script = readFileSync(fileURLToPath(new URL('./proof7-split-guest.sh', import.meta.url)), 'utf8')
    .replaceAll('$EUID != 0', '1 == 0')
    .replaceAll(/\/(?:opt|usr|etc|proc)\//g, match => '$LAB_GUEST' + match);
  const endpoint = { c1: '198.18.124.1', c2: '198.18.124.2', h1: '198.18.124.5', h2: '198.18.124.6' };
  const call = (slot, operation, args = [], env = {}) => {
    writeFileSync(join(guest, 'opt/canaveral-lab-managed/owner'), JSON.stringify({ build_sha256: pin, guest: 'cvl-lab-' + (env.OWNER ?? slot) }));
    return spawnSync('/bin/bash', ['-c', script, 'proof7-split-guest', pin, 'cvl-lab-' + slot, env.ENDPOINT ?? endpoint[slot],
      operation, ...args], { cwd: guest, encoding: 'utf8',
      env: { ...process.env, PATH: bin + ':' + process.env.PATH, LAB_GUEST: guest, ...env } });
  };
  return { root, call, promise, continuation };
}

test('phase1 proof 7 split guest reads voter status with lossPins and only validated promise and continuation records of this boot', t => {
  const { root, call, promise, continuation } = guestFixture(t);
  const status = call('c2', 'status', [], { LAB_SERVICE: 'active', LAB_STATUS: 'none',
    LAB_BEFORE_NS: '1766000099999999999' });
  assert.equal(proof7SplitStatusFresh(JSON.parse(status.stdout), { boot_id: boot(1) }), true,
    'a fresh report stamped in the next whole second while status runs must count');
  const rollback = guestFixture(t).call('c2', 'status', [], { LAB_SERVICE: 'active', LAB_STATUS: 'none',
    LAB_BEFORE_NS: '1766000100500000001' });
  assert.notEqual(rollback.status, 0);
  assert.equal(rollback.stdout, '');
  assert.match(rollback.stderr, /went backwards/);
  assert.equal(status.status, 0, status.stderr);
  assert.deepEqual(JSON.parse(status.stdout), { observedAt: 1766000100, daemonRunning: true, raftRunning: true,
    lossPins: { status: 'none' }, service_state: 'active', boot_id: boot(1), sampled_realtime_ns: '1766000100500000000' });
  assert.equal(JSON.parse(call('c1', 'status', [], { LAB_SERVICE: 'active', LAB_STATUS: 'pinned' }).stdout).lossPins.count, 1);
  assert.deepEqual(JSON.parse(call('c1', 'status', [], { LAB_SERVICE: 'inactive' }).stdout),
    { service_state: 'inactive', boot_id: boot(1), sampled_realtime_ns: '1766000100500000000' });
  assert.match(call('c1', 'status', [], { LAB_SERVICE: 'active', LAB_STATUS: 'garbage' }).stderr, /could not read the local control status/);
  assert.match(call('h1', 'status', [], { LAB_SERVICE: 'active' }).stderr, /only to a control voter/);

  const promises = call('c1', 'promises', [workload, '1766000000']);
  assert.equal(promises.status, 0, promises.stderr);
  const { event, message, ...kept } = promise;
  assert.deepEqual(JSON.parse(promises.stdout), { boot: boot(1), rejected: 2, truncated: false, records: [
    { ...kept, journal_boot: boot(1), monotonic_us: '5040000', realtime_us: '1766000005040000' },
    { ...kept, boot: null, boot_ns: null, journal_boot: boot(1), monotonic_us: '5040000', realtime_us: '1766000005040000' },
  ] });
  assert.match(readFileSync(join(root, 'journal-args'), 'utf8'), /-b -u canaveral-core.service --since=@1766000000 -o json/);
  const continuations = call('h1', 'continuations', [workload, '1766000000']);
  assert.equal(continuations.status, 0, continuations.stderr);
  const { event: kind, message: text, ...installed } = continuation;
  assert.deepEqual(JSON.parse(continuations.stdout), { boot: boot(1), rejected: 2, truncated: false, records: [
    { ...installed, journal_boot: boot(1), monotonic_us: '5040000', realtime_us: '1766000005040000' },
    { ...installed, installed_ns: null, journal_boot: boot(1), monotonic_us: '5040000', realtime_us: '1766000005040000' },
  ] });
  assert.match(readFileSync(join(root, 'journal-args'), 'utf8'), /-b -u canaveral-supervisor.service --since=@1766000000 -o json/);

  assert.match(call('h1', 'promises', [workload, '1766000000']).stderr, /only on a control voter/);
  assert.match(call('c1', 'continuations', [workload, '1766000000']).stderr, /only on a VM host/);
  assert.match(call('c1', 'promises', ['x', '1766000000']).stderr, /invalid workload selector/);
  assert.match(call('c1', 'promises', [workload, 'soon']).stderr, /invalid journal lower bound/);
  assert.match(call('c1', 'promises', [workload]).stderr, /takes a workload and a journal lower bound/);
  assert.match(call('c1', 'promises', [workload, '1766000000'], { OWNER: 'c2' }).stderr, /owner differs/);
  assert.match(call('c1', 'status', [], { ENDPOINT: '198.18.124.2' }).stderr, /proof 7 slot with its mesh endpoint/);
  assert.match(call('c1', 'reset').stderr, /unknown proof 7 split operation/);
});
