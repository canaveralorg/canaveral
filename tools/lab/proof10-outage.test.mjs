// Offline tests for the phase1 proof 10 unplanned outage runner. None starts
// Lima, a guest, a fault or a VM: the lab commands and guest verbs are
// simulated on one clock.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  assessProof10Outage, controlContradiction, controlDeviation, parseProof10OutageArgs, proof10OutageClaim, proof10OutageLimits,
  proof10OutagePlan, runProof10Outage, scopeState, sleepRecords,
} from './proof10-outage.mjs';

const names = ['c1', 'h1', 'h2'].map(slot => 'cvl-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const original = '40000000-0000-0000-0000-000000000001';
const restarted = '40000000-0000-0000-0000-000000000002';
const stray = '40000000-0000-0000-0000-000000000003';
// Permits are decimal identifiers in every journal record.
const originalPermit = '7';
const permitId = '12';
const workload = '50000000-0000-0000-0000-000000000001';
const installation = '30000000-0000-0000-0000-000000000001';
const revision = { term: 1, index: 9, leader: node(1) };
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;

function receipt(options = {}, extra = {}) {
  return {
    status: 'deployed', voters: 1, build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40), installation_id: installation,
    raft_leader: { status: 'known', nodeId: node(1), term: 1 },
    roster: { membership: { voterSets: [[node(1)]] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: false, ...options },
    lab_controls: { raftCuts: false, lossTimingProfile: false },
    renewal_pins: { revision, prepared: [], voters: [{ guest: names[0], node_id: node(1), revision, membership_changed: false }] },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 1 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 2}`, raft_port: i < 1 ? 7101 : null,
      mesh: { namespace: 'cnv-mesh', host_link: 'cnv-mesh-host', interface: 'cnvwg0',
        endpoint: ['198.18.124.1', '198.18.124.5', '198.18.124.6'][i], port: 51820 },
      ...(i >= 1 && { placement: { roster_loaded: true } }),
    })),
    ...extra,
  };
}

function plan(overrides = {}, deployed = receipt()) {
  return proof10OutagePlan(deployed, { workload, target: 'cvl-lab-h1', witness: 'cvl-lab-h2',
    receiptPath: '/lab/receipt.json', ...overrides });
}

test('phase1 proof 10 outage arguments name the receipt, workload, target, witness and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`, '--target=cvl-lab-h1', '--witness=cvl-lab-h2'];
  const parsed = parseProof10OutageArgs([...base, '--pause-s=200', '/tmp/run']);
  assert.deepEqual(parsed, { receiptPath: 'r.json', workload, target: 'cvl-lab-h1', witness: 'cvl-lab-h2',
    pauseS: 200, resumeS: undefined, output: '/tmp/run' });
  assert.throws(() => parseProof10OutageArgs(base), /one new evidence directory/);
  assert.throws(() => parseProof10OutageArgs([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parseProof10OutageArgs([...base, '--target=cvl-lab-h2', '/tmp/run']), /repeated/);
  assert.throws(() => parseProof10OutageArgs([...base, '--timing-profile=p.json', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof10OutageArgs([...base.slice(0, 3), '/tmp/run']), /--witness is required/);
  assert.throws(() => parseProof10OutageArgs([...base, '--resume-s=5m', '/tmp/run']), /whole seconds/);
});

test('phase1 proof 10 outage plan requires the one-voter deployment with ordinary renewal, failover and production timing', () => {
  const planned = plan();
  assert.equal(planned.control.guest, 'cvl-lab-c1');
  assert.equal(planned.target.guest, 'cvl-lab-h1');
  assert.equal(planned.other.guest, 'cvl-lab-h2');
  assert.equal(planned.pauseS, proof10OutageLimits.pause_default_s);
  assert.equal(planned.resumeS, proof10OutageLimits.resume_default_s);
  assert.ok(planned.pauseS > proof10OutageLimits.lease_s + 20);
  assert.deepEqual(planned.rosterRevision, revision);
  assert.equal(plan({ target: 'cvl-lab-h2', witness: 'cvl-lab-h2' }).other.guest, 'cvl-lab-h1');
  assert.throws(() => plan({}, receipt({}, { voters: 3 })), /one voter/);
  assert.throws(() => plan({}, receipt({ labLossTiming: true })), /without --lab-loss-timing/);
  assert.throws(() => plan({}, receipt({ protectedHostFailover: false })), /--protected-host-failover/);
  assert.throws(() => plan({}, receipt({}, { lab_controls: { raftCuts: false, lossTimingProfile: true } })), /no lab loss profile/);
  assert.throws(() => plan({}, receipt({}, { lab_controls: undefined })), /no lab Raft cuts/);
  assert.throws(() => plan({}, receipt({}, { roster: { membership: { voterSets: [[node(1), node(2)]] } } })), /roster/);
  assert.throws(() => plan({}, receipt({}, { raft_leader: { status: 'known', nodeId: node(2), term: 1 } })), /leader/);
  assert.throws(() => plan({}, receipt({}, { renewal_pins: undefined })), /renewal roster pin/);
  const latched = receipt();
  latched.renewal_pins.voters[0].membership_changed = true;
  assert.throws(() => plan({}, latched), /renewal roster pin/);
  const extra = receipt();
  extra.guests.splice(1, 0, { ...extra.guests[0], guest: 'cvl-lab-c2', node_id: node(7), management_ipv4: '192.168.104.20' });
  assert.throws(() => plan({}, extra), /exactly cvl-lab-c1, h1 and h2/);
  const unplaced = receipt();
  delete unplaced.guests[2].placement;
  assert.throws(() => plan({}, unplaced), /Both hosts/);
  assert.throws(() => plan({ target: 'cvl-lab-c1' }), /target must be/);
  assert.throws(() => plan({ target: 'h1' }), /target must be/);
  assert.throws(() => plan({ witness: 'cvl-lab-c1' }), /witness/);
  assert.throws(() => plan({ witness: 'cvl-lab-c2' }), /witness/);
  assert.throws(() => plan({ workload: 'vm' }), /UUID/);
  assert.throws(() => plan({ pauseS: 100 }), /--pause-s/);
  assert.throws(() => plan({ pauseS: 301 }), /--pause-s/);
  assert.throws(() => plan({ resumeS: 30 }), /--resume-s/);
  assert.throws(() => plan({ receiptPath: 'receipt.json' }), /absolute/);
  assert.ok(proof10OutageClaim.does_not_prove.some(line => /planned maintenance arm/.test(line)));
});

test('phase1 proof 10 outage reads the voter status and host scopes in their real field shapes', () => {
  const planned = plan();
  const state = { boot_id: boot(1), service_state: 'active', raftLeader: { status: 'known', nodeId: node(1), term: 1 },
    bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: false },
    lossTiming: { status: 'absent' }, renewalRosterPin: { revision, membershipChanged: false }, lossPins: { status: 'none' } };
  assert.equal(controlDeviation(state, planned), null);
  assert.match(controlDeviation({ ...state, lossTiming: { status: 'applied', version: '1', provenance: 'measured-lab',
    sha256: 'e'.repeat(64), meshDrain: true } }, planned), /loss timing profile/);
  assert.match(controlDeviation({ ...state, lossTiming: undefined }, planned), /loss timing profile/);
  assert.match(controlDeviation({ ...state, lossPins: { status: 'pinned', count: 1, oldest: [] } }, planned), /loss pin/);
  assert.match(controlDeviation({ ...state, lossPins: undefined }, planned), /loss pin/);
  assert.match(controlDeviation({ ...state, renewalRosterPin: { revision: { ...revision, index: 8 }, membershipChanged: false } }, planned), /pin/);
  assert.match(controlDeviation({ ...state, raftLeader: { status: 'unknown', reason: 'quorum_unavailable' } }, planned), /leader/);
  assert.match(controlDeviation({ ...state, bootstrapOptions: { ...state.bootstrapOptions, labLossTiming: true } }, planned), /bootstrap/);
  const stamp = { boot: boot(2), boottime_ns: '1000', realtime_ns: '1' };
  const read = { scopes: [{ execution: original, populated: true }], before: stamp, after: stamp };
  assert.equal(scopeState(read, planned.target, original), true);
  assert.equal(scopeState({ ...read, scopes: [{ execution: original, populated: false }] }, planned.target, original), false);
  assert.equal(scopeState({ ...read, scopes: [] }, planned.target, original), false);
  assert.equal(scopeState({ ...read, before: { ...stamp, boot: boot(9) } }, planned.target, original), null);
  assert.equal(scopeState({ error: 'Guest transfer or verification failed.' }, planned.target, original), null);
  // Just after a thaw a read may not know its leader: that contradicts nothing.
  const unknown = { ...state, raftLeader: { status: 'unknown', reason: 'no_live_report' } };
  assert.match(controlDeviation(unknown, planned), /leader/);
  assert.equal(controlContradiction(unknown, planned), null);
  assert.equal(controlContradiction({ boot_id: boot(1), service_state: 'active' }, planned), null);
  assert.match(controlContradiction({ ...state, raftLeader: { status: 'known', nodeId: node(2), term: 2 } }, planned), /another node/);
  assert.match(controlContradiction({ ...state, lossPins: { status: 'pinned', count: 1, oldest: [] } }, planned), /loss pin/);
  assert.match(controlContradiction({ ...state, lossTiming: { status: 'applied' } }, planned), /profile/);
  assert.match(controlContradiction({ ...state, renewalRosterPin: { revision, membershipChanged: true } }, planned), /pin changed/);
});

// One simulated Mac clock. Each guest's boot clock equals it, rounded like
// /proc/uptime in clock samples. Guest calls take 20 ms. Grants arrive every
// five seconds while the voter runs.
function world(planned, scenario = {}) {
  const signals = new EventEmitter();
  const files = new Map();
  const calls = [];
  const written = {};
  const timers = [];
  let clock = 200n * second;
  const t0 = clock;
  const state = { frozenFrom: null, frozenUntil: null, statusReads: 0, outageReads: 0 };
  const target = planned.target;
  const restartHost = scenario.restartOn === 'other' ? planned.other : target;
  const advance = ns => {
    clock += ns;
    for (const timer of timers.splice(0)) {
      if (clock >= timer.at) timer.resolve();
      else timers.push(timer);
    }
  };
  const after = ns => new Promise(resolve => timers.push({ at: clock + ns, resolve }));
  const rounded = () => String(clock - clock % 10_000_000n);
  const frozen = () => state.frozenFrom !== null && clock >= state.frozenFrom && clock < state.frozenUntil;
  // Grants to the original at five-second steps until the freeze.
  const grantTimes = () => {
    const times = [];
    const until = state.frozenFrom ?? clock;
    for (let at = t0 - 60n * second; at < until && at <= clock; at += 5n * second) times.push(at);
    return times;
  };
  const lastGrant = () => grantTimes().at(-1);
  // As on the host: the heartbeat is sent 15 ms before the voter receives
  // it, the grant deadline is sent plus the 90 s lease, and the watchdog arms
  // that less the 250 ms clock-loss allowance, rounded down to 25 ms.
  const grantDeadline = at => at - 15_000_000n + 90n * second;
  const dueOf = at => { const value = grantDeadline(at) - 250_000_000n; return value - value % 25_000_000n; };
  const deadline = () => (state.frozenFrom === null ? null : grantDeadline(lastGrant()));
  // The real lab confirmed the scope empty 155 to 200 ms before the grant
  // deadline: 60 ms after the armed deadline here.
  const stopAt = () => {
    if (state.frozenFrom === null || scenario.neverStops) return null;
    return dueOf(lastGrant()) + BigInt(scenario.stopDelayMs ?? 60) * 1_000_000n;
  };
  const restartAt = () => {
    if (state.frozenFrom === null || scenario.noRestart) return null;
    if (scenario.restartWhileFrozen) return state.frozenFrom + 120n * second;
    return state.frozenUntil + BigInt(scenario.restartAfter ?? 20) * second;
  };
  const originalRunning = () => { const stop = stopAt(); return stop === null || clock < stop; };
  const restartRunning = () => { const at = restartAt(); return at !== null && clock >= at + second / 2n; };
  const receiptRow = (at, extra = {}) => ({ workloadId: workload, executionId: original, sender: { nodeId: target.node_id },
    hostBootId: target.boot_id, stage: 'renewal', outcome: 'granted', received: { boot_id: boot(1), boot_ns: String(at) },
    grantDeadlineHostBootNs: String(grantDeadline(at)), ...extra });
  const receipts = () => {
    const rows = scenario.noGrant ? [] : grantTimes().map(at => receiptRow(at));
    if (scenario.ambiguous) rows.push(receiptRow(t0 - 30n * second, { executionId: stray }));
    const at = restartAt();
    if (at !== null && clock >= at) {
      const sender = { nodeId: restartHost.node_id };
      rows.push(receiptRow(at, { executionId: restarted, sender, hostBootId: restartHost.boot_id, stage: 'initial_authority' }));
      for (let next = at + 5n * second; next <= clock; next += 5n * second) {
        rows.push(receiptRow(next, { executionId: restarted, sender, hostBootId: restartHost.boot_id }));
      }
      if (scenario.secondRestart) {
        rows.push(receiptRow(at + second, { executionId: stray, sender, hostBootId: restartHost.boot_id, stage: 'initial_authority' }));
      }
    }
    if (scenario.grantWhileFrozen && state.frozenFrom !== null && clock > state.frozenFrom + 30n * second) {
      rows.push(receiptRow(state.frozenFrom + 30n * second));
    }
    return rows.sort((a, b) => (BigInt(a.received.boot_ns) < BigInt(b.received.boot_ns) ? -1 : 1));
  };
  const stamp = slot => ({ boot: slot.boot_id, boottime_ns: rounded(), realtime_ns: String(real0 + clock) });
  // drain-move-guest projects every placement record onto the same keys,
  // with its journal clocks; the journal names the boot without dashes.
  const placementRow = (fields, at) => ({ event: null, execution: null, boot: null, permit: null, deadline_ns: null,
    requested_ns: null, stopped_ns: null, dispatched_ns: null, returned_ns: null, state: null, cause: null, message: null,
    ...fields, journal_boot: fields.boot.replaceAll('-', ''), realtime_us: String((real0 + at) / 1000n),
    monotonic_us: String(at / 1000n) });
  // proof10-outage-guest returns lab sleep records with the same clocks.
  const sleepRow = (event, at, extra = {}) => ({ event, execution: original, permit: originalPermit, boot: target.boot_id,
    boot_ns: String(at), deadline_ns: null, reason: null, journal_boot: target.boot_id, monotonic_us: String(at / 1000n),
    realtime_us: String((real0 + at) / 1000n), ...extra });
  const sleepRecords = () => {
    const times = grantTimes();
    const announced = scenario.noArmed ? [] : scenario.staleArmed && state.frozenFrom !== null ? times.slice(0, -1) : times;
    const records = announced.map(at => sleepRow('armed', at + 5_000_000n, { deadline_ns: String(dueOf(at)) }));
    if (scenario.sleepActed === 'before') records.push(sleepRow('refused', t0 - second, { reason: 'not_lab_guest' }));
    if (scenario.sleepActed === 'during' && state.frozenFrom !== null && clock > state.frozenFrom + 10n * second) {
      records.push(sleepRow('paused', state.frozenFrom + 10n * second, { deadline_ns: String(dueOf(lastGrant())) }));
    }
    const rejected = scenario.rejected === 'before' || (scenario.rejected === 'during' && state.frozenFrom !== null);
    return { boot: target.boot_id, records, rejected: rejected ? 1 : 0, truncated: false };
  };
  const invocation = guest => {
    let base = { 'cvl-lab-c1': '1', 'cvl-lab-h1': '4', 'cvl-lab-h2': '5' }[guest];
    if (guest === 'cvl-lab-c1' && scenario.controlRestarts && state.frozenFrom !== null && clock > state.frozenFrom) base = '6';
    return base.repeat(32);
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
    async deploy(slot, operation) {
      calls.push(['deploy', slot.guest, operation]);
      advance(20_000_000n);
      switch (operation) {
        case 'inspect':
          return { build_sha256: 'a'.repeat(64), address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: slot.boot_id, identity: { installation_id: installation, node_id: slot.node_id },
            lab_settings: { lab_raft_cuts: false, lab_loss_timing_profile: slot.role === 'control' && !!scenario.labProfileInstalled },
            lab_guest: true };
        case 'status':
          if (slot.role === 'control' && frozen()) throw new Error('Guest transfer or verification failed.');
          if (slot.role === 'control' && state.frozenFrom !== null) {
            state.statusReads++;
            if (state.statusReads === scenario.interruptAtStatus) signals.emit('SIGTERM');
          }
          return { boot_id: slot.boot_id, service_state: 'active',
            ...(slot.role === 'control' && { raftLeader: scenario.leaderUnknownAt === state.statusReads
              ? { status: 'unknown', reason: 'no_live_report' } : { status: 'known', nodeId: node(1), term: 1 },
              bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: false },
              lossTiming: scenario.profileApplied ? { status: 'applied', version: '1', provenance: 'measured-lab',
                sha256: 'e'.repeat(64), meshDrain: true } : { status: 'absent' },
              renewalRosterPin: { revision, membershipChanged: false },
              lossPins: scenario.lossPin || (scenario.pinAfter && state.frozenUntil !== null && clock > state.frozenUntil) ? { status: 'pinned', count: 1, oldest: [{ index: 4, nodeId: node(2), incarnation: 1 }] }
                : { status: 'none' } }) };
        case 'host-loss-units': {
          const stuck = scenario.stuckFrozen && state.frozenFrom !== null && clock >= state.frozenFrom;
          const freezer = slot.role === 'control' && (frozen() || stuck || scenario.alreadyFrozen) ? 'frozen' : 'running';
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer, started_monotonic_us: '1000' });
          return { boot_id: slot.boot_id, realtime_ns: String(real0 + clock), core: unit(invocation(slot.guest)),
            supervisor: slot.role === 'host' ? unit((slot === target ? 'a' : 'b').repeat(32)) : null };
        }
        case 'proof4-clock':
          return { boot: slot.boot_id, boottime_ns: rounded(), monotonic_ns: String(clock), monotonic_after_ns: String(clock + 1n),
            realtime_ns: String(real0 + clock), discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async guest(slot, operation, ...args) {
      calls.push(['guest', slot.guest, operation, ...args]);
      if (slot.role === 'control' && frozen() && ['receipts', 'permits'].includes(operation) && scenario.strictFrozen) {
        throw new Error('the frozen voter was read');
      }
      advance(20_000_000n);
      switch (operation) {
        case 'receipts':
          assert.equal(slot.role, 'control');
          return receipts();
        case 'permits': {
          const at = restartAt();
          return at !== null && clock >= at && !scenario.noPermit ? [{ event: 'permit_committed', workload, permit: permitId,
            node: restartHost.node_id, incarnation: '1', generation: '1', boot: boot(1), boot_ns: String(at - second),
            committed_by_ns: String(at - second + 1_000_000n), index: '40' }] : [];
        }
        case 'supervisor': {
          const rows = [];
          if (slot === target) {
            for (const at of grantTimes()) rows.push(placementRow({ event: 'deadline', execution: original, boot: slot.boot_id,
              deadline_ns: String(grantDeadline(at)) }, at + 5_000_000n));
            const stop = stopAt();
            if (stop !== null && clock >= stop && !scenario.noStopRecord) {
              rows.push(placementRow({ event: 'stop', execution: original, boot: slot.boot_id, permit: originalPermit,
                stopped_ns: String(stop), cause: scenario.stopCause ?? 'unrequested', deadline_ns: String(deadline()) }, stop));
            }
          }
          const at = restartAt();
          if (slot === restartHost && at !== null && clock >= at + second) {
            rows.push(placementRow({ event: 'launch', execution: restarted, boot: slot.boot_id, permit: permitId,
              dispatched_ns: String(at + 200_000_000n), returned_ns: String(at + 300_000_000n), state: 'running' }, at + 300_000_000n));
            rows.push(placementRow({ event: 'deadline', execution: restarted, boot: slot.boot_id,
              deadline_ns: String(grantDeadline(at)) }, at + 400_000_000n));
          }
          return rows;
        }
        case 'host': {
          if (slot === target && frozen() && ++state.outageReads === scenario.interruptAtOutageRead) signals.emit('SIGINT');
          const before = stamp(slot);
          const scopes = [];
          if (slot === target) {
            scopes.push({ execution: original, populated: originalRunning() && !scenario.notOnTarget });
          }
          if (slot === planned.other && scenario.otherScope) scopes.push({ execution: original, populated: true });
          if (slot === restartHost && restartRunning()) scopes.push({ execution: restarted, populated: true });
          if (slot === planned.other && scenario.strayDuringOutage && frozen() && clock > state.frozenFrom + 10n * second) {
            scopes.push({ execution: stray, populated: true });
          }
          advance(10_000_000n);
          return { scopes, placement: { host: slot.node_id, roster_loaded: true }, supervisor: { state: 'active', pid: '640' },
            before, after: stamp(slot) };
        }
        case 'conditions': {
          const core = [];
          if (slot.role === 'control' && state.frozenUntil !== null && clock > state.frozenUntil) {
            const at = (real0 + state.frozenUntil + 5n * second) / 1000n;
            core.push({ condition: 'protected_host_suspect', node: target.node_id, realtime_us: String(at) });
            core.push({ condition: scenario.lossRecorded ? 'protected_host_loss_recorded' : 'no_qualified_timing_profile',
              node: target.node_id, realtime_us: String(at + 1000n) });
          }
          if (slot.role === 'control' && scenario.profileCommitted && state.frozenUntil !== null && clock > state.frozenUntil) {
            core.push({ condition: 'loss_timing_profile_committed', node: null, realtime_us: String((real0 + state.frozenUntil) / 1000n + 2_000_000n) });
          }
          return core;
        }
        default: throw new Error('unexpected guest operation ' + operation);
      }
    },
    async sleepRecords(slot, execution, since) {
      calls.push(['guest', slot.guest, 'sleep-records', execution, since]);
      assert.equal(slot, target);
      advance(20_000_000n);
      return sleepRecords();
    },
    lab(args, base) {
      calls.push(['lab', ...args]);
      calls.push(['lab-base', base]);
      let resolve;
      const done = new Promise(r => { resolve = r; });
      assert.equal(args[3], 'daemon-pause');
      const dir = args[4];
      const failed = scenario.pauseFails;
      state.frozenFrom = clock + second;
      state.frozenUntil = state.frozenFrom + BigInt(args[5]) * second;
      files.set(join(dir, 'run.log'), `id=${'2'.repeat(32)}\nmode=daemon-pause\nactor=${args[1]}\npeer=${args[2]}\n` +
        `seconds=${args[5]}\nstarted=x\n`);
      after(BigInt(args[5]) * second + 2n * second).then(() => {
        files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + `finished=x\nstatus=${failed ? 1 : 0}\n`);
        resolve({ code: failed ? 1 : 0 });
      });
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
  try { evidence = await runProof10Outage(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
  return { planned, io, evidence: evidence ?? io.written['/evidence/run/proof10-outage.json'], error };
}

const labCalls = io => io.calls.filter(call => call[0] === 'lab').map(call => call.slice(1));

test('phase1 proof 10 outage refuses before any fault on a deviating voter, an ambiguous target or no live execution', async () => {
  for (const [scenario, pattern] of [
    [{ noGrant: true }, /no renewal grant/],
    [{ ambiguous: true }, /target is ambiguous/],
    [{ profileApplied: true }, /loss timing profile/],
    [{ lossPin: true }, /loss pin/],
    [{ alreadyFrozen: true }, /not running unfrozen/],
    [{ otherScope: true }, /target alone/],
    [{ notOnTarget: true }, /target alone/],
    [{ noArmed: true }, /announced no armed deadline/],
    [{ rejected: 'before' }, /announced no armed deadline/],
    [{ sleepActed: 'before' }, /lab sleep rehearsal already acted/],
    [{ labProfileInstalled: true }, /cvl-lab-c1: the installed configuration names lab Raft cuts or a lab loss timing profile/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.equal(evidence.cleanup, 'none');
  }
  // The operator names the other host: the grants are not from that target.
  const io = world(plan());
  await assert.rejects(runProof10Outage(plan({ target: 'cvl-lab-h2', witness: 'cvl-lab-h1' }), io, '/evidence/run'),
    /no renewal grant/);
  assert.deepEqual(labCalls(io), []);
});

test('phase1 proof 10 outage passes only with the deadline halt while control is absent and one restart after its return', async () => {
  for (const restartOn of ['target', 'other']) {
    const { planned, io, evidence, error } = await run({}, { restartOn, strictFrozen: true });
    assert.equal(error, undefined);
    assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing.concat(evidence.result.failures)));
    assert.equal(evidence.cleanup, 'confirmed');
    assert.deepEqual(labCalls(io), [['fault', 'cvl-lab-c1', 'cvl-lab-h2', 'daemon-pause', '/evidence/run/pause',
      String(planned.pauseS)]]);
    const { result } = evidence;
    assert.equal(result.restart.execution, restarted);
    assert.equal(result.restart.host, restartOn === 'other' ? 'cvl-lab-h2' : 'cvl-lab-h1');
    assert.equal(result.separation.status, 'pass');
    assert.ok(BigInt(result.separation.minimum_gap_ns) > 0n);
    assert.ok(result.restart.permit && result.restart.launch);
    assert.equal(result.original.scope_empty.stage, 'outage');
    // As in the real lab: confirmed empty after the armed deadline but 150 to
    // 215 ms before the grant deadline the placement records name.
    const { stop: halted, armed } = result.original;
    assert.equal(armed.trusted, true);
    assert.equal(armed.permit, '7');
    assert.equal(halted.confirmed_after_due_ns, '60000000');
    assert.ok(BigInt(halted.confirmed_before_grant_deadline_ns) >= 150_000_000n &&
      BigInt(halted.confirmed_before_grant_deadline_ns) <= 215_000_000n, halted.confirmed_before_grant_deadline_ns);
    assert.ok(BigInt(halted.stopped_host_boot_ns) < BigInt(halted.grant_deadline_host_boot_ns));
    assert.ok(io.calls.some(call => call[2] === 'sleep-records' && call[3] === original));
    assert.ok(BigInt(result.original.stop.latest_ns) < BigInt(result.outage.thaw_earliest_ns));
    assert.deepEqual(result.loss.recorded, []);
    assert.match(result.notes.join(' '), /qualified profile/);
    // The frozen voter is read only through systemd while it is frozen.
    assert.ok(evidence.outage_rounds.length > 10);
    assert.ok(evidence.outage_rounds.every(round => !round.status));
    assert.ok(evidence.resume_rounds.every(round => !round.status['cvl-lab-c1'].error));
    // Calibrations close after the journal reads.
    const order = io.calls.map(call => call.slice(1, 3).join(' '));
    assert.ok(order.lastIndexOf('cvl-lab-c1 proof4-clock') > order.lastIndexOf('cvl-lab-c1 conditions'));
    assert.ok(order.lastIndexOf('cvl-lab-h1 proof4-clock') > order.lastIndexOf('cvl-lab-h1 supervisor'));
    assert.ok(io.written['/evidence/run/proof10-outage.json']);
  }
});

test('phase1 proof 10 outage fails a late halt, a start while frozen, overlap, a second restart or a recorded loss', async () => {
  for (const [scenario, pattern] of [
    [{ stopDelayMs: 10_000 }, /after its deadline and halt bound/],
    [{ strayDuringOutage: true }, /ran on cvl-lab-h2 while the voter was frozen/],
    [{ neverStops: true, restartOn: 'other' }, /observed running together/],
    [{ secondRestart: true }, /More than one new execution/],
    [{ lossRecorded: true }, /loss was recorded without a qualified timing profile/],
    [{ restartWhileFrozen: true, restartOn: 'other' }, /while the voter was frozen/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', JSON.stringify(scenario));
    assert.match(evidence.result.failures.join(' '), pattern, JSON.stringify(scenario));
    assert.equal(evidence.cleanup, 'confirmed');
  }
});

test('phase1 proof 10 outage is inconclusive without a restart, a deadline halt, the outage or an unchanged voter', async () => {
  for (const [scenario, overrides, pattern] of [
    [{ noRestart: true }, { resumeS: 60 }, /No new execution of the workload/],
    [{ stopCause: 'requested' }, {}, /not shown as the supervisor's own deadline halt/],
    [{ noStopRecord: true }, {}, /recorded no stop of the original/],
    [{ stopDelayMs: 2_000 }, {}, null],
    [{ controlRestarts: true }, {}, /control daemon restarted/],
    [{ grantWhileFrozen: true }, {}, /heartbeat decision while it was frozen/],
    [{ restartAfter: 250 }, { resumeS: 60 }, /No new execution of the workload/],
    [{ leaderUnknownAt: 1 }, {}, null],
    [{ pinAfter: true }, {}, /loss pin is held/],
    [{ stopDelayMs: -100 }, {}, /confirmed empty before the armed deadline/],
    [{ stopDelayMs: 2_150 }, {}, null],
    // A stale armed record names the arm before the last: no late halt is
    // inferred from it, and the run proves nothing.
    [{ staleArmed: true }, {}, /older arm than the last grant deadline/],
    [{ rejected: 'during' }, {}, /No complete lab sleep records/],
    [{ sleepActed: 'during' }, {}, /lab sleep rehearsal acted on the original \(paused\)/],
    [{ profileCommitted: true }, {}, /loss timing profile was committed during the run \(cvl-lab-c1\)/],
  ]) {
    const { evidence } = await run(overrides, scenario);
    if (!pattern) {
      assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
      continue;
    }
    assert.equal(evidence.status, 'inconclusive', JSON.stringify(scenario) + JSON.stringify(evidence.result.failures));
    assert.match(evidence.result.missing.join(' '), pattern, JSON.stringify(scenario));
  }
});

test('phase1 proof 10 outage never credits missing evidence in the assessment', async () => {
  const { planned, evidence } = await run();
  assert.equal(evidence.status, 'passed');
  const without = (mutate) => {
    const copy = structuredClone(evidence);
    mutate(copy);
    return assessProof10Outage(planned, copy);
  };
  for (const [mutate, pattern] of [
    [copy => { copy.receipts = { error: 'timeout' }; }, /No heartbeat receipts/],
    [copy => { copy.supervisor['cvl-lab-h1'] = { error: 'timeout' }; }, /No supervisor records from the target/],
    [copy => { delete copy.clocks['cvl-lab-h1'].after; }, /cvl-lab-h1: clock calibration/],
    [copy => { copy.conditions['cvl-lab-c1'] = { error: 'timeout' }; }, /No daemon conditions from the voter/],
    [copy => { copy.resume_rounds.forEach(round => { round.status['cvl-lab-c1'] = { error: 'x' }; }); }, /status was not read after it returned/],
    [copy => { copy.outage_rounds.forEach(round => { round.hosts['cvl-lab-h1'] = { error: 'x' }; }); }, /never observed empty while control was absent/],
    [copy => { copy.faults.pause.run_log.seconds = '120'; }, /freeze of the sole voter's daemon was not observed/],
    [copy => { copy.identities.after['cvl-lab-h2'] = { error: 'x' }; }, /cvl-lab-h2: no unit identity/],
    [copy => { copy.resume_rounds.forEach(round => { delete round.hosts['cvl-lab-h1']; }); }, /never observed running in a host scope/],
    [copy => { copy.sleep = { error: 'timeout' }; }, /armed deadline is unknown/],
    [copy => { copy.sleep.truncated = true; }, /armed deadline is unknown/],
    [copy => { copy.sleep.boot = boot(9); }, /armed deadline is unknown/],
    [copy => { copy.sleep.records = copy.sleep.records.filter(row => row.event !== 'armed'); }, /announced no armed deadline/],
    [copy => { copy.supervisor['cvl-lab-h1'].find(row => row.event === 'stop').permit = '8'; }, /another permit than the stop/],
    [copy => { const row = copy.supervisor['cvl-lab-h1'].find(row => row.event === 'stop');
      copy.supervisor['cvl-lab-h1'].push({ ...row }); }, /more than one stop/],
    [copy => { copy.sleep.records.at(-1).deadline_ns = String(BigInt(copy.result.original.stop.grant_deadline_host_boot_ns) + 1n); },
      /armed deadline lies past/],
    // A stop between the fault's spawn and the observed freeze is not shown
    // while control was absent.
    [copy => { copy.faults.pause.mac_confirmed_ns = copy.result.original.stop.latest_ns; }, /not shown after the freeze was confirmed/],
  ]) {
    const result = without(mutate);
    assert.notEqual(result.verdict, 'passed');
    assert.match(result.missing.join(' '), pattern);
  }
});

test('phase1 proof 10 outage times the halt from the armed deadline, not the later grant deadline', async () => {
  const { planned, evidence } = await run();
  assert.equal(evidence.status, 'passed');
  const due = BigInt(evidence.result.original.armed.deadline_ns);
  const granted = BigInt(evidence.result.original.stop.grant_deadline_host_boot_ns);
  const halt = BigInt(proof10OutageLimits.halt_bound_ns);
  const last = evidence.outage_rounds.at(-1);
  // One extra target read at a boot time between the two bounds.
  const read = (populated, boottime) => {
    const copy = structuredClone(evidence);
    const stamp = { boot: boot(2), boottime_ns: String(boottime), realtime_ns: String(real0 + boottime) };
    copy.outage_rounds.splice(1, 0, { ...structuredClone(last), index: 99, hosts: { ...last.hosts,
      'cvl-lab-h1': { scopes: [{ execution: original, populated }], before: stamp, after: stamp,
        mac_sent_ns: last.mac_sent_ns, mac_received_ns: last.mac_received_ns } } });
    return assessProof10Outage(planned, copy);
  };
  const lateRun = due + halt + 50_000_000n;
  assert.ok(lateRun < granted + halt);
  const running = read(true, lateRun);
  assert.equal(running.verdict, 'failed');
  assert.match(running.failures.join(' '), /observed running in its scope after its deadline and halt bound/);
  // Populated just inside the bound is no failure.
  assert.deepEqual(read(true, due + halt - 20_000_000n).failures.filter(line => /halt bound/.test(line)), []);
  // Empty in a read that ended before the armed deadline: not the deadline halt.
  const early = read(false, due - 20_000_000n);
  assert.notEqual(early.verdict, 'passed');
  assert.match(early.missing.join(' '), /observed empty before its armed deadline/);
  // A read stamped in the 10 ms step that holds the deadline proves nothing early.
  assert.match(read(false, due - 10_000_000n).missing.join(' '), /before its armed deadline/);
  assert.doesNotMatch(read(false, due).missing.join(' '), /before its armed deadline/);
  // The sleep record shapes: an armed record without its deadline is not used.
  const planless = sleepRecords({ boot: boot(2), truncated: false, rejected: 0, records: [
    { event: 'armed', execution: original, permit: '7', boot: boot(2), boot_ns: '5', deadline_ns: null },
    { event: 'armed', execution: original, permit: '7', boot: boot(9), boot_ns: '6', deadline_ns: '9' },
    { event: 'armed', execution: restarted, permit: '7', boot: boot(2), boot_ns: '7', deadline_ns: '9' },
    { event: 'armed', execution: original, permit: '7', boot: boot(2), boot_ns: '20', deadline_ns: '30' },
    { event: 'armed', execution: original, permit: '7', boot: boot(2), boot_ns: '10', deadline_ns: '25' },
    { event: 'refused', execution: original, permit: '7', boot: boot(2), boot_ns: '11', deadline_ns: '25', reason: 'deadline' },
  ] }, planned.target, original);
  assert.deepEqual(planless.armed.map(row => row.deadline_ns), ['25', '30']);
  assert.deepEqual(planless.acted.map(row => row.event), ['refused']);
  assert.equal(sleepRecords({ boot: boot(2), records: [] }, planned.target, original), null);
  assert.equal(sleepRecords({ error: 'x' }, planned.target, original), null);
});

test('phase1 proof 10 outage guest reads only validated lab sleep records of this boot for one execution', t => {
  const root = mkdtempSync(join(tmpdir(), 'proof10-outage-guest-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const guest = join(root, 'guest');
  const bin = join(root, 'bin');
  const pin = 'a'.repeat(64);
  for (const dir of [bin, join(guest, 'opt/canaveral-lab-managed'), join(guest, 'proc/sys/kernel/random'), join(guest, 'etc')]) {
    mkdirSync(dir, { recursive: true });
  }
  writeFileSync(join(guest, 'proc/sys/kernel/random/boot_id'), boot(2) + '\n');
  writeFileSync(join(guest, 'etc/canaveral-lab-guest'), '');
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  // The supervisor's tracing JSON: every value a string, unknown fields left out.
  const armed = { event: 'armed', execution: original, permit: '7', boot: boot(2), boot_ns: '5000000000',
    deadline_ns: '94725000000', message: 'lab sleep rehearsal' };
  const line = (target, fields, bootId = boot(2).replaceAll('-', '')) => JSON.stringify({ _BOOT_ID: bootId,
    __MONOTONIC_TIMESTAMP: '5040000', __REALTIME_TIMESTAMP: '1766000005040000', MESSAGE: JSON.stringify({ target, fields }) });
  const sleep = 'canaveral::lab_sleep_evidence';
  writeFileSync(join(root, 'journal'), [
    line(sleep, armed),
    line(sleep, { event: 'refused', execution: original, permit: '7', boot: boot(2), deadline_ns: '94725000000', reason: 'not_lab_guest',
      message: 'lab sleep rehearsal' }),
    line(sleep, { ...armed, deadline_ns: undefined }),
    line(sleep, { ...armed, boot_ns: undefined }),
    line(sleep, { ...armed, permit: '60000000-0000-0000-0000-000000000001' }),
    line(sleep, { ...armed, event: 'resumed' }),
    line(sleep, { ...armed, execution: restarted }),
    line(sleep, armed, 'f'.repeat(32)),
    line('canaveral::vm_placement_evidence', { event: 'deadline', execution: original, boot: boot(2), deadline_ns: '94975000000' }),
  ].join('\n') + '\n');
  stub('journalctl', `#!/bin/sh\necho "$@" >> "${join(root, 'journal-args')}"\ncat "${join(root, 'journal')}"\n`);
  const script = readFileSync(fileURLToPath(new URL('./proof10-outage-guest.sh', import.meta.url)), 'utf8')
    .replaceAll('$EUID != 0', '1 == 0')
    .replaceAll(/\/(?:opt|etc|proc)\//g, match => '$LAB_GUEST' + match);
  const endpoint = { c1: '198.18.124.1', h1: '198.18.124.5', h2: '198.18.124.6' };
  const call = (slot, operation, args = [], env = {}) => {
    writeFileSync(join(guest, 'opt/canaveral-lab-managed/owner'), JSON.stringify({ build_sha256: pin, guest: 'cvl-lab-' + (env.OWNER ?? slot) }));
    return spawnSync('/bin/bash', ['-c', script, 'proof10-outage-guest', pin, 'cvl-lab-' + slot, env.ENDPOINT ?? endpoint[slot],
      operation, ...args], { cwd: guest, encoding: 'utf8', env: { ...process.env, PATH: bin + ':' + process.env.PATH, LAB_GUEST: guest } });
  };
  const read = call('h1', 'sleep-records', [original, '1766000000']);
  assert.equal(read.status, 0, read.stderr);
  const clocks = { journal_boot: boot(2), monotonic_us: '5040000', realtime_us: '1766000005040000' };
  assert.deepEqual(JSON.parse(read.stdout), { boot: boot(2), rejected: 4, truncated: false, records: [
    { event: 'armed', execution: original, permit: '7', boot: boot(2), boot_ns: '5000000000', deadline_ns: '94725000000',
      reason: null, ...clocks },
    { event: 'refused', execution: original, permit: '7', boot: boot(2), boot_ns: null, deadline_ns: '94725000000',
      reason: 'not_lab_guest', ...clocks },
  ] });
  assert.match(readFileSync(join(root, 'journal-args'), 'utf8'), /-b -u canaveral-supervisor.service --since=@1766000000 -o json --no-pager/);
  assert.match(call('c1', 'sleep-records', [original, '1766000000']).stderr, /VM host slot with its mesh endpoint/);
  assert.match(call('h1', 'sleep-records', [original, '1766000000'], { ENDPOINT: '198.18.124.6' }).stderr, /mesh endpoint/);
  assert.match(call('h1', 'sleep-records', ['x', '1766000000']).stderr, /invalid execution selector/);
  assert.match(call('h1', 'sleep-records', [original, 'soon']).stderr, /invalid journal lower bound/);
  assert.match(call('h1', 'sleep-records', [original]).stderr, /takes an execution and a journal lower bound/);
  assert.match(call('h1', 'sleep-records', [original, '1766000000'], { OWNER: 'h2' }).stderr, /owner differs/);
  assert.match(call('h1', 'pause').stderr, /unknown proof 10 outage operation/);
});

test('phase1 proof 10 outage waits for the self-healing thaw on interruption and reports unconfirmed cleanup', async () => {
  const interrupted = await run({}, { interruptAtStatus: 1 });
  assert.equal(interrupted.evidence.status, 'inconclusive');
  assert.match(interrupted.evidence.result.missing.join(' '), /Interrupted by SIGTERM/);
  assert.equal(interrupted.evidence.cleanup, 'confirmed');
  assert.equal(interrupted.evidence.identities.after['cvl-lab-c1'].core.freezer, 'running');
  // Interrupted while frozen: the runner heals nothing itself and waits for
  // the fault to thaw the voter before reading it again.
  const frozen = await run({}, { interruptAtOutageRead: 3 });
  assert.equal(frozen.evidence.status, 'inconclusive');
  assert.match(frozen.evidence.result.missing.join(' '), /Interrupted by SIGINT/);
  assert.equal(frozen.evidence.cleanup, 'confirmed');
  assert.equal(labCalls(frozen.io).length, 1);
  assert.equal(frozen.evidence.identities.after['cvl-lab-c1'].core.freezer, 'running');
  assert.equal(frozen.evidence.resume_rounds.length, 0);
  for (const scenario of [{ pauseFails: true }, { stuckFrozen: true }]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.cleanup, 'unconfirmed', JSON.stringify(scenario));
    assert.notEqual(evidence.status, 'passed');
  }
});

test('phase1 proof 10 outage entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'proof10-outage-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./proof10-outage.mjs', import.meta.url));
  const args = ['--receipt=r.json', `--workload=${workload}`, '--target=cvl-lab-h1', '--witness=cvl-lab-h2', join(root, 'run')];
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
  assert.equal(unprofiled.status, 1);
  assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
  const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
  assert.equal(empty.status, 1);
  assert.match(empty.stderr, /lab proof10-outage: Unexpected lab list output/);
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
