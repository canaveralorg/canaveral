// Offline tests for phase1 proof 5. None starts Lima, a guest, a fault or a
// VM: the lab commands, guest verbs and Raft elections are simulated.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { assessProof5, parseProof5Args, proof5AppliedAfter, proof5Frames, proof5Messages, proof5Plan, proof5StatusFresh,
  proof5StatusRecord, runProof5 } from './proof5.mjs';

const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cvl-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const original = '40000000-0000-0000-0000-000000000001';
const replacementId = '40000000-0000-0000-0000-000000000002';
const workload = '50000000-0000-0000-0000-000000000001';
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;
const frameLines = Object.entries(proof5Frames).map(([key, value]) => `${key}=${value}\n`).join('');

function receipt(options = {}, controls = {}) {
  return {
    lab_controls: { raftCuts: true, lossTimingProfile: true, ...controls },
    status: 'deployed', voters: 4, build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40),
    installation_id: '30000000-0000-0000-0000-000000000001',
    raft_leader: { status: 'known', nodeId: node(1), term: 3 },
    roster: { membership: { voterSets: [[node(1), node(2), node(3), node(4)]] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true, ...options },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 4 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 2}`, raft_port: i < 4 ? 7101 : null,
      mesh: { namespace: 'cnv-mesh', host_link: 'cnv-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${i + 1}`, port: 51820 },
      ...(i >= 4 && { placement: { roster_loaded: true } }),
    })),
  };
}

const bounds = { slowHostPpm: 999_000, fastControllerPpm: 1_001_000, stopHostNs: 2_000_000_000,
  lostHostNs: 1_000_000_000, initiationRealNs: 1_000_000_000, controllerErrorNs: 1_000_000_000 };
const profile = (extra = {}) => ({ version: 1, provenance: 'measured-lab', evidence: 'lab timing run 7',
  meshDrain: { slowSurvivorPpm: 998_000, fastObserverPpm: 1_002_000,
    survivorClockLossNs: 500_000_000, observerErrorNs: 100_000_000 },
  executions: { [original]: { ...bounds }, [replacementId]: { ...bounds } }, ...extra });
const plan = (overrides = {}, deployed = receipt()) =>
  proof5Plan(deployed, { workload, receiptPath: '/lab/receipt.json', profile: profile(), profileSha256: 'e'.repeat(64), ...overrides });

test('phase1 proof 5 arguments name the receipt, workload reservation and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`, '--timing-profile=p.json'];
  const parsed = parseProof5Args([...base, '--peer=cvl-lab-c3', '--cut-s=280', '/tmp/run']);
  assert.deepEqual(parsed, { receiptPath: 'r.json', workload, profilePath: 'p.json', peer: 'cvl-lab-c3', cutS: 280, output: '/tmp/run' });
  assert.throws(() => parseProof5Args(['--receipt=r.json', `--workload=${workload}`, '/tmp/run']), /--timing-profile is required/);
  assert.equal(parseProof5Args([...base, '/tmp/run']).cutS, undefined);
  assert.throws(() => parseProof5Args(base), /one new evidence directory/);
  assert.throws(() => parseProof5Args([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parseProof5Args([...base, '--receipt=x', '/tmp/run']), /repeated/);
  assert.throws(() => parseProof5Args([...base, '--password=x', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof5Args([...base, '--session=x', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof5Args(['--receipt=r.json', '--timing-profile=p.json', '/tmp/run']), /--workload is required/);
  assert.throws(() => parseProof5Args([...base, '--cut-s=4m', '/tmp/run']), /whole seconds/);
});

test('phase1 proof 5 accepts either Lima gateway layout but never both gateway addresses as guests', () => {
  const deployed = receipt();
  assert.doesNotThrow(() => plan({}, deployed)); // .1 gateway
  deployed.guests[4].management_ipv4 = '192.168.104.1';
  assert.throws(() => plan({}, deployed), /four-voter receipt/); // c1 still holds .2
  deployed.guests[0].management_ipv4 = '192.168.104.6';
  assert.doesNotThrow(() => plan({}, deployed)); // .2 gateway
  for (const address of ['192.168.104.0', '192.168.104.255', '192.168.105.1', '192.168.104.6']) {
    deployed.guests[4].management_ipv4 = address;
    assert.throws(() => plan({}, deployed), /four-voter receipt/);
  }
});

test('phase1 proof 5 plan requires the four-voter deployment, placed hosts and a reservation workload', () => {
  const planned = plan();
  assert.deepEqual([planned.actor, planned.target, planned.interim, planned.quiet].map(slot => slot.guest),
    ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.equal(planned.cutS, 300);
  assert.deepEqual(planned.groups.split, { from: 'cvl-lab-c1', to: ['cvl-lab-c2'], seconds: 300 });
  assert.deepEqual(planned.groups['depose-actor'].to, ['cvl-lab-c3', 'cvl-lab-c4']);
  const other = plan({ peer: 'cvl-lab-c4' });
  assert.deepEqual([other.target, other.interim, other.quiet].map(slot => slot.guest), ['cvl-lab-c4', 'cvl-lab-c2', 'cvl-lab-c3']);
  assert.throws(() => plan({ peer: 'cvl-lab-c1' }), /--peer/);
  assert.throws(() => plan({ peer: 'cvl-lab-h1' }), /--peer/);
  assert.throws(() => plan({ cutS: 120 }), /--cut-s/);
  assert.throws(() => plan({ cutS: 301 }), /--cut-s/);
  assert.throws(() => plan({ workload: 'vm' }), /reservation UUID/);
  assert.throws(() => plan({ receiptPath: 'receipt.json' }), /absolute/);
  const three = receipt();
  three.voters = 3;
  assert.throws(() => plan({}, three), /four-voter/);
  const missing = receipt();
  missing.guests.splice(3, 1);
  assert.throws(() => plan({}, missing), /four-voter/);
  const roster = receipt();
  roster.roster.membership.voterSets = [[node(1), node(2), node(3)]];
  assert.throws(() => plan({}, roster), /roster/);
  const unplaced = receipt();
  delete unplaced.guests[5].placement;
  assert.throws(() => plan({}, unplaced), /placement/);
  assert.throws(() => plan({}, receipt({ protectedHostFailover: false })), /failover/);
  assert.throws(() => plan({}, receipt({ ordinaryRenewal: false })), /renewal/);
});

// One simulated Mac clock; each guest's monotonic clock equals it. A voter
// wins an election when it alone can send requests to every other voter,
// three seconds after that became true.
function world(planned, scenario = {}) {
  const signals = new EventEmitter();
  const files = new Map();
  const calls = [];
  const written = {};
  const timers = [];
  let clock = 500n * second;
  const t0 = clock;
  const voters = planned.voters;
  const groups = new Map();
  const events = Object.fromEntries(voters.map(slot => [slot.guest, []]));
  const applied = Object.fromEntries(voters.map(slot => [slot.guest, 40]));
  const state = { leader: planned.actor, term: 3, electAt: null, candidate: null, rounds: 0, groupCount: 0,
    repAt: scenario.replaceAt === undefined ? null : t0 + BigInt(scenario.replaceAt) * second,
    stopAt: scenario.stopAt === undefined ? null : t0 + BigInt(scenario.stopAt) * second };
  if (scenario.leader) state.leader = voters.find(slot => slot.guest === scenario.leader);
  // Each voter's heartbeat receipts. Hosts renew every five seconds with the
  // leader of the moment, which records its role and term.
  const logs = Object.fromEntries(voters.map(slot => [slot.guest, []]));
  const receiptRow = (leader, at, extra = {}) => ({ workloadId: workload, executionId: original, sender: { nodeId: node(5) },
    hostBootId: boot(5), stage: 'renewal', outcome: 'granted', received: { boot_id: leader.boot_id, boot_ns: String(at) },
    raftRoleSampledAfterDecision: 'leader', raftTermSampledAfterDecision: state.term,
    grantDeadlineHostBootNs: String(at + 90n * second), ...extra });
  for (let at = t0 - 60n * second; at <= t0; at += 5n * second) logs[state.leader.guest].push(receiptRow(state.leader, at));
  state.nextRenewal = t0 + 5n * second;
  state.repLogged = false;
  const advance = ns => {
    clock += ns;
    for (const timer of timers.splice(0)) {
      if (clock >= timer.at) timer.resolve();
      else timers.push(timer);
    }
  };
  const log = (slot, message, fields) => events[slot.guest].push({ message, local: slot.node_id, cut: null,
    frame_class: null, frame_type: null, monotonic_us: String(clock / 1000n), ...fields });
  const cutOf = (from, to) => [...groups.values()].find(group => group.active && group.from === from.guest && group.to.includes(to.guest));
  const requester = slot => voters.filter(other => other === slot || !cutOf(slot, other)).length >= 3;
  // Raft, coarsely: elections, the new leader's blank entry, replication and
  // the lab fault events the daemons log.
  const step = () => {
    const able = voters.filter(requester);
    let candidate = able.length === 1 && able[0] !== state.leader ? able[0] : null;
    // A leader can continue heartbeating one follower even without enough
    // replies for ReadIndex. That follower will never start a campaign.
    if (candidate && !cutOf(state.leader, candidate)) candidate = null;
    if (candidate && scenario.wrongLeader && candidate === planned.interim) candidate = planned.quiet;
    if (scenario.noElection) candidate = null;
    // Give the stop, replacement and restart cases enough simulated time
    // without advancing the clock for cancelled cleanup timeouts.
    if (candidate !== state.candidate) { state.candidate = candidate; state.electAt = candidate ? clock + 25n * second : null; }
    if (candidate && clock >= state.electAt) {
      state.leader = candidate;
      state.term += 1;
      applied[candidate.guest] = Math.max(...Object.values(applied)) + 1;
      state.candidate = null;
    }
    const leader = state.leader;
    if (state.repAt !== null && !state.repLogged && clock >= state.repAt) {
      state.repLogged = true;
      logs[leader.guest].push(receiptRow(leader, state.repAt, { executionId: replacementId, sender: { nodeId: node(6) },
        hostBootId: boot(6), stage: 'initial_authority' }));
    }
    for (; state.nextRenewal <= clock; state.nextRenewal += 5n * second) {
      const at = state.nextRenewal;
      if (scenario.noRenewal === leader.guest) continue;
      const extra = scenario.staleTerm === leader.guest ? { raftTermSampledAfterDecision: state.term - 1 } : {};
      if (state.repAt !== null && at >= state.repAt) {
        logs[leader.guest].push(receiptRow(leader, at, { executionId: replacementId, sender: { nodeId: node(6) }, hostBootId: boot(6), ...extra }));
      }
      if (originalAt(at)) logs[leader.guest].push(receiptRow(leader, at, extra));
    }
    for (const follower of voters) {
      if (follower === leader) continue;
      const cut = cutOf(leader, follower);
      if (cut) {
        log(leader, proof5Messages.dropped, { peer: follower.node_id, cut: cut.id, frame_type: 'Append' });
        continue;
      }
      if (applied[follower.guest] < applied[leader.guest]) {
        if (!scenario.noSuffix) log(leader, proof5Messages.suffix, { peer: follower.node_id });
        applied[follower.guest] = applied[leader.guest];
      }
      const back = cutOf(follower, leader);
      if (back) {
        log(follower, proof5Messages.permitted, { peer: leader.node_id, cut: back.id, frame_class: 'response', frame_type: 'Append' });
        log(follower, proof5Messages.permitted, { peer: leader.node_id, cut: back.id, frame_class: 'keepalive', frame_type: 'Keepalive' });
      }
    }
  };
  const invocation = guest => {
    const base = String(names.indexOf(guest) + 1);
    return (scenario.restart === guest && clock > t0 + 60n * second ? '9' : base).repeat(32);
  };
  function originalAt(at) { return !(state.stopAt !== null && at >= state.stopAt) || scenario.keepOriginal; }
  const originalRunning = () => originalAt(clock);
  const repRunning = () => state.repAt !== null && clock >= state.repAt;
  const status = slot => {
    // A stale report: still within the daemon's live window at first, but
    // never rewritten after the run starts.
    const observed = scenario.staleStatus === slot.guest ? real0 + t0 :
      state.groupCount === 1 && scenario.staleSplit === slot.guest ? real0 + t0 - 20n * second : real0 + clock;
    // A follower's status barrier is a Raft request to the current leader.
    // It cannot report a known leader when that path is suppressed.
    const unavailable = cutOf(slot, state.leader) ||
      (scenario.noReconfirmation && state.leader === planned.target && slot === planned.actor);
    return { boot_id: slot.boot_id, service_state: 'active', daemonRunning: true,
      raftRunning: scenario.raftStopped === slot.guest ? null : true, observedAt: Number(observed / second),
      sampled_realtime_ns: String(real0 + clock), lastApplied: applied[slot.guest],
      raftLeader: state.groupCount === 1 && scenario.splitGuest === slot.guest ? scenario.splitReport :
        unavailable && !scenario.wrongLeader ? { status: 'unknown', reason: 'quorum_unavailable' } :
        { status: 'known', nodeId: state.leader.node_id, term: state.term },
      bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
      lossTiming: scenario.mismatch === slot.guest && clock > t0 + (scenario.mismatchAfter ?? 0n) ?
        { ...planned.profile.applied, sha256: '0'.repeat(64) } : planned.profile.applied };
  };
  const io = {
    calls, signals, written, files, state, events, applied, groups, logs,
    hrtime: () => (clock += 1000n),
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    async sleep(ms, signal) {
      if (ms >= 30000) await new Promise(resolve => setImmediate(resolve));
      if (!signal?.aborted) advance(BigInt(Math.round(ms * 1e6)));
      await new Promise(resolve => setImmediate(resolve));
    },
    mkdir: path => calls.push(['mkdir', path]),
    write: (path, text) => { written[path] = JSON.parse(text); },
    id: () => 'f'.repeat(32),
    uuid: () => `60000000-0000-0000-0000-00000000000${calls.filter(call => call[2] === 'write').length}`,
    readText: path => files.get(path) ?? '',
    async deploy(slot, operation, ...args) {
      calls.push(['deploy', slot.guest, operation, ...args]);
      advance(20_000_000n);
      step();
      switch (operation) {
        case 'inspect':
          return { build_sha256: 'a'.repeat(64), address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: scenario.rebooted === slot.guest ? boot(9) : slot.boot_id,
            identity: { installation_id: '30000000-0000-0000-0000-000000000001', node_id: slot.node_id } };
        case 'host-loss-units': {
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer: 'running', started_monotonic_us: '1000' });
          return { boot_id: slot.boot_id, realtime_ns: String(real0 + clock), core: unit(invocation(slot.guest)),
            supervisor: slot.role === 'host' ? unit(slot.guest === 'cvl-lab-h1' ? 'a'.repeat(32) : 'b'.repeat(32)) : null };
        }
        case 'proof4-clock':
          return { boot: slot.boot_id, boottime_ns: String(clock - clock % 10_000_000n), monotonic_ns: String(clock),
            monotonic_after_ns: String(clock + 1n), realtime_ns: String(real0 + clock),
            discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        case 'proof4-receipts':
          return scenario.noGrant ? [] : logs[slot.guest].slice();
        case 'proof4-supervisor':
          if (args[0] === original && slot.guest === 'cvl-lab-h1') {
            return [{ execution: original, boot: slot.boot_id, deadline_ns: String(t0 + 90n * second) },
              ...(!originalRunning() && !scenario.noStopRecord ? [{ execution: original, boot: slot.boot_id, stopped_ns: String(state.stopAt) }] : [])];
          }
          if (args[0] === replacementId && slot.guest === 'cvl-lab-h2' && repRunning()) {
            return [{ execution: replacementId, boot: slot.boot_id, deadline_ns: String(state.repAt + 90n * second) }];
          }
          return [];
        case 'proof4-scope':
          return { populated: (args[0] === original && slot.guest === 'cvl-lab-h1' && originalRunning()) ||
            (args[0] === replacementId && slot.guest === 'cvl-lab-h2' && repRunning()) };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async guest(slot, operation, ...args) {
      calls.push(['guest', slot.guest, operation, ...args]);
      // Slow status reads in the first poll after a deposition is healed.
      if (operation === 'status' && !state.slowed && [...groups.values()].some(group =>
        group.key === scenario.slowAgreement && !group.active)) {
        state.slowed = true;
        advance(61n * second);
      }
      advance(20_000_000n);
      step();
      if (operation === 'write') {
        if (state.leader !== slot || scenario.writeRefused) return { status: 'not_leader', id: args[0], leader: null };
        applied[slot.guest] += 1;
        return { status: 'created', id: args[0] };
      }
      if (operation === 'raft-events') return { boot: slot.boot_id, truncated: false, events: events[slot.guest].slice() };
      if (operation === 'status') {
        if (slot === voters[0] && Object.keys(written).length === 0) {
          state.rounds++;
          if (state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
        }
        return status(slot);
      }
      throw new Error('unexpected guest operation ' + operation);
    },
    lab(args, base) {
      calls.push(['lab', ...args]);
      let resolve;
      const done = new Promise(r => { resolve = r; });
      const handle = { done, terminate: () => calls.push(['terminate', base]) };
      if (args[0] === 'fault-group') {
        const [, from, to, mode, , dir, length] = args;
        const key = dir.split('/').at(-1);
        const id = (++state.groupCount).toString(16).padStart(32, '0');
        const head = `id=${id}\nmode=${mode}\nfrom=${from}\nto=${to}\nseconds=${length}\nstarted=x\nsemantics=x\n` +
          (scenario.frames === key ? frameLines.replace('Append,Vote', 'Vote') : frameLines);
        if (scenario.refuse === key) {
          files.set(join(dir, 'run.log'), head + 'finished=x\ncleanup_status=0\nstatus=1\n');
          resolve({ code: 1 });
          return handle;
        }
        files.set(join(dir, 'run.log'), head);
        files.set(join(dir, from + '.log'), `2026-12-20T00:00:00Z uptime=1.00 id=${id} deployment_verified\n` +
          `2026-12-20T00:00:01Z uptime=2.00 id=${id} ready\n`);
        groups.set(id, { id, key, dir, from, to: to.split(','), active: true, resolve });
        return handle;
      }
      if (args[0] === 'fault-heal') {
        const group = groups.get(args[1]);
        group.active = false;
        if (scenario.slowHeal === group.key) advance(BigInt(scenario.healSeconds ?? 61) * second);
        if (!scenario.stuckHeal) {
          files.set(join(group.dir, 'run.log'), files.get(join(group.dir, 'run.log')) +
            'heal_requested=x\nfinished=x\ncleanup_status=0\nstatus=0\n');
          group.resolve({ code: 0 });
          resolve({ code: 0 });
        }
        return handle;
      }
      throw new Error('unexpected lab command ' + args.join(' '));
    },
  };
  return io;
}

async function run(overrides = {}, scenario = {}) {
  const planned = plan(overrides);
  const io = world(planned, scenario);
  let evidence;
  let error;
  try { evidence = await runProof5(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
  return { planned, io, evidence: evidence ?? io.written['/evidence/run/proof5.json'], error };
}

const labCalls = io => io.calls.filter(call => call[0] === 'lab').map(call => call.slice(1));
const group = (key, from, to, seconds = '300') =>
  ['fault-group', from, to, 'raft-requests-one-way', '/lab/receipt.json', '/evidence/run/' + key, seconds];

test('phase1 proof 5 refuses before any fault without an owned live deployment led by c1 and a placed workload', async () => {
  for (const [scenario, pattern] of [
    [{ noGrant: true }, /no renewal grant/],
    [{ rebooted: 'cvl-lab-c3' }, /cvl-lab-c3 is not the receipt's active, owned deployment/],
    [{ leader: 'cvl-lab-c2' }, /cvl-lab-c1 must lead before the split/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error.message, pattern);
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.equal(evidence.cleanup, 'none');
    assert.ok(!io.calls.some(call => call[2] === 'write'));
  }
});

test('phase1 proof 5 requires a fresh split majority and permits only the cut peer to report quorum unavailable', async () => {
  const unknown = { status: 'unknown', reason: 'quorum_unavailable' };
  const splitGuest = 'cvl-lab-c2';
  const { evidence } = await run({}, { splitGuest, splitReport: unknown });
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.errors));
  const progress = evidence.rounds[evidence.phases.split.progress.round];
  assert.deepEqual(progress.status[splitGuest].leader, unknown);
  assert.deepEqual(progress.leader_witnesses, ['cvl-lab-c1', 'cvl-lab-c3', 'cvl-lab-c4']);
  const stale = await run({}, { splitGuest, splitReport: unknown, staleSplit: splitGuest });
  assert.equal(stale.evidence.status, 'inconclusive');
  assert.equal(stale.evidence.writes.length, 0);
  for (const [guest, splitReport] of [
    ['cvl-lab-c3', unknown], ['cvl-lab-c1', unknown], [splitGuest, null],
    [splitGuest, { status: 'unknown', reason: 'stopped' }],
    [splitGuest, { status: 'known', nodeId: node(3), term: 4 }],
    [splitGuest, { status: 'known', nodeId: node(1), term: 2 }],
  ]) {
    const bad = await run({}, { splitGuest: guest, splitReport });
    assert.equal(bad.evidence.status, 'inconclusive', JSON.stringify([guest, splitReport]));
    assert.equal(bad.evidence.cleanup, 'confirmed');
    assert.equal(bad.evidence.writes.length, 0);
  }
});

test('phase1 proof 5 preserves a barrier path through steering and confirms the reverse term on all voters after heal', async () => {
  const { evidence } = await run();
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.errors));
  const { lose, reverse, regain } = evidence.phases;
  const round = index => evidence.rounds[index];
  for (const [key, elected] of [['depose-actor', lose], ['depose-interim', reverse], ['depose-target', regain]]) {
    const group = evidence.groups[key];
    assert.equal(group.successor_barrier.term, elected.leader.term);
    assert.ok(group.successor_barrier.round < elected.round);
    assert.ok(BigInt(group.mac_exited_ns) <= BigInt(round(elected.round).mac_sent_ns));
  }
  assert.equal(round(lose.round).leader_witnesses.length, 4);
  assert.deepEqual(round(reverse.round).leader_witnesses, ['cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.equal(round(reverse.round).status['cvl-lab-c1'].leader.reason, 'quorum_unavailable');
  const confirmed = round(reverse.confirmed_round);
  assert.equal(confirmed.leader_witnesses.length, 4);
  assert.equal(confirmed.leader.term, reverse.leader.term);
  assert.ok(BigInt(confirmed.mac_sent_ns) >= BigInt(evidence.groups.split.mac_exited_ns));
  assert.ok(BigInt(confirmed.mac_received_ns) <= BigInt(evidence.groups['depose-target'].mac_spawned_ns));
  assert.equal(round(regain.round).leader_witnesses.length, 4);
  const absent = structuredClone(evidence);
  delete absent.phases.reverse.confirmed_round;
  assert.equal(assessProof5(plan(), absent).verdict, 'inconclusive');
  const missing = await run({}, { noReconfirmation: true });
  assert.equal(missing.evidence.status, 'inconclusive');
  assert.match(missing.evidence.result.missing.join(' '), /confirm.*reverse term/i);
  assert.equal(missing.evidence.cleanup, 'confirmed');
  assert.equal(missing.evidence.groups['depose-target'], undefined);
});

test('phase1 proof 5 steers leaders in turn under a one-way split and passes only with positive Raft evidence', async () => {
  const { io, evidence, error } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  assert.equal(evidence.cleanup, 'confirmed');
  const id = n => n.toString(16).padStart(32, '0');
  assert.deepEqual(labCalls(io), [
    group('split', 'cvl-lab-c1', 'cvl-lab-c2'),
    group('quiet', 'cvl-lab-c4', 'cvl-lab-c1,cvl-lab-c2'),
    group('hold-target', 'cvl-lab-c2', 'cvl-lab-c1,cvl-lab-c4'),
    group('depose-actor', 'cvl-lab-c1', 'cvl-lab-c3,cvl-lab-c4'),
    ['fault-heal', id(4)],
    ['fault-heal', id(3)],
    ['fault-heal', id(2)],
    group('reverse-quiet', 'cvl-lab-c4', 'cvl-lab-c1,cvl-lab-c3'),
    group('reverse-actor', 'cvl-lab-c1', 'cvl-lab-c4'),
    group('depose-interim', 'cvl-lab-c3', 'cvl-lab-c1,cvl-lab-c2,cvl-lab-c4'),
    ['fault-heal', id(7)],
    ['fault-heal', id(1)],
    ['fault-heal', id(6)],
    ['fault-heal', id(5)],
    group('regain-quiet', 'cvl-lab-c4', 'cvl-lab-c2,cvl-lab-c3'),
    group('regain-interim', 'cvl-lab-c3', 'cvl-lab-c2,cvl-lab-c4'),
    group('depose-target', 'cvl-lab-c2', 'cvl-lab-c1,cvl-lab-c3,cvl-lab-c4'),
    ['fault-heal', id(10)],
    ['fault-heal', id(9)],
    ['fault-heal', id(8)],
  ]);
  assert.deepEqual(evidence.result.leaders.map(entry => [entry.guest, entry.term]),
    [['cvl-lab-c1', 3], ['cvl-lab-c3', 4], ['cvl-lab-c2', 5], ['cvl-lab-c1', 6]]);
  assert.ok(evidence.result.suppressed.dropped_append_after_write > 0);
  assert.ok(evidence.result.reverse.suffix_replies_in_split > 0);
  assert.ok(evidence.result.reverse.permitted_by_type['response:Append'] > 0);
  assert.ok(evidence.result.reverse.permitted_by_type['keepalive:Keepalive'] > 0);
  assert.ok(evidence.result.resumed.suffix_replies_after_heal > 0);
  assert.deepEqual(evidence.writes.map(entry => [entry.phase, entry.status]), [['split', 'created'], ['regain', 'created']]);
  assert.ok(evidence.phases.split.progress.target_applied < evidence.phases.split.progress.applied['cvl-lab-c3']);
  assert.match(evidence.result.notes.join(' '), /No operator write was made under cvl-lab-c2/);
  assert.match(evidence.result.notes.join(' '), /kept running on cvl-lab-h1; nothing was replaced/);
  assert.equal(evidence.original.execution, original);
  assert.ok(evidence.raft_events['cvl-lab-c2'].events.length);
  assert.ok(evidence.clocks['cvl-lab-c1'].after && evidence.clocks['cvl-lab-c2'].after);
  assert.ok(Object.values(evidence.groups).every(record => record.run_log.status === '0'));
  // Only c1 writes, and only through its own guest verb.
  assert.ok(io.calls.filter(call => call[2] === 'write').every(call => call[1] === 'cvl-lab-c1'));
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
});

test('phase1 proof 5 grades refused cuts, unobserved or unsteered transitions and missing writes as inconclusive and heals every group', async () => {
  for (const [scenario, pattern] of [
    [{ refuse: 'split' }, /split was not confirmed active|Fault group split ended/],
    [{ noElection: true }, /did not agree on cvl-lab-c3 as leader/],
    [{ wrongLeader: true }, /did not agree on cvl-lab-c3 as leader/],
    [{ writeRefused: true }, /split write through cvl-lab-c1 was not confirmed created/],
    [{ noSuffix: true }, /no accepted AppendEntries suffix reply/],
  ]) {
    const { io, evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'inconclusive', JSON.stringify(scenario));
    assert.match(evidence.result.missing.join(' '), pattern);
    assert.equal(evidence.cleanup, 'confirmed', JSON.stringify(scenario));
    const started = labCalls(io).filter(call => call[0] === 'fault-group').length;
    const healed = labCalls(io).filter(call => call[0] === 'fault-heal').length;
    assert.equal(healed, scenario.refuse ? 0 : started, JSON.stringify(scenario));
    assert.ok([...io.groups.values()].every(entry => !entry.active));
  }
  const unsteered = await run({}, { wrongLeader: true });
  assert.match(unsteered.evidence.result.notes.join(' '), /Unsteered leaders observed: cvl-lab-c4@4/);
  const restarted = await run({}, { restart: 'cvl-lab-c1' });
  assert.equal(restarted.evidence.status, 'inconclusive');
  assert.match(restarted.evidence.result.missing.join(' '), /cvl-lab-c1: daemon restarted/);
});

test('phase1 proof 5 fails a reversed cut or a forbidden frame and never passes on incomplete histories', async () => {
  const { planned, evidence } = await run();
  const reassess = change => {
    const copy = structuredClone(evidence);
    change(copy);
    return assessProof5(planned, copy);
  };
  const splitId = evidence.groups.split.id;
  assert.equal(reassess(() => {}).verdict, 'passed');
  const reversed = reassess(copy => copy.raft_events['cvl-lab-c2'].events.push({ message: proof5Messages.dropped,
    local: node(2), peer: node(1), cut: splitId, frame_type: 'Append', frame_class: null, monotonic_us: copy.raft_events['cvl-lab-c2'].events[0].monotonic_us }));
  assert.equal(reversed.verdict, 'failed');
  assert.match(reversed.failures.join(' '), /wrong direction/);
  const request = reassess(copy => {
    const event = copy.raft_events['cvl-lab-c1'].events.find(entry => entry.message === proof5Messages.permitted && entry.peer === node(2));
    copy.raft_events['cvl-lab-c1'].events.push({ ...event, frame_class: 'request', frame_type: 'Vote' });
  });
  assert.equal(request.verdict, 'failed');
  assert.match(request.failures.join(' '), /cvl-lab-c1 sent a Vote request to cvl-lab-c2 under cut/);
  for (const [change, pattern] of [
    [copy => { copy.raft_events['cvl-lab-c1'].events = copy.raft_events['cvl-lab-c1'].events.filter(e => e.message !== proof5Messages.dropped); }, /no dropped Append/],
    [copy => { copy.raft_events['cvl-lab-c2'].events = copy.raft_events['cvl-lab-c2'].events.filter(e => e.message !== proof5Messages.suffix); }, /no accepted AppendEntries suffix reply from cvl-lab-c1/],
    [copy => { copy.raft_events['cvl-lab-c1'].events = copy.raft_events['cvl-lab-c1'].events.filter(e => e.message !== proof5Messages.permitted); }, /no permitted Append response/],
    [copy => { copy.raft_events['cvl-lab-c1'].events = copy.raft_events['cvl-lab-c1'].events.filter(e => e.message !== proof5Messages.suffix); }, /after the split healed/],
    [copy => { copy.raft_events['cvl-lab-c3'].truncated = true; }, /truncated/],
    [copy => { copy.raft_events['cvl-lab-c4'] = { error: 'Guest transfer or verification failed.' }; }, /cvl-lab-c4: no Raft fault events/],
    [copy => { copy.clocks['cvl-lab-c2'].after = undefined; }, /cvl-lab-c2: clock calibration/],
    [copy => { delete copy.receipts['cvl-lab-c3']; }, /cvl-lab-c3: no heartbeat receipts/],
    [copy => { copy.groups.split.run_log.peer_to_actor_passing_requests = 'Vote'; }, /exact peer_to_actor_passing_requests/],
    [copy => { copy.groups.split.run_log.from = 'cvl-lab-c3'; }, /requested one-way Raft cut/],
    [copy => { delete copy.groups.split.heal; }, /not healed by its ID/],
    [copy => { for (const round of copy.rounds) if (round.leader?.nodeId === node(3)) round.status['cvl-lab-c4'].raft_running = null; },
      /leader sequence/],
    [copy => { delete copy.phases.reverse; }, /Phase reverse/],
    [copy => { copy.identities.after['cvl-lab-h2'].supervisor.invocation = '7'.repeat(32); }, /cvl-lab-h2: supervisor restarted/],
    [copy => { delete copy.supervisor['cvl-lab-h1'][original]; }, /No supervisor records for execution/],
    [copy => { copy.rounds = copy.rounds.filter(round => round.why !== 'final executions'); }, /No final sample/],
    [copy => { copy.errors.push('collect: Guest transfer or verification failed.'); }, /collect: Guest transfer/],
    // The split ending before the reverse exchange leaves it unproven.
    [copy => { copy.groups.split.mac_exited_ns = copy.groups.split.mac_confirmed_ns; }, /only after the split ended|inside the split/],
  ]) {
    const result = reassess(change);
    assert.equal(result.verdict, 'inconclusive', String(pattern));
    assert.match(result.missing.join(' '), pattern);
  }
  const renewal = reassess(copy => {
    const event = copy.raft_events['cvl-lab-c1'].events.find(entry => entry.message === proof5Messages.dropped && entry.peer === node(2));
    copy.raft_events['cvl-lab-c1'].events.push({ ...event, frame_type: 'RenewalRound' });
  });
  assert.equal(renewal.verdict, 'passed');
  assert.match(renewal.notes.join(' '), /also dropped RenewalRound, which the run.log request list does not name/);
  const backwards = reassess(copy => {
    for (const state of Object.values(copy.rounds[copy.phases.regain.round].status)) state.leader.term = 2;
  });
  assert.equal(backwards.verdict, 'failed');
  assert.match(backwards.failures.join(' '), /term went backwards/);
});

test('phase1 proof 5 rederives elections, confirmation and catch-up from the voters\' own status reads', async () => {
  const { planned, evidence } = await run();
  // As proof5.json stores it. Every recorded summary stays as the runner
  // wrote it unless a case says otherwise.
  const saved = JSON.stringify(evidence);
  const reassess = change => { const copy = JSON.parse(saved); change(copy); return assessProof5(planned, copy); };
  assert.equal(reassess(() => {}).verdict, 'passed');
  // Recorded leaders, witnesses and barriers are not read.
  const undecorated = reassess(copy => {
    copy.leaders = [];
    for (const round of copy.rounds) Object.assign(round, { leader: null, leader_witnesses: [] });
    for (const record of Object.values(copy.groups)) delete record.successor_barrier;
  });
  assert.equal(undecorated.verdict, 'passed', JSON.stringify(undecorated.missing));
  assert.deepEqual(undecorated.leaders, evidence.result.leaders);

  const all = (copy, why) => copy.rounds.filter(round => round.why === why);
  const last = (copy, why) => all(copy, why).at(-1);
  const read = (copy, why, slot) => last(copy, why).status['cvl-lab-c' + slot];
  const unavailable = { status: 'unknown', reason: 'quorum_unavailable' };
  const stale = state => { state.observed_at -= 20; };
  const lose = /Phase lose: no agreed transition/;
  const reverse = /Phase reverse: no agreed transition/;
  const regain = /Phase regain: no agreed transition/;
  const confirm = /confirm the reverse term/;
  const cases = [
    // Loss and regain need all four, fresh, at the successor's term.
    [copy => { read(copy, 'lose: election', 4).leader = unavailable; }, lose],
    [copy => { read(copy, 'lose: election', 1).leader = unavailable; }, lose],
    [copy => { stale(read(copy, 'lose: election', 2)); }, lose],
    [copy => { read(copy, 'regain: election', 2).leader = unavailable; }, regain],
    [copy => { read(copy, 'regain: election', 3).leader.term -= 1; }, regain],
    [copy => { stale(read(copy, 'regain: election', 4)); }, regain],
    // Only c1 may sit out the reverse election, and only the target the split.
    [copy => { read(copy, 'reverse: election', 4).leader = unavailable; }, reverse],
    [copy => { stale(read(copy, 'reverse: election', 1)); }, reverse],
    [copy => { read(copy, 'reverse: election', 1).leader = { status: 'unknown', reason: 'stopped' }; }, reverse],
    [copy => { for (const round of all(copy, 'split: progress')) round.status['cvl-lab-c3'].leader = unavailable; },
      /do not show the fresh write's progress/],
    [copy => { read(copy, 'split: before write', 4).leader = unavailable; }, /do not show the fresh write's progress/],
    // The term moves between the successor's barrier and the agreement.
    [copy => { read(copy, 'lose: successor barrier', 3).leader.term += 1; }, lose],
    [copy => { for (const state of Object.values(last(copy, 'reverse: election').status)) {
      if (state.leader.status === 'known') state.leader.term += 1;
    } }, reverse],
    [copy => { read(copy, 'regain: successor barrier', 1).leader.term += 1; }, regain],
    // The successor's own barrier is missing, stale, early or late.
    [copy => { read(copy, 'lose: successor barrier', 3).leader = unavailable; }, lose],
    [copy => { stale(read(copy, 'reverse: successor barrier', 2)); }, reverse],
    [copy => { last(copy, 'lose: successor barrier').mac_sent_ns =
      String(BigInt(copy.groups['depose-actor'].mac_confirmed_ns) - 1n); }, lose],
    [copy => { last(copy, 'reverse: successor barrier').mac_received_ns =
      String(BigInt(copy.groups['depose-interim'].mac_heal_requested_ns) + 1n); }, reverse],
    // The agreeing poll starts before the deposition finished.
    ...[['lose', 'depose-actor', lose], ['reverse', 'depose-interim', reverse], ['regain', 'depose-target', regain]]
      .map(([phase, key, pattern]) => [copy => { last(copy, phase + ': election').mac_sent_ns =
        String(BigInt(copy.groups[key].mac_exited_ns) - 1n); }, pattern]),
    [copy => { copy.groups['depose-actor'].exit_code = 1; }, lose],
    // All four confirm at t2, after the split healed, before any regain group.
    [copy => { read(copy, 'confirm: reverse', 1).leader = unavailable; }, confirm],
    [copy => { read(copy, 'confirm: reverse', 4).leader.term -= 1; }, confirm],
    [copy => { stale(read(copy, 'confirm: reverse', 3)); }, confirm],
    [copy => { last(copy, 'confirm: split healed').mac_sent_ns = String(BigInt(copy.groups.split.mac_exited_ns) - 1n); }, confirm],
    ...['regain-quiet', 'regain-interim', 'depose-target'].map(key => [copy => {
      copy.groups[key].mac_spawned_ns = String(BigInt(last(copy, 'confirm: reverse').mac_received_ns) - 1n);
    }, confirm]),
    // Applied progress comes from the reads too, not from the phase summary.
    [copy => { for (const round of all(copy, 'lose: catch-up')) round.status['cvl-lab-c2'].last_applied = 0; },
      /do not show cvl-lab-c2 catching up/],
    [copy => { for (const round of all(copy, 'reverse: accepted')) round.status['cvl-lab-c1'].last_applied = 0; },
      /not shown applying the entries/],
    [copy => { for (const round of all(copy, 'regain: replication')) round.status['cvl-lab-c2'].last_applied = 0; },
      /do not show cvl-lab-c2 applying the write/],
    // A write receipt later than the reads that are meant to follow it.
    [copy => { copy.writes[0].mac_received_ns = String(BigInt(last(copy, 'split: after write').mac_sent_ns) + 1n); },
      /do not show the fresh write's progress/],
    [copy => { copy.writes[1].mac_received_ns = String(BigInt(last(copy, 'regain: after write').mac_sent_ns) + 1n); },
      /do not show cvl-lab-c2 applying the write/],
  ];
  cases.forEach(([change, pattern], i) => {
    const result = reassess(change);
    assert.notEqual(result.verdict, 'passed', `case ${i}: ${pattern}`);
    assert.match(result.missing.join(' '), pattern, `case ${i}`);
  });
});

test('phase1 proof 5 requires each election\'s agreement poll to finish within 60 s of its confirmed deposition, heal included', async () => {
  const { planned, evidence } = await run();
  const saved = JSON.stringify(evidence);
  const budget = 60n * second;
  const elections = [['lose', 'depose-actor', 'cvl-lab-c3'], ['reverse', 'depose-interim', 'cvl-lab-c2'],
    ['regain', 'depose-target', 'cvl-lab-c1']];
  const shift = (value, ns) => String(BigInt(value) + ns);
  for (const [phase, key, successor] of elections) {
    const pattern = new RegExp(`Phase ${phase}: no agreed transition`);
    const reassess = change => {
      const copy = JSON.parse(saved);
      const group = copy.groups[key];
      change(group, copy.rounds[copy.phases[phase].round], copy.rounds[group.successor_barrier.round]);
      return assessProof5(planned, copy);
    };
    // The budget starts at the group's confirmed readiness and its last
    // nanosecond is still inside it. The reverse poll cannot move later
    // without outliving the split, so its confirmation moves earlier.
    const boundary = reassess(phase === 'reverse'
      ? (group, agreed) => { group.mac_spawned_ns = group.mac_confirmed_ns = shift(agreed.mac_received_ns, -budget); }
      : (group, agreed) => { agreed.mac_received_ns = shift(group.mac_confirmed_ns, budget); });
    assert.equal(boundary.verdict, 'passed', JSON.stringify(boundary.missing));
    const read = (poll, ns) => { poll.status[successor].mac_received_ns = ns; };
    const mutations = {
      late: (group, agreed) => { agreed.mac_received_ns = shift(group.mac_confirmed_ns, budget + 1n); },
      'confirmed too early': (group, agreed) => {
        group.mac_spawned_ns = group.mac_confirmed_ns = shift(agreed.mac_received_ns, -budget - 1n);
      },
      'no spawn': group => { delete group.mac_spawned_ns; },
      'no confirmation': group => { delete group.mac_confirmed_ns; },
      'malformed confirmation': group => { group.mac_confirmed_ns = 'soon'; },
      'no heal request': group => { delete group.mac_heal_requested_ns; },
      'no heal': group => { delete group.heal; },
      'no exit': group => { delete group.mac_exited_ns; },
      'no poll start': (group, agreed) => { delete agreed.mac_sent_ns; },
      'no poll end': (group, agreed) => { delete agreed.mac_received_ns; },
      'no voter read': (group, agreed) => { delete agreed.status['cvl-lab-c4'].mac_received_ns; },
      'no barrier start': (group, agreed, barrier) => { delete barrier.mac_sent_ns; },
      'no barrier end': (group, agreed, barrier) => { delete barrier.mac_received_ns; },
      'no successor read': (group, agreed, barrier) => { delete barrier.status[successor].mac_received_ns; },
      'confirmed before spawn': group => { group.mac_spawned_ns = shift(group.mac_confirmed_ns, 1n); },
      'healed before requested': group => { group.heal.mac_ns = shift(group.mac_heal_requested_ns, -1n); },
      'exited before heal request': group => { group.mac_exited_ns = shift(group.mac_heal_requested_ns, -1n); },
      'healed after the poll started': (group, agreed) => { group.heal.mac_ns = shift(agreed.mac_sent_ns, 1n); },
      'poll ends before it starts': (group, agreed) => { agreed.mac_received_ns = shift(agreed.mac_sent_ns, -1n); },
      'read before its poll': (group, agreed) => { read(agreed, shift(agreed.mac_sent_ns, -1n)); },
      'read after its poll': (group, agreed) => { read(agreed, shift(agreed.mac_received_ns, 1n)); },
      'barrier ends before it starts': (group, agreed, barrier) => { barrier.mac_received_ns = shift(barrier.mac_sent_ns, -1n); },
      'barrier read after its poll': (group, agreed, barrier) => { read(barrier, shift(barrier.mac_received_ns, 1n)); },
    };
    for (const [name, change] of Object.entries(mutations)) {
      const result = reassess(change);
      assert.equal(result.verdict, 'inconclusive', `${phase}: ${name}`);
      assert.match(result.missing.join(' '), pattern, `${phase}: ${name}`);
    }
    // The runner counts from the same start: a slow heal leaves no time to
    // poll, and a poll that finishes late is not accepted.
    for (const [scenario, polls] of [[{ slowHeal: key }, 0], [{ slowAgreement: key }, 1]]) {
      const late = await run({}, scenario);
      assert.equal(late.evidence.status, 'inconclusive', JSON.stringify(scenario));
      assert.match(late.evidence.result.missing.join(' '), new RegExp(`${phase}: The voters did not agree on ${successor} as leader`));
      assert.match(late.evidence.result.missing.join(' '), pattern);
      assert.equal(late.evidence.rounds.filter(round => round.why === phase + ': election').length, polls, JSON.stringify(scenario));
      assert.equal(late.evidence.cleanup, 'confirmed');
    }
    const slower = await run({}, { slowHeal: key, healSeconds: 20 });
    assert.equal(slower.evidence.status, 'passed', JSON.stringify(slower.evidence.result.missing));
  }
});

test('phase1 proof 5 binds the split\'s term to all four voters\' own preflight status reads', async () => {
  const { planned, evidence } = await run();
  const saved = JSON.stringify(evidence);
  const reassess = change => { const copy = JSON.parse(saved); change(copy); return assessProof5(planned, copy); };
  const voters = planned.voters.map(slot => slot.guest);
  assert.deepEqual(Object.keys(evidence.preflight.status), voters);
  assert.ok(BigInt(evidence.preflight.mac_received_ns) <= BigInt(evidence.groups.split.mac_spawned_ns));
  // The recorded leader and the receipt's term are not where t0 comes from.
  assert.equal(reassess(copy => { copy.leaders = [{ nodeId: node(3), term: 99 }]; }).verdict, 'passed');
  const each = change => copy => { for (const guest of voters) change(copy.preflight.status[guest]); };
  const one = (guest, change) => copy => change(copy.preflight.status[guest]);
  const unbound = /preflight status reads do not show all four voters/;
  const moved = /do not show the fresh write's progress/;
  const shift = (value, ns) => String(BigInt(value) + ns);
  const cases = {
    'no preflight': [copy => { delete copy.preflight; }, unbound],
    // Nobody sits out before the split, the cut peer included.
    'target without quorum': [one('cvl-lab-c2', state => { state.leader = { status: 'unknown', reason: 'quorum_unavailable' }; }), unbound],
    'missing voter': [copy => { delete copy.preflight.status['cvl-lab-c4']; }, unbound],
    'failed read': [copy => { copy.preflight.status['cvl-lab-c3'] = { error: 'x' }; }, unbound],
    'stale read': [one('cvl-lab-c3', state => { state.observed_at -= 20; }), unbound],
    'other boot': [one('cvl-lab-c4', state => { state.boot_id = boot(9); }), unbound],
    'split terms': [one('cvl-lab-c4', state => { state.leader.term += 1; }), unbound],
    'no term': [each(state => { delete state.leader.term; }), unbound],
    'another leader': [each(state => { state.leader.nodeId = node(3); }), unbound],
    'no poll start': [copy => { delete copy.preflight.mac_sent_ns; }, unbound],
    'no poll end': [copy => { delete copy.preflight.mac_received_ns; }, unbound],
    'no voter read time': [one('cvl-lab-c2', state => { delete state.mac_received_ns; }), unbound],
    'reversed poll': [copy => { copy.preflight.mac_received_ns = shift(copy.preflight.mac_sent_ns, -1n); }, unbound],
    'read outside its poll': [one('cvl-lab-c1', state => { state.mac_received_ns = '1'; }), unbound],
    'read after the split spawned': [copy => {
      copy.preflight.mac_received_ns = shift(copy.groups.split.mac_spawned_ns, 1n);
    }, unbound],
    'split confirmed before spawn': [copy => { copy.groups.split.mac_spawned_ns = shift(copy.groups.split.mac_confirmed_ns, 1n); }, unbound],
    'earlier preflight term': [each(state => { state.leader.term -= 1; }), moved],
    'later preflight term': [each(state => { state.leader.term += 1; }), moved],
    'split polled before the cut': [copy => {
      copy.rounds.find(round => round.why === 'split: before write').mac_sent_ns = shift(copy.groups.split.mac_confirmed_ns, -1n);
    }, moved],
  };
  for (const [name, [change, pattern]] of Object.entries(cases)) {
    const result = reassess(change);
    assert.equal(result.verdict, 'inconclusive', name);
    assert.match(result.missing.join(' '), pattern, name);
  }
});

test('phase1 proof 5 checks hosts keep no replaced workload with exact supervisor and receipt records', async () => {
  const clean = await run({}, { stopAt: 40, replaceAt: 60 });
  assert.equal(clean.evidence.status, 'passed', JSON.stringify(clean.evidence.result, null, 2));
  assert.deepEqual(clean.evidence.result.workload.executions,
    [{ execution: original, host: 'cvl-lab-h1' }, { execution: replacementId, host: 'cvl-lab-h2' }]);
  assert.ok(clean.evidence.supervisor['cvl-lab-h1'][original].some(row => row.stopped_ns));
  assert.ok(clean.evidence.supervisor['cvl-lab-h2'][replacementId].some(row => row.deadline_ns));
  const kept = await run({}, { stopAt: 40, replaceAt: 60, keepOriginal: true });
  assert.equal(kept.evidence.status, 'failed');
  assert.match(kept.evidence.result.failures.join(' '), /running together|kept running .* after|still running after it was replaced/);
  const unrecorded = await run({}, { stopAt: 40, replaceAt: 60, noStopRecord: true });
  assert.equal(unrecorded.evidence.status, 'inconclusive');
  assert.match(unrecorded.evidence.result.missing.join(' '), /recorded no stop of replaced execution/);
  // A workload that simply stops, with nothing to replace it, did not
  // survive the leader changes.
  const lapsed = await run({}, { stopAt: 40 });
  assert.equal(lapsed.evidence.status, 'inconclusive');
  assert.match(lapsed.evidence.result.missing.join(' '), /stopped without a replacement/);
  assert.doesNotMatch(lapsed.evidence.result.notes.join(' '), /stopped without a replacement/);
});

test('phase1 proof 5 requires an eligible measured lab timing profile on every voter in every round', async () => {
  assert.equal(plan().profile.applied.meshDrain, true);
  assert.equal(plan().profile.sha256, 'e'.repeat(64));
  assert.throws(() => plan({}, receipt({ labLossTiming: false })), /--lab-loss-timing/);
  assert.throws(() => plan({}, receipt({}, { raftCuts: false })), /lab_controls.raftCuts/);
  assert.throws(() => plan({}, receipt({}, { lossTimingProfile: undefined })), /lab_controls.lossTimingProfile/);
  const uncontrolled = receipt();
  delete uncontrolled.lab_controls;
  assert.throws(() => plan({}, uncontrolled), /lab_controls/);
  assert.throws(() => plan({ profile: profile({ meshDrain: undefined }) }), /mesh drain bounds/);
  assert.throws(() => plan({ profile: profile({ provenance: 'measured-native' }) }), /measured-native/);
  assert.throws(() => plan({ profile: undefined }), /timing profile JSON object/);
  assert.throws(() => plan({ profileSha256: undefined }), /timing profile digest/);

  // Refused before any fault: a voter applied another profile, or its
  // status is not fresh, or the profile lacks the running execution.
  for (const [overrides, scenario, pattern] of [
    [{}, { mismatch: 'cvl-lab-c3' }, /cvl-lab-c3: the applied loss profile or failover settings differ/],
    [{}, { raftStopped: 'cvl-lab-c4' }, /cvl-lab-c4 gave no fresh status/],
    [{ profile: profile({ executions: { [replacementId]: bounds } }) }, {}, /no bounds for the running execution/],
  ]) {
    const { io, evidence, error } = await run(overrides, scenario);
    assert.match(error.message, pattern);
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(labCalls(io), []);
  }

  // A voter whose applied profile changes mid-run leaves failover unshown.
  const changed = await run({}, { mismatch: 'cvl-lab-c4', mismatchAfter: 30n * second });
  assert.equal(changed.evidence.status, 'inconclusive');
  assert.match(changed.evidence.result.missing.join(' '), /cvl-lab-c4: applied timing profile or failover settings unconfirmed in round/);
  // So does a replacement the profile gives no bounds for.
  const unbounded = await run({ profile: profile({ executions: { [original]: bounds } }) }, { stopAt: 40, replaceAt: 60 });
  assert.equal(unbounded.evidence.status, 'inconclusive');
  assert.match(unbounded.evidence.result.missing.join(' '), new RegExp(`no bounds for execution ${replacementId}`));
  const { planned, evidence } = await run();
  const reassess = change => { const copy = structuredClone(evidence); change(copy); return assessProof5(planned, copy); };
  assert.match(reassess(copy => { copy.rounds[3].status['cvl-lab-c2'] = { error: 'Guest transfer failed.' }; }).missing.join(' '),
    /cvl-lab-c2: applied timing profile or failover settings unconfirmed in round 3/);
  assert.match(reassess(copy => { copy.rounds[2].status['cvl-lab-c1'].bootstrap_options.labLossTiming = false; }).missing.join(' '),
    /cvl-lab-c1: applied timing profile or failover settings unconfirmed in round 2/);
  assert.match(reassess(copy => { copy.applied_profiles['cvl-lab-c3'] = null; }).missing.join(' '),
    /cvl-lab-c3: applied timing profile unconfirmed before the split/);
});

test('phase1 proof 5 orders the original empty-scope mark before the first replacement authority request on calibrated clocks', async () => {
  const { planned, evidence } = await run({}, { stopAt: 40, replaceAt: 60 });
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  const separation = evidence.result.workload.separation;
  assert.equal(separation.status, 'pass');
  assert.ok(BigInt(separation.original_empty_by.latest_ns) < BigInt(separation.replacement_request_not_before.earliest_ns));
  assert.ok(evidence.clocks['cvl-lab-h1'].after && evidence.clocks['cvl-lab-h2'].after);
  const reassess = change => { const copy = structuredClone(evidence); change(copy); return assessProof5(planned, copy); };
  const stopRow = copy => copy.supervisor['cvl-lab-h1'][original].find(row => row.stopped_ns);
  const firstRequest = copy => Object.values(copy.receipts).flat()
    .find(row => row.executionId === replacementId && row.stage === 'initial_authority');
  for (const [change, pattern] of [
    // The stop marked after the replacement's first request.
    [copy => { stopRow(copy).stopped_ns = String(BigInt(firstRequest(copy).received.boot_ns) + second); }, /intervals touch or overlap/],
    [copy => { copy.supervisor['cvl-lab-h1'][original] = copy.supervisor['cvl-lab-h1'][original].filter(row => !row.stopped_ns); }, /No empty-scope mark/],
    [copy => { delete copy.clocks['cvl-lab-h1'].after; }, /cvl-lab-h1: clock calibration|outside its host clock calibration/],
    [copy => { firstRequest(copy).received.boot_id = boot(9); }, /outside the voter clock calibration/],
    [copy => { for (const rows of Object.values(copy.receipts)) for (const row of rows) if (row.stage === 'initial_authority') row.outcome = 'refused'; },
      /No initial authority grant/],
    [copy => { for (const round of copy.rounds) round.scopes = round.scopes.filter(sample => sample.execution !== original || sample.host !== 'cvl-lab-h1'); },
      /not shown empty on cvl-lab-h1 in every round after the replacement/],
  ]) {
    const result = reassess(change);
    assert.equal(result.verdict, 'inconclusive', String(pattern));
    assert.match(result.missing.join(' '), pattern);
  }
  const late = reassess(copy => {
    const request = firstRequest(copy);
    const rows = Object.values(copy.receipts).find(list => list.includes(request));
    rows.push({ ...request, executionId: original, sender: { nodeId: node(5) }, hostBootId: boot(5), stage: 'renewal',
      received: { ...request.received, boot_ns: String(BigInt(request.received.boot_ns) + 10n * second) } });
  });
  assert.equal(late.verdict, 'failed');
  assert.match(late.failures.join(' '), /granted the original execution .* after the replacement's first authority request/);
  for (const offset of [0n, 600n * second]) {
    const ambiguous = reassess(copy => {
      const request = firstRequest(copy);
      const rows = Object.values(copy.receipts).find(list => list.includes(request));
      rows.push({ ...request, executionId: original, sender: { nodeId: node(5) }, hostBootId: boot(5), stage: 'renewal',
        received: { ...request.received, boot_ns: String(BigInt(request.received.boot_ns) + offset) } });
    });
    assert.equal(ambiguous.verdict, 'inconclusive');
    assert.match(ambiguous.missing.join(' '), /cannot place an original grant/);
  }
  // Overlapping marks from a live run are inconclusive, never a pass.
  const touching = await run({}, { stopAt: 60, replaceAt: 60 });
  assert.equal(touching.evidence.status, 'inconclusive');
  assert.match(touching.evidence.result.missing.join(' '), /intervals touch or overlap/);
});

test('phase1 proof 5 requires a live renewal grant at each new leader\'s term for the current execution', async () => {
  const { planned, evidence } = await run();
  assert.deepEqual(Object.values(evidence.result.workload.renewed).map(entry => [entry.leader, entry.term, entry.execution]),
    [['cvl-lab-c3', 4, original], ['cvl-lab-c2', 5, original], ['cvl-lab-c1', 6, original]]);
  assert.deepEqual(Object.keys(evidence.renewals), ['lose', 'reverse', 'regain']);
  assert.ok(Object.values(evidence.renewals).every(entry => entry.execution === original && !entry.error));
  // Each renewal wait ends before the next cut starts.
  assert.ok(BigInt(evidence.renewals.lose.mac_received_ns) < BigInt(evidence.groups['depose-interim'].mac_spawned_ns));
  assert.ok(BigInt(evidence.renewals.reverse.mac_received_ns) < BigInt(evidence.groups['depose-target'].mac_spawned_ns));
  // Inside the split the wait ends before the split's guest deadline.
  assert.ok(BigInt(evidence.renewals.lose.mac_limit_ns) <= BigInt(evidence.groups.split.mac_spawned_ns) + 270n * second);

  const silent = await run({}, { noRenewal: 'cvl-lab-c3' });
  assert.equal(silent.evidence.status, 'inconclusive');
  assert.match(silent.evidence.result.missing.join(' '), /lose: cvl-lab-c3 decided no renewal grant at term 4/);
  assert.match(silent.evidence.result.missing.join(' '), /cvl-lab-c3 decided no live renewal grant for the current execution at term 4/);
  assert.ok(silent.evidence.phases.regain, 'the run continues after a missed renewal');
  const stale = await run({}, { staleTerm: 'cvl-lab-c2' });
  assert.equal(stale.evidence.status, 'inconclusive');
  assert.match(stale.evidence.result.missing.join(' '), /cvl-lab-c2 decided no live renewal grant for the current execution at term 5/);

  const reassess = change => { const copy = structuredClone(evidence); change(copy); return assessProof5(planned, copy); };
  const grants = (copy, guest, term) => copy.receipts[guest].filter(row => row.raftTermSampledAfterDecision === term);
  for (const [change, pattern] of [
    [copy => { for (const row of grants(copy, 'cvl-lab-c1', 6)) row.raftRoleSampledAfterDecision = 'follower'; }, /cvl-lab-c1 .* at term 6/],
    [copy => { for (const row of grants(copy, 'cvl-lab-c3', 4)) row.received.boot_id = boot(9); }, /cvl-lab-c3 .* at term 4/],
    [copy => { for (const row of grants(copy, 'cvl-lab-c2', 5)) row.hostBootId = boot(9); }, /cvl-lab-c2 .* at term 5/],
    [copy => { for (const row of grants(copy, 'cvl-lab-c2', 5)) delete row.grantDeadlineHostBootNs; }, /cvl-lab-c2 .* at term 5/],
    [copy => { for (const row of grants(copy, 'cvl-lab-c3', 4)) row.executionId = replacementId; }, /cvl-lab-c3 .* at term 4/],
  ]) {
    const result = reassess(change);
    assert.equal(result.verdict, 'inconclusive', String(pattern));
    assert.match(result.missing.join(' '), pattern);
  }
  // After a replacement, the leaders that follow it must renew the replacement.
  const replaced = await run({}, { stopAt: 40, replaceAt: 60 });
  assert.equal(replaced.evidence.status, 'passed', JSON.stringify(replaced.evidence.result, null, 2));
  assert.equal(replaced.evidence.result.workload.renewed.regain.execution, replacementId);
});

test('phase1 proof 5 confirms applied progress only from fresh status reports written after each action', async () => {
  const sampled = 1_766_000_100_500_000_000n;
  const fresh = { boot_id: boot(1), service_state: 'active', daemon_running: true, raft_running: true, observed_at: 1_766_000_100,
    sampled_realtime_ns: String(sampled), last_applied: 50 };
  assert.equal(proof5StatusFresh(fresh), true);
  assert.equal(proof5AppliedAfter(fresh), 50);
  for (const stale of [{ raft_running: null }, { daemon_running: false }, { service_state: 'inactive' },
    { observed_at: 1_766_000_090 }, { observed_at: 1_766_000_101 }, { observed_at: null }, { error: 'x' }, { sampled_realtime_ns: 'x' }]) {
    assert.equal(proof5StatusFresh({ ...fresh, ...stale }), false, JSON.stringify(stale));
    assert.equal(proof5AppliedAfter({ ...fresh, ...stale }), null, JSON.stringify(stale));
  }
  assert.equal(proof5AppliedAfter({ ...fresh, last_applied: null }), null);
  // A report from the reference's own second may predate the reference.
  const reference = { boot_id: boot(1), sampled_realtime_ns: String(sampled - 400_000_000n) };
  assert.equal(proof5AppliedAfter(fresh, reference), null);
  const before = { boot_id: boot(1), sampled_realtime_ns: String(sampled - 600_000_000n) };
  // The first loop stamped after the write may have read lastApplied before it.
  assert.equal(proof5AppliedAfter(fresh, before), null);
  const next = { ...fresh, last_applied: 51, observed_at: fresh.observed_at + 2, sampled_realtime_ns: String(sampled + 2n * second) };
  assert.equal(proof5AppliedAfter(next, before, [fresh]), 51);
  assert.equal(proof5AppliedAfter(next, before, [next]), null);
  assert.equal(proof5AppliedAfter(next, before, [{ ...fresh, boot_id: boot(2) }]), null);
  assert.equal(proof5AppliedAfter(next, before, [{ ...fresh, daemon_running: false }]), null);
  assert.equal(proof5AppliedAfter(next, reference, [fresh]), null);
  assert.equal(proof5AppliedAfter(fresh, { error: 'x' }), null);
  // The record keeps the daemon's own field names' values.
  assert.deepEqual(proof5StatusRecord({ boot_id: boot(1), service_state: 'active', daemonRunning: true, raftRunning: true,
    observedAt: 1, sampled_realtime_ns: '2', raftLeader: { status: 'known' }, lastApplied: 3,
    lossTiming: { status: 'absent' }, bootstrapOptions: { labLossTiming: true } }, '9'), {
    boot_id: boot(1), service_state: 'active', daemon_running: true, raft_running: true, observed_at: 1,
    sampled_realtime_ns: '2', leader: { status: 'known' }, last_applied: 3, loss_timing: { status: 'absent' },
    bootstrap_options: { labLossTiming: true }, mac_received_ns: '9' });

  // Progress is read from reports made after the write, and the target's
  // lag is current.
  const { evidence } = await run();
  const progress = evidence.phases.split.progress;
  const written = evidence.rounds[progress.reference_round];
  assert.equal(written.why, 'split: after write');
  const confirming = evidence.rounds[progress.round];
  for (const guest of ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']) {
    assert.ok(evidence.rounds.slice(written.index + 1, confirming.index).some(round =>
      BigInt(round.status[guest].observed_at) * second > BigInt(written.status[guest].sampled_realtime_ns) &&
      round.status[guest].observed_at < confirming.status[guest].observed_at), guest);
  }
  assert.ok(progress.leader_applied > progress.before['cvl-lab-c1']);
  assert.ok(progress.applied['cvl-lab-c3'] >= progress.leader_applied && progress.target_applied < progress.leader_applied);
  assert.ok(evidence.phases.lose.applied['cvl-lab-c2'] >= evidence.phases.lose.interim_applied);
  assert.ok(evidence.phases.reverse.actor_applied >= evidence.phases.reverse.target_applied);
  assert.ok(evidence.phases.regain.target_applied >= evidence.phases.regain.actor_applied);
  // A voter whose report stops refreshing never confirms progress or a leader.
  const frozen = await run({}, { staleStatus: 'cvl-lab-c3' });
  assert.equal(frozen.evidence.status, 'inconclusive');
  assert.match(frozen.evidence.result.missing.join(' '), /did not reach cvl-lab-c3|did not agree on cvl-lab-c3/);
});

test('phase1 proof 5 heals every group and grades an interruption or unconfirmed cleanup honestly', async () => {
  const { io, evidence } = await run({}, { interruptAtRound: 8 });
  assert.equal(evidence.status, 'inconclusive');
  assert.equal(evidence.interrupted.signal, 'SIGTERM');
  assert.match(evidence.result.missing.join(' '), /Interrupted by SIGTERM/);
  assert.equal(evidence.cleanup, 'confirmed');
  assert.ok([...io.groups.values()].every(entry => !entry.active));
  assert.equal(labCalls(io).filter(call => call[0] === 'fault-heal').length, labCalls(io).filter(call => call[0] === 'fault-group').length);
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
  assert.equal(io.signals.listenerCount('SIGINT'), 0);

  const stuck = await run({}, { stuckHeal: true });
  assert.equal(stuck.evidence.cleanup, 'unconfirmed');
  assert.notEqual(stuck.evidence.status, 'passed');
  assert.ok(stuck.io.calls.some(call => call[0] === 'terminate'), 'lab is asked to stop a group it did not finish');
});

function guestFixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'proof5-guest-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const guest = join(root, 'guest');
  const bin = join(root, 'bin');
  const pin = 'a'.repeat(64);
  for (const dir of [bin, join(guest, 'opt/canaveral-lab-managed'), join(guest, 'proc/sys/kernel/random'),
    join(guest, 'etc'), join(guest, 'var/lib/canaveral-core/lab-operator'), join(guest, 'tmp')]) mkdirSync(dir, { recursive: true });
  writeFileSync(join(guest, 'proc/sys/kernel/random/boot_id'), boot(1) + '\n');
  writeFileSync(join(guest, 'etc/canaveral-lab-guest'), '');
  writeFileSync(join(guest, 'var/lib/canaveral-core/lab-operator/session.json'), '{"secret":"session"}');
  writeFileSync(join(guest, 'opt/canaveral-lab-managed/canaveral'), '', { mode: 0o755 });
  mkdirSync(join(guest, 'usr/lib/canaveral-core'), { recursive: true });
  writeFileSync(join(guest, 'usr/lib/canaveral-core/canaverald'), '', { mode: 0o755 });
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  stub('date', '#!/bin/sh\n[ "$1" = +%s%N ] || exit 9\necho 1766000100500000000\n');
  stub('systemctl', '#!/bin/sh\n[ "$1 $2" = "is-active canaveral-core.service" ] || exit 9\necho "$LAB_SERVICE"\n[ "$LAB_SERVICE" = active ]\n');
  const line = (fields, monotonic = '5000000', bootId = boot(1).replaceAll('-', '')) =>
    JSON.stringify({ _BOOT_ID: bootId, __MONOTONIC_TIMESTAMP: monotonic, MESSAGE: JSON.stringify({ target: 'x', fields }) });
  const journal = [
    line({ message: proof5Messages.dropped, cut: 'e'.repeat(32), local: node(1), peer: node(2), frame_type: 'Append' }),
    line({ message: proof5Messages.permitted, cut: 'e'.repeat(32), local: node(1), peer: node(2), frame_class: 'response', frame_type: 'Append' }, '6000000'),
    line({ message: proof5Messages.suffix, local: node(1), peer: node(2) }, '7000000'),
    line({ message: 'unrelated', local: node(1) }),
    line({ message: proof5Messages.dropped, cut: 'e'.repeat(32), local: node(1), peer: node(2), frame_type: 'Append' }, '8000000', 'f'.repeat(32)),
    line({ message: proof5Messages.dropped, cut: 'x; rm', local: node(1), peer: node(2), frame_type: 'Append' }),
  ].join('\n');
  writeFileSync(join(root, 'journal'), journal + '\n');
  stub('journalctl', `#!/bin/sh\necho "$@" > "${join(root, 'journal-args')}"\ncat "${join(root, 'journal')}"\n`);
  // The CLI, run as the daemon account: LAB_CLI picks its answer.
  stub('runuser', `#!/bin/bash
[[ $1 == -u && $2 == canaveral-core && $3 == -- ]] || exit 9
shift 3
printf '%s\\n' "$*" >> "${join(root, 'cli-calls')}"
case "$LAB_CLI:$*" in
  created:*'org create'*) echo '{"organisation":{}}' ;;
  leader:*'org create'*) echo '{"code":"control_leader_required","leader":"192.168.104.3:7444"}' >&2; exit 7 ;;
  unknown:*'org create'*) echo '{"code":"outcome_unknown"}' >&2; exit 8 ;;
  unknown:*'org show'*) echo '{}' ;;
  lost:*'org create'*) echo '{"code":"outcome_unknown"}' >&2; exit 8 ;;
  lost:*'org show'*) echo '{"code":"not_found"}' >&2; exit 4 ;;
  refused:*) echo '{"code":"forbidden"}' >&2; exit 3 ;;
  status:*'status --local --system') echo '{"lastApplied":51,"observedAt":1766000100,"daemonRunning":true,"raftRunning":true}' ;;
  garbage:*'status --local --system') echo 'not json' ;;
  *) exit 9 ;;
esac
`);
  const script = readFileSync(fileURLToPath(new URL('./proof5-guest.sh', import.meta.url)), 'utf8')
    .replaceAll('$EUID != 0', '1 == 0')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc|tmp)\//g, match => '$LAB_GUEST' + match);
  const owner = slot => writeFileSync(join(guest, 'opt/canaveral-lab-managed/owner'),
    JSON.stringify({ build_sha256: pin, guest: 'cvl-lab-' + slot, address: '192.168.104.2' }));
  const call = (slot, operation, args = [], env = {}) => {
    owner(env.OWNER ?? slot);
    return spawnSync('/bin/bash', ['-c', script, 'proof5-guest', pin, 'cvl-lab-' + slot,
      `198.18.124.${slot.replace(/\D/g, '')}`, operation, ...args], { cwd: guest, encoding: 'utf8',
      env: { ...process.env, PATH: bin + ':' + process.env.PATH, LAB_GUEST: guest, ...env } });
  };
  return { root, call };
}

test('phase1 proof 5 guest reads only validated lab Raft fault events from this boot', t => {
  const { root, call } = guestFixture(t);
  const result = call('c1', 'raft-events', ['1766000000']);
  assert.equal(result.status, 0, result.stderr);
  const read = JSON.parse(result.stdout);
  assert.equal(read.boot, boot(1));
  assert.equal(read.truncated, false);
  assert.deepEqual(read.events, [
    { message: proof5Messages.dropped, cut: 'e'.repeat(32), local: node(1), peer: node(2), frame_class: null, frame_type: 'Append', monotonic_us: '5000000' },
    { message: proof5Messages.permitted, cut: 'e'.repeat(32), local: node(1), peer: node(2), frame_class: 'response', frame_type: 'Append', monotonic_us: '6000000' },
    { message: proof5Messages.suffix, cut: null, local: node(1), peer: node(2), frame_class: null, frame_type: null, monotonic_us: '7000000' },
  ]);
  assert.match(readFileSync(join(root, 'journal-args'), 'utf8'), /-b -u canaveral-core.service --since=@1766000000 -o json/);
  assert.match(call('c1', 'raft-events', ['soon']).stderr, /invalid journal lower bound/);
  assert.match(call('c1', 'raft-events', ['1766000000'], { OWNER: 'c2' }).stderr, /owner differs/);
  assert.match(call('h1', 'raft-events', ['1766000000']).stderr, /control slot/);
  assert.match(call('c2', 'reset', []).stderr, /unknown proof 5 operation/);
});

test('phase1 proof 5 guest writes one marker organisation through the c1 operator session only', t => {
  const { root, call } = guestFixture(t);
  const id = '60000000-0000-0000-0000-000000000001';
  const created = call('c1', 'write', [id], { LAB_CLI: 'created' });
  assert.equal(created.status, 0, created.stderr);
  assert.deepEqual(JSON.parse(created.stdout), { status: 'created', id });
  assert.doesNotMatch(created.stdout + created.stderr, /secret/);
  assert.match(readFileSync(join(root, 'cli-calls'), 'utf8'),
    new RegExp(`--api http://127.0.0.1:7401 --session-file .*/lab-operator/session.json org create Phase 1 proof 5 write --id ${id} --self-owner`));
  assert.deepEqual(JSON.parse(call('c1', 'write', [id], { LAB_CLI: 'leader' }).stdout),
    { status: 'not_leader', id, leader: '192.168.104.3:7444' });
  assert.deepEqual(JSON.parse(call('c1', 'write', [id], { LAB_CLI: 'unknown' }).stdout),
    { status: 'created', id, uncertain_response: true });
  assert.deepEqual(JSON.parse(call('c1', 'write', [id], { LAB_CLI: 'lost' }).stdout),
    { status: 'unknown', id, code: 'outcome_unknown' });
  assert.match(call('c1', 'write', [id], { LAB_CLI: 'refused' }).stderr, /marker write was refused \(forbidden\)/);
  assert.match(call('c2', 'write', [id], { LAB_CLI: 'created' }).stderr, /operator session is on cvl-lab-c1 only/);
  assert.match(call('c1', 'write', ['x'], { LAB_CLI: 'created' }).stderr, /invalid marker organisation ID/);
});

test('phase1 proof 5 guest reads fresh local control status with the guest sample time', t => {
  const { root, call } = guestFixture(t);
  const result = call('c3', 'status', [], { LAB_CLI: 'status', LAB_SERVICE: 'active' });
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { lastApplied: 51, observedAt: 1766000100, daemonRunning: true,
    raftRunning: true, service_state: 'active', boot_id: boot(1), sampled_realtime_ns: '1766000100500000000' });
  assert.match(readFileSync(join(root, 'cli-calls'), 'utf8'), /\/usr\/lib\/canaveral-core\/canaverald --output json status --local --system/);
  assert.deepEqual(JSON.parse(call('c3', 'status', [], { LAB_SERVICE: 'inactive' }).stdout),
    { service_state: 'inactive', boot_id: boot(1), sampled_realtime_ns: '1766000100500000000' });
  assert.match(call('c3', 'status', [], { LAB_CLI: 'garbage', LAB_SERVICE: 'active' }).stderr, /could not read the local control status/);
  assert.match(call('c3', 'status', ['x'], { LAB_SERVICE: 'active' }).stderr, /status takes no arguments/);
  assert.match(call('h2', 'status', [], { LAB_SERVICE: 'active' }).stderr, /control slot/);
});

test('phase1 proof 5 entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'proof5-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./proof5.mjs', import.meta.url));
  const args = ['--receipt=r.json', `--workload=${workload}`, '--timing-profile=p.json', join(root, 'run')];
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
  assert.equal(unprofiled.status, 1);
  assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
  const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
  assert.equal(empty.status, 1);
  assert.match(empty.stderr, /lab proof5: Unexpected lab list output/);
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
