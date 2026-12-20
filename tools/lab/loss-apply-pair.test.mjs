// Offline tests for applying a lab loss timing profile to the two-voter
// phase1 pair. None starts Lima or a guest: a simulated pair stands in for
// c1, c2, h1 and h2. Bounds, clocks and grant counts below are test inputs,
// not measurements.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { applyLossTiming } from './loss-apply.mjs';
import { applyPairTiming, main, pairDeployment, pairExitCodes, termJustification } from './loss-apply-pair.mjs';
import { boundRules, measurementKind, measurementSetReference, parseLossTimingProfile, timingSummary } from './loss-timing.mjs';

const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const installation = '30000000-0000-0000-0000-000000000001';
const e1 = '40000000-0000-0000-0000-000000000001';
const e2 = '40000000-0000-0000-0000-000000000002';
const e3 = '40000000-0000-0000-0000-000000000003';
const workload1 = '50000000-0000-0000-0000-000000000001';
const workload2 = '50000000-0000-0000-0000-000000000002';
const pin = 'a'.repeat(64);
const commit = 'b'.repeat(40);
const limits = { poll_ms: 1000, stable_polls: 3, ready_ms: 20_000, recovery_ms: 30_000, lease_margin_ms: 15_000,
  lease_wait_ms: 10_000, confirm_ms: 10_000, journal_window_s: 300 };
const voters = ['cnv-lab-c1', 'cnv-lab-c2'];
const revision = { term: 2, index: 9, leader: node(1) };

function receipt({ count = 2, labControls = { raftCuts: false, lossTimingProfile: true }, roster, renewalPins, ...options } = {}) {
  const names = [...Array.from({ length: count }, (_, i) => `cnv-lab-c${i + 1}`), 'cnv-lab-h1', 'cnv-lab-h2'];
  const endpoints = [...Array.from({ length: count }, (_, i) => i + 1), 5, 6];
  return {
    status: 'deployed', build_sha256: pin, commit, installation_id: installation, voters: count,
    ...(labControls !== null && { lab_controls: labControls }),
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true, ...options },
    roster: roster === undefined ? { membership: { voterSets: [Array.from({ length: count }, (_, i) => node(i + 1))] } } : roster,
    renewal_pins: renewalPins === undefined ? { revision, voters: Array.from({ length: count }, (_, i) =>
      ({ guest: `cnv-lab-c${i + 1}`, node_id: node(i + 1), membership_changed: false, revision })) } : renewalPins,
    guests: names.map((guest, i) => ({
      guest, expected_role: i < count ? 'control' : 'host', node_id: node(endpoints[i]), boot_id: boot(endpoints[i]),
      management_ipv4: `192.168.104.${endpoints[i] + 1}`, mesh: { endpoint: `198.18.124.${endpoints[i]}` },
    })),
  };
}

const bounds = {
  slowHostPpm: 999_000, fastControllerPpm: 1_001_000, stopHostNs: 2_000_000_000, lostHostNs: 100_000_000,
  initiationRealNs: 500_000_000, controllerErrorNs: 100_000_000,
};
const mesh = { slowSurvivorPpm: 999_000, fastObserverPpm: 1_001_000, survivorClockLossNs: 60_000_000, observerErrorNs: 90_000_000 };
const measured = {
  slowHostPpm: '999500', fastControllerPpm: '1000500', stopHostNs: '1500000000', lostHostNs: '50000000',
  initiationRealNs: '400000000', controllerErrorNs: '80000000', slowSurvivorPpm: '999500', fastObserverPpm: '1000500',
  survivorClockLossNs: '50000000', observerErrorNs: '80000000',
};
const measurement = (bound, n) => Buffer.from(JSON.stringify({
  kind: measurementKind, schema: 1, provenance: 'measured-lab', installation_id: installation, build_sha256: pin,
  commit, bound, subject: { node_id: node(n), boot_id: boot(n) }, conservative_value: measured[bound], samples: 40,
  method: 'Boot clock against Mac monotonic brackets.',
}));
function measurements({ skip = [] } = {}) {
  const list = [];
  for (const [bound, rule] of Object.entries(boundRules)) {
    const subjects = rule.subjects === 'host' ? [5, 6] : rule.subjects === 'voters' ? [1, 2] : [1, 2, 5, 6];
    for (const n of subjects) if (!skip.includes(`${bound} ${n}`)) list.push(measurement(bound, n));
  }
  return list;
}
const reference = list => measurementSetReference(list.map(bytes => ({ sha256: sha(bytes) })));
const profile = ({ list = measurements(), version = 2, executions = { [e1]: bounds, [e2]: bounds }, ...fields } = {}) =>
  Buffer.from(JSON.stringify({ version, provenance: 'measured-lab', evidence: `lab run 7 ${reference(list)}`,
    executions, meshDrain: mesh, ...fields }));
const expected = timingSummary(parseLossTimingProfile(profile()));
const loadedProfile = { state: 'loaded', version: '2', digest: `sha256:${expected.sha256}` };

// A simulated healthy pair: c1 leads in term 4, e1 runs on h1 and e2 on h2.
// The clock moves only in sleep and restart. While both voters are up and a
// leader is known, each sleep grants every execution, renewing its lease on
// the host's boot clock. A restarted voter is down for down_ms: the other
// voter then has no quorum, reports no leader and nothing is granted. The
// leader's restart elects c2 in the next term; once both voters loaded the
// profile and a leader holds, the leader commits it.
function pair(scenario = {}) {
  const calls = [];
  const leaseMs = scenario.leaseMs ?? 90_000;
  const sim = {
    leader: node(1), term: 4, clock: 0,
    committed: scenario.committed === undefined ? { status: 'absent' } : scenario.committed,
    pins: Object.fromEntries(voters.map(guest => [guest, { status: 'none' }])),
    voters: Object.fromEntries(voters.map((guest, i) => [guest, {
      node: node(i + 1), file: scenario.files?.[guest] ?? 'absent', invocation: `${i + 1}`.repeat(32), downUntil: -1,
      loaded: scenario.loaded?.[guest] ?? { state: 'absent' },
    }])),
    grants: { 'cnv-lab-c1': { [e1]: 12, [e2]: 3 }, 'cnv-lab-c2': { [e1]: 0, [e2]: 0 } },
    deadlines: { [e1]: [String((1_000_000 - 2000 + leaseMs) * 1e6)], [e2]: [String((1_000_000 - 2000 + leaseMs) * 1e6)] },
    scopes: { 'cnv-lab-h1': [e1], 'cnv-lab-h2': [e2] },
    stops: [], supervisorPid: { 'cnv-lab-h1': '700', 'cnv-lab-h2': '800' }, extraRenewal: null,
  };
  const hostNs = () => BigInt(1_000_000 + sim.clock) * 1_000_000n;
  const down = guest => sim.clock < sim.voters[guest].downUntil;
  const quorum = () => voters.every(guest => !down(guest)) && sim.leader !== null;
  const leaderGuest = () => voters.find(guest => sim.voters[guest].node === sim.leader);
  const settle = () => {
    if (sim.leader === null && voters.every(guest => !down(guest))) {
      sim.term += 1;
      sim.leader = scenario.elect ?? node(2);
    }
    if (quorum() && !scenario.neverCommit && voters.every(guest => sim.voters[guest].loaded.state === 'loaded') &&
      sim.committed.status === 'absent') {
      sim.committed = { ...expected };
    }
  };
  const peers = Array.from({ length: 3 }, () => ({ directPathVerified: true }));
  return {
    calls, sim,
    async deploy(slot, operation) {
      assert.equal(operation, 'status');
      calls.push(['status', slot.guest]);
      settle();
      if (slot.role === 'control' && down(slot.guest)) return { service_state: 'activating' };
      const state = { service_state: 'active', boot_id: slot.boot_id, daemonRunning: true, mesh: { gate: 'open', peers } };
      if (slot.role === 'control') {
        Object.assign(state, {
          storePresent: true, raftRunning: true,
          raftLeader: quorum() ? { status: 'known', nodeId: sim.leader, term: sim.term } : { status: 'unknown', reason: 'quorum_unavailable' },
          bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
          renewalRosterPin: { revision: { ...revision }, membershipChanged: false },
          lossTiming: sim.committed,
          ...(!scenario.noPins && { lossPins: sim.pins[slot.guest] }),
        });
      } else {
        Object.assign(state, { storePresent: false, raftRunning: false, memberRunning: true });
      }
      scenario.onStatus?.(sim, slot, state);
      return state;
    },
    async observe(slot) {
      calls.push(['observe', slot.guest]);
      const host = slot.role === 'host';
      const grants = sim.grants[slot.guest];
      return {
        guest: slot.guest, role: host ? 'host' : 'voter', boot_id: slot.boot_id,
        identity: { installation_id: installation, node_id: slot.node_id },
        unit: { active: 'active', managed_fragment: true, drop_ins: false, managed_executable: true,
          profile_configured: { process_environment: false, manager_environment: false, config_field: false } },
        renewals: host ? null : [
          ...(grants[e1] ? [{ execution: e1, node: node(5), host_boot: boot(5), workload: workload1, grants: grants[e1] }] : []),
          ...(grants[e2] ? [{ execution: e2, node: node(6), host_boot: boot(6), workload: workload2, grants: grants[e2] }] : []),
          ...(sim.extraRenewal && slot.guest === 'cnv-lab-c1' ? [sim.extraRenewal] : []),
        ],
        conditions: host ? null : [],
        executions: !host ? null : sim.scopes[slot.guest].map(execution => ({ execution, deadline: true,
          stopped: sim.stops.includes(execution) })),
      };
    },
    async build(slot) {
      calls.push(['build', slot.guest]);
      const control = slot.role === 'control';
      const row = { build_sha256: pin, address: slot.management_ipv4, boot_id: slot.boot_id, active: true,
        identity: { installation_id: installation, node_id: slot.node_id }, replicated: control, pending: false,
        replacing_build: false, lab_settings: { lab_raft_cuts: false, lab_loss_timing_profile: control }, lab_guest: control };
      scenario.onBuild?.(sim, slot, row);
      return row;
    },
    async guest(slot, operation, since) {
      calls.push([operation, slot.guest]);
      assert.equal(slot.role, 'host');
      if (operation === 'host') {
        const stamp = { boot: slot.boot_id, boottime_ns: String(hostNs()), realtime_ns: String(BigInt(1_800_000_000_000 + sim.clock) * 1_000_000n) };
        return { scopes: sim.scopes[slot.guest].map(execution => ({ execution, populated: true })),
          placement: { host: slot.node_id, roster_loaded: true }, supervisor: { state: 'active', pid: sim.supervisorPid[slot.guest] },
          before: stamp, after: stamp };
      }
      assert.equal(operation, 'supervisor');
      assert.match(since, /^[0-9]{10}$/);
      return sim.scopes[slot.guest].flatMap(execution => [
        ...sim.deadlines[execution].map(deadline_ns => ({ event: 'deadline', execution, boot: slot.boot_id, deadline_ns })),
        ...(sim.stops.includes(execution) ? [{ event: 'stop', execution, boot: slot.boot_id, stopped_ns: String(hostNs()) }] : []),
      ]);
    },
    async inspect({ slot, version, profileSha }) {
      calls.push(['inspect', slot.guest]);
      assert.equal(version, 2);
      assert.equal(profileSha, expected.sha256);
      const voter = sim.voters[slot.guest];
      return { guest: slot.guest, invocation: voter.invocation, directory: voter.file === 'absent' ? 'absent' : 'trusted',
        file: voter.file, loaded: voter.loaded };
    },
    async place({ slot, envelopeSha }, envelope) {
      calls.push(['place', slot.guest]);
      assert.equal(sha(envelope), envelopeSha);
      const voter = sim.voters[slot.guest];
      const previous = voter.file;
      voter.file = 'current';
      return { placed: true, previous };
    },
    async restart({ slot, version, profileSha }, invocation) {
      calls.push(['restart', slot.guest]);
      const voter = sim.voters[slot.guest];
      assert.equal(invocation, voter.invocation);
      assert.equal(voter.file, 'current');
      if (scenario.restartFails === slot.guest) throw new Error('Guest transfer or verification failed.');
      voter.invocation = voter.invocation.replace(/^./, 'f');
      voter.loaded = { state: 'loaded', version: String(version), digest: `sha256:${profileSha}` };
      sim.clock += 2000;
      voter.downUntil = sim.clock + (scenario.downMs?.[slot.guest] ?? 3000);
      if (voter.node === sim.leader) sim.leader = null;
      scenario.afterRestart?.(sim, slot.guest);
      return { restarted: true, invocation: voter.invocation, loaded: voter.loaded };
    },
    async sleep(ms) {
      sim.clock += ms;
      settle();
      if (quorum() && !scenario.noGrants?.(sim)) {
        const leader = leaderGuest();
        for (const execution of [e1, e2]) {
          sim.grants[leader][execution] += 1;
          sim.deadlines[execution] = [...sim.deadlines[execution].slice(-4), String(hostNs() + BigInt(leaseMs) * 1_000_000n)];
        }
      }
      scenario.onSleep?.(sim);
    },
    now: () => sim.clock,
  };
}

const input = fields => ({ receipt: receipt(), profileBytes: profile(), version: 2, measurementBytes: measurements(), ...fields });
const changes = io => io.calls.filter(([verb]) => verb === 'place' || verb === 'restart');

test('phase1 pair apply restarts the follower then the leader inside the live lease and confirms both voters', async () => {
  const io = pair();
  const result = await applyPairTiming(input(), io, limits);
  assert.equal(result.status, 'applied', result.error);
  assert.equal(result.applied, true);
  assert.equal(result.changed, true);
  assert.equal(result.topology, 'two-voter-pair');
  assert.deepEqual(result.order, ['cnv-lab-c2', 'cnv-lab-c1']);
  assert.deepEqual(result.live, { 'cnv-lab-h1': [e1], 'cnv-lab-h2': [e2] });
  assert.deepEqual(changes(io), [['place', 'cnv-lab-c2'], ['restart', 'cnv-lab-c2'], ['place', 'cnv-lab-c1'],
    ['restart', 'cnv-lab-c1']]);
  // The builds, the plan, the hosts' leases and both voters' grants are read before the first change.
  const firstChange = io.calls.findIndex(([verb]) => verb === 'place');
  for (const verb of ['build', 'observe', 'host', 'supervisor', 'inspect']) {
    assert.ok(io.calls.slice(0, firstChange).some(([seen]) => seen === verb), verb);
  }
  const [follower, leader] = result.steps;
  assert.equal(follower.leader, false);
  assert.equal(follower.term_change, null);
  assert.deepEqual(follower.leader_after, { nodeId: node(1), term: 4 });
  assert.equal(leader.leader, true);
  assert.deepEqual(leader.term_change, { from: 4, to: 5, justification: termJustification.leader });
  assert.deepEqual(result.leader.after, { nodeId: node(2), term: 5 });
  for (const step of result.steps) {
    assert.equal(step.ready, true);
    assert.ok(step.lease_ms >= limits.recovery_ms + limits.lease_margin_ms, String(step.lease_ms));
    assert.ok(step.recovered_ms <= limits.recovery_ms, String(step.recovered_ms));
    assert.ok(step.grants_resumed[e1] > 0 && step.grants_resumed[e2] > 0);
  }
  for (const summary of Object.values(result.confirmed)) assert.deepEqual(summary, expected);
  assert.deepEqual(result.loss_pins, { 'cnv-lab-c1': { status: 'none' }, 'cnv-lab-c2': { status: 'none' } });
  // Only the lab file and the managed daemon change: no fault, no database write, no leadership request.
  assert.deepEqual([...new Set(io.calls.map(([verb]) => verb))].sort(),
    ['build', 'host', 'inspect', 'observe', 'place', 'restart', 'status', 'supervisor']);
  assert.doesNotMatch(JSON.stringify(result), /lab run 7/);
});

test('phase1 pair apply accepts a higher term after a follower restart only with its recorded justification', async () => {
  // c2 times out while down and wins term 5; c1 then restarts as a follower.
  const io = pair({ afterRestart: (sim, guest) => { if (guest === 'cnv-lab-c2') { sim.leader = null; sim.term = 4; } },
    elect: node(2) });
  const result = await applyPairTiming(input(), io, limits);
  assert.equal(result.status, 'applied', result.error);
  assert.deepEqual(result.steps[0].term_change, { from: 4, to: 5, justification: termJustification.follower });
  // c1 is no longer the leader when its turn comes, so it restarts as a follower and the term holds.
  assert.equal(result.steps[1].leader, false);
  assert.equal(result.steps[1].term_change, null);
  assert.deepEqual(result.leader.after, { nodeId: node(2), term: 5 });

  // The default apply never accepts that: it refuses two voters, and with three a follower's election is fatal.
  const refused = pair();
  await assert.rejects(applyLossTiming(input(), refused, limits), /at least three.*apply-pair-timing/);
  assert.deepEqual(changes(refused), []);
});

test('phase1 pair apply refuses before any change', async () => {
  const pinned = { status: 'pinned', count: 1, oldest: [{ index: 31, nodeId: node(5), incarnation: 1 }] };
  const refusals = [
    [{ receipt: receipt({ count: 3 }) }, {}, /only to the disposable two-voter pair.*3 voters/],
    [{ receipt: receipt({ count: 4 }) }, {}, /only to the disposable two-voter pair/],
    [{ receipt: receipt({ protectedHostFailover: false }) }, {}, /protected host failover/],
    [{ receipt: receipt({ ordinaryRenewal: false }) }, {}, /ordinary renewal/],
    [{ receipt: receipt({ labLossTiming: false }) }, {}, /--lab-loss-timing/],
    [{ receipt: receipt({ labControls: null }) }, {}, /lab_controls/],
    [{ receipt: receipt({ labControls: { raftCuts: false, lossTimingProfile: false } }) }, {}, /lab_controls/],
    [{ receipt: receipt({ roster: { membership: { voterSets: [[node(1), node(2)], [node(1)]] } } }) }, {}, /roster/],
    [{ receipt: receipt({ renewalPins: null }) }, {}, /renewal roster pins/],
    [{ profileBytes: profile({ meshDrain: undefined }) }, {}, /meshDrain bounds/],
    [{ profileBytes: profile({ provenance: 'measured-native' }) }, {}, /measured-native/],
    [{ measurementBytes: [] }, {}, /measurement receipts/],
    [{}, { onBuild: (sim, slot, row) => { if (slot.guest === 'cnv-lab-h2') row.replacing_build = true; } }, /cnv-lab-h2 does not run the receipt's build/],
    [{}, { onBuild: (sim, slot, row) => { if (slot.guest === 'cnv-lab-c1') row.build_sha256 = 'c'.repeat(64); } }, /cnv-lab-c1 does not run the receipt's build/],
    [{}, { onBuild: (sim, slot, row) => { if (slot.guest === 'cnv-lab-c2') row.lab_settings.lab_raft_cuts = true; } }, /lab control settings differ/],
    [{}, { noPins: true }, /not ready within the bound.*lossPins report/],
    [{}, { onStatus: (sim, slot, state) => { if (slot.guest === 'cnv-lab-c2') state.lossPins = pinned; } }, /cnv-lab-c2 holds 1 unresolved loss pin/],
    [{}, { onStatus: (sim, slot, state) => { if (slot.guest === 'cnv-lab-c1') state.lossPins = { status: 'none', count: 0 }; } }, /invalid lossPins/],
    [{}, { onStatus: (sim, slot, state) => { if (slot.role === 'control') state.renewalRosterPin.revision.index = 10; } }, /not the receipt's settled revision/],
    [{}, { onStatus: (sim, slot, state) => { if (slot.role === 'control' && sim.clock > 0) state.raftLeader.term = 5; } }, /leader changed/],
    [{}, { committed: { ...expected, sha256: 'd'.repeat(64) } }, /different profile with version 2/],
    [{}, { leaseMs: 40_000 }, /earliest live lease runs out in \d+ s, less than the 45 s/],
    [{}, { onSleep: sim => { sim.stops = [e2]; } }, /Before applying: cnv-lab-h2 recorded a stop of execution/],
    [{}, { onSleep: sim => { sim.scopes['cnv-lab-h1'] = [e1, e3]; } }, /cnv-lab-h1 runs .* not exactly its live execution/],
    [{}, { onSleep: sim => { if (sim.clock >= 4000) sim.supervisorPid['cnv-lab-h2'] = '801'; } }, /VM supervisor restarted/],
  ];
  for (const [fields, scenario, message] of refusals) {
    const io = pair(scenario);
    await assert.rejects(applyPairTiming(input(fields), io, limits), message, String(message));
    assert.deepEqual(changes(io), [], String(message));
  }

  // Both protected hosts must run a covered execution: one idle host refuses.
  const idle = pair();
  idle.sim.scopes['cnv-lab-h2'] = [];
  const one = measurements({ skip: ['slowHostPpm 6', 'stopHostNs 6', 'lostHostNs 6', 'initiationRealNs 6'] });
  await assert.rejects(applyPairTiming(input({ measurementBytes: one,
    profileBytes: profile({ list: one, executions: { [e1]: bounds } }) }), idle, limits), /cnv-lab-h2 runs no live protected execution/);
  assert.deepEqual(changes(idle), []);

  // Missing real evidence changes nothing and exits 3.
  const missing = pair();
  const list = measurements({ skip: ['lostHostNs 6'] });
  const result = await applyPairTiming(input({ measurementBytes: list, profileBytes: profile({ list }) }), missing, limits);
  assert.equal(result.status, 'missing_evidence');
  assert.deepEqual(result.missing, [`lostHostNs for cnv-lab-h2 (execution ${e2}).`]);
  assert.deepEqual(changes(missing), []);
  assert.equal(pairExitCodes.missing_evidence, 3);
});

// A pair whose hosts report short leases before a restart. From the first
// gated read of the named step, every lease reads leftMs until forMs passed on
// the simulated clock. The reads before the inspection, which carry no lease
// threshold, stay as they are.
function shortPair({ step = 'cnv-lab-c2', forMs = Infinity, leftMs = 40_000, ...scenario } = {}) {
  const io = pair(scenario);
  const guest = io.guest;
  let boottime;
  io.guest = async (slot, operation, since) => {
    const value = await guest(slot, operation, since);
    if (operation === 'host') {
      boottime = BigInt(value.before.boottime_ns);
      return value;
    }
    const due = io.calls.some(([verb]) => verb === 'inspect') &&
      (step === 'cnv-lab-c2' || io.sim.voters['cnv-lab-c2'].loaded.state === 'loaded' &&
        io.calls.filter(([verb]) => verb === 'inspect').length >= 4);
    if (due) io.sim.shortAt ??= io.sim.clock;
    if (io.sim.shortAt === undefined || io.sim.clock >= io.sim.shortAt + forMs) return value;
    return value.map(row => row.event === 'deadline'
      ? { ...row, deadline_ns: String(boottime + BigInt(leftMs) * 1_000_000n) } : row);
  };
  return io;
}

test('phase1 pair apply waits for a short lease to refresh and rechecks every gate before restarting', async () => {
  for (const [step, index] of [['cnv-lab-c2', 0], ['cnv-lab-c1', 1]]) {
    const io = shortPair({ step, forMs: 4000 });
    const result = await applyPairTiming(input(), io, limits);
    assert.equal(result.status, 'applied', result.error);
    assert.deepEqual(changes(io), [['place', 'cnv-lab-c2'], ['restart', 'cnv-lab-c2'], ['place', 'cnv-lab-c1'],
      ['restart', 'cnv-lab-c1']]);
    const waited = result.steps[index];
    assert.ok(waited.lease_waited_ms >= 4000 && waited.lease_waited_ms < limits.lease_wait_ms, String(waited.lease_waited_ms));
    assert.equal(result.steps[1 - index].lease_waited_ms, 0);
    assert.ok(waited.lease_ms >= limits.recovery_ms + limits.lease_margin_ms, String(waited.lease_ms));
    assert.ok(waited.recovered_ms <= limits.recovery_ms, String(waited.recovered_ms));
    // The last sample before the placement follows fresh status, build, grant and inspection reads.
    const place = io.calls.findIndex(([verb, guest]) => verb === 'place' && guest === step);
    const sample = io.calls.slice(0, place).map(([verb]) => verb).lastIndexOf('inspect');
    const before = io.calls.slice(0, sample).map(([verb]) => verb);
    const last = before.slice(before.lastIndexOf('supervisor') + 1);
    for (const verb of ['status', 'build', 'observe']) assert.ok(last.includes(verb), verb);
    assert.deepEqual(io.calls.slice(sample + 1, place).map(([verb]) => verb), ['host', 'supervisor', 'host', 'supervisor']);
  }
});

test('phase1 pair apply never restarts on a lease that stays short or has run out', async () => {
  const follower = shortPair();
  await assert.rejects(applyPairTiming(input(), follower, limits),
    /Before restarting cnv-lab-c2: the earliest live lease runs out in 40 s, less than the 45 s .* within 10 s/);
  assert.deepEqual(changes(follower), []);
  const waited = follower.sim.clock - follower.sim.shortAt;
  assert.ok(waited >= limits.lease_wait_ms && waited < limits.lease_wait_ms + 4000, String(waited));

  const leader = shortPair({ step: 'cnv-lab-c1' });
  const result = await applyPairTiming(input(), leader, limits);
  assert.equal(result.status, 'aborted');
  assert.match(result.error, /Before restarting cnv-lab-c1: the earliest live lease runs out in 40 s/);
  assert.deepEqual(changes(leader), [['place', 'cnv-lab-c2'], ['restart', 'cnv-lab-c2']]);

  // A lapsed lease is not waited for, and a limit that is missing allows no wait.
  const lapsed = shortPair({ leftMs: 0 });
  await assert.rejects(applyPairTiming(input(), lapsed, limits), /has run out/);
  assert.equal(lapsed.sim.clock, lapsed.sim.shortAt);
  const unbounded = shortPair();
  await assert.rejects(applyPairTiming(input(), unbounded, { ...limits, lease_wait_ms: undefined }), /earliest live lease/);
  assert.equal(unbounded.sim.clock, unbounded.sim.shortAt);
  assert.deepEqual([...changes(lapsed), ...changes(unbounded)], []);
});

test('phase1 pair apply stops a lease wait when a gate fails or the state changes', async () => {
  const during = sim => sim.shortAt !== undefined && sim.clock > sim.shortAt;
  const onStatus = change => ({ onStatus: (sim, slot, state) => { if (during(sim) && slot.role === 'control') change(state, slot); } });
  const onBuild = change => ({ onBuild: (sim, slot, row) => { if (during(sim) && slot.role === 'control') change(row); } });
  const onSleep = change => ({ onSleep: sim => { if (during(sim)) change(sim); } });
  const cases = [
    [onStatus(state => { state.raftLeader.term = 9; }), /the leader changed to .* in term 9/],
    [onStatus(state => { state.lossPins = { status: 'pinned', count: 1, oldest: [] }; }), /holds 1 unresolved loss pin/],
    [onStatus(state => { state.renewalRosterPin.revision.index = 10; }), /renewal pin changed/],
    [onStatus(state => { state.raftRunning = false; }), /not ready within the bound.*running Raft store/],
    [onStatus(state => { state.lossTiming = { ...expected, sha256: 'd'.repeat(64) }; }), /committed loss timing changed/],
    [onBuild(row => { row.build_sha256 = 'c'.repeat(64); }), /does not run the receipt's build/],
    [onBuild(row => { row.lab_settings.lab_raft_cuts = true; }), /lab control settings differ/],
    [onSleep(sim => { sim.extraRenewal = { execution: e3, node: node(6), host_boot: boot(6), workload: workload2, grants: 1 }; }),
      /granted renewal to an execution that did not hold one before/],
    [onSleep(sim => { sim.supervisorPid['cnv-lab-h2'] = '801'; }), /VM supervisor restarted/],
    [onSleep(sim => { sim.stops = [e2]; }), /recorded a stop of execution/],
    [onSleep(sim => { sim.scopes['cnv-lab-h1'] = [e1, e3]; }), /not exactly its live execution/],
    [onSleep(sim => { sim.voters['cnv-lab-c2'].invocation = 'e'.repeat(32); }), /daemon or its lab file changed/],
    [onSleep(sim => { sim.voters['cnv-lab-c2'].file = 'stale'; }), /daemon or its lab file changed/],
  ];
  for (const [scenario, message] of cases) {
    // The leases would refresh in time, so only the changed state refuses.
    const io = shortPair({ forMs: 4000, ...scenario });
    await assert.rejects(applyPairTiming(input(), io, limits), message, String(message));
    assert.deepEqual(changes(io), [], String(message));
  }
});

test('phase1 pair apply aborts when recovery outlasts its bound, a pin appears, grants stop or the executions change', async () => {
  const cases = [
    [{ downMs: { 'cnv-lab-c2': 1e9 } }, /After restarting cnv-lab-c2: not ready within the bound.*cnv-lab-c2: active service/, 2],
    [{ afterRestart: (sim, guest) => { if (guest === 'cnv-lab-c2') sim.pins['cnv-lab-c1'] = { status: 'pinned', count: 2, oldest: [] }; } },
      /After restarting cnv-lab-c2: cnv-lab-c1 holds 2 unresolved loss pin/, 2],
    [{ noGrants: sim => sim.voters['cnv-lab-c2'].loaded.state === 'loaded' },
      /After restarting cnv-lab-c2: ordinary grants did not resume for .* within the bound/, 2],
    [{ afterRestart: (sim, guest) => { if (guest === 'cnv-lab-c2') sim.extraRenewal = { execution: e3, node: node(6), host_boot: boot(6), workload: workload2, grants: 1 }; } },
      /granted renewal to an execution that did not hold one before: .*000003/, 2],
    [{ afterRestart: (sim, guest) => { if (guest === 'cnv-lab-c2') sim.scopes['cnv-lab-h2'] = [e2, e3]; } },
      /cnv-lab-h2 runs .* not exactly its live execution/, 2],
    [{ afterRestart: (sim, guest) => { if (guest === 'cnv-lab-c2') sim.term = 3; } }, /After restarting cnv-lab-c2: the leader changed to .* in term 3/, 2],
    [{ afterRestart: (sim, guest) => { if (guest === 'cnv-lab-c2') sim.leader = node(2); } }, /the leader changed to .*2 in term 4/, 2],
    [{ restartFails: 'cnv-lab-c1' }, /Guest transfer/, 4],
  ];
  for (const [scenario, message, made] of cases) {
    const io = pair(scenario);
    const result = await applyPairTiming(input(), io, limits);
    assert.equal(result.status, 'aborted', String(message));
    assert.match(result.error, message);
    assert.equal(changes(io).length, made, String(message));
    assert.match(result.recovery, /Rerun the same apply-pair/);
  }

  // A term change after the pair is back and grants resumed is not justified by any restart.
  let resumed = 0;
  const late = pair({ onSleep: sim => {
    if (sim.voters['cnv-lab-c2'].loaded.state === 'loaded' && sim.term === 4 && ++resumed === 8) sim.term = 6;
  } });
  const moved = await applyPairTiming(input(), late, limits);
  assert.equal(moved.status, 'aborted');
  assert.match(moved.error, /After restarting cnv-lab-c2: the leader changed to .* in term 6/);

  // Unconfirmed when the leader never commits the profile both voters loaded.
  const silent = pair({ neverCommit: true });
  const unconfirmed = await applyPairTiming(input(), silent, limits);
  assert.equal(unconfirmed.status, 'unconfirmed');
  assert.deepEqual(unconfirmed.observed['cnv-lab-c1'], { status: 'absent' });
});

test('phase1 pair apply is idempotent and continues a partial application', async () => {
  const done = pair({ committed: { ...expected } });
  const again = await applyPairTiming(input(), done, limits);
  assert.equal(again.status, 'applied');
  assert.equal(again.changed, false);
  assert.deepEqual(changes(done), []);
  assert.deepEqual(again.loss_pins, { 'cnv-lab-c1': { status: 'none' }, 'cnv-lab-c2': { status: 'none' } });

  // c2 holds and loaded the profile from an earlier run: only c1 restarts.
  const partial = pair({ files: { 'cnv-lab-c2': 'current' }, loaded: { 'cnv-lab-c2': loadedProfile } });
  const continued = await applyPairTiming(input(), partial, limits);
  assert.equal(continued.status, 'applied', continued.error);
  assert.deepEqual(changes(partial), [['place', 'cnv-lab-c1'], ['restart', 'cnv-lab-c1']]);
  assert.deepEqual(continued.steps[0], { guest: 'cnv-lab-c2', placed: false, restarted: false, ready: true });
});

test('phase1 pair apply checks the pair receipt exactly', () => {
  const deployment = pairDeployment(receipt());
  assert.equal(deployment.voters, 2);
  assert.deepEqual(deployment.labControls, { raftCuts: false, lossTimingProfile: true });
  assert.deepEqual(deployment.revision, revision);
  assert.equal(pairDeployment(receipt({ labControls: { raftCuts: true, lossTimingProfile: true } })).labControls.raftCuts, true);
  assert.throws(() => pairDeployment(receipt({ count: 1 })), /1 voters/);
  assert.throws(() => pairDeployment(receipt({ renewalPins: { revision, voters: [
    { guest: 'cnv-lab-c1', node_id: node(1), membership_changed: true, revision },
    { guest: 'cnv-lab-c2', node_id: node(2), membership_changed: false, revision }] } })), /renewal roster pins/);
  assert.throws(() => pairDeployment(receipt({ roster: { membership: { voterSets: [[node(1), node(3)]] } } })), /roster/);
});

test('phase1 pair apply command validates its arguments and the lab home before any guest call', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'cnv-loss-apply-pair.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const files = { receipt: join(directory, 'receipt.json'), profile: join(directory, 'profile.json') };
  writeFileSync(files.receipt, JSON.stringify(receipt()));
  writeFileSync(files.profile, profile());
  const paths = measurements().map((bytes, i) => { const path = join(directory, `m${i}.json`); writeFileSync(path, bytes); return path; });
  let output;
  assert.equal(await main(['apply-pair', files.receipt, files.profile, '2', ...paths], { io: pair(), limits,
    log: text => { output = text; } }), 0);
  assert.equal(JSON.parse(output).status, 'applied');
  assert.equal(await main(['apply-pair', files.receipt, files.profile, '2', ...paths],
    { io: pair({ downMs: { 'cnv-lab-c2': 1e9 } }), limits, log: () => {} }), 2);
  for (const args of [['apply', files.receipt, files.profile, '2', ...paths], ['apply-pair', files.receipt, files.profile, '2'],
    ['apply-pair', files.receipt, files.profile, '02', ...paths]]) {
    await assert.rejects(main(args, { io: pair(), log: () => {} }), /usage/);
  }
  const env = { CANAVERAL_LAB_HOME: join(directory, 'missing'), LIMA_INSTANCE: 'x' };
  await assert.rejects(main(['apply-pair', files.receipt, files.profile, '2', ...paths], { env, log: () => {} }),
    /Not a phase1 lab home/);
});
