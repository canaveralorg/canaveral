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
import { assessProof5, parseProof5Args, proof5Frames, proof5Messages, proof5Plan, runProof5 } from './proof5.mjs';

const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const original = '40000000-0000-0000-0000-000000000001';
const replacementId = '40000000-0000-0000-0000-000000000002';
const workload = '50000000-0000-0000-0000-000000000001';
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;
const frameLines = Object.entries(proof5Frames).map(([key, value]) => `${key}=${value}\n`).join('');

function receipt(options = {}) {
  return {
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

const plan = (overrides = {}, deployed = receipt()) =>
  proof5Plan(deployed, { workload, receiptPath: '/lab/receipt.json', ...overrides });

test('phase1 proof 5 arguments name the receipt, workload reservation and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`];
  const parsed = parseProof5Args([...base, '--peer=cnv-lab-c3', '--cut-s=280', '/tmp/run']);
  assert.deepEqual(parsed, { receiptPath: 'r.json', workload, peer: 'cnv-lab-c3', cutS: 280, output: '/tmp/run' });
  assert.equal(parseProof5Args([...base, '/tmp/run']).cutS, undefined);
  assert.throws(() => parseProof5Args(base), /one new evidence directory/);
  assert.throws(() => parseProof5Args([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parseProof5Args([...base, '--receipt=x', '/tmp/run']), /repeated/);
  assert.throws(() => parseProof5Args([...base, '--password=x', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof5Args([...base, '--session=x', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof5Args(['--receipt=r.json', '/tmp/run']), /--workload is required/);
  assert.throws(() => parseProof5Args([...base, '--cut-s=4m', '/tmp/run']), /whole seconds/);
});

test('phase1 proof 5 plan requires the four-voter deployment, placed hosts and a reservation workload', () => {
  const planned = plan();
  assert.deepEqual([planned.actor, planned.target, planned.interim, planned.quiet].map(slot => slot.guest),
    ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-c3', 'cnv-lab-c4']);
  assert.equal(planned.cutS, 300);
  assert.deepEqual(planned.groups.split, { from: 'cnv-lab-c1', to: ['cnv-lab-c2'], seconds: 300 });
  assert.deepEqual(planned.groups['depose-actor'].to, ['cnv-lab-c3', 'cnv-lab-c4']);
  const other = plan({ peer: 'cnv-lab-c4' });
  assert.deepEqual([other.target, other.interim, other.quiet].map(slot => slot.guest), ['cnv-lab-c4', 'cnv-lab-c2', 'cnv-lab-c3']);
  assert.throws(() => plan({ peer: 'cnv-lab-c1' }), /--peer/);
  assert.throws(() => plan({ peer: 'cnv-lab-h1' }), /--peer/);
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
  const requester = slot => voters.every(other => other === slot || !cutOf(slot, other));
  // Raft, coarsely: elections, the new leader's blank entry, replication and
  // the lab fault events the daemons log.
  const step = () => {
    const able = voters.filter(requester);
    let candidate = able.length === 1 && able[0] !== state.leader ? able[0] : null;
    if (candidate && scenario.wrongLeader && candidate === planned.interim) candidate = planned.quiet;
    if (scenario.noElection) candidate = null;
    if (candidate !== state.candidate) { state.candidate = candidate; state.electAt = candidate ? clock + 3n * second : null; }
    if (candidate && clock >= state.electAt) {
      state.leader = candidate;
      state.term += 1;
      applied[candidate.guest] = Math.max(...Object.values(applied)) + 1;
      state.candidate = null;
    }
    const leader = state.leader;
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
  const originalRunning = () => !(state.stopAt !== null && clock >= state.stopAt) || scenario.keepOriginal;
  const repRunning = () => state.repAt !== null && clock >= state.repAt;
  const receipts = () => {
    const rows = [];
    const row = (at, extra = {}) => ({ workloadId: workload, executionId: original, sender: { nodeId: node(5) },
      hostBootId: boot(5), stage: 'renewal', outcome: 'granted', received: { boot_id: boot(1), boot_ns: String(at) },
      grantDeadlineHostBootNs: String(at + 90n * second), ...extra });
    for (let at = t0 - 60n * second; at <= clock && (state.stopAt === null || at < state.stopAt); at += 5n * second) rows.push(row(at));
    if (repRunning()) {
      rows.push(row(state.repAt, { executionId: replacementId, sender: { nodeId: node(6) }, hostBootId: boot(6), stage: 'initial_authority' }));
    }
    return rows;
  };
  const io = {
    calls, signals, written, files, state, events, applied, groups,
    hrtime: () => (clock += 1000n),
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    async sleep(ms, signal) {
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
        case 'status':
          if (slot === voters[0] && Object.keys(written).length === 0) {
            state.rounds++;
            if (state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
          }
          return { boot_id: slot.boot_id, service_state: 'active', lastApplied: applied[slot.guest],
            raftLeader: { status: 'known', nodeId: state.leader.node_id, term: state.term } };
        case 'host-loss-units': {
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer: 'running', started_monotonic_us: '1000' });
          return { boot_id: slot.boot_id, realtime_ns: String(real0 + clock), core: unit(invocation(slot.guest)),
            supervisor: slot.role === 'host' ? unit(slot.guest === 'cnv-lab-h1' ? 'a'.repeat(32) : 'b'.repeat(32)) : null };
        }
        case 'proof4-clock':
          return { boot: slot.boot_id, boottime_ns: String(clock - clock % 10_000_000n), monotonic_ns: String(clock),
            monotonic_after_ns: String(clock + 1n), realtime_ns: String(real0 + clock),
            discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        case 'proof4-receipts':
          return scenario.noGrant ? [] : receipts();
        case 'proof4-supervisor':
          if (args[0] === original && slot.guest === 'cnv-lab-h1') {
            return [{ execution: original, boot: slot.boot_id, deadline_ns: String(t0 + 90n * second) },
              ...(!originalRunning() && !scenario.noStopRecord ? [{ execution: original, boot: slot.boot_id, stopped_ns: String(state.stopAt) }] : [])];
          }
          if (args[0] === replacementId && slot.guest === 'cnv-lab-h2' && repRunning()) {
            return [{ execution: replacementId, boot: slot.boot_id, deadline_ns: String(state.repAt + 90n * second) }];
          }
          return [];
        case 'proof4-scope':
          return { populated: (args[0] === original && slot.guest === 'cnv-lab-h1' && originalRunning()) ||
            (args[0] === replacementId && slot.guest === 'cnv-lab-h2' && repRunning()) };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async guest(slot, operation, ...args) {
      calls.push(['guest', slot.guest, operation, ...args]);
      advance(20_000_000n);
      step();
      if (operation === 'write') {
        if (state.leader !== slot || scenario.writeRefused) return { status: 'not_leader', id: args[0], leader: null };
        applied[slot.guest] += 1;
        return { status: 'created', id: args[0] };
      }
      if (operation === 'raft-events') return { boot: slot.boot_id, truncated: false, events: events[slot.guest].slice() };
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
    [{ rebooted: 'cnv-lab-c3' }, /cnv-lab-c3 is not the receipt's active, owned deployment/],
    [{ leader: 'cnv-lab-c2' }, /cnv-lab-c1 must lead before the split/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error.message, pattern);
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.equal(evidence.cleanup, 'none');
    assert.ok(!io.calls.some(call => call[2] === 'write'));
  }
});

test('phase1 proof 5 steers leaders in turn under a one-way split and passes only with positive Raft evidence', async () => {
  const { io, evidence, error } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  assert.equal(evidence.cleanup, 'confirmed');
  const id = n => n.toString(16).padStart(32, '0');
  assert.deepEqual(labCalls(io), [
    group('split', 'cnv-lab-c1', 'cnv-lab-c2'),
    group('quiet', 'cnv-lab-c4', 'cnv-lab-c1,cnv-lab-c2,cnv-lab-c3'),
    group('hold-target', 'cnv-lab-c2', 'cnv-lab-c1,cnv-lab-c3,cnv-lab-c4'),
    group('depose-actor', 'cnv-lab-c1', 'cnv-lab-c3,cnv-lab-c4'),
    ['fault-heal', id(3)],
    group('depose-interim', 'cnv-lab-c3', 'cnv-lab-c1,cnv-lab-c2,cnv-lab-c4'),
    ['fault-heal', id(1)],
    ['fault-heal', id(4)],
    group('depose-target', 'cnv-lab-c2', 'cnv-lab-c1,cnv-lab-c3,cnv-lab-c4'),
    ['fault-heal', id(6)],
    ['fault-heal', id(5)],
    ['fault-heal', id(2)],
  ]);
  assert.deepEqual(evidence.result.leaders.map(entry => [entry.guest, entry.term]),
    [['cnv-lab-c1', 3], ['cnv-lab-c3', 4], ['cnv-lab-c2', 5], ['cnv-lab-c1', 6]]);
  assert.ok(evidence.result.suppressed.dropped_append_after_write > 0);
  assert.ok(evidence.result.reverse.suffix_replies_in_split > 0);
  assert.ok(evidence.result.reverse.permitted_by_type['response:Append'] > 0);
  assert.ok(evidence.result.reverse.permitted_by_type['keepalive:Keepalive'] > 0);
  assert.ok(evidence.result.resumed.suffix_replies_after_heal > 0);
  assert.deepEqual(evidence.writes.map(entry => [entry.phase, entry.status]), [['split', 'created'], ['regain', 'created']]);
  assert.ok(evidence.phases.split.progress.after['cnv-lab-c2'] < evidence.phases.split.progress.after['cnv-lab-c3']);
  assert.match(evidence.result.notes.join(' '), /No operator write was made under cnv-lab-c2/);
  assert.match(evidence.result.notes.join(' '), /kept running on cnv-lab-h1; nothing was replaced/);
  assert.equal(evidence.original.execution, original);
  assert.ok(evidence.raft_events['cnv-lab-c2'].events.length);
  assert.ok(evidence.clocks['cnv-lab-c1'].after && evidence.clocks['cnv-lab-c2'].after);
  assert.ok(Object.values(evidence.groups).every(record => record.run_log.status === '0'));
  // Only c1 writes, and only through its own guest verb.
  assert.ok(io.calls.filter(call => call[2] === 'write').every(call => call[1] === 'cnv-lab-c1'));
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
});

test('phase1 proof 5 grades refused cuts, unobserved or unsteered transitions and missing writes as inconclusive and heals every group', async () => {
  for (const [scenario, pattern] of [
    [{ refuse: 'split' }, /split was not confirmed active|Fault group split ended/],
    [{ noElection: true }, /did not agree on cnv-lab-c3 as leader/],
    [{ wrongLeader: true }, /did not agree on cnv-lab-c3 as leader/],
    [{ writeRefused: true }, /split write through cnv-lab-c1 was not confirmed created/],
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
  assert.match(unsteered.evidence.result.notes.join(' '), /Unsteered leaders observed: cnv-lab-c4@4/);
  const restarted = await run({}, { restart: 'cnv-lab-c1' });
  assert.equal(restarted.evidence.status, 'inconclusive');
  assert.match(restarted.evidence.result.missing.join(' '), /cnv-lab-c1: daemon restarted/);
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
  const reversed = reassess(copy => copy.raft_events['cnv-lab-c2'].events.push({ message: proof5Messages.dropped,
    local: node(2), peer: node(1), cut: splitId, frame_type: 'Append', frame_class: null, monotonic_us: copy.raft_events['cnv-lab-c2'].events[0].monotonic_us }));
  assert.equal(reversed.verdict, 'failed');
  assert.match(reversed.failures.join(' '), /wrong direction/);
  const request = reassess(copy => {
    const event = copy.raft_events['cnv-lab-c1'].events.find(entry => entry.message === proof5Messages.permitted && entry.peer === node(2));
    copy.raft_events['cnv-lab-c1'].events.push({ ...event, frame_class: 'request', frame_type: 'Vote' });
  });
  assert.equal(request.verdict, 'failed');
  assert.match(request.failures.join(' '), /cnv-lab-c1 sent a Vote request to cnv-lab-c2 under cut/);
  for (const [change, pattern] of [
    [copy => { copy.raft_events['cnv-lab-c1'].events = copy.raft_events['cnv-lab-c1'].events.filter(e => e.message !== proof5Messages.dropped); }, /no dropped Append/],
    [copy => { copy.raft_events['cnv-lab-c2'].events = copy.raft_events['cnv-lab-c2'].events.filter(e => e.message !== proof5Messages.suffix); }, /no accepted AppendEntries suffix reply from cnv-lab-c1/],
    [copy => { copy.raft_events['cnv-lab-c1'].events = copy.raft_events['cnv-lab-c1'].events.filter(e => e.message !== proof5Messages.permitted); }, /no permitted Append response/],
    [copy => { copy.raft_events['cnv-lab-c1'].events = copy.raft_events['cnv-lab-c1'].events.filter(e => e.message !== proof5Messages.suffix); }, /after the split healed/],
    [copy => { copy.raft_events['cnv-lab-c3'].truncated = true; }, /truncated/],
    [copy => { copy.raft_events['cnv-lab-c4'] = { error: 'Guest transfer or verification failed.' }; }, /cnv-lab-c4: no Raft fault events/],
    [copy => { copy.clocks['cnv-lab-c2'].after = undefined; }, /cnv-lab-c2: clock calibration/],
    [copy => { delete copy.receipts['cnv-lab-c3']; }, /cnv-lab-c3: no heartbeat receipts/],
    [copy => { copy.groups.split.run_log.peer_to_actor_passing_requests = 'Vote'; }, /exact peer_to_actor_passing_requests/],
    [copy => { copy.groups.split.run_log.from = 'cnv-lab-c3'; }, /requested one-way Raft cut/],
    [copy => { delete copy.groups.split.heal; }, /not healed by its ID/],
    [copy => { copy.leaders.splice(2, 1); }, /leader sequence/],
    [copy => { delete copy.phases.reverse; }, /Phase reverse/],
    [copy => { copy.identities.after['cnv-lab-h2'].supervisor.invocation = '7'.repeat(32); }, /cnv-lab-h2: supervisor restarted/],
    [copy => { delete copy.supervisor['cnv-lab-h1'][original]; }, /No supervisor records for execution/],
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
    const event = copy.raft_events['cnv-lab-c1'].events.find(entry => entry.message === proof5Messages.dropped && entry.peer === node(2));
    copy.raft_events['cnv-lab-c1'].events.push({ ...event, frame_type: 'RenewalRound' });
  });
  assert.equal(renewal.verdict, 'passed');
  assert.match(renewal.notes.join(' '), /also dropped RenewalRound, which the run.log request list does not name/);
  const backwards = reassess(copy => { copy.leaders[2].term = 2; });
  assert.equal(backwards.verdict, 'failed');
});

test('phase1 proof 5 checks hosts keep no replaced workload with exact supervisor and receipt records', async () => {
  const clean = await run({}, { stopAt: 40, replaceAt: 60 });
  assert.equal(clean.evidence.status, 'passed', JSON.stringify(clean.evidence.result, null, 2));
  assert.deepEqual(clean.evidence.result.workload.executions,
    [{ execution: original, host: 'cnv-lab-h1' }, { execution: replacementId, host: 'cnv-lab-h2' }]);
  assert.ok(clean.evidence.supervisor['cnv-lab-h1'][original].some(row => row.stopped_ns));
  assert.ok(clean.evidence.supervisor['cnv-lab-h2'][replacementId].some(row => row.deadline_ns));
  const kept = await run({}, { stopAt: 40, replaceAt: 60, keepOriginal: true });
  assert.equal(kept.evidence.status, 'failed');
  assert.match(kept.evidence.result.failures.join(' '), /running together|kept running .* after|still running after it was replaced/);
  const unrecorded = await run({}, { stopAt: 40, replaceAt: 60, noStopRecord: true });
  assert.equal(unrecorded.evidence.status, 'inconclusive');
  assert.match(unrecorded.evidence.result.missing.join(' '), /recorded no stop of replaced execution/);
  const lapsed = await run({}, { stopAt: 40 });
  assert.equal(lapsed.evidence.status, 'passed');
  assert.match(lapsed.evidence.result.notes.join(' '), /stopped without a replacement/);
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
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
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
  *) exit 9 ;;
esac
`);
  const script = readFileSync(fileURLToPath(new URL('./proof5-guest.sh', import.meta.url)), 'utf8')
    .replaceAll('$EUID != 0', '1 == 0')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc|tmp)\//g, match => '$LAB_GUEST' + match);
  const owner = slot => writeFileSync(join(guest, 'opt/canaveral-lab-managed/owner'),
    JSON.stringify({ build_sha256: pin, guest: 'cnv-lab-' + slot, address: '192.168.104.2' }));
  const call = (slot, operation, args = [], env = {}) => {
    owner(env.OWNER ?? slot);
    return spawnSync('/bin/bash', ['-c', script, 'proof5-guest', pin, 'cnv-lab-' + slot,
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
  assert.match(call('c2', 'write', [id], { LAB_CLI: 'created' }).stderr, /operator session is on cnv-lab-c1 only/);
  assert.match(call('c1', 'write', ['x'], { LAB_CLI: 'created' }).stderr, /invalid marker organisation ID/);
});

test('phase1 proof 5 entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'proof5-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./proof5.mjs', import.meta.url));
  const args = ['--receipt=r.json', `--workload=${workload}`, join(root, 'run')];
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
