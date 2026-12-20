// Offline tests for the phase 1 proof 7 rehearsal with a pin. None starts
// Lima, a guest, a fault or a VM: the lab commands, guest verbs, receipts,
// promise, continuation and supervisor records and clocks are simulated in
// the formats the guest helpers return, along the timeline the two-voter
// fixture in renewal_replication_tests/promise/loss_pin.rs drives.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  assessProof7Pin, defaultIo, parseProof7PinArgs, proof7PinCleanup, proof7PinExact, proof7PinLimits, proof7PinPlan,
  proof7PinTiming, proof7PinWindow, runProof7Pin,
} from './proof7-pin.mjs';

const names = ['c1', 'c2', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const executionT = '40000000-0000-0000-0000-000000000001';
const executionB = '40000000-0000-0000-0000-000000000002';
const stranger = '40000000-0000-0000-0000-000000000009';
const workload = '50000000-0000-0000-0000-000000000001';
const bystander = '50000000-0000-0000-0000-000000000002';
const installation = '30000000-0000-0000-0000-000000000001';
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;
const revision = { term: 2, index: 41, leader: node(1) };
const timing = { status: 'applied', version: '3', provenance: 'measured-lab', sha256: 'c'.repeat(64), meshDrain: true };

function receipt(changes = {}) {
  const deployed = {
    status: 'deployed', voters: 2, build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40), installation_id: installation,
    roster: { membership: { voterSets: [[node(1), node(2)]] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
    lab_controls: { raftCuts: false, lossTimingProfile: true },
    renewal_pins: { revision, prepared: ['cnv-lab-c2'], voters: [0, 1].map(i =>
      ({ guest: names[i], node_id: node(i + 1), revision, membership_changed: false })) },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 2 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 3}`, raft_port: i < 2 ? 7101 : null,
      mesh: { namespace: 'cnv-mesh', host_link: 'cnv-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${i < 2 ? i + 1 : i + 3}`, port: 51820 },
    })),
  };
  return { ...deployed, ...changes };
}

const plan = (overrides = {}, deployed = receipt()) =>
  proof7PinPlan(deployed, { workload, bystander, receiptPath: '/lab/receipt.json', ...overrides });

test('phase1 proof 7 pin arguments name the receipt, both workloads, the split and final times and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`, `--bystander-workload=${bystander}`];
  assert.deepEqual(parseProof7PinArgs([...base, '--split-at-s=60', '--final-s=200', '/tmp/run']),
    { receiptPath: 'r.json', workload, bystander, splitAtS: 60, finalS: 200, output: '/tmp/run' });
  assert.equal(parseProof7PinArgs([...base, '/tmp/run']).splitAtS, undefined);
  assert.throws(() => parseProof7PinArgs(base), /one new evidence directory/);
  assert.throws(() => parseProof7PinArgs([...base, '--workload=x', '/tmp/run']), /repeated/);
  assert.throws(() => parseProof7PinArgs([...base, '--cut-s=200', '/tmp/run']), /Unknown/);
  assert.throws(() => parseProof7PinArgs([...base, '--final-s=2m', '/tmp/run']), /whole seconds/);
  assert.throws(() => parseProof7PinArgs(['--receipt=r.json', `--workload=${workload}`, '/tmp/run']),
    /--bystander-workload is required/);
});

test('phase1 proof 7 pin plan requires the two-voter pair with lab loss timing, the lab timing profile and two workloads', () => {
  const planned = plan();
  assert.deepEqual(planned.voters.map(slot => slot.guest), ['cnv-lab-c1', 'cnv-lab-c2']);
  assert.equal(planned.splitAtS, 70);
  assert.equal(planned.finalS, 160);
  assert.equal(planned.voterCut, 'paths');
  assert.equal(planned.cutS, undefined);
  assert.equal(plan({}, receipt({ lab_controls: { raftCuts: true, lossTimingProfile: true } })).voterCut, 'raft-requests-one-way');
  assert.throws(() => plan({ splitAtS: 44 }), /--split-at-s/);
  assert.throws(() => plan({ splitAtS: 81 }), /--split-at-s/);
  assert.throws(() => plan({ finalS: 129 }), /--final-s/);
  assert.throws(() => plan({ finalS: 281 }), /--final-s/);
  assert.throws(() => plan({ bystander: workload }), /second, different/);
  assert.throws(() => plan({ bystander: 'vm' }), /second, different/);
  assert.throws(() => plan({}, receipt({ voters: 3 })), /two voters/);
  assert.throws(() => plan({}, receipt({ bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true } })),
    /--lab-loss-timing/);
  assert.throws(() => plan({}, receipt({ lab_controls: { raftCuts: false, lossTimingProfile: false } })), /--lab-loss-profile/);
  assert.throws(() => plan({}, receipt({ lab_controls: undefined })), /--lab-loss-profile/);
  assert.throws(() => plan({}, receipt({ renewal_pins: undefined })), /renewal roster pins/);
  assert.ok(proof7PinTiming(timing));
  assert.ok(!proof7PinTiming({ ...timing, provenance: 'unqualified' }));
  assert.ok(!proof7PinTiming({ status: 'absent' }));
  const pinned = { status: 'pinned', count: 1, oldest: [{ index: 120, nodeId: node(3), incarnation: 1 }] };
  assert.deepEqual(proof7PinExact(pinned, node(3), '1'), { index: 120, nodeId: node(3), incarnation: 1 });
  assert.equal(proof7PinExact(pinned, node(3), '2'), null);
  assert.equal(proof7PinExact(pinned, node(4), '1'), null);
  assert.equal(proof7PinExact({ ...pinned, count: 2 }, node(3), '1'), null);
  assert.equal(proof7PinExact({ status: 'none' }, node(3), '1'), null);
});

// One simulated Mac clock; every guest clock equals it, and boot stamps round
// down to 10 ms. c1 leads in term 3. The target VM on h1 heartbeats every five
// seconds, the bystander on h2 2.5 s later. A voter without quorum for six
// seconds promises to the hosts that reach it, except that a pinned voter
// refuses its target.
function world(planned, scenario = {}) {
  const signals = new EventEmitter();
  const files = new Map();
  const calls = [];
  const written = {};
  const groups = new Map();
  const at = {};
  const healed = {};
  let clock = 400n * second;
  let ids = 0;
  const [c1, c2] = planned.voters;
  const [h1, h2] = planned.hosts;
  const start = clock - 60n * second;
  const round10 = value => value - value % 10_000_000n;
  // The loss and quantum charges between a deadline and the due the timer holds.
  const charges = 260_000_000n;
  const active = (key, t) => at[key] !== undefined && t >= at[key] && (healed[key] === undefined || t < healed[key]);
  const voterKey = planned.voterCut === 'paths' ? 'voter' : 'voter-a';
  // Under the Raft cut only A's suppressed requests cost the quorum.
  const voterOn = t => active(voterKey, t);
  const finalOn = t => active('final', t);
  const silenceOn = t => active('silence', t);
  const quorum = t => !voterOn(t) && !finalOn(t);
  const lapsed = t => (voterOn(t) && t - at[voterKey] >= 6n * second) || (finalOn(t) && t - at.final >= 6n * second);
  const voterHeal = () => healed[voterKey];
  const changed = t => scenario.leaderChange && voterHeal() !== undefined && t >= voterHeal();
  const leaderAt = (t, slot) => {
    if (changed(t)) return { status: 'known', nodeId: node(2), term: 4 };
    if (scenario.followerTerm && slot === c2 && voterHeal() !== undefined && t >= voterHeal()) {
      return { status: 'known', nodeId: node(1), term: 5 };
    }
    // B confirms a leader through a read barrier: its own request to A.
    if (slot === c2 && planned.voterCut !== 'paths' && active('voter-b', t)) {
      return { status: 'unknown', reason: 'quorum_unavailable' };
    }
    return quorum(t) ? { status: 'known', nodeId: node(1), term: 3 } : { status: 'unknown', reason: 'quorum_unavailable' };
  };
  // The target's heartbeats in order, with what answered each, until its
  // supervisor halts at an armed deadline no later arm replaced.
  const targetLine = () => {
    const rows = [];
    let armed = null;
    let due = null;
    let stopped = null;
    for (let hb = start; hb <= clock; hb += 5n * second) {
      if (armed !== null && hb > armed) { stopped = armed; break; }
      let kind = 'refused';
      if (quorum(hb) && (at.silence === undefined || hb < at.silence)) kind = 'grant';
      else if (silenceOn(hb) && !finalOn(hb) && voterOn(hb) && lapsed(hb) && !scenario.noReservation) kind = 'reserve';
      else if (finalOn(hb) && !silenceOn(hb) && scenario.pinnedPromise && lapsed(hb)) kind = 'promise-a';
      // A retry can get its first answer long after the request was recorded.
      const first = scenario.retryFirst && kind === 'reserve' && !rows.some(row => row.kind === 'reserve');
      const sent = first ? rows.find(row => row.kind === 'refused').hb : hb;
      const row = { hb, sent, kind, applied: hb + (kind === 'grant' ? 20_000_000n : 50_000_000n), deadline: sent + 90n * second };
      rows.push(row);
      if (kind !== 'refused' && row.applied <= clock && (armed === null || row.deadline > armed)) {
        armed = row.deadline;
        due = row.deadline - charges;
      }
    }
    const haltAfterDue = scenario.haltAfterDue ?? (scenario.lateStop ? 3n * second : 80_000_000n);
    if (stopped === null && armed !== null && clock >= due + haltAfterDue) stopped = armed;
    const haltAt = stopped === null ? null : due + haltAfterDue;
    return { rows: rows.filter(row => row.applied <= clock), armed, stopped, haltAt: haltAt !== null && haltAt <= clock ? haltAt : null };
  };
  const bystanderLine = () => {
    const rows = [];
    let armed = null;
    let stopped = null;
    for (let hb = start + 2_500_000_000n; hb <= clock; hb += 5n * second) {
      if (armed !== null && hb > armed) { stopped = armed; break; }
      let kind = 'refused';
      if (quorum(hb)) kind = 'grant';
      else if (voterOn(hb) && lapsed(hb)) kind = 'promise-ab';
      else if (finalOn(hb) && lapsed(hb) && !scenario.bystanderStops) kind = scenario.bystanderViaB ? 'promise-ab' : 'promise-a';
      const row = { hb, kind, applied: hb + (kind === 'grant' ? 20_000_000n : 50_000_000n), deadline: hb + 90n * second };
      rows.push(row);
      if (kind !== 'refused' && row.applied <= clock) armed = armed === null || row.deadline > armed ? row.deadline : armed;
    }
    if (stopped === null && armed !== null && clock > armed + 100_000_000n) stopped = armed;
    const haltAt = stopped === null ? null : stopped + 100_000_000n;
    return { rows: rows.filter(row => row.applied <= clock), armed, stopped, haltAt: haltAt !== null && haltAt <= clock ? haltAt : null };
  };
  // A appends and pins its confirmation 105 s after the target's last grant,
  // once the voters are healed under A and B holds a live reservation.
  const lastTargetGrant = () => targetLine().rows.filter(row => row.kind === 'grant').at(-1)?.hb ?? null;
  const pinAt = () => {
    if (scenario.noPin || scenario.leaderChange || voterHeal() === undefined) return null;
    if (!targetLine().rows.some(row => row.kind === 'reserve')) return null;
    const due = lastTargetGrant() + 105n * second;
    return due > voterHeal() + second ? due : voterHeal() + second;
  };
  const pinIndex = t => (scenario.pinChangesInFinal && finalOn(t) && t - at.final > 30n * second ? 121 : 120);
  const pinnedAt = t => {
    const pinned = pinAt();
    return pinned !== null && t >= pinned && !(healed.final !== undefined && t >= healed.final + 2n * second);
  };
  const lossAt = () => {
    if (scenario.noReservation && voterHeal() !== undefined && lastTargetGrant() !== null) {
      const due = lastTargetGrant() + 105n * second;
      return due > voterHeal() + second ? due : voterHeal() + second;
    }
    if (scenario.lossBeforeFinal && pinAt() !== null) return pinAt() + 3n * second;
    return healed.final !== undefined && pinAt() !== null ? healed.final + 2n * second : null;
  };
  const invocation = slot => String(names.indexOf(slot.guest) + 1).repeat(32);
  const overlayOf = slot => `fd00::${names.indexOf(slot.guest) + 1}`;
  const meshOpen = () => !scenario.slowMesh || healed.final === undefined || clock >= healed.final + 23n * second;
  const voterStatus = slot => {
    if (slot === c1 && scenario.interruptAt && at[scenario.interruptAt.phase] !== undefined &&
        clock - at[scenario.interruptAt.phase] > BigInt(scenario.interruptAt.after_s) * second) signals.emit('SIGTERM');
    const report = clock - clock % (2n * second);
    const stale = scenario.staleInFinal && slot === c2 && finalOn(clock) && clock - at.final > 20n * second;
    let lossPins = { status: 'none' };
    if (scenario.existingPin && slot === c2) lossPins = { status: 'pinned', count: 1, oldest: [{ index: 9, nodeId: node(4), incarnation: 1 }] };
    if (slot === c1 && pinnedAt(clock)) {
      lossPins = { status: 'pinned', count: 1, oldest: [{ index: pinIndex(clock), nodeId: h1.node_id, incarnation: 1 }] };
    }
    if (slot === c2 && scenario.followerPinned && pinnedAt(clock)) {
      lossPins = { status: 'pinned', count: 1, oldest: [{ index: 120, nodeId: h1.node_id, incarnation: 1 }] };
    }
    if (scenario.pinInHold && slot === c2 && healed['voter-a'] !== undefined && healed['voter-b'] === undefined) {
      lossPins = { status: 'pinned', count: 1, oldest: [{ index: 120, nodeId: h1.node_id, incarnation: 1 }] };
    }
    const pinned = pinAt();
    const applied = slot === c1 ? (pinnedAt(clock) ? 119 : 100) : (pinned !== null && clock >= pinned ? 119 : 100);
    const peers = planned.guests.filter(other => other !== slot).map(other => ({ nodeId: other.node_id, overlayAddress: overlayOf(other) }));
    return { boot_id: slot.boot_id, service_state: 'active', daemonRunning: true, raftRunning: true,
      observedAt: Number((real0 + report) / second) - (stale ? 30 : 0), sampled_realtime_ns: String(real0 + clock),
      raftLeader: scenario.leadersDisagree && slot === c2 && at.silence === undefined
        ? { status: 'known', nodeId: node(2), term: 3 } : leaderAt(clock, slot),
      renewalRosterPin: { revision, membershipChanged: false }, lastApplied: applied,
      bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
      ...(!(scenario.noTiming && slot === c1) && { lossTiming: timing }), lossPins, mesh: { gate: meshOpen() ? 'open' : 'closed', peers } };
  };
  const heartbeat = (host, own, wl, hb) => ({ installation, host: host.node_id, workload: wl, execution: own, epoch: '1',
    incarnation: '1', generation: '3', supervisor: '4', challenge: String(hb / 1_000_000n), sent_ns: String(hb),
    duration_ns: String(90n * second), deadline_ns: String(hb + 90n * second) });
  const journalled = (slot, t) => ({ journal_boot: slot.boot_id, monotonic_us: String(t / 1000n), realtime_us: String((real0 + t) / 1000n) });
  const promiseRecord = (voter, host, own, wl, { hb, sent = hb }) => ({ ...heartbeat(host, own, wl, sent), issuer: voter.node_id, host_boot: host.boot_id,
    list: 0, activation_index: '41', activation_term: '2', activation_leader: node(1), boot: voter.boot_id,
    boot_ns: String(round10(hb + 30_000_000n)), ...journalled(voter, hb + 30_000_000n) });
  const continuationRecord = (host, own, wl, { hb, sent = hb }, issuers) => ({ ...heartbeat(host, own, wl, sent), boot: host.boot_id, permit: '9',
    due_ns: String(sent + 90n * second - charges), issuers: issuers.map(slot => slot.node_id).sort().join(','),
    installed_ns: String(hb + 50_000_000n), ...journalled(host, hb + 50_000_000n) });
  const issuersOf = kind => (kind === 'reserve' ? [c2] : kind === 'promise-a' ? [c1] : [c1, c2]);
  const lines = () => ({ [h1.guest]: { line: targetLine(), own: executionT, wl: workload },
    [h2.guest]: { line: bystanderLine(), own: executionB, wl: bystander } });
  const io = {
    calls, signals, written, files, at, healed,
    hrtime: () => (clock += 1000n),
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    // A bound that races a lab child sleeps only if the child has not ended
    // by the next turn, so a heal does not jump the clock.
    async sleep(ms, signal) {
      await new Promise(resolve => setImmediate(resolve));
      await new Promise(resolve => setImmediate(resolve));
      if (!signal?.aborted) clock += BigInt(Math.round(ms * 1e6));
    },
    mkdir: path => calls.push(['mkdir', path]),
    write: (path, text) => { written[path] = JSON.parse(text); },
    id: () => 'f'.repeat(32),
    readText: path => files.get(path) ?? '',
    async deploy(slot, operation) {
      calls.push(['deploy', slot.guest, operation]);
      clock += 20_000_000n;
      switch (operation) {
        case 'inspect':
          return { build_sha256: 'a'.repeat(64), address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: slot.boot_id, identity: { installation_id: installation, node_id: slot.node_id } };
        case 'status': return { boot_id: slot.boot_id, service_state: 'active' };
        case 'host-loss-units': {
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer: 'running', started_monotonic_us: '1000' });
          const core = scenario.restart === slot.guest && at.silence !== undefined ? '9'.repeat(32) : invocation(slot);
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
      clock += 20_000_000n;
      const stamp = () => ({ boot: slot.boot_id, boottime_ns: String(round10(clock)), realtime_ns: String(real0 + clock) });
      switch (operation) {
        case 'host': {
          const before = stamp();
          const { line, own } = lines()[slot.guest];
          const scopes = [{ execution: own, populated: line.haltAt === null }];
          if (scenario.sameHost && slot === h1) scopes.push({ execution: executionB, populated: true });
          if (scenario.newExecution && slot === h2 && finalOn(clock)) scopes.push({ execution: stranger, populated: true });
          return { scopes, placement: { host: slot.node_id, roster_loaded: true }, supervisor: { state: 'active', pid: '200' },
            before, after: stamp() };
        }
        case 'supervisor': {
          const { line, own } = lines()[slot.guest];
          const rows = line.rows.filter(row => row.kind !== 'refused').map(row => ({ event: 'deadline', execution: own,
            boot: slot.boot_id, deadline_ns: String(row.deadline), ...journalled(slot, row.applied) }));
          if (line.haltAt !== null) {
            rows.push({ event: 'stop', execution: own, boot: slot.boot_id, stopped_ns: String(line.haltAt),
              deadline_ns: String(line.stopped), cause: 'unrequested', ...journalled(slot, line.haltAt) });
          }
          return rows;
        }
        case 'receipts': {
          const [wl] = args;
          const host = wl === workload ? h1 : scenario.sameHost ? h1 : h2;
          const { line, own } = lines()[(wl === workload ? h1 : h2).guest];
          const rows = [];
          for (const row of line.rows) {
            const decider = row.kind === 'grant' ? c1 : wl === workload ? (silenceOn(row.hb) ? c2 : c1) : c1;
            if (decider !== slot) continue;
            rows.push({ received: { boot_id: slot.boot_id, boot_ns: String(row.hb + 10_000_000n), unix_ns: String(real0 + row.hb) },
              decided: { boot_id: slot.boot_id, boot_ns: String(row.hb + 15_000_000n), unix_ns: String(real0 + row.hb) },
              stage: 'renewal', sender: { nodeId: host.node_id }, workloadId: wl, executionId: own, hostBootId: host.boot_id,
              challenge: String(row.hb / 1_000_000n), outcome: row.kind === 'grant' ? 'granted' : 'refused',
              reason: row.kind === 'grant' ? null : 'not_leader', cause: null,
              raftRoleSampledAfterDecision: row.kind === 'grant' ? 'leader' : 'follower', raftTermSampledAfterDecision: 3,
              grantDeadlineHostBootNs: row.kind === 'grant' ? String(row.deadline) : null });
          }
          if (scenario.noGrant && wl === bystander) return [];
          return rows;
        }
        case 'conditions': {
          const rows = [];
          const row = (condition, t, host = h1) => ({ condition, node: host.node_id, incarnation: 1, step: null,
            boot: slot.boot_id.replaceAll('-', ''), realtime_us: String((real0 + t) / 1000n), monotonic_us: String(t / 1000n) });
          if (scenario.priorLoss) rows.push(row('protected_host_loss_recorded', start));
          if (slot === c1 && at.silence !== undefined && !scenario.noSuspect && clock >= at.silence + 15n * second) {
            rows.push(row('protected_host_suspect', at.silence + 15n * second));
          }
          const loss = lossAt();
          if (loss !== null && clock >= loss && (slot === c2 || !scenario.lossBeforeFinal)) {
            rows.push(row('protected_host_loss_recorded', loss));
          }
          return rows;
        }
        default: throw new Error('unexpected guest operation ' + operation);
      }
    },
    async split(slot, operation, wl) {
      calls.push(['split', slot.guest, operation, ...(wl ? [wl] : [])]);
      clock += 20_000_000n;
      const read = records => ({ boot: slot.boot_id, records, rejected: 0, truncated: false });
      switch (operation) {
        case 'status': return voterStatus(slot);
        case 'promises': {
          const records = [];
          for (const [guest, { line, own, wl: owned }] of Object.entries(lines())) {
            if (owned !== wl) continue;
            const host = planned.hosts.find(h => h.guest === guest);
            for (const row of line.rows) {
              if (row.kind === 'refused' || row.kind === 'grant' || !issuersOf(row.kind).includes(slot)) continue;
              if (scenario.unsignedReservation && row.kind === 'reserve') continue;
              records.push(promiseRecord(slot, host, own, wl, row));
            }
          }
          return read(records);
        }
        case 'continuations': {
          const { line, own } = lines()[slot.guest];
          return read(line.rows.filter(row => row.kind !== 'refused' && row.kind !== 'grant')
            .map(row => continuationRecord(slot, own, wl, row, issuersOf(row.kind))));
        }
        default: throw new Error('unexpected proof7-split-guest operation ' + operation);
      }
    },
    async ping(slot, kind, address, count) {
      calls.push(['ping', slot.guest, kind, address, count]);
      // The guest transfer runs before the ping starts.
      clock += 300_000_000n;
      const started = String(round10(clock));
      clock += second;
      const to = planned.guests.find(other => other.management_ipv4 === address || overlayOf(other) === address);
      const pair = (x, y) => (slot === x && to === y) || (slot === y && to === x);
      let blocked = kind === 'overlay' && !meshOpen();
      if (silenceOn(clock) && pair(h1, c1)) blocked = true;
      if (planned.voterCut === 'paths' && voterOn(clock) && pair(c1, c2)) blocked = true;
      if (finalOn(clock) && (pair(c1, c2) || pair(h1, c2) || pair(h2, c2))) blocked = !(scenario.finalLeak && pair(h1, c2));
      return { boot: slot.boot_id, kind, address, count, sent: count, received: blocked ? 0 : count,
        error: blocked ? 'send_errors' : null, started_boottime_ns: started, finished_boottime_ns: String(round10(clock)) };
    },
    lab(args) {
      calls.push(['lab', ...args]);
      const [verb] = args;
      let resolve;
      const done = new Promise(r => { resolve = r; });
      if (verb === 'fault-group') {
        const dir = args[5];
        const key = basename(dir);
        const id = String(++ids).padStart(32, '0');
        at[key] = clock;
        files.set(join(dir, 'run.log'), `id=${id}\nmode=${args[3]}\nfrom=${args[1]}\nto=${args[2]}\nseconds=${args[6]}\nstarted=x\n`);
        for (const actor of args[1].split(',')) files.set(join(dir, actor + '.log'), `2026-12-20T00:00:00Z uptime=1.00 id=${id} ready\n`);
        const group = { dir, key, resolve, ended: false };
        groups.set(id, group);
        const end = code => {
          if (group.ended) return;
          group.ended = true;
          healed[key] ??= clock;
          files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + `finished=x\ncleanup_status=${code}\nstatus=${code}\n`);
          resolve({ code });
        };
        group.end = end;
        const deadline = clock + BigInt(args[6]) * second;
        const watch = () => {
          if (group.ended) return;
          if (clock >= deadline) end(0);
          else setImmediate(watch);
        };
        setImmediate(watch);
      } else if (verb === 'fault-heal') {
        const group = groups.get(args[1]);
        const code = scenario.healFails === group.key ? 1 : 0;
        group.end(code);
        resolve({ code });
      } else {
        throw new Error('unexpected lab command ' + args.join(' '));
      }
      return { done };
    },
  };
  return io;
}

async function run(overrides = {}, scenario = {}, deployed = receipt()) {
  const planned = plan(overrides, deployed);
  const io = world(planned, scenario);
  let evidence;
  let error;
  try { evidence = await runProof7Pin(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
  return { planned, io, evidence: evidence ?? io.written['/evidence/run/proof7-pin.json'], error };
}

const labCalls = io => io.calls.filter(call => call[0] === 'lab').map(call => call.slice(1));
const id = n => String(n).padStart(32, '0');

test('phase1 proof 7 pin refuses before any cut on an existing pin, no measured profile, one host for both workloads or no agreed leader', async () => {
  for (const [scenario, pattern] of [
    [{ existingPin: true }, /cnv-lab-c2 already holds a loss pin/],
    [{ noTiming: true }, /cnv-lab-c1: status does not report a committed measured-lab loss timing profile/],
    [{ leadersDisagree: true }, /do not agree on one known leader/],
    [{ noGrant: true }, /no renewal grant for workload 5.*2 from either host/],
    [{ priorLoss: true }, /journalled protected_host_loss_recorded/],
    [{ sameHost: true }, /Both workloads run on one host/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(evidence.cleanup, { cuts: {}, status: 'confirmed' });
  }
});

test('phase1 proof 7 pin passes only with A\'s exact pin, B unpinned, the target\'s deadline halt and the bystander continuing on A alone', async () => {
  const { io, evidence, error } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 1));
  assert.deepEqual(labCalls(io), [
    ['fault-group', 'cnv-lab-h1', 'cnv-lab-c1', 'paths', '/lab/receipt.json', '/evidence/run/silence', '300'],
    ['fault-group', 'cnv-lab-c1', 'cnv-lab-c2', 'paths', '/lab/receipt.json', '/evidence/run/voter', '45'],
    ['fault-heal', id(2)],
    ['fault-group', 'cnv-lab-c1,cnv-lab-h1,cnv-lab-h2', 'cnv-lab-c2', 'paths', '/lab/receipt.json', '/evidence/run/final', '175'],
    ['fault-heal', id(1)],
    ['fault-heal', id(3)],
  ]);
  // Only read-only verbs reach the guests.
  const verbs = kind => [...new Set(io.calls.filter(call => call[0] === kind).map(call => call[2]))].sort();
  assert.deepEqual(verbs('deploy'), ['host-loss-units', 'inspect', 'proof4-clock', 'status']);
  assert.deepEqual(verbs('guest'), ['conditions', 'host', 'receipts', 'supervisor']);
  assert.deepEqual(verbs('split'), ['continuations', 'promises', 'status']);
  assert.deepEqual(evidence.roles, { leader: 'cnv-lab-c1', follower: 'cnv-lab-c2', target: 'cnv-lab-h1', bystander: 'cnv-lab-h2' });
  const { pin, reservation, stop, bystander: kept, windows } = evidence.result;
  assert.deepEqual(pin, { index: 120, nodeId: node(3), incarnation: 1 });
  assert.deepEqual(reservation.issuers, ['cnv-lab-c2']);
  assert.equal(stop.deadline_ns, reservation.deadline_ns);
  assert.equal(stop.due_ns, reservation.due_ns);
  // On time against the due, though before the grant deadline.
  assert.equal(BigInt(stop.stopped_ns) - BigInt(stop.due_ns), 80_000_000n);
  assert.equal(BigInt(stop.stopped_ns) - BigInt(stop.deadline_ns), -180_000_000n);
  assert.equal(kept.status, 'shown');
  assert.ok(kept.verified.length > 5 && kept.verified.every(row => row.issuers.join() === 'cnv-lab-c1'));
  // The sequence ran in order on the Mac's timeline: silence, suspect, voter
  // cut, heal, pin observed, final split, restore.
  const order = [windows.silence.from, evidence.sequence.suspect_mac_ns, windows.voter.from, windows.voter.end,
    evidence.sequence.pin.mac_ns, windows.final_cut.from, windows.final.from].map(BigInt);
  assert.deepEqual([...order].sort((x, y) => (x < y ? -1 : x > y ? 1 : 0)), order);
  assert.ok(BigInt(windows.voter.from) - BigInt(windows.silence.from) >= 70n * second);
  // The pin was polled at most two seconds apart and seen before any loss.
  const pins = evidence.rounds.filter(row => row.phase === 'pin');
  for (let i = 1; i < pins.length; i++) {
    assert.ok(BigInt(pins[i].mac_sent_ns) - BigInt(pins[i - 1].mac_sent_ns) <= 2_100_000_000n);
  }
  assert.equal(evidence.sequence.pin.last_applied['cnv-lab-c2'], 119);
  // The deferred loss committed only after the final heal, and is noted.
  assert.ok(evidence.result.notes.some(line => /protected_host_loss_recorded .* after the final heal/.test(line)));
  assert.deepEqual(evidence.cleanup.status, 'confirmed');
  assert.deepEqual(Object.keys(evidence.cleanup.cuts), ['silence', 'voter', 'final']);
  assert.ok(evidence.result.claim.length === 4);
});

test('phase1 proof 7 pin waits for a new heartbeat after an old challenge is finally answered', async () => {
  const deployed = receipt({ lab_controls: { raftCuts: true, lossTimingProfile: true } });
  const { evidence } = await run({ splitAtS: 58 }, { retryFirst: true }, deployed);
  const target = evidence.roles.target;
  const first = evidence.rounds.find(row => row.phase === 'voter');
  const records = evidence.continuations[target].records;
  assert.ok(BigInt(records[0].sent_ns) < BigInt(first.scopes[target].before.boottime_ns));
  assert.ok(BigInt(evidence.sequence.reservation.continuation.sent_ns) > BigInt(first.scopes[target].before.boottime_ns));
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
  assert.equal(evidence.result.stop.due_ns, records.at(-1).due_ns);
});

test('phase1 proof 7 pin leaves room for calibrated cut probes and waits for the healed mesh', async () => {
  const { evidence, io } = await run({}, { slowMesh: true });
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result.missing));
  for (const stage of ['silence', 'voter', 'final']) {
    const first = evidence.pings.find(row => row.stage === stage);
    assert.ok(BigInt(first.mac_sent_ns) - BigInt(evidence.result.windows[stage].from) >= second);
  }
  assert.ok(BigInt(evidence.pings.find(row => row.stage === 'healed').mac_sent_ns) >= io.healed.final + 23n * second);
});

test('phase1 proof 7 pin heals A to B first under the lab Raft cut and holds B to A cut for 10 s before healing it', async () => {
  const deployed = receipt({ lab_controls: { raftCuts: true, lossTimingProfile: true } });
  const { io, evidence } = await run({}, {}, deployed);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 1));
  assert.deepEqual(labCalls(io).map(call => [call[0], call[1], call[2], call[3]]), [
    ['fault-group', 'cnv-lab-h1', 'cnv-lab-c1', 'paths'],
    ['fault-group', 'cnv-lab-c1', 'cnv-lab-c2', 'raft-requests-one-way'],
    ['fault-group', 'cnv-lab-c2', 'cnv-lab-c1', 'raft-requests-one-way'],
    ['fault-heal', id(2), undefined, undefined],
    ['fault-heal', id(3), undefined, undefined],
    ['fault-group', 'cnv-lab-c1,cnv-lab-h1,cnv-lab-h2', 'cnv-lab-c2', 'paths'],
    ['fault-heal', id(1), undefined, undefined],
    ['fault-heal', id(4), undefined, undefined],
  ]);
  const { faults } = evidence;
  assert.equal(faults['voter-b'].run_log.seconds, '60');
  assert.ok(BigInt(faults['voter-b'].mac_heal_requested_ns) - BigInt(faults['voter-a'].mac_exited_ns) >= 10n * second);
  const holds = evidence.rounds.filter(row => row.phase === 'hold');
  assert.ok(holds.length >= 5);
  assert.ok(holds.every(row => row.status['cnv-lab-c2'].raftLeader.status === 'unknown' &&
    row.status['cnv-lab-c1'].raftLeader.term === 3));
  const after = evidence.rounds.filter(row => row.phase === 'heal').at(-1);
  assert.deepEqual(after.status['cnv-lab-c2'].raftLeader, { status: 'known', nodeId: node(1), term: 3 });
  assert.ok(!evidence.pings.some(row => row.stage === 'voter'));
  assert.ok(evidence.result.notes.some(line => /reconfirmed only after both directions healed/.test(line)));
  const planned = plan({}, deployed);
  const reverse = { ...evidence.faults['voter-b'] };
  const closing = BigInt(reverse.mac_heal_requested_ns);
  const confirmed = BigInt(reverse.mac_confirmed_ns);
  const window = () => proof7PinWindow({ faults: { reverse } }, 'reverse', { mode: 'raft-requests-one-way' });
  reverse.mac_spawned_ns = String(closing - 60n * second - 100_000_000n);
  assert.deepEqual(window(), { from: confirmed, end: closing - 100_000_000n });
  reverse.mac_spawned_ns = String(confirmed + 1n);
  assert.equal(window(), null);
  delete reverse.mac_spawned_ns;
  assert.equal(window(), null);
  for (const edit of [
    copy => { copy.faults['voter-b'].mac_spawned_ns = String(closing - 60n * second - 100_000_000n); },
    copy => { delete copy.faults['voter-b'].mac_spawned_ns; },
    copy => { copy.faults['voter-b'].mac_heal_requested_ns = copy.faults['voter-a'].mac_exited_ns; },
    copy => { copy.faults['voter-b'].run_log.seconds = '9'; },
    copy => { copy.faults['voter-a'].exit_code = 1; },
    copy => { delete copy.faults['voter-b'].mac_heal_requested_ns; },
  ]) {
    const copy = structuredClone(evidence);
    edit(copy);
    const assessed = assessProof7Pin(planned, copy);
    assert.notEqual(assessed.verdict, 'passed');
    assert.ok(assessed.missing.some(line => /not shown open for 10 s/.test(line)), String(edit));
  }
});

test('phase1 proof 7 pin aborts the one-way hold on another term, a pin on B or an unconfirmed A to B heal', async () => {
  const deployed = receipt({ lab_controls: { raftCuts: true, lossTimingProfile: true } });
  for (const [scenario, pattern] of [
    [{ leaderChange: true }, /hold: cnv-lab-c1 reported leader 1.*2 in term 4 during the one-way hold/],
    [{ pinInHold: true }, /hold: cnv-lab-c2, which holds the reservation, reported a loss pin/],
    [{ healFails: 'voter-a' }, /did not confirm that A to B was open/],
  ]) {
    const { evidence, io } = await run({}, scenario, deployed);
    assert.notEqual(evidence.status, 'passed');
    assert.ok(evidence.errors.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.errors}`);
    assert.ok(!evidence.rounds.some(row => row.phase === 'pin' || row.phase === 'final'));
    // Silence and both voter cuts are each asked to heal once.
    assert.equal(labCalls(io).filter(call => call[0] === 'fault-heal').length, 3);
  }
});

test('phase1 proof 7 pin fails a committed loss, a pinned promise, a late halt, a stopped bystander or a new execution', async () => {
  for (const [scenario, pattern] of [
    [{ lossBeforeFinal: true }, /cnv-lab-c2 journalled protected_host_loss_recorded for node .*3 before the final heal/],
    [{ pinnedPromise: true }, /The target installed a continuation naming the pinned cnv-lab-c1/],
    [{ lateStop: true }, /stopped later than the halt bound/],
    [{ bystanderStops: true }, /bystander supervisor stopped/],
    [{ newExecution: true }, /new protected execution 4.*9 ran on cnv-lab-h2/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', `${JSON.stringify(scenario)}: ${evidence.result.missing}`);
    assert.ok(evidence.result.failures.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
    assert.equal(evidence.result.claim.length, 0);
    assert.equal(evidence.cleanup.status, 'confirmed');
  }
});

test('phase1 proof 7 pin grades the target halt against the installed due, not the grant deadline', async () => {
  const halt = BigInt(proof7PinLimits.halt_bound_ns);
  // 2.25 s after the due is under 2 s after the grant deadline, and still late.
  const { planned, evidence: lateRun } = await run({}, { haltAfterDue: 2_250_000_000n });
  assert.equal(lateRun.status, 'failed');
  assert.ok(BigInt(lateRun.result.stop.stopped_ns) - BigInt(lateRun.result.stop.deadline_ns) < halt);
  assert.ok(lateRun.result.failures.some(line => /later than the halt bound after its installed due/.test(line)));
  const { evidence: earlyRun } = await run({}, { haltAfterDue: -50_000_000n });
  assert.equal(earlyRun.status, 'inconclusive', String(earlyRun.result.failures));
  assert.ok(earlyRun.result.missing.some(line => /before its installed due/.test(line)));

  const { evidence } = await run();
  assert.equal(evidence.status, 'passed');
  const due = BigInt(evidence.result.stop.due_ns);
  const assess = edit => {
    const copy = structuredClone(evidence);
    edit(copy);
    return assessProof7Pin(planned, copy);
  };
  const stopAt = (copy, at) => { copy.supervisor['cnv-lab-h1'].find(row => row.event === 'stop').stopped_ns = String(at); };
  assert.equal(assess(copy => stopAt(copy, due)).verdict, 'passed');
  assert.equal(assess(copy => stopAt(copy, due + halt)).verdict, 'passed');
  assert.equal(assess(copy => stopAt(copy, due + halt + 1n)).verdict, 'failed');
  assert.equal(assess(copy => stopAt(copy, due - 1n)).verdict, 'inconclusive');
  // A scope still populated past the due's bound, before the deadline's.
  const overrun = assess(copy => {
    const row = copy.rounds.find(r => r.phase === 'final' && r.scopes['cnv-lab-h1'].scopes.some(s => s.populated));
    row.scopes['cnv-lab-h1'].before.boottime_ns = String(due + halt + 1n);
  });
  assert.ok(overrun.failures.some(line => /ran after its installed due and halt bound/.test(line)), String(overrun.failures));
  const records = copy => copy.continuations['cnv-lab-h1'].records;
  for (const bad of [undefined, 'soon', row => row.sent_ns, row => String(BigInt(row.deadline_ns) + 1n)]) {
    const assessed = assess(copy => {
      for (const row of records(copy)) row.due_ns = typeof bad === 'function' ? bad(row) : bad;
    });
    assert.equal(assessed.verdict, 'inconclusive', String(bad));
    assert.equal(assessed.stop.due_ns, null);
    assert.ok(assessed.missing.some(line => /the halt is not graded/.test(line)), String(assessed.missing));
  }
  const other = assess(copy => {
    const row = copy.supervisor['cnv-lab-h1'].find(r => r.event === 'stop');
    row.deadline_ns = String(BigInt(row.deadline_ns) + 1n);
  });
  assert.equal(other.verdict, 'inconclusive');
  assert.equal(other.stop.due_ns, null);
});

test('phase1 proof 7 pin is inconclusive without a reservation, a pin, a stable leader or a held final topology', async () => {
  for (const [scenario, pattern, cuts] of [
    [{ noReservation: true }, /signed no new reserved promise/, ['silence', 'voter']],
    [{ noReservation: true }, /pinned case was not reached/],
    [{ unsignedReservation: true }, /signed no new reserved promise/],
    [{ noSuspect: true }, /journalled no new suspect/, ['silence']],
    [{ leaderChange: true }, /reported leader 1.*2 in term 4 after the voter heal/],
    [{ followerTerm: true }, /reported leader 1.*1 in term 5/],
    [{ noPin: true }, /showed no exact pin/],
    [{ followerPinned: true }, /cnv-lab-c2, which holds the reservation, reported a loss pin/],
    [{ finalLeak: true }, /ping cnv-lab-h1 to cnv-lab-c2 succeeded during the final cut/],
    [{ pinChangesInFinal: true }, /cnv-lab-c1 did not report exactly the observed pin/],
    [{ staleInFinal: true }, /cnv-lab-c2 gave no fresh status/],
    [{ bystanderViaB: true }, /names cnv-lab-c1, cnv-lab-c2, not cnv-lab-c1 alone/],
    [{ restart: 'cnv-lab-c2' }, /cnv-lab-c2: daemon restarted/],
    [{ healFails: 'voter' }, /recovery was not confirmed/],
  ]) {
    const { evidence, io } = await run({}, scenario);
    assert.equal(evidence.status, 'inconclusive', `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
    assert.ok(evidence.result.missing.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.missing}`);
    assert.equal(evidence.result.claim.length, 0);
    if (cuts) {
      assert.deepEqual(Object.keys(evidence.cleanup.cuts), cuts);
      // Every cut started is healed again.
      assert.equal(labCalls(io).filter(call => call[0] === 'fault-heal').length, cuts.length);
    }
  }
  const { evidence } = await run({}, { healFails: 'voter' });
  assert.deepEqual(evidence.cleanup, { cuts: { silence: 'confirmed', voter: 'unconfirmed', final: 'confirmed' },
    status: 'unconfirmed' });
});

test('phase1 proof 7 pin heals every cut on interruption and reports unconfirmed cleanup', async () => {
  for (const [phase, after, keys] of [['voter', 3, ['silence', 'voter']], ['final', 20, ['silence', 'voter', 'final']]]) {
    const { io, evidence } = await run({}, { interruptAt: { phase, after_s: after } });
    assert.equal(evidence.status, 'inconclusive');
    assert.ok(evidence.result.missing.includes('Interrupted by SIGTERM.'));
    assert.deepEqual(Object.keys(evidence.cleanup.cuts), keys);
    assert.equal(evidence.cleanup.status, 'confirmed');
    assert.equal(labCalls(io).filter(call => call[0] === 'fault-heal').length, keys.length);
    assert.equal(io.calls.filter(call => call[2] === 'promises' && call[1] === 'cnv-lab-c1').length, 0);
  }
  assert.equal(proof7PinCleanup({ faults: { silence: { exit_code: 0, run_log: { status: '1' } } } }).status, 'unconfirmed');
  assert.equal(proof7PinCleanup({ faults: { 'heal-silence': { exit_code: 1 } } }).status, 'confirmed');
});

test('phase1 proof 7 pin never credits missing evidence in the assessment', async () => {
  const { planned, evidence } = await run();
  assert.equal(evidence.status, 'passed');
  const strip = edit => {
    const copy = structuredClone(evidence);
    edit(copy);
    return assessProof7Pin(planned, copy);
  };
  for (const [edit, pattern] of [
    [copy => { delete copy.clocks['cnv-lab-h1'].after; }, /cnv-lab-h1: clock calibration/],
    [copy => { copy.promises['cnv-lab-c2'][workload] = { error: 'x' }; }, /cnv-lab-c2: no reserved promise records/],
    [copy => { copy.continuations['cnv-lab-h2'].truncated = true; }, /continuation records were truncated/],
    [copy => { copy.supervisor['cnv-lab-h1'] = { error: 'x' }; }, /cnv-lab-h1: no supervisor records after the run/],
    [copy => { copy.conditions['cnv-lab-c1'] = { error: 'x' }; }, /cnv-lab-c1: no loss conditions/],
    [copy => { copy.rounds = copy.rounds.filter(row => row.phase !== 'pin'); }, /pin for the target with cnv-lab-c2 unpinned was never observed/],
    [copy => { copy.rounds = copy.rounds.filter(row => row.phase !== 'heal'); }, /agreeing on A as leader/],
    [copy => { copy.pings = copy.pings.filter(row => row.stage !== 'final'); }, /not shown cut during the final stage/],
    [copy => { delete copy.faults.final.mac_confirmed_ns; }, /final split was not confirmed active/],
    // The target's own timeout can end the silence cut while the final
    // group is coming up, even though its heal was requested later.
    [copy => {
      const silence = copy.faults.silence;
      silence.mac_spawned_ns = String(BigInt(copy.faults.final.mac_confirmed_ns) - BigInt(silence.run_log.seconds) * second);
    }, /not shown restored to A only after/],
    [copy => {
      const silence = copy.faults.silence;
      silence.mac_exited_ns = String(BigInt(silence.mac_heal_requested_ns) - 1n);
    }, /not shown restored to A only after/],
    [copy => { copy.faults.silence.mac_heal_requested_ns = '1'; }, /restored to A only after the final split held|restored to A before/],
    [copy => { copy.rounds.find(row => row.phase === 'pin' && row.index === copy.sequence.pin.round).status['cnv-lab-c2'].lastApplied = 120; },
      /had applied the pinned index 120/],
    [copy => { for (const row of copy.rounds) if (row.phase === 'final') row.status['cnv-lab-c1'].lossTiming = { ...timing, version: '4' }; },
      /another loss timing profile/],
    [copy => { copy.identities.after = {}; }, /no unit identity after the rehearsal/],
    [copy => { copy.interrupted = { signal: 'SIGINT' }; }, /Interrupted by SIGINT/],
  ]) {
    const assessed = strip(edit);
    assert.notEqual(assessed.verdict, 'passed', String(pattern));
    assert.ok(assessed.missing.some(line => pattern.test(line)), `${pattern}: ${assessed.missing}`);
    assert.equal(assessed.claim.length, 0);
  }
  const bare = assessProof7Pin(planned, { faults: {} });
  assert.equal(bare.verdict, 'inconclusive');
  assert.ok(bare.missing.includes('The roles, leader or executions were never established.'));
});

test('phase1 proof 7 pin leaves no heal or child drain timer pending after success', async () => {
  const planned = plan();
  const io = world(planned);
  const real = defaultIo(receipt()).sleep;
  const bounds = [proof7PinLimits.heal_wait_s * 1000, proof7PinLimits.child_margin_s * 1000];
  const simulated = io.sleep;
  let pending = 0;
  const started = [];
  io.sleep = (ms, signal) => {
    if (!bounds.includes(ms)) return simulated(ms, signal);
    started.push(ms);
    pending++;
    return real(ms, signal).finally(() => { pending--; });
  };
  const evidence = await runProof7Pin(planned, io, '/evidence/run');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 2));
  // Two bounds per heal (the heal command and the cut's own exit), then the
  // child drain.
  assert.deepEqual(started, [...Array(6).fill(90_000), 30_000]);
  assert.equal(pending, 0);
});

test('phase1 proof 7 pin entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'proof7-pin-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./proof7-pin.mjs', import.meta.url));
  const args = ['--receipt=r.json', `--workload=${workload}`, `--bystander-workload=${bystander}`, join(root, 'run')];
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
  assert.equal(unprofiled.status, 1);
  assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
  const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
  assert.equal(empty.status, 1);
  assert.match(empty.stderr, /lab proof7-pin: Unexpected lab list output/);
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
