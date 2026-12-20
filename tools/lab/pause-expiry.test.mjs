// Offline tests for the phase1 workload VM pause rehearsal past expiry. None
// starts Lima, a guest, a fault, QEMU or a VM: the lab commands, guest verbs,
// the supervisor's lab sleep records, /proc, cgroups and clocks are simulated.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  armedState, assessPauseExpiry, executionScope, managedQemu, parsePauseExpiryArgs, pauseExpiryCleanup, pauseExpiryPlan,
  runPauseExpiry, sleepRequestPath, vmBinding,
} from './pause-expiry.mjs';

const names = ['c1', 'c2', 'c3', 'h1', 'h2'].map(slot => 'cvl-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const execution = '40000000-0000-0000-0000-000000000001';
const workload = '50000000-0000-0000-0000-000000000001';
const installation = '30000000-0000-0000-0000-000000000001';
const nonce = '7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d';
const cutId = 'd'.repeat(32);
const second = 1_000_000_000n;
const ms = 1_000_000n;
const real0 = 1_766_000_000_000_000_000n;
const build = 'a'.repeat(64);
const permit = '7';

function receipt(options = {}, voters = 3) {
  const slots = [...Array.from({ length: voters }, (_, i) => `cvl-lab-c${i + 1}`), 'cvl-lab-h1', 'cvl-lab-h2'];
  return {
    status: 'deployed', voters, build_sha256: build, commit: 'b'.repeat(40), installation_id: installation,
    roster: { membership: { voterSets: [slots.slice(0, voters).map((_, i) => node(i + 1))] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: false, labLossTiming: false, ...options },
    guests: slots.map((guest, i) => ({
      guest, expected_role: i < voters ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 3}`, raft_port: i < voters ? 7101 : null,
      mesh: { namespace: 'cvl-mesh', host_link: 'cvl-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${i < voters ? i + 1 : i - voters + 5}`, port: 51820 },
      ...(i >= voters && { placement: { roster_loaded: true } }),
    })),
  };
}

const plan = (overrides = {}, deployed = receipt()) =>
  pauseExpiryPlan(deployed, { target: 'cvl-lab-h1', workload, receiptPath: '/lab/receipt.json', ...overrides });

test('phase1 pause expiry arguments name the receipt, workload reservation, target host and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`, '--target=cvl-lab-h1'];
  assert.deepEqual(parsePauseExpiryArgs([...base, '--cut-s=210', '/tmp/run']),
    { receiptPath: 'r.json', workload, target: 'cvl-lab-h1', cutS: 210, output: '/tmp/run' });
  assert.equal(parsePauseExpiryArgs([...base, '/tmp/run']).cutS, undefined);
  assert.throws(() => parsePauseExpiryArgs(base), /one new evidence directory/);
  assert.throws(() => parsePauseExpiryArgs([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parsePauseExpiryArgs([...base, '--target=cvl-lab-h2', '/tmp/run']), /repeated/);
  // The managed QMP pause is gone: no pause length is taken.
  assert.throws(() => parsePauseExpiryArgs([...base, '--pause-s=180', '/tmp/run']), /Unknown/);
  assert.throws(() => parsePauseExpiryArgs([...base, '--cut-s=3m', '/tmp/run']), /whole seconds/);
  assert.throws(() => parsePauseExpiryArgs(['--receipt=r.json', `--workload=${workload}`, '/tmp/run']), /--target is required/);
  assert.throws(() => parsePauseExpiryArgs(['--receipt=r.json', '--target=cvl-lab-h1', '/tmp/run']), /--workload is required/);
  // A left-behind request is removed by its execution and nonce only.
  assert.deepEqual(parsePauseExpiryArgs(['--receipt=r.json', '--target=cvl-lab-h1', `--clear-request=${execution},${nonce}`]),
    { receiptPath: 'r.json', target: 'cvl-lab-h1', clear: { execution, nonce } });
  for (const value of [execution, `${execution},${execution}`, `${execution},${nonce},x`, `x,${nonce}`]) {
    assert.throws(() => parsePauseExpiryArgs(['--receipt=r.json', '--target=cvl-lab-h1', `--clear-request=${value}`]),
      /EXECUTION,NONCE/, value);
  }
  assert.throws(() => parsePauseExpiryArgs([...base, `--clear-request=${execution},${nonce}`]), /only --receipt and --target/);
});

test('phase1 pause expiry plan cuts every voter, keeps the other host as data peer and bounds the cut', () => {
  const planned = plan();
  assert.equal(planned.target.guest, 'cvl-lab-h1');
  assert.equal(planned.peer.guest, 'cvl-lab-h2');
  assert.deepEqual(planned.voters.map(slot => slot.guest), ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3']);
  assert.equal(planned.cutS, 240);
  assert.deepEqual([plan({ cutS: 180 }).cutS, plan({ cutS: 300 }).cutS], [180, 300]);
  assert.equal(plan({ target: 'cvl-lab-h2' }).peer.guest, 'cvl-lab-h1');
  assert.deepEqual(plan({}, receipt({}, 1)).voters.map(slot => slot.guest), ['cvl-lab-c1']);
  assert.deepEqual(plan({}, receipt({}, 4)).voters.map(slot => slot.endpoint),
    ['198.18.124.1', '198.18.124.2', '198.18.124.3', '198.18.124.4']);
  assert.throws(() => plan({ cutS: 179 }), /--cut-s/);
  assert.throws(() => plan({ cutS: 301 }), /--cut-s/);
  assert.throws(() => plan({ target: 'cvl-lab-c1' }), /target must be/);
  assert.throws(() => plan({ workload: 'lab-vm' }), /reservation UUID/);
  assert.throws(() => plan({ receiptPath: 'receipt.json' }), /absolute/);
  assert.throws(() => plan({}, receipt({ ordinaryRenewal: false })), /ordinary renewal/);
  const five = receipt();
  five.voters = 5;
  assert.throws(() => plan({}, five), /1 to 4 voters/);
  const missing = receipt();
  missing.guests.splice(1, 1);
  assert.throws(() => plan({}, missing), /exactly cvl-lab-c1/);
  const endpoint = receipt();
  endpoint.guests[3].mesh.endpoint = '198.18.124.4';
  assert.throws(() => plan({}, endpoint), /exactly cvl-lab-c1/);
  const roster = receipt();
  roster.roster.membership.voterSets = [[node(1), node(2)]];
  assert.throws(() => plan({}, roster), /roster/);
  const unplaced = receipt();
  delete unplaced.guests[3].placement;
  assert.throws(() => plan({}, unplaced), /placement roster/);
});

const qemuRow = (overrides = {}) => ({ pid: 321, exe: managedQemu, start_ticks: '99', state: 'S',
  cgroup: executionScope(execution), ...overrides });
const vmRead = (overrides = {}) => ({
  boot: boot(4), sampled_boottime_ns: '1000',
  scope: { path: executionScope(execution), present: true, populated: true, members: 2, others: 1 },
  qemu: [qemuRow()], request: { present: false, nonce: null }, ...overrides,
});
// The placement deadline carries the grant deadline; the armed record after
// it carries the watchdog's due, 250 ms earlier.
const records = (overrides = {}) => ({
  boot: boot(4), sampled_boottime_ns: '1000', invalid: 0,
  launches: [{ seq: 0, boot: boot(4), permit, dispatched_ns: '10', returned_ns: '20', state: 'running' }],
  deadlines: [{ seq: 1, boot: boot(4), deadline_ns: '90000000000' }], deadline_count: 12,
  armed: [{ seq: 2, boot: boot(4), permit, boot_ns: '5000', deadline_ns: '89750000000' }], armed_count: 12,
  stops: [], sleep: [], ...overrides,
});

test('phase1 pause expiry binds the protected execution\'s QEMU and armed launch permit and deadline or refuses them', () => {
  assert.deepEqual(vmBinding(vmRead(), execution, boot(4)), { bound: true, failed: [], pid: 321, start_ticks: '99' });
  for (const [read, check] of [
    [vmRead({ qemu: [qemuRow(), qemuRow({ pid: 322 })] }), 'qemu'],
    [vmRead({ qemu: [] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ exe: '/opt/qemu/qemu-system-aarch64' })] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ cgroup: '/system.slice/other.scope' })] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ state: 'Z' })] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ start_ticks: 'x' })] }), 'qemu'],
    [vmRead({ scope: { path: executionScope(execution), present: true, populated: false } }), 'scope'],
    [vmRead({ request: { present: true, nonce } }), 'request'],
    [vmRead({ boot: boot(5) }), 'boot'],
  ]) {
    const result = vmBinding(read, execution, boot(4));
    assert.equal(result.bound, false, check);
    assert.ok(result.failed.includes(check), `${check}: ${result.failed}`);
    assert.equal(result.pid, null);
  }
  assert.equal(vmBinding(undefined, execution, boot(4)).bound, false);

  assert.deepEqual(armedState(records(), execution, boot(4)), { armed: true, failed: [], execution, permit,
    deadline_ns: '89750000000', grant_deadline_ns: '90000000000', deadline_count: 12, armed_count: 12 });
  const arm = records().armed[0];
  for (const [read, check] of [
    [records({ armed: [] }), 'arm'],
    // A deadline applied after the last announcement: the announced due is stale.
    [records({ armed: [{ ...arm, seq: 0 }] }), 'arm'],
    // The grant deadline itself, or a due that is not just before it.
    [records({ armed: [{ ...arm, deadline_ns: '90000000000' }] }), 'arm'],
    [records({ armed: [{ ...arm, deadline_ns: '88000000000' }] }), 'arm'],
    [records({ armed: [{ ...arm, permit: '8' }] }), 'arm'],
    [records({ armed: [{ ...arm, boot: boot(5) }] }), 'arm'],
    [records({ armed_count: undefined }), 'arm'],
    [records({ launches: [] }), 'launch'],
    [records({ launches: [records().launches[0], records().launches[0]] }), 'launch'],
    [records({ launches: [{ ...records().launches[0], permit: '-1' }] }), 'launch'],
    [records({ deadlines: [] }), 'deadline'],
    [records({ deadlines: [{ boot: boot(5), deadline_ns: '9' }] }), 'deadline'],
    [records({ stops: [{ boot: boot(4), permit, stopped_ns: '5', cause: 'unrequested' }] }), 'stopped'],
    [records({ sleep: [{ event: 'refused', nonce: null }] }), 'sleep'],
    [records({ invalid: 1 }), 'boot'],
  ]) {
    const result = armedState(read, execution, boot(4));
    assert.equal(result.armed, false, check);
    assert.ok(result.failed.includes(check), `${check}: ${result.failed}`);
  }
});

// One simulated Mac clock. Every guest's boot clock equals it; uptime-based
// stamps round down to 10 ms. Guest calls take 20 ms and pings one second.
// The target supervisor renews every five seconds until the cut, pauses on
// an exact request, halts at its deadline and wakes ten seconds later.
function world(planned, scenario = {}) {
  const signals = new EventEmitter();
  const files = new Map();
  const calls = [];
  const written = {};
  const timers = [];
  let clock = 400n * second;
  const t0 = clock;
  const state = { cutAt: null, healedAt: null, request: null, file: null, rounds: 0, clears: 0 };
  const { target, peer, voters } = planned;
  const advance = ns => {
    clock += ns;
    for (const timer of timers.splice(0)) {
      if (clock >= timer.at) timer.resolve();
      else timers.push(timer);
    }
  };
  const after = ns => new Promise(resolve => timers.push({ at: clock + ns, resolve }));
  const round10 = value => value - value % 10_000_000n;
  const cutActive = () => state.cutAt !== null && clock >= state.cutAt && (state.healedAt === null || clock < state.healedAt);
  const min = (...values) => values.filter(value => value !== null).reduce((a, b) => (a < b ? a : b));
  const renewalsUntil = until => until - (until - t0) % (5n * second);
  // What the host sent and the voters granted.
  const lastRenewal = () => renewalsUntil(state.cutAt === null || scenario.renewalLeak ? clock : state.cutAt);
  const meshDeadline = () => {
    if (scenario.meshRenewalLeak && state.cutAt !== null && clock > state.cutAt + 30n * second) return state.cutAt + 120n * second;
    return lastRenewal() + 60n * second;
  };
  const request = state => state.request;
  // The supervisor reads the request half a second after it is written.
  const readAt = () => (request(state) ? request(state).at + 500n * ms : null);
  const pausedAt = () => (request(state)?.accepted && !scenario.failEvent ? readAt() : null);
  // A paused supervisor refuses renewal: what it applied stops at the pause.
  const applied = () => renewalsUntil(min(clock, state.cutAt === null || scenario.renewalLeak ? null : state.cutAt, pausedAt()));
  const grantOf = renewal => renewal + BigInt(scenario.leaseS ?? 90) * second;
  // The watchdog's due: the grant less the 250 ms loss charge, on the 25 ms quantum.
  const dueOf = renewal => grantOf(renewal) - 250n * ms;
  const supDeadline = () => dueOf(applied());
  const haltAt = () => (scenario.noHalt || state.cutAt === null ? null : supDeadline() + 100n * ms);
  const halted = () => haltAt() !== null && clock >= haltAt();
  const wokeAt = () => {
    const r = request(state);
    if (!r?.accepted || scenario.noWake) return null;
    if (scenario.failEvent) return readAt();
    return scenario.wakeEarly ? r.deadline + 2n * second : r.deadline + 10n * second + 100n * ms;
  };
  // The supervisor's journal for the execution, in order, as the helper
  // reads it: placement launch, deadline and stop records and every lab
  // sleep record, each with its seq. Only what happened by now.
  const journal = () => {
    const rows = [{ kind: 'launch', at: t0 - 100n * second, boot: target.boot_id, permit, dispatched_ns: '1', returned_ns: '2',
      state: 'running' }];
    if (scenario.priorSleep) rows.push({ kind: 'sleep', at: t0 - 90n * second, event: 'refused', execution, permit,
      boot: target.boot_id, nonce: null, boot_ns: '1', deadline_ns: null, reason: 'not_running' });
    for (let renewal = t0 - 55n * second; renewal <= applied(); renewal += 5n * second) {
      rows.push({ kind: 'deadline', at: renewal, boot: target.boot_id, deadline_ns: String(grantOf(renewal)) });
      // Announced only while the run still watches for its request.
      if (readAt() === null || renewal + ms < readAt()) {
        rows.push({ kind: 'armed', at: renewal + ms, boot: target.boot_id, permit, boot_ns: String(renewal + ms),
          deadline_ns: String(dueOf(renewal)) });
      }
    }
    const r = request(state);
    if (r) {
      const base = { kind: 'sleep', execution, permit: r.permit, boot: target.boot_id, nonce: r.nonce,
        deadline_ns: String(r.deadline), reason: null };
      const event = (name, at, extra = {}) => rows.push({ ...base, at, event: name, boot_ns: String(at), ...extra });
      if (!r.accepted) {
        event('refused', readAt(), { reason: 'deadline', deadline_ns: String(supDeadline()), nonce: r.nonce });
      } else {
        if (scenario.failEvent) event('failed', readAt(), { reason: 'pause_unconfirmed' });
        else event('paused', readAt());
        const empty = halted() && !scenario.helperOnly ? supDeadline() + 200n * ms : null;
        if (empty !== null && !scenario.failEvent) event('empty', empty);
        const woke = wokeAt();
        if (woke !== null) {
          if (!scenario.failEvent && (empty === null || empty > woke)) {
            event('failed', woke, { reason: 'watchdog_not_observed' });
          }
          event('woke', woke);
        }
        if (scenario.armWhilePaused) rows.push({ kind: 'deadline', at: readAt() + 2n * second, boot: target.boot_id,
          deadline_ns: String(grantOf(readAt() + 2n * second)) });
        // A sleeping run loop reads an unchanged report: the stop follows the wake.
        if (halted() && woke !== null) {
          const stopped = scenario.stopAt ? supDeadline() + BigInt(scenario.stopAt) * ms : woke + 50n * ms;
          rows.push({ kind: 'stop', at: stopped, boot: target.boot_id, permit, stopped_ns: String(stopped),
            cause: scenario.stopCause ?? 'unrequested', requested_ns: null,
            deadline_ns: String(scenario.stopDue ? supDeadline() : grantOf(applied())) });
        }
      }
    }
    return rows.filter(row => row.at <= clock).sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0))
      .map(({ at, ...row }, seq) => ({ seq, ...row }));
  };
  const qemus = () => {
    const r = request(state);
    if (scenario.relaunch && r && clock >= wokeAt()) return [{ pid: 400, exe: managedQemu, start_ticks: '777', state: 'S', cgroup: executionScope(execution) }];
    if (halted()) return [];
    const pid = scenario.pidChanged && r && clock > r.at + 3n * second ? 322 : 321;
    const rows = [{ pid, exe: managedQemu, start_ticks: pid === 321 ? '99' : '555', state: 'S', cgroup: executionScope(execution) }];
    if (scenario.twoQemu) rows.push({ ...rows[0], pid: 323 });
    return scenario.noQemu ? [] : rows;
  };
  const invocation = slot => String(names.indexOf(slot.guest) + 1).repeat(32);
  const io = {
    calls, signals, written, files, state,
    hrtime: () => (clock += 1000n),
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    // Time passes a tick later, unless the sleep was cancelled by then.
    async sleep(msDelay, signal) {
      await new Promise(resolve => setImmediate(resolve));
      if (!signal?.aborted) advance(BigInt(Math.round(msDelay * 1e6)));
      await new Promise(resolve => setImmediate(resolve));
    },
    mkdir: path => calls.push(['mkdir', path]),
    write: (path, text) => { written[path] = JSON.parse(text); },
    id: () => 'f'.repeat(32),
    nonce: () => scenario.nonce ?? nonce,
    readText: path => files.get(path) ?? '',
    async deploy(slot, operation, ...args) {
      calls.push(['deploy', slot.guest, operation, ...args]);
      advance(20_000_000n);
      switch (operation) {
        case 'inspect':
          return { build_sha256: build, address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: slot.boot_id, identity: { installation_id: installation, node_id: slot.node_id } };
        case 'status': {
          if (slot === target && state.request && ++state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
          const others = planned.guests.filter(other => other !== slot);
          return { boot_id: slot.boot_id, service_state: 'active',
            ...(slot.role === 'control' && { raftLeader: { status: 'known', nodeId: node(1), term: 3 } }),
            mesh: { gate: slot === target && clock >= meshDeadline() ? 'expired' : scenario.gateClosed ? 'closed' : 'open',
              peers: others.map(other => ({ nodeId: other.node_id, overlayAddress: `fd00::${names.indexOf(other.guest) + 1}` })) } };
        }
        case 'host-loss-units': {
          const unit = id => ({ active: 'active', sub: 'running', invocation: id, main_pid: 100, restarts: 0,
            freezer: 'running', started_monotonic_us: '1000' });
          const core = scenario.restart === slot.guest && state.cutAt !== null ? '9'.repeat(32) : invocation(slot);
          return { boot_id: slot.boot_id, realtime_ns: String(real0 + clock), core: unit(core),
            supervisor: slot.role === 'host' ? unit(slot === target ? 'a'.repeat(32) : 'b'.repeat(32)) : null };
        }
        case 'proof4-clock':
          return { boot: slot.boot_id, boottime_ns: String(round10(clock)), monotonic_ns: String(clock),
            monotonic_after_ns: String(clock + 1n), realtime_ns: String(real0 + clock),
            discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        case 'proof4-receipts': {
          if (slot.guest !== 'cvl-lab-c1' || scenario.noGrant) return [];
          const rows = [];
          for (let at = t0 - 60n * second; at <= lastRenewal(); at += 5n * second) {
            rows.push({ workloadId: workload, executionId: execution, sender: { nodeId: target.node_id },
              hostBootId: target.boot_id, stage: 'renewal', outcome: 'granted',
              received: { boot_id: slot.boot_id, boot_ns: String(at + 10_000_000n) } });
          }
          return rows;
        }
        case 'proof4-scope':
          return { populated: slot === target && args[0] === execution && (qemus().length > 0 || (scenario.helperOnly && halted())) };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async guest(slot, operation, ...args) {
      calls.push(['guest', slot.guest, operation, ...args]);
      advance(20_000_000n);
      const sampled = String(round10(clock));
      switch (operation) {
        case 'vm': {
          assert.equal(slot, target);
          const rows = qemus();
          const populated = rows.length > 0 || Boolean(scenario.helperOnly && halted());
          return { boot: slot.boot_id, sampled_boottime_ns: sampled,
            scope: { path: executionScope(args[0]), present: true, populated, members: rows.length + (populated ? 1 : 0),
              others: populated ? 1 : 0 },
            qemu: rows, request: { present: Boolean(state.file || scenario.requestPresent), nonce: state.file } };
        }
        case 'supervisor': {
          assert.equal(slot, target);
          if (scenario.noSupervisor) return { boot: slot.boot_id, sampled_boottime_ns: sampled, launches: [], deadlines: [],
            deadline_count: 0, armed: [], armed_count: 0, stops: [], sleep: [], invalid: 0 };
          const rows = journal();
          const of = kind => rows.filter(row => row.kind === kind).map(({ kind: _, ...row }) => row);
          const deadlines = of('deadline');
          const armed = of('armed');
          return { boot: slot.boot_id, sampled_boottime_ns: sampled, invalid: 0,
            launches: scenario.noLaunch ? [] : of('launch'),
            deadlines: deadlines.slice(-32), deadline_count: deadlines.length,
            armed: armed.slice(-32), armed_count: armed.length,
            stops: of('stop'), sleep: of('sleep') };
        }
        case 'sleep-request': {
          assert.equal(slot, target);
          if (scenario.requestFails) throw new Error('Guest transfer or verification failed.');
          const [exec, granted, bootArg, requestNonce, notAfter, inst, nodeArg, core, supervisor, pid, start] = args;
          assert.deepEqual([exec, granted, bootArg, inst, nodeArg, core, supervisor, pid, start],
            [execution, permit, target.boot_id, installation, target.node_id, invocation(target), 'a'.repeat(32), '321', '99']);
          // The supervisor accepts only its armed due, never the grant deadline.
          state.request = { at: clock, nonce: requestNonce, permit: granted, deadline: BigInt(notAfter),
            accepted: !scenario.daemonRefuses && BigInt(notAfter) === supDeadline() };
          state.file = requestNonce;
          if (scenario.requestLost) throw new Error('Guest transfer or verification failed.');
          const body = { execution: exec, permit: granted, boot: bootArg, nonce: requestNonce, not_after_ns: notAfter };
          return { boot: target.boot_id, sampled_boottime_ns: sampled, written_boottime_ns: String(round10(clock)),
            path: scenario.otherPath ? '/run/canaveral-lab-sleep/other.json' : sleepRequestPath(exec), request: body,
            published: { owner: 0, mode: '640', group: 'canaveral-supervisor', links: scenario.linked ? 2 : 1, size: JSON.stringify(body).length } };
        }
        case 'sleep-clear': {
          state.clears++;
          if (scenario.clearForeign) return { boot: slot.boot_id, sampled_boottime_ns: sampled, outcome: 'foreign',
            temp_removed: false, present_after: true };
          const removed = state.file === args[1];
          if (removed) state.file = null;
          return { boot: slot.boot_id, sampled_boottime_ns: sampled, outcome: removed ? 'removed' : 'absent',
            temp_removed: false, present_after: false };
        }
        case 'mesh': {
          if (scenario.noMesh) throw new Error('Guest transfer or verification failed.');
          const deadline = meshDeadline();
          return { boot: slot.boot_id, sampled_boottime_ns: sampled, gate: 'open',
            condition: 'mesh_enforced', observed_at: 1, grant_revision: 4,
            kernel_deadline: { boot: slot.boot_id, secs: String(deadline / second), nanos: String(deadline % second) } };
        }
        case 'ping': {
          const [kind, address] = args;
          const started = String(round10(clock));
          advance(second);
          const finished = String(round10(clock));
          const to = planned.guests.find(other => other.management_ipv4 === address ||
            `fd00::${names.indexOf(other.guest) + 1}` === address);
          let ok;
          if (kind === 'overlay') ok = round10(clock) < meshDeadline() || scenario.meshLeak;
          else if (to === peer) ok = !(scenario.dataDown && cutActive());
          else ok = !cutActive() || scenario.cutLeak;
          if (scenario.prePingFails && state.cutAt === null && kind === 'overlay') ok = false;
          return { boot: slot.boot_id, kind, address, count: 5, sent: 5, received: ok ? 5 : 0, error: ok ? null : 'send_errors',
            started_boottime_ns: started, finished_boottime_ns: finished };
        }
        default: throw new Error('unexpected guest operation ' + operation);
      }
    },
    lab(args) {
      calls.push(['lab', ...args]);
      const [verb] = args;
      let resolve;
      const done = new Promise(r => { resolve = r; });
      if (verb === 'fault-group') {
        const dir = args[5];
        state.cutAt = clock + second;
        files.set(join(dir, 'run.log'), `id=${cutId}\nmode=paths\nfrom=${args[1]}\nto=${scenario.cutTo ?? args[2]}\nseconds=${args[6]}\nstarted=x\n`);
        files.set(join(dir, args[1] + '.log'), `2026-12-20T00:00:00Z uptime=1.00 id=${cutId} ready\n`);
        state.cut = { dir, resolve };
        after(BigInt(args[6]) * second).then(() => {
          files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + 'finished=x\ncleanup_status=0\nstatus=0\n');
          resolve({ code: 0 });
        });
      } else if (verb === 'fault-heal') {
        state.healedAt = clock;
        const { dir, resolve: ended } = state.cut;
        files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + 'heal_requested=x\nfinished=x\n' +
          `cleanup_status=${scenario.healFails ? 1 : 0}\nstatus=${scenario.healFails ? 1 : 0}\n`);
        ended({ code: scenario.healFails ? 1 : 0 });
        resolve({ code: scenario.healFails ? 1 : 0 });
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
  try { evidence = await runPauseExpiry(planned, io, '/evidence/run'); } catch (caught) { error = caught; }
  return { planned, io, evidence: evidence ?? io.written['/evidence/run/pause-expiry.json'], error };
}

const labCalls = io => io.calls.filter(call => call[0] === 'lab').map(call => call.slice(1));
const guestCalls = (io, operation) => io.calls.filter(call => call[0] === 'guest' && call[2] === operation);

test('phase1 pause expiry refuses before any fault without a bound VM, armed launch, live execution, open mesh or pre-test data', async () => {
  for (const [scenario, pattern] of [
    [{ twoQemu: true }, /QEMU is not bound \(qemu\), so a sleep request would not name exactly that VM/],
    [{ noQemu: true }, /scope is not populated on the target alone/],
    [{ requestPresent: true }, /not bound \(request\)/],
    [{ noGrant: true }, /no renewal grant/],
    [{ noSupervisor: true }, /no single launch with a permit, a live deadline and its armed due .*launch, deadline, arm/],
    [{ noLaunch: true }, /\(launch\)/],
    [{ priorSleep: true }, /already stopped or rehearsed it \(sleep\)/],
    [{ gateClosed: true }, /open mesh gates/],
    [{ noMesh: true }, /no open mesh gate/],
    [{ prePingFails: true }, /pre-test ping failed/],
    [{ leaseS: 200 }, /cut would not outlast the current deadlines, the wake/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.deepEqual(labCalls(io), []);
    assert.deepEqual(guestCalls(io, 'sleep-request'), []);
    assert.equal(evidence.status, 'refused');
    assert.deepEqual(evidence.cleanup, { cut: 'none', request: 'none', sleep: 'none', status: 'confirmed' });
  }
});

test('phase1 pause expiry passes on the supervisor\'s paused, empty and woke records with the cut first and no mesh after expiry', async () => {
  const { io, evidence, error } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 1));
  assert.deepEqual(labCalls(io), [
    ['fault-group', 'cvl-lab-h1', 'cvl-lab-c1,cvl-lab-c2,cvl-lab-c3', 'paths', '/lab/receipt.json', '/evidence/run/cut', '240'],
    ['fault-heal', cutId],
  ]);
  // The request follows the confirmed cut and names the stable armed due,
  // not the later grant deadline of the placement record.
  const cut = io.calls.findIndex(call => call[0] === 'lab' && call[1] === 'fault-group');
  const sent = io.calls.findIndex(call => call[2] === 'sleep-request');
  assert.ok(cut < sent);
  const deadline = evidence.records.armed[1].armed.at(-1).deadline_ns;
  const grant = evidence.records.armed[1].deadlines.at(-1).deadline_ns;
  assert.equal(BigInt(grant) - BigInt(deadline), 250n * ms);
  assert.deepEqual(evidence.request.body, { execution, permit, boot: boot(4), nonce, not_after_ns: deadline });
  assert.equal(evidence.request.grant_deadline_ns, grant);
  assert.deepEqual(io.calls[sent].slice(3), [execution, permit, boot(4), nonce, deadline, installation, node(4),
    '4'.repeat(32), 'a'.repeat(32), '321', '99']);
  assert.equal(evidence.records.armed[0].armed.at(-1).deadline_ns, deadline);
  assert.deepEqual(evidence.request.result.published, { owner: 0, mode: '640', group: 'canaveral-supervisor', links: 1,
    size: JSON.stringify(evidence.request.body).length });
  // Only read verbs and the request pair reach the guests: no QMP, signal, rule or unit change.
  const verbs = new Set(io.calls.filter(call => call[0] === 'deploy' || call[0] === 'guest').map(call => call[2]));
  assert.deepEqual([...verbs].sort(), ['host-loss-units', 'inspect', 'mesh', 'ping', 'proof4-clock', 'proof4-receipts',
    'proof4-scope', 'sleep-clear', 'sleep-request', 'status', 'supervisor', 'vm']);
  assert.deepEqual(evidence.result.sleep_sequence, ['paused', 'empty', 'woke']);
  const timeline = Object.fromEntries(Object.entries(evidence.result.target_boot_clock_ns).map(([key, value]) => [key, BigInt(value)]));
  assert.ok(timeline.request_written <= timeline.paused && timeline.paused < timeline.supervisor_deadline);
  assert.equal(timeline.grant_deadline - timeline.supervisor_deadline, 250n * ms);
  assert.ok(timeline.supervisor_deadline <= timeline.empty && timeline.empty_after_deadline <= 2_200n * ms);
  assert.ok(timeline.woke - timeline.supervisor_deadline >= 10n * second);
  // The stop record follows the wake; the empty scope bounds the halt.
  assert.ok(timeline.woke < timeline.stop);
  assert.deepEqual(evidence.records.after.stops.map(row => [row.cause, row.deadline_ns]), [['unrequested', grant]]);
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', request: 'removed', sleep: 'woke', status: 'confirmed' });
  assert.equal(evidence.request.clear.outcome, 'removed');
  assert.equal(io.state.file, null);
  assert.ok(evidence.result.claim.length === 3 && evidence.result.does_not_prove.some(line => /no operating system slept/.test(line)));
  assert.match(evidence.scope, /Workload VM pause rehearsal only; no operating system sleeps/);
  for (const stage of ['before', 'expired', 'woke']) {
    const set = evidence.pings.filter(row => row.stage === stage);
    const overlay = set.filter(row => row.kind === 'overlay');
    assert.deepEqual(overlay.map(row => `${row.from}>${row.to}`), ['cvl-lab-h1>cvl-lab-h2', 'cvl-lab-h2>cvl-lab-h1']);
    assert.ok(overlay.every(row => (row.received > 0) === (stage === 'before')), stage);
    assert.ok(set.find(row => row.kind === 'underlay' && row.to === 'cvl-lab-h2').received > 0);
    assert.equal(set.filter(row => row.kind === 'underlay' && row.to.startsWith('cvl-lab-c') && row.received > 0).length,
      stage === 'before' ? 3 : 0);
  }
  // The heal follows every post-wake observation, and the clear follows the heal.
  const heal = io.calls.findIndex(call => call[0] === 'lab' && call[1] === 'fault-heal');
  assert.ok(io.calls.findLastIndex(call => call[2] === 'ping') < heal);
  assert.ok(heal < io.calls.findIndex(call => call[2] === 'sleep-clear'));
  assert.deepEqual(guestCalls(io, 'sleep-clear').map(call => call.slice(3)), [[execution, nonce]]);
});

test('phase1 pause expiry fails a QEMU in the scope after the deadline or wake, a replacement while paused or mesh after expiry', async () => {
  for (const [scenario, pattern] of [
    [{ noHalt: true }, /observed QEMU was still in the execution scope after the deadline/],
    [{ noHalt: true }, /observed QEMU was still in the execution scope after the wake/],
    [{ relaunch: true }, /QEMU other than the observed one \(PID 400\) was in the execution scope after the wake/],
    [{ pidChanged: true }, /QEMU other than the observed one \(PID 322\) was in the execution scope before the deadline/],
    [{ meshLeak: true }, /mesh ping cvl-lab-h1 to cvl-lab-h2 succeeded after expiry/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', JSON.stringify(scenario));
    assert.ok(evidence.result.failures.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
    assert.equal(evidence.result.claim.length, 0);
  }
  // A VM that outlived its deadline leaves no empty record, and the cleanup still removes the request.
  const { evidence } = await run({}, { noHalt: true });
  assert.deepEqual(evidence.result.sleep_sequence, ['paused', 'failed', 'woke']);
  assert.deepEqual([evidence.cleanup.request, evidence.cleanup.sleep], ['removed', 'woke']);
});

test('phase1 pause expiry is inconclusive on a refusal, failure, helper-only scope, wrong timing, leaked cut or unconfirmed cleanup', async () => {
  for (const [scenario, pattern] of [
    [{ helperOnly: true }, /non-QEMU process stayed in the execution scope after the deadline/],
    [{ helperOnly: true }, /records were paused → failed → woke, not paused → empty → woke/],
    [{ helperOnly: true }, /reported the lab sleep failed: watchdog_not_observed/],
    [{ daemonRefuses: true }, /reported the lab sleep refused: deadline/],
    [{ failEvent: true }, /reported the lab sleep failed: pause_unconfirmed/],
    [{ noWake: true }, /records were paused → empty, not/],
    [{ wakeEarly: true }, /wake is not shown ten seconds after the deadline/],
    [{ stopCause: 'requested' }, /not recorded as the supervisor's own halt under the requested arm/],
    [{ stopDue: true }, /not recorded as the supervisor's own halt under the requested arm/],
    [{ stopAt: '-1000' }, /stop preceded the deadline or the empty scope/],
    [{ stopAt: '100' }, /stop preceded the deadline or the empty scope/],
    [{ stopAt: '16000' }, /stop was recorded later than 5 s after the wake/],
    [{ linked: true }, /request: The sleep request was not confirmed written/],
    [{ otherPath: true }, /request: The sleep request was not confirmed written/],
    [{ cutLeak: true }, /control path to cvl-lab-c1 is not shown cut/],
    [{ dataDown: true }, /direct data path to cvl-lab-h2 is not shown available/],
    [{ meshRenewalLeak: true }, /mesh deadline moved during the cut/],
    [{ renewalLeak: true }, /renewal got through|granted the original execution during the cut|not stable under the cut/],
    [{ restart: 'cvl-lab-c2' }, /cvl-lab-c2: daemon restarted/],
    [{ cutTo: 'cvl-lab-c1,cvl-lab-c2' }, /cut from the target to every voter was not confirmed/],
    [{ requestFails: true }, /request: The sleep request was not confirmed written/],
    [{ leaseS: 45 }, /armed deadline is too close for a sleep request; no request was sent/],
    [{ clearForeign: true }, /sleep request was not confirmed removed/],
    [{ healFails: true }, /recovery was not confirmed/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.notEqual(evidence.status, 'passed', JSON.stringify(scenario));
    assert.ok(evidence.result.missing.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.missing}`);
    assert.equal(evidence.result.failures.length, 0, `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
  }
  const cleanup = async scenario => (await run({}, scenario)).evidence.cleanup;
  assert.deepEqual(await cleanup({ daemonRefuses: true }), { cut: 'confirmed', request: 'removed', sleep: 'refused', status: 'confirmed' });
  // A failure before the pause wakes the supervisor at once: settled, but graded inconclusive above.
  assert.deepEqual(await cleanup({ failEvent: true }), { cut: 'confirmed', request: 'removed', sleep: 'woke', status: 'confirmed' });
  assert.equal((await cleanup({ noWake: true })).sleep, 'paused_unwoken');
  assert.deepEqual(await cleanup({ clearForeign: true }), { cut: 'confirmed', request: 'foreign', sleep: 'woke', status: 'unconfirmed' });
  assert.equal((await cleanup({ healFails: true })).status, 'unconfirmed');
  // A refused create left nothing: the clear finds no request and no record is expected.
  const { io, evidence } = await run({}, { requestFails: true });
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', request: 'absent', sleep: 'none', status: 'confirmed' });
  assert.equal(io.state.clears, 1);
  // Nothing is requested when the arming checks fail.
  const { io: close } = await run({}, { leaseS: 45 });
  assert.deepEqual(guestCalls(close, 'sleep-request'), []);
  assert.deepEqual(guestCalls(close, 'sleep-clear'), []);
});

test('phase1 pause expiry grades missing evidence as inconclusive and never passes on a partial record', async () => {
  const { planned, evidence } = await run();
  assert.equal(evidence.status, 'passed');
  const strip = edit => {
    const copy = structuredClone(evidence);
    edit(copy);
    return assessPauseExpiry(planned, copy);
  };
  const sleepEdit = fn => copy => { copy.records.after.sleep = fn(copy.records.after.sleep); delete copy.records.latest; };
  for (const [edit, pattern] of [
    [copy => { delete copy.clocks['cvl-lab-h2'].after; }, /cvl-lab-h2: clock calibration missing calibration/],
    [copy => { delete copy.request.created; }, /sleep request was not confirmed written/],
    [copy => { copy.request.mac_sent_ns = '1'; }, /not sent after the cut was confirmed/],
    [copy => { copy.request.body.permit = '8'; }, /not the execution's only launch permit/],
    [copy => { copy.request.deadline_count += 1; }, /applied another deadline after the request/],
    [copy => { copy.request.armed_count += 1; }, /applied another deadline after the request/],
    [copy => { copy.request.grant_deadline_ns = copy.request.body.not_after_ns; }, /applied another deadline after the request/],
    [sleepEdit(rows => rows.map(row => (row.event === 'empty'
      ? { ...row, boot_ns: String(BigInt(row.deadline_ns) + 2_200_000_001n) } : row))), /empty scope was confirmed later than 2.2 s/],
    [sleepEdit(rows => rows.map(row => (row.event === 'empty'
      ? { ...row, boot_ns: String(BigInt(row.deadline_ns) - 1n) } : row))), /scope emptied before the deadline/],
    [copy => { copy.records = {}; }, /No supervisor records read/],
    [copy => { copy.records.after.stops = []; delete copy.records.latest; }, /recorded no single stop/],
    [sleepEdit(rows => rows.slice(0, 2)), /records were paused → empty, not/],
    [sleepEdit(rows => [rows[1], rows[0], rows[2]]), /records were empty → paused → woke/],
    [sleepEdit(rows => rows.map(row => ({ ...row, deadline_ns: '1' }))), /record does not name the request's execution, permit, boot and deadline/],
    [sleepEdit(rows => [...rows, { ...rows[0], nonce: '00000000-0000-4000-8000-000000000000' }]), /another nonce/],
    [sleepEdit(rows => rows.map(row => (row.event === 'paused' ? { ...row, boot_ns: '1' } : row))), /pause is not shown after the request/],
    [copy => { copy.vm = copy.vm.filter(row => row.stage !== 'healed'); }, /No VM read after the heal/],
    [copy => { copy.vm = copy.vm.filter(row => row.stage !== 'round'); }, /same QEMU was not shown in the scope while paused/],
    [copy => { copy.binding = { bound: false }; }, /QEMU was not bound before the request/],
    [copy => { copy.mesh = []; }, /No mesh kernel deadline/],
    [copy => { copy.pings = copy.pings.filter(row => row.stage !== 'woke'); }, /No placed mesh ping cvl-lab-h1 to cvl-lab-h2 after the wake/],
    [copy => { copy.pings = copy.pings.map(row => ({ ...row, boot: boot(9) })); }, /No placed mesh ping/],
    [copy => { copy.receipts = {}; }, /cvl-lab-c1: no heartbeat receipts/],
    [copy => { copy.identities.after = {}; }, /no unit identity after the rehearsal/],
    [copy => { delete copy.request.clear; }, /sleep request was not confirmed removed/],
    [copy => { copy.errors = ['observe: lost']; }, /observe: lost/],
  ]) {
    const result = strip(edit);
    assert.notEqual(result.verdict, 'passed', String(pattern));
    assert.ok(result.missing.some(line => pattern.test(line)), `${pattern}: ${result.missing}`);
  }
  // A successful mesh ping the clocks cannot place is never counted as a pass.
  const unplaced = strip(copy => {
    for (const row of copy.pings) if (row.stage === 'woke' && row.from === 'cvl-lab-h2' && row.kind === 'overlay') row.received = 5;
    delete copy.clocks['cvl-lab-h2'].after;
  });
  assert.equal(unplaced.verdict, 'inconclusive');
  assert.ok(unplaced.missing.some(line => /succeeded at a time the clocks cannot place/.test(line)));
  // A QEMU in the scope after the heal is a failure; a helper there is not.
  const healed = structuredClone(evidence);
  healed.vm.find(row => row.stage === 'healed').qemu = [qemuRow({ pid: 900, start_ticks: '1' })];
  assert.ok(assessPauseExpiry(planned, healed).failures.some(line => /PID 900\) was in the execution scope after the heal/.test(line)));
  const helper = structuredClone(evidence);
  Object.assign(helper.vm.find(row => row.stage === 'healed').scope, { populated: true, others: 1 });
  const graded = assessPauseExpiry(planned, helper);
  assert.deepEqual([graded.verdict, graded.failures], ['inconclusive', []]);
  // The empty scope may come as late as 2.2 s after the due, not later.
  const edge = structuredClone(evidence);
  for (const row of edge.records.after.sleep) if (row.event === 'empty') row.boot_ns = String(BigInt(row.deadline_ns) + 2_200_000_000n);
  delete edge.records.latest;
  assert.equal(assessPauseExpiry(planned, edge).verdict, 'passed');
  // A wake that left the VM running is not a settled sleep.
  const resumed = structuredClone(evidence);
  resumed.records.after.sleep = resumed.records.after.sleep.map(row => (row.event === 'woke'
    ? { ...row, event: 'failed', reason: 'resumed' } : row));
  assert.deepEqual([pauseExpiryCleanup(resumed).sleep, pauseExpiryCleanup(resumed).status], ['resumed', 'unconfirmed']);
  // Cleanup reads the sleep records: no record after an existing request is unconfirmed.
  const silent = structuredClone(evidence);
  silent.records.after.sleep = [];
  assert.equal(pauseExpiryCleanup(silent).sleep, 'unreported');
  assert.equal(pauseExpiryCleanup(silent).status, 'unconfirmed');
});

test('phase1 pause expiry requests the armed due rather than the grant deadline and grades the stop the supervisor writes after the wake', async () => {
  // The supervisor refuses a request naming the grant deadline; the runner never sends one.
  const { evidence } = await run();
  const armed = evidence.records.armed[1];
  assert.notEqual(evidence.request.body.not_after_ns, armed.deadlines.at(-1).deadline_ns);
  assert.equal(evidence.request.body.not_after_ns, armed.armed.at(-1).deadline_ns);
  assert.ok(armed.armed.at(-1).seq > armed.deadlines.at(-1).seq);
  // No placement deadline or armed record after the request: no fresh arm, renewal or relaunch.
  const after = evidence.records.after;
  assert.deepEqual([after.deadline_count, after.armed_count], [evidence.request.deadline_count, evidence.request.armed_count]);
  assert.equal(after.launches.length, 1);
  // A stop recorded right after the empty scope, before the wake, also passes.
  const early = await run({}, { stopAt: '250' });
  assert.equal(early.evidence.status, 'passed', JSON.stringify(early.evidence.result.missing));
  assert.ok(BigInt(early.evidence.result.target_boot_clock_ns.stop) < BigInt(early.evidence.result.target_boot_clock_ns.woke));
  // A deadline applied while the supervisor sleeps is a failure: it must refuse renewal then.
  const fresh = await run({}, { armWhilePaused: true });
  assert.equal(fresh.evidence.status, 'failed');
  assert.ok(fresh.evidence.result.failures.includes('The supervisor armed a new deadline while paused.'));
  // A request with a second link, or at another path, is not confirmed; the clear still removes it.
  for (const scenario of [{ linked: true }, { otherPath: true }]) {
    const { evidence: graded } = await run({}, scenario);
    assert.equal(graded.request.created, undefined);
    assert.equal(graded.cleanup.request, 'removed');
    assert.equal(graded.status, 'inconclusive');
  }
});

test('phase1 pause expiry heals the cut and removes its request on interruption and grades the run inconclusive', async () => {
  const { io, evidence } = await run({}, { interruptAtRound: 3 });
  assert.equal(evidence.interrupted.signal, 'SIGTERM');
  assert.equal(evidence.status, 'inconclusive');
  assert.ok(evidence.result.missing.includes('Interrupted by SIGTERM.'));
  assert.deepEqual(labCalls(io).map(call => call[0]), ['fault-group', 'fault-heal']);
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', request: 'removed', sleep: 'paused_unwoken', status: 'unconfirmed' });
  assert.equal(io.state.file, null);
  assert.ok(!io.calls.some(call => call[0] === 'guest' && call[2] === 'ping' && io.calls.indexOf(call) >
    io.calls.findIndex(other => other[0] === 'lab' && other[1] === 'fault-heal')));
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
  // A request call cut off after the file was linked is still removed by its nonce.
  const { io: lost, evidence: cut } = await run({}, { requestLost: true });
  assert.equal(cut.request.created, undefined);
  assert.equal(cut.cleanup.request, 'removed');
  assert.equal(lost.state.file, null);
  assert.ok(cut.result.missing.some(line => /request: The sleep request was not confirmed written: Guest transfer/.test(line)));
});

// A host guest tree beneath LAB_GUEST: the execution's scope with QEMU (PID
// 321) and a helper (PID 500), the daemon (900) and supervisor (901), the
// supervisor journal and stubs for stat, systemctl, runuser, journalctl, mv
// and ping. Absolute guest paths in the script are rewritten beneath it. The
// mv stub has GNU mv -n -T semantics: it never replaces an existing name.
function helperFixture(t) {
  const root = mkdtempSync('/tmp/cvl-pause-guest.');
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const guest = join(root, 'g');
  const bin = join(root, 'bin');
  const scope = join(guest, 'sys/fs/cgroup', executionScope(execution));
  for (const dir of [bin, join(guest, 'opt/canaveral-lab-managed'), join(guest, 'proc/sys/kernel/random'), join(guest, 'etc'),
    join(guest, 'run/canaveral-core'), join(guest, 'proc/321'), join(guest, 'proc/500'), join(guest, 'proc/900'),
    join(guest, 'proc/901'), join(guest, 'usr/bin'), join(guest, 'usr/lib/canaveral-core'), join(guest, 'var/lib/canaveral-core'),
    scope, join(guest, 'run')]) mkdirSync(dir, { recursive: true });
  const files = {
    'proc/sys/kernel/random/boot_id': boot(4) + '\n', 'proc/uptime': '100.00 10.00\n', 'etc/canaveral-lab-guest': '',
    'var/lib/canaveral-core/node-enrolment.json': JSON.stringify({ installation_id: installation, node_id: node(4) }),
    [join('sys/fs/cgroup', executionScope(execution), 'cgroup.events')]: 'populated 1\nfrozen 0\n',
    [join('sys/fs/cgroup', executionScope(execution), 'cgroup.procs')]: '321\n500\n',
    'proc/321/cgroup': `0::${executionScope(execution)}\n`,
    'proc/321/stat': '321 (qemu-system-aar) S 1 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 3 0 99 0 0\n',
    'proc/500/cgroup': `0::${executionScope(execution)}\n`,
    'usr/bin/qemu-system-aarch64': '', 'usr/lib/canaveral-core/canaverald': '',
    'run/canaveral-core/mesh-status.json': JSON.stringify({ stateDirectory: '/var/lib/canaveral-core/mesh', observedAt: 1766000000,
      gate: 'open', condition: 'mesh_enforced', peers: [], kernelDeadline: [boot(4), { secs: 1300, nanos: 250000000 }], grantRevision: 7 }),
  };
  for (const [path, text] of Object.entries(files)) writeFileSync(join(guest, path), text);
  writeFileSync(join(root, 'swtpm'), '');
  symlinkSync(join(guest, 'usr/bin/qemu-system-aarch64'), join(guest, 'proc/321/exe'));
  symlinkSync(join(root, 'swtpm'), join(guest, 'proc/500/exe'));
  symlinkSync(join(guest, 'usr/lib/canaveral-core/canaverald'), join(guest, 'proc/900/exe'));
  const journal = (...lines) => writeFileSync(join(root, 'journal'), lines.map(line =>
    (typeof line === 'string' ? line : JSON.stringify(line))).join('\n') + '\n');
  const placement = fields => ({ target: 'canaveral::vm_placement_evidence', fields: { execution, boot: boot(4), ...fields } });
  const sleepEvent = fields => ({ target: 'canaveral::lab_sleep_evidence', fields: { execution, permit, boot: boot(4), nonce,
    deadline_ns: '200000000000', ...fields } });
  // As the supervisor writes them: the placement deadline carries the grant
  // deadline, the armed record after it the due 250 ms earlier, with no nonce.
  const arm = (due, at) => ({ target: 'canaveral::lab_sleep_evidence', fields: { event: 'armed', execution, permit, boot: boot(4),
    boot_ns: at, deadline_ns: due, message: 'lab sleep rehearsal' } });
  const armed = [
    'not json',
    placement({ event: 'launch', permit, dispatched_ns: '10', returned_ns: '20', state: 'running', message: 'protected VM launch dispatched' }),
    placement({ event: 'deadline', deadline_ns: '190250000000' }),
    arm('190000000000', '30000000000'),
    { target: 'canaveral::vm_placement_evidence', fields: { event: 'deadline', execution: node(9), boot: boot(4), deadline_ns: '1' } },
    placement({ event: 'deadline', deadline_ns: '200250000000' }),
    arm('200000000000', '40000000000'),
  ];
  journal(...armed);
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  stub('id', '#!/bin/sh\n[ "$1" = -g ] && [ "$2" = canaveral-supervisor ] || exit 9\necho "${LAB_GID:-601}"\n');
  stub('chgrp', '#!/bin/sh\n[ "$1" = -- ] && [ "$2" = 601 ] && [ -e "$3" ] || exit 9\n');
  stub('stat', `#!/bin/bash
path=\${@: -1}
case $2 in
  '%u:%a') if [[ -d $path ]]; then echo "\${LAB_DIR_STAT:-0:700}"; else echo "\${LAB_FILE_STAT:-0:600}"; fi ;;
  '%u:%a:%h') echo "\${LAB_FILE_STAT:-0:600}:$(ls -ld "$path" | awk '{print $2}')" ;;
  '%u:%g:%a') echo "\${LAB_DIR_STAT:-0:601:750}" ;;
  '%u:%g:%a:%h') echo "\${LAB_READY_STAT:-0:601:640}:$(ls -ld "$path" | awk '{print $2}')" ;;
  '%u:%g:%a:%h:%s') echo "\${LAB_PUBLISHED_STAT:-0:601:640}:$(ls -ld "$path" | awk '{print $2}'):$(wc -c < "$path" | tr -d ' ')" ;;
  '%u:%s') echo "\${LAB_FILE_UID:-0}:$(wc -c < "$path" | tr -d ' ')" ;;
  '%u') echo "\${LAB_FILE_UID:-0}" ;;
  '%s') wc -c < "$path" | tr -d ' ' ;;
  *) exit 9 ;;
esac
`);
  stub('systemctl', `#!/bin/bash
[[ $1 == show && $2 == -p && $4 == --value ]] || exit 9
case $5:$3 in
  canaveral-core.service:ActiveState) echo active ;;
  canaveral-core.service:InvocationID) echo "\${LAB_CORE_INVOCATION:-${'1'.repeat(32)}}" ;;
  canaveral-core.service:MainPID) echo 900 ;;
  canaveral-supervisor.service:ActiveState) echo "\${LAB_SUPERVISOR_STATE:-active}" ;;
  canaveral-supervisor.service:InvocationID) echo ${'a'.repeat(32)} ;;
  canaveral-supervisor.service:MainPID) echo 901 ;;
  *) exit 9 ;;
esac
`);
  stub('runuser', '#!/bin/bash\n[[ $1 == -u && $2 == canaveral-core && $3 == -- ]] || exit 9\nshift 3\nexec "$@"\n');
  stub('journalctl', `#!/bin/bash\necho "$@" > "${join(root, 'journal-args')}"\ncat "${join(root, 'journal')}"\n`);
  // LAB_RACE makes another request appear just before the rename; LAB_TAMPER
  // changes the published bytes after it.
  stub('mv', `#!/bin/bash
[[ $1 == -n && $2 == -T && $3 == -- && $# == 5 ]] || exit 9
if [[ -d $4 && ! -e $5 ]]; then exec /bin/mv -- "$4" "$5"; fi
printf '%s\\n' "$4 $5" >> "${join(root, 'mv-args')}"
[[ -z \${LAB_RACE:-} ]] || printf '{}' > "$5"
if [[ -e $5 || -L $5 ]]; then exit 1; fi
/bin/mv -- "$4" "$5" || exit 1
[[ -z \${LAB_TAMPER:-} ]] || printf ' ' >> "$5"
`);
  // ping: LAB_PING picks a reply; ip netns exec records and runs it.
  stub('ping', `#!/bin/bash
printf '%s\\n' "$*" >> "${join(root, 'ping-args')}"
case $LAB_PING in
  ok) echo "5 packets transmitted, 5 received, 0% packet loss" ;;
  silent) echo "5 packets transmitted, 0 received, 100% packet loss"; exit 1 ;;
  eperm) echo "ping: sendmsg: Operation not permitted"; echo "5 packets transmitted, 0 received, +5 errors, 100% packet loss"; exit 1 ;;
  unreachable) echo "ping: connect: Network is unreachable"; exit 2 ;;
  weird) echo "surprise"; exit 2 ;;
esac
`);
  stub('ip', `#!/bin/bash\n[[ $1 == netns && $2 == exec && $3 == cvl-mesh ]] || exit 9\nshift 3\nprintf 'netns ' >> "${join(root, 'ping-args')}"\nexec "$@"\n`);
  const script = readFileSync(fileURLToPath(new URL('./pause-expiry-guest.sh', import.meta.url)), 'utf8')
    .replaceAll('$EUID != 0', '1 == 0')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc|sys)\//g, match => '$LAB_GUEST' + match);
  const owner = slot => writeFileSync(join(guest, 'opt/canaveral-lab-managed/owner'),
    JSON.stringify({ build_sha256: build, guest: 'cvl-lab-' + slot, address: '192.168.104.6' }));
  const endpoint = slot => (slot === 'h1' ? '198.18.124.5' : slot === 'h2' ? '198.18.124.6' : `198.18.124.${slot.slice(1)}`);
  const call = (slot, operation, args = [], env = {}) => {
    owner(env.OWNER ?? slot);
    return spawnSync('/bin/bash', ['-c', script, 'pause-expiry-guest', build, 'cvl-lab-' + slot, endpoint(slot), operation, ...args],
      { cwd: guest, encoding: 'utf8', env: { ...process.env, PATH: bin + ':' + process.env.PATH, LAB_GUEST: guest, ...env } });
  };
  const sleepDir = join(guest, 'run/canaveral-lab-sleep');
  return { root, guest, scope, call, journal, armed, placement, sleepEvent, sleepDir, request: join(sleepDir, `${execution}.json`),
    temp: join(sleepDir, `.${execution}.${nonce}.tmp`) };
}

const requestArgs = (overrides = {}) => Object.values({ execution, permit, boot: boot(4), nonce, not_after: '200000000000',
  installation, node: node(4), core: '1'.repeat(32), supervisor: 'a'.repeat(32), pid: '321', start: '99', ...overrides });

test('phase1 pause expiry guest reads the execution scope, its QEMU and the supervisor\'s placement and sleep records', t => {
  const fixture = helperFixture(t);
  const live = fixture.call('h1', 'vm', [execution]);
  assert.equal(live.status, 0, live.stderr);
  const scope = executionScope(execution);
  assert.deepEqual(JSON.parse(live.stdout.replaceAll(fixture.guest, '')), { boot: boot(4), sampled_boottime_ns: '100000000000',
    scope: { path: scope, present: true, populated: true, members: 2, others: 1 },
    qemu: [{ pid: 321, exe: managedQemu, start_ticks: '99', state: 'S', cgroup: scope }], request: { present: false, nonce: null } });
  assert.equal(vmBinding(JSON.parse(live.stdout.replaceAll(fixture.guest, '')), execution, boot(4)).bound, true);
  // After the halt only the helper may remain; it is counted, not reported as a VM.
  writeFileSync(join(fixture.scope, 'cgroup.procs'), '500\n');
  const helper = JSON.parse(fixture.call('h1', 'vm', [execution]).stdout);
  assert.deepEqual([helper.qemu, helper.scope.populated, helper.scope.others], [[], true, 1]);
  assert.match(fixture.call('h1', 'vm', ['x']).stderr, /invalid execution/);
  assert.match(fixture.call('c1', 'vm', [execution]).stderr, /host slot only/);
  assert.match(fixture.call('h1', 'vm', [execution], { OWNER: 'h2' }).stderr, /owner differs/);

  // The stop follows the wake and carries the grant deadline, as the supervisor writes it.
  fixture.journal(...fixture.armed,
    fixture.placement({ event: 'launch', permit: '-1' }),
    fixture.sleepEvent({ event: 'paused', boot_ns: '150000000000' }),
    fixture.sleepEvent({ event: 'empty', boot_ns: '200200000000' }),
    fixture.sleepEvent({ event: 'woke', boot_ns: '210100000000' }),
    fixture.placement({ event: 'stop', permit, stopped_ns: '210150000000', cause: 'unrequested', deadline_ns: '200250000000' }),
    fixture.sleepEvent({ event: 'refused', nonce: null, boot_ns: '1', deadline_ns: null, reason: 'not running; <x>' }),
    fixture.sleepEvent({ event: 'resumed', boot_ns: '1' }),
    fixture.sleepEvent({ event: 'paused', nonce: 'not-a-uuid', boot_ns: '1' }),
    fixture.sleepEvent({ event: 'paused', permit: null, boot_ns: '1' }),
    fixture.sleepEvent({ event: 'armed', boot_ns: '1' }),
    fixture.sleepEvent({ event: 'armed', nonce: null, boot_ns: '1', deadline_ns: null }),
    { target: 'canaveral::lab_sleep_evidence', fields: { event: 'paused', execution: node(9), nonce, boot_ns: '1' } });
  const read = fixture.call('h1', 'supervisor', [execution]);
  assert.equal(read.status, 0, read.stderr);
  const rows = JSON.parse(read.stdout);
  assert.match(readFileSync(join(fixture.root, 'journal-args'), 'utf8'), /^-b -u canaveral-supervisor.service -o cat --no-pager$/m);
  assert.deepEqual(rows.launches, [{ seq: 0, boot: boot(4), permit, dispatched_ns: '10', returned_ns: '20', state: 'running' }]);
  assert.deepEqual([rows.deadlines, rows.deadline_count], [[{ seq: 1, boot: boot(4), deadline_ns: '190250000000' },
    { seq: 3, boot: boot(4), deadline_ns: '200250000000' }], 2]);
  // Armed records are kept apart from the sleep events, with the due each announced.
  assert.deepEqual([rows.armed, rows.armed_count], [[
    { seq: 2, boot: boot(4), permit, boot_ns: '30000000000', deadline_ns: '190000000000' },
    { seq: 4, boot: boot(4), permit, boot_ns: '40000000000', deadline_ns: '200000000000' }], 2]);
  assert.deepEqual(rows.stops, [{ seq: 9, boot: boot(4), permit, stopped_ns: '210150000000', cause: 'unrequested',
    requested_ns: null, deadline_ns: '200250000000' }]);
  assert.deepEqual(rows.sleep.map(row => [row.seq, row.event]), [[6, 'paused'], [7, 'empty'], [8, 'woke'], [10, 'refused']]);
  assert.deepEqual(rows.sleep[0], { seq: 6, event: 'paused', execution, permit, boot: boot(4), nonce, boot_ns: '150000000000',
    deadline_ns: '200000000000', reason: null });
  assert.equal(rows.sleep[3].reason, 'unprintable');
  assert.equal(rows.invalid, 6);
  assert.equal(rows.seq, undefined);
  const state = armedState({ ...rows, stops: [], sleep: [], invalid: 0 }, execution, boot(4));
  assert.deepEqual([state.armed, state.deadline_ns, state.grant_deadline_ns], [true, '200000000000', '200250000000']);
  assert.match(fixture.call('c1', 'supervisor', [execution]).stderr, /host slot only/);
});

test('phase1 pause expiry guest writes one exact private sleep request only for the bound live VM and armed deadline', t => {
  const fixture = helperFixture(t);
  const made = fixture.call('h1', 'sleep-request', requestArgs());
  assert.equal(made.status, 0, made.stderr);
  const body = { execution, permit, boot: boot(4), nonce, not_after_ns: '200000000000' };
  assert.deepEqual(JSON.parse(made.stdout.replaceAll(fixture.guest, '')), { boot: boot(4), sampled_boottime_ns: '100000000000',
    written_boottime_ns: '100000000000', path: sleepRequestPath(execution), request: body,
    published: { owner: 0, mode: '640', group: 'canaveral-supervisor', links: 1, size: JSON.stringify(body).length } });
  // Published by one no-clobber rename of the temporary name, never by a second link.
  assert.deepEqual(readFileSync(join(fixture.root, 'mv-args'), 'utf8').split('\n'), [`${fixture.temp} ${fixture.request}`, '']);
  assert.equal(readFileSync(fixture.request, 'utf8'), JSON.stringify(body));
  assert.deepEqual(Object.keys(JSON.parse(readFileSync(fixture.request, 'utf8'))), ['execution', 'permit', 'boot', 'nonce', 'not_after_ns']);
  assert.equal(statSync(fixture.request).mode & 0o777, 0o640);
  assert.equal(statSync(fixture.request).nlink, 1);
  assert.equal(statSync(fixture.sleepDir).mode & 0o777, 0o750);
  assert.ok(!existsSync(fixture.temp));
  assert.equal(JSON.parse(fixture.call('h1', 'vm', [execution]).stdout).request.nonce, nonce);
  // A second request for the execution is refused and leaves the first.
  const again = fixture.call('h1', 'sleep-request', requestArgs({ nonce: '00000000-0000-4000-8000-000000000001' }));
  assert.match(again.stderr, /already exists/);
  assert.equal(readFileSync(fixture.request, 'utf8'), JSON.stringify(body));
  rmSync(fixture.request);

  const qemuStat = start => `321 (qemu-system-aar) S 1 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 3 0 ${start} 0 0\n`;
  for (const [label, args, setup, env, pattern] of [
    ['control slot', requestArgs(), () => {}, { OWNER: 'c1' }, /owner differs/],
    ['other boot', requestArgs({ boot: boot(5) }), () => {}, {}, /guest boot differs/],
    ['restarted daemon', requestArgs(), () => {}, { LAB_CORE_INVOCATION: '2'.repeat(32) }, /daemon is not the recorded live unit/],
    ['stopped supervisor', requestArgs(), () => {}, { LAB_SUPERVISOR_STATE: 'inactive' }, /supervisor is not the recorded live unit/],
    ['other installation', requestArgs({ installation: node(8) }), () => {}, {}, /another installation or node/],
    ['other node', requestArgs({ node: node(5) }), () => {}, {}, /another installation or node/],
    ['empty scope', requestArgs(), f => writeFileSync(join(f.scope, 'cgroup.events'), 'populated 0\n'), {}, /scope is not populated/],
    ['other PID', requestArgs({ pid: '322' }), () => {}, {}, /observed QEMU is not in the execution scope/],
    ['restarted QEMU', requestArgs(), f => writeFileSync(join(f.guest, 'proc/321/stat'), qemuStat(100)), {}, /observed QEMU changed/],
    ['zombie', requestArgs(), f => writeFileSync(join(f.guest, 'proc/321/stat'), qemuStat(99).replace(' S ', ' Z ')), {}, /observed QEMU changed/],
    ['other permit', requestArgs({ permit: '8' }), () => {}, {}, /not the one the supervisor armed/],
    ['old deadline', requestArgs({ not_after: '190000000000' }), () => {}, {}, /not the one the supervisor armed/],
    // The placement record's grant deadline is not the armed due: the supervisor would refuse it.
    ['grant deadline', requestArgs({ not_after: '200250000000' }), () => {}, {}, /not the one the supervisor armed/],
    ['stale arm', requestArgs(), f => f.journal(...f.armed, f.placement({ event: 'deadline', deadline_ns: '205250000000' })),
      {}, /not the one the supervisor armed/],
    ['unpaired arm', requestArgs(), f => f.journal(...f.armed.slice(0, -2), f.placement({ event: 'deadline', deadline_ns: '202000000000' }),
      f.armed.at(-1)), {}, /does not belong to the last placement deadline/],
    ['used request', requestArgs(), f => f.journal(...f.armed, f.sleepEvent({ event: 'refused', nonce: null, reason: 'file' })),
      {}, /not the one the supervisor armed/],
    ['stopped', requestArgs(), f => f.journal(...f.armed, f.placement({ event: 'stop', permit, stopped_ns: '1', cause: 'unrequested' })),
      {}, /not the one the supervisor armed/],
    ['too close', requestArgs(), f => writeFileSync(join(f.guest, 'proc/uptime'), '166.00 1.00\n'), {}, /too close/],
    ['worker in root group', requestArgs(), () => {}, { LAB_GID: '0' }, /invalid supervisor group/],
    ['other directory group', requestArgs(), f => mkdirSync(f.sleepDir), { LAB_DIR_STAT: '0:199:750' }, /not root-owned and private/],
    ['unreadable directory', requestArgs(), f => mkdirSync(f.sleepDir), { LAB_DIR_STAT: '0:601:700' }, /not root-owned and private/],
    ['unreadable request', requestArgs(), () => {}, { LAB_READY_STAT: '0:601:600' }, /incorrect sleep request group/],
    ['foreign published group', requestArgs(), () => {}, { LAB_PUBLISHED_STAT: '0:198:640' }, /published sleep request differs/],
    ['unsafe directory', requestArgs(), f => mkdirSync(f.sleepDir), { LAB_DIR_STAT: '0:777' }, /not root-owned and private/],
    ['foreign directory', requestArgs(), f => mkdirSync(f.sleepDir), { LAB_DIR_STAT: '1000:700' }, /not root-owned and private/],
    ['linked directory', requestArgs(), f => symlinkSync(f.root, f.sleepDir), {}, /not root-owned and private/],
    ['leftover temporary', requestArgs(), f => { mkdirSync(f.sleepDir); writeFileSync(f.temp, ''); }, {}, /temporary sleep request already exists/],
    ['racing request', requestArgs(), () => {}, { LAB_RACE: '1' }, /a sleep request for this execution already exists/],
    ['changed bytes', requestArgs(), () => {}, { LAB_TAMPER: '1' }, /published sleep request differs/],
    ['version 1 nonce', requestArgs({ nonce: '00000000-0000-1000-8000-000000000001' }), () => {}, {}, /invalid sleep request/],
    ['hex permit', requestArgs({ permit: '0x7' }), () => {}, {}, /invalid sleep request/],
  ]) {
    const each = helperFixture(t);
    setup(each);
    const result = each.call('h1', 'sleep-request', args, env);
    assert.notEqual(result.status, 0, label);
    assert.match(result.stderr, pattern, `${label}: ${result.stderr}`);
    // A racing request stays as it was and the temporary name is gone.
    if (label === 'racing request') assert.equal(readFileSync(each.request, 'utf8'), '{}');
    else assert.ok(!existsSync(each.request) || ['linked directory', 'changed bytes', 'foreign published group'].includes(label), label);
    assert.ok(!existsSync(each.temp) || label === 'leftover temporary', label);
  }
  assert.match(fixture.call('h1', 'sleep-request', requestArgs().slice(1)).stderr, /eleven arguments/);
});

test('phase1 pause expiry guest removes only the request its nonce wrote, idempotently and after an interrupted create', t => {
  const fixture = helperFixture(t);
  const clear = (env = {}) => {
    const result = fixture.call('h1', 'sleep-clear', [execution, nonce], env);
    assert.equal(result.status, 0, result.stderr);
    const { outcome, temp_removed: temp, present_after: present } = JSON.parse(result.stdout);
    return { outcome, temp, present };
  };
  // No directory, then no file: nothing to do.
  assert.deepEqual(clear(), { outcome: 'absent', temp: false, present: false });
  assert.equal(fixture.call('h1', 'sleep-request', requestArgs()).status, 0);
  assert.deepEqual(clear(), { outcome: 'removed', temp: false, present: false });
  assert.ok(!existsSync(fixture.request));
  assert.deepEqual(clear(), { outcome: 'absent', temp: false, present: false });
  // Interrupted before the rename, and with both names present.
  writeFileSync(fixture.temp, '{"execution"');
  assert.deepEqual(clear(), { outcome: 'absent', temp: true, present: false });
  const body = JSON.stringify({ execution, permit, boot: boot(4), nonce, not_after_ns: '200000000000' });
  writeFileSync(fixture.temp, body);
  writeFileSync(fixture.request, body);
  assert.deepEqual(clear(), { outcome: 'removed', temp: true, present: false });
  assert.ok(!existsSync(fixture.temp) && !existsSync(fixture.request));
  // Another nonce's request, a link or a file another user owns stays.
  writeFileSync(fixture.request, body.replace(nonce, '00000000-0000-4000-8000-000000000001'));
  assert.deepEqual(clear(), { outcome: 'foreign', temp: false, present: true });
  rmSync(fixture.request);
  writeFileSync(fixture.request, body);
  assert.deepEqual(clear({ LAB_FILE_UID: '1000' }), { outcome: 'foreign', temp: false, present: true });
  rmSync(fixture.request);
  symlinkSync(join(fixture.root, 'journal'), fixture.request);
  assert.deepEqual(clear(), { outcome: 'foreign', temp: false, present: true });
  assert.ok(existsSync(join(fixture.root, 'journal')));
  rmSync(fixture.request);
  assert.match(fixture.call('h1', 'sleep-clear', [execution, nonce], { LAB_DIR_STAT: '0:777' }).stderr, /not root-owned and private/);
  assert.match(fixture.call('h1', 'sleep-clear', [execution, 'x']).stderr, /invalid sleep request selector/);
  assert.match(fixture.call('c1', 'sleep-clear', [execution, nonce]).stderr, /host slot only/);
  for (const removed of ['managed-vm', 'pause-unit', 'resume', 'qmp']) {
    assert.match(fixture.call('h1', removed, [execution]).stderr, /unknown pause-expiry operation/, removed);
  }
});

test('phase1 pause expiry guest reads the mesh kernel deadline and classifies pings without their text', t => {
  const { root, call } = helperFixture(t);
  const mesh = call('h1', 'mesh');
  assert.equal(mesh.status, 0, mesh.stderr);
  assert.deepEqual(JSON.parse(mesh.stdout), { boot: boot(4), sampled_boottime_ns: '100000000000', gate: 'open',
    condition: 'mesh_enforced', observed_at: 1766000000, grant_revision: 7,
    kernel_deadline: { boot: boot(4), secs: '1300', nanos: '250000000' } });
  const ping = (kind, address, mode) => {
    const result = call('h1', 'ping', [kind, address, '5'], { LAB_PING: mode });
    assert.equal(result.status, 0, result.stderr);
    const { sent, received, error, started_boottime_ns: started } = JSON.parse(result.stdout);
    assert.equal(started, '100000000000');
    return { sent, received, error };
  };
  assert.deepEqual(ping('overlay', 'fd00::5', 'ok'), { sent: 5, received: 5, error: null });
  assert.deepEqual(ping('overlay', 'fd00::5', 'silent'), { sent: 5, received: 0, error: null });
  assert.deepEqual(ping('overlay', 'fd00::5', 'eperm'), { sent: 5, received: 0, error: 'send_errors' });
  assert.deepEqual(ping('overlay', 'fd00::5', 'unreachable'), { sent: 0, received: 0, error: 'unreachable' });
  assert.deepEqual(ping('underlay', '192.168.104.6', 'ok'), { sent: 5, received: 5, error: null });
  const args = readFileSync(join(root, 'ping-args'), 'utf8').split('\n');
  assert.equal(args[0], 'netns -6 -n -I cnvwg0 -c 5 -i 0.2 -W 1 fd00::5');
  assert.equal(args.at(-2), '-4 -n -c 5 -i 0.2 -W 1 192.168.104.6');
  assert.match(call('h1', 'ping', ['overlay', 'fd00::5', '5'], { LAB_PING: 'weird' }).stderr, /unexpected ping output/);
  assert.match(call('h1', 'ping', ['underlay', '10.0.0.1', '5']).stderr, /invalid underlay address/);
  assert.match(call('h1', 'ping', ['underlay', '192.168.104.255', '5']).stderr, /invalid underlay address/);
  assert.match(call('h1', 'ping', ['overlay', 'fd00::5;id', '5']).stderr, /invalid overlay address/);
  assert.match(call('h1', 'ping', ['overlay', 'fd00::5', '50']).stderr, /invalid ping count/);
  assert.match(call('h1', 'ping', ['arp', 'fd00::5', '5']).stderr, /unknown ping kind/);
});

test('phase1 pause expiry entry point refuses without the phase1 lab profile or owned slots before any guest call', t => {
  const root = mkdtempSync(join(tmpdir(), 'pause-expiry-entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), `#!/bin/sh\ntouch "${join(root, 'lima-called')}"\nexit 1\n`, { mode: 0o755 });
  const script = fileURLToPath(new URL('./pause-expiry.mjs', import.meta.url));
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  for (const args of [['--receipt=r.json', `--workload=${workload}`, '--target=cvl-lab-h1', join(root, 'run')],
    ['--receipt=r.json', '--target=cvl-lab-h1', `--clear-request=${execution},${nonce}`]]) {
    const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
    assert.equal(unprofiled.status, 1);
    assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
    const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
      env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
    assert.equal(empty.status, 1);
    assert.match(empty.stderr, /lab pause-expiry: Unexpected lab list output/);
  }
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
