// Offline tests for the phase1 VM pause-past-expiry rehearsal. None starts
// Lima, a guest, a fault, QEMU or a VM: the lab commands, guest verbs, QMP and
// clocks are simulated.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  assessPauseExpiry, executionScope, fixtureBinding, parsePauseExpiryArgs, pauseExpiryCleanup, pauseExpiryPlan,
  runPauseExpiry,
} from './pause-expiry.mjs';

const names = ['c1', 'c2', 'c3', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const execution = '40000000-0000-0000-0000-000000000001';
const workload = '50000000-0000-0000-0000-000000000001';
const cutId = 'd'.repeat(32);
const pauseId = 'e'.repeat(32);
const second = 1_000_000_000n;
const real0 = 1_766_000_000_000_000_000n;
const identity = '64768:77';
const retained = '/run/canaveral-lab-fault.AbCd1234';

function receipt(options = {}, voters = 3) {
  const slots = [...Array.from({ length: voters }, (_, i) => `cnv-lab-c${i + 1}`), 'cnv-lab-h1', 'cnv-lab-h2'];
  return {
    status: 'deployed', voters, build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40),
    installation_id: '30000000-0000-0000-0000-000000000001',
    roster: { membership: { voterSets: [slots.slice(0, voters).map((_, i) => node(i + 1))] } },
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: false, labLossTiming: false, ...options },
    guests: slots.map((guest, i) => ({
      guest, expected_role: i < voters ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 3}`, raft_port: i < voters ? 7101 : null,
      mesh: { namespace: 'cnv-mesh', host_link: 'cnv-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${i < voters ? i + 1 : i - voters + 5}`, port: 51820 },
      ...(i >= voters && { placement: { roster_loaded: true } }),
    })),
  };
}

const plan = (overrides = {}, deployed = receipt()) =>
  pauseExpiryPlan(deployed, { target: 'cnv-lab-h1', workload, receiptPath: '/lab/receipt.json', ...overrides });

test('phase1 pause expiry arguments name the receipt, workload reservation, target host and a new evidence directory', () => {
  const base = ['--receipt=r.json', `--workload=${workload}`, '--target=cnv-lab-h1'];
  assert.deepEqual(parsePauseExpiryArgs([...base, '--pause-s=150', '--cut-s=210', '/tmp/run']),
    { receiptPath: 'r.json', workload, target: 'cnv-lab-h1', pauseS: 150, cutS: 210, output: '/tmp/run' });
  assert.equal(parsePauseExpiryArgs([...base, '/tmp/run']).pauseS, undefined);
  assert.throws(() => parsePauseExpiryArgs(base), /one new evidence directory/);
  assert.throws(() => parsePauseExpiryArgs([...base, 'a', 'b']), /one new evidence directory/);
  assert.throws(() => parsePauseExpiryArgs([...base, '--target=cnv-lab-h2', '/tmp/run']), /repeated/);
  assert.throws(() => parsePauseExpiryArgs([...base, '--sleep=host', '/tmp/run']), /Unknown/);
  assert.throws(() => parsePauseExpiryArgs([...base, '--pause-s=3m', '/tmp/run']), /whole seconds/);
  assert.throws(() => parsePauseExpiryArgs(['--receipt=r.json', `--workload=${workload}`, '/tmp/run']), /--target is required/);
});

test('phase1 pause expiry plan cuts every voter, keeps the other host as data peer and bounds the pause and cut', () => {
  const planned = plan();
  assert.equal(planned.target.guest, 'cnv-lab-h1');
  assert.equal(planned.peer.guest, 'cnv-lab-h2');
  assert.deepEqual(planned.voters.map(slot => slot.guest), ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-c3']);
  assert.deepEqual([planned.pauseS, planned.cutS], [180, 240]);
  assert.deepEqual([plan({ pauseS: 240 }).cutS, plan({ pauseS: 120, cutS: 165 }).cutS], [300, 165]);
  assert.equal(plan({ target: 'cnv-lab-h2' }).peer.guest, 'cnv-lab-h1');
  assert.deepEqual(plan({}, receipt({}, 1)).voters.map(slot => slot.guest), ['cnv-lab-c1']);
  assert.deepEqual(plan({}, receipt({}, 4)).voters.map(slot => slot.endpoint),
    ['198.18.124.1', '198.18.124.2', '198.18.124.3', '198.18.124.4']);
  assert.throws(() => plan({ pauseS: 119 }), /--pause-s/);
  assert.throws(() => plan({ pauseS: 241 }), /--pause-s/);
  assert.throws(() => plan({ cutS: 224 }), /--cut-s must outlast/);
  assert.throws(() => plan({ pauseS: 240, cutS: 301 }), /--cut-s/);
  assert.throws(() => plan({ target: 'cnv-lab-c1' }), /target must be/);
  assert.throws(() => plan({ workload: 'lab-vm' }), /reservation UUID/);
  assert.throws(() => plan({ receiptPath: 'receipt.json' }), /absolute/);
  assert.throws(() => plan({}, receipt({ ordinaryRenewal: false })), /ordinary renewal/);
  const five = receipt();
  five.voters = 5;
  assert.throws(() => plan({}, five), /1 to 4 voters/);
  const missing = receipt();
  missing.guests.splice(1, 1);
  assert.throws(() => plan({}, missing), /exactly cnv-lab-c1/);
  const endpoint = receipt();
  endpoint.guests[3].mesh.endpoint = '198.18.124.4';
  assert.throws(() => plan({}, endpoint), /exactly cnv-lab-c1/);
  const roster = receipt();
  roster.roster.membership.voterSets = [[node(1), node(2)]];
  assert.throws(() => plan({}, roster), /roster/);
  const unplaced = receipt();
  delete unplaced.guests[3].placement;
  assert.throws(() => plan({}, unplaced), /placement roster/);
});

const fixtureRead = (overrides = {}) => ({
  boot: boot(4), sampled_boottime_ns: '1000', scope: { path: executionScope(execution), populated: true },
  socket: { path: '/run/canaveral-lab-qemu/qmp.sock', present: true, directory_private: true, identity, uid: 0 },
  listeners: [{ pid: 321, cgroup: executionScope(execution), comm: 'qemu-system-aar', exe: 'qemu-system-aarch64', start_ticks: '99' }],
  ...overrides,
});

test('phase1 pause expiry binds the vm-pause fixture to the protected execution or refuses it', () => {
  const bound = fixtureBinding(fixtureRead(), execution, boot(4));
  assert.equal(bound.bound, true);
  assert.equal(bound.identity, identity);
  assert.equal(bound.listener.pid, 321);
  // Today's runtime: the standalone fixture QEMU runs outside the execution scope.
  const standalone = fixtureRead({ listeners: [{ ...fixtureRead().listeners[0], cgroup: '/system.slice/qemu-fixture.service' }] });
  assert.equal(fixtureBinding(standalone, execution, boot(4)).bound, false);
  for (const read of [
    fixtureRead({ listeners: [...fixtureRead().listeners, { ...fixtureRead().listeners[0], pid: 322 }] }),
    fixtureRead({ listeners: [] }),
    fixtureRead({ listeners: [{ ...fixtureRead().listeners[0], start_ticks: 'x' }] }),
    fixtureRead({ socket: { ...fixtureRead().socket, present: false, identity: null } }),
    fixtureRead({ socket: { ...fixtureRead().socket, directory_private: false } }),
    fixtureRead({ socket: { ...fixtureRead().socket, uid: 1000 } }),
    fixtureRead({ scope: { path: executionScope(execution), populated: false } }),
    fixtureRead({ boot: boot(5) }),
    undefined,
  ]) assert.equal(fixtureBinding(read, execution, boot(4)).bound, false);
});

// One simulated Mac clock. Every guest's boot clock equals it; uptime-based
// stamps round down to 10 ms. Guest calls take 20 ms and pings one second.
function world(planned, scenario = {}) {
  const signals = new EventEmitter();
  const files = new Map();
  const calls = [];
  const written = {};
  const timers = [];
  let clock = 400n * second;
  const t0 = clock;
  const state = { cutAt: null, healedAt: null, appliedAt: null, resumeAt: null, cleanupAt: null, rounds: 0 };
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
  const uptime = value => `${round10(value) / second}.${String((round10(value) % second) / 10_000_000n).padStart(2, '0')}`;
  const cutActive = () => state.cutAt !== null && clock >= state.cutAt && (state.healedAt === null || clock < state.healedAt);
  // Renewals and mesh grants every five seconds until the cut, unless it leaks.
  const lastRenewal = () => {
    const until = state.cutAt === null || scenario.renewalLeak ? clock : state.cutAt;
    return until - (until - t0) % (5n * second);
  };
  const meshDeadline = () => {
    if (scenario.meshRenewalLeak && state.cutAt !== null && clock > state.cutAt + 30n * second) return state.cutAt + 120n * second;
    return lastRenewal() + 60n * second;
  };
  const supDeadline = () => lastRenewal() + BigInt(scenario.leaseS ?? 90) * second;
  const haltAt = () => {
    if (scenario.noHalt || state.cutAt === null) return null;
    if (scenario.haltBeforeDeadline) return supDeadline() - second;
    if (scenario.haltLate) return state.resumeAt + 5n * second;
    return supDeadline() + 100_000_000n;
  };
  const halted = () => haltAt() !== null && clock >= haltAt();
  const resumed = () => state.resumeAt !== null && clock >= state.resumeAt;
  const populated = () => !halted() || Boolean(scenario.repopulate && resumed());
  const invocation = slot => String(names.indexOf(slot.guest) + 1).repeat(32);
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
    async deploy(slot, operation, ...args) {
      calls.push(['deploy', slot.guest, operation, ...args]);
      advance(20_000_000n);
      switch (operation) {
        case 'inspect':
          return { build_sha256: 'a'.repeat(64), address: slot.management_ipv4, active: true, pending: false,
            replacing_build: false, boot_id: slot.boot_id,
            identity: { installation_id: '30000000-0000-0000-0000-000000000001', node_id: slot.node_id } };
        case 'status': {
          if (slot === target && state.appliedAt !== null && ++state.rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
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
          if (slot.guest !== 'cnv-lab-c1' || scenario.noGrant) return [];
          const rows = [];
          for (let at = t0 - 60n * second; at <= lastRenewal(); at += 5n * second) {
            rows.push({ workloadId: workload, executionId: execution, sender: { nodeId: target.node_id },
              hostBootId: target.boot_id, stage: 'renewal', outcome: 'granted',
              received: { boot_id: slot.boot_id, boot_ns: String(at + 10_000_000n) } });
          }
          return rows;
        }
        case 'proof4-supervisor': {
          if (scenario.noSupervisor) return [];
          const rows = [{ execution: args[0], boot: slot.boot_id, deadline_ns: String(supDeadline()) }];
          if (halted() && !scenario.noStopRecord) rows.push({ execution: args[0], boot: slot.boot_id, stopped_ns: String(haltAt()) });
          return rows;
        }
        case 'proof4-scope':
          return { populated: slot === target && args[0] === execution && populated() };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async guest(slot, operation, ...args) {
      calls.push(['guest', slot.guest, operation, ...args]);
      advance(20_000_000n);
      const sampled = String(round10(clock));
      switch (operation) {
        case 'fixture': {
          const inScope = { pid: 321, cgroup: executionScope(execution), comm: 'qemu-system-aar', exe: 'qemu-system-aarch64', start_ticks: '99' };
          let listeners = halted() ? [] : [inScope];
          if (scenario.standaloneFixture) listeners = [{ ...inScope, cgroup: '/system.slice/qemu-fixture.service' }];
          if (scenario.relaunch && resumed()) listeners = [{ ...inScope, pid: 400 }];
          return { boot: slot.boot_id, sampled_boottime_ns: sampled, scope: { path: executionScope(args[0]), populated: populated() },
            socket: { path: '/run/canaveral-lab-qemu/qmp.sock', present: true, directory_private: true, identity, uid: 0 }, listeners };
        }
        case 'pause-unit': {
          const ended = state.cleanupAt !== null && clock >= state.cleanupAt;
          const alive = !halted();
          return { boot: slot.boot_id, sampled_boottime_ns: sampled, id: args[0],
            unit: { load: ended ? 'not-found' : 'loaded', active: ended ? 'inactive' : 'active', sub: ended ? 'dead' : 'running' },
            applied_boottime_ns: state.appliedAt !== null && clock >= state.appliedAt ? String(round10(state.appliedAt)) : null,
            cleanup: ended ? (alive ? 'finished' : 'failed') : null,
            cleanup_boottime_ns: ended ? String(round10(state.cleanupAt)) : null,
            retained_state: ended && !alive ? retained : null, retained_identity: ended && !alive ? identity : null };
        }
        case 'mesh': {
          if (scenario.noMesh) throw new Error('Guest transfer or verification failed.');
          const deadline = meshDeadline();
          return { boot: slot.boot_id, sampled_boottime_ns: sampled, gate: clock >= deadline ? 'open' : 'open',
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
          if (kind === 'overlay') {
            const host = slot === target ? slot : to;
            ok = round10(clock) < meshDeadline() || scenario.meshLeak;
            if (host !== target) ok = true;
          } else if (to === peer) {
            ok = !(scenario.dataDown && cutActive());
          } else {
            ok = !cutActive() || scenario.cutLeak;
          }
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
      } else if (verb === 'fault' && args[3] === 'vm-pause') {
        const dir = args[4];
        const seconds = BigInt(args[5]);
        files.set(join(dir, 'run.log'), `id=${pauseId}\nmode=vm-pause\nactor=${args[1]}\npeer=${args[2]}\nseconds=${args[5]}\nstarted=x\n`);
        if (!scenario.pauseNeverApplied) state.appliedAt = clock + 2n * second;
        state.resumeAt = clock + 2n * second + seconds * second;
        state.cleanupAt = state.resumeAt + 500_000_000n;
        after(2n * second + seconds * second + 2n * second).then(() => {
          const code = halted() ? 1 : 0;
          files.set(join(dir, 'run.log'), files.get(join(dir, 'run.log')) + `finished=x\nstatus=${code}\n`);
          resolve({ code });
        });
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

test('phase1 pause expiry refuses before any fault without a bound fixture, live execution, open mesh or pre-test data', async () => {
  for (const [scenario, pattern] of [
    [{ standaloneFixture: true }, /vm-pause fixture socket is not served by one QEMU in this execution's scope/],
    [{ noGrant: true }, /no renewal grant/],
    [{ noSupervisor: true }, /no live supervisor deadline/],
    [{ gateClosed: true }, /open mesh gates/],
    [{ noMesh: true }, /no open mesh gate/],
    [{ prePingFails: true }, /pre-test ping failed/],
    [{ leaseS: 200 }, /would not outlast the current deadlines/],
  ]) {
    const { io, evidence, error } = await run({}, scenario);
    assert.match(error?.message ?? '', pattern, JSON.stringify(scenario));
    assert.deepEqual(labCalls(io), []);
    assert.equal(evidence.status, 'refused');
    assert.equal(evidence.cleanup.status, 'confirmed');
    assert.deepEqual([evidence.cleanup.cut, evidence.cleanup.pause], ['none', 'none']);
  }
});

test('phase1 pause expiry passes with a deadline halt while paused, a resume that starts nothing and no mesh after expiry', async () => {
  const { io, evidence, error } = await run();
  assert.equal(error, undefined);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result, null, 1));
  assert.deepEqual(labCalls(io), [
    ['fault-group', 'cnv-lab-h1', 'cnv-lab-c1,cnv-lab-c2,cnv-lab-c3', 'paths', '/lab/receipt.json', '/evidence/run/cut', '240'],
    ['fault', 'cnv-lab-h1', 'cnv-lab-h2', 'vm-pause', '/evidence/run/pause', '180'],
    ['fault-heal', cutId],
  ]);
  // Only read-only verbs reach the guests: no QMP, no rule, no unit change.
  const verbs = new Set(io.calls.filter(call => call[0] === 'deploy' || call[0] === 'guest').map(call => call[2]));
  assert.deepEqual([...verbs].sort(), ['fixture', 'host-loss-units', 'inspect', 'mesh', 'pause-unit', 'ping', 'proof4-clock',
    'proof4-receipts', 'proof4-scope', 'proof4-supervisor', 'status']);
  const timeline = Object.fromEntries(Object.entries(evidence.result.target_boot_clock_ns).map(([key, value]) => [key, BigInt(value)]));
  assert.ok(timeline.pause_applied < timeline.supervisor_deadline);
  assert.ok(timeline.supervisor_deadline <= timeline.halt && timeline.halt < timeline.resume_not_before);
  assert.ok(timeline.resume_not_before < timeline.resume_by);
  assert.equal(evidence.result.pause_outcome, 'resume_found_no_vm');
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', pause: 'retained_after_halt', retained_state: retained, status: 'confirmed' });
  assert.equal(evidence.binding.identity, identity);
  assert.ok(evidence.result.claim.length === 3 && evidence.result.does_not_prove.some(line => /whole-host pause/.test(line)));
  assert.match(evidence.scope, /VM pause is Linux VM evidence only/);
  for (const stage of ['before', 'expired', 'resumed']) {
    const set = evidence.pings.filter(row => row.stage === stage);
    const overlay = set.filter(row => row.kind === 'overlay');
    assert.deepEqual(overlay.map(row => `${row.from}>${row.to}`), ['cnv-lab-h1>cnv-lab-h2', 'cnv-lab-h2>cnv-lab-h1']);
    assert.ok(overlay.every(row => (row.received > 0) === (stage === 'before')), stage);
    assert.ok(set.find(row => row.kind === 'underlay' && row.to === 'cnv-lab-h2').received > 0);
    assert.equal(set.filter(row => row.kind === 'underlay' && row.to.startsWith('cnv-lab-c') && row.received > 0).length,
      stage === 'before' ? 3 : 0);
  }
  // The heal follows every after-resume observation.
  const heal = io.calls.findIndex(call => call[0] === 'lab' && call[1] === 'fault-heal');
  const lastResumedPing = io.calls.findLastIndex(call => call[0] === 'guest' && call[2] === 'ping');
  assert.ok(lastResumedPing < heal);
});

test('phase1 pause expiry fails a live resume, a relaunch, a repopulated scope or mesh traffic after expiry', async () => {
  for (const [scenario, pattern] of [
    [{ noHalt: true }, /QMP resume found the protected VM still present/],
    [{ repopulate: true }, /ran after the resume attempt|populated again/],
    [{ relaunch: true }, /process ran in the protected execution's scope after the resume attempt/],
    [{ meshLeak: true }, /mesh ping cnv-lab-h1 to cnv-lab-h2 succeeded after expiry/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', JSON.stringify(scenario));
    assert.ok(evidence.result.failures.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
    assert.equal(evidence.result.claim.length, 0);
  }
  const { evidence } = await run({}, { noHalt: true });
  assert.equal(evidence.result.pause_outcome, 'resumed_live_vm');
  assert.equal(evidence.cleanup.pause, 'resumed');
});

test('phase1 pause expiry is inconclusive when the cut, data path, halt, mesh deadline or identities are not shown', async () => {
  for (const [scenario, pattern] of [
    [{ cutLeak: true }, /control path to cnv-lab-c1 is not shown cut/],
    [{ dataDown: true }, /direct data path to cnv-lab-h2 is not shown available/],
    [{ haltLate: true }, /halt is not shown before the resume attempt/],
    [{ haltBeforeDeadline: true }, /halt preceded the supervisor deadline/],
    [{ noStopRecord: true }, /recorded no halt/],
    [{ meshRenewalLeak: true }, /mesh deadline moved during the cut/],
    [{ renewalLeak: true }, /granted the original execution during the cut/],
    [{ restart: 'cnv-lab-c2' }, /cnv-lab-c2: daemon restarted/],
    [{ cutTo: 'cnv-lab-c1,cnv-lab-c2' }, /cut from the target to every voter was not confirmed/],
    [{ pauseNeverApplied: true }, /pause was not observed applied/],
    [{ healFails: true }, /recovery was not confirmed/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.notEqual(evidence.status, 'passed', JSON.stringify(scenario));
    assert.ok(evidence.result.missing.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.missing}`);
  }
  const { evidence: healed } = await run({}, { healFails: true });
  assert.equal(healed.cleanup.status, 'unconfirmed');
});

test('phase1 pause expiry grades missing evidence as inconclusive and never passes on a partial record', async () => {
  const { planned, evidence } = await run();
  assert.equal(evidence.status, 'passed');
  const strip = edit => {
    const copy = structuredClone(evidence);
    edit(copy);
    return assessPauseExpiry(planned, copy);
  };
  for (const [edit, pattern] of [
    [copy => { delete copy.clocks['cnv-lab-h2'].after; }, /cnv-lab-h2: clock calibration missing calibration/],
    [copy => { copy.pause_unit = []; }, /QMP pause of the protected VM was not observed applied/],
    [copy => { copy.pause_unit = copy.pause_unit.map(row => ({ ...row, cleanup: null, cleanup_boottime_ns: null })); }, /resume attempt was not observed/],
    [copy => { copy.pause_unit = copy.pause_unit.map(row => ({ ...row, retained_identity: '1:2' })); }, /recorded fixture identity differs/],
    [copy => { copy.mesh = []; }, /No mesh kernel deadline/],
    [copy => { copy.pings = copy.pings.filter(row => row.stage !== 'resumed'); }, /No placed mesh ping cnv-lab-h1 to cnv-lab-h2 after the resume attempt/],
    [copy => { copy.pings = copy.pings.map(row => ({ ...row, boot: boot(9) })); }, /No placed mesh ping/],
    [copy => { delete copy.fixture.resumed; }, /No fixture read after the resume attempt/],
    [copy => { copy.binding = { bound: false }; }, /not shown to be the protected VM/],
    [copy => { copy.rounds = copy.rounds.map(round => ({ ...round, pause_running: true })); }, /not observed after the resume attempt/],
    [copy => { copy.supervisor = {}; }, /No supervisor deadline/],
    [copy => { copy.receipts = {}; }, /cnv-lab-c1: no heartbeat receipts/],
    [copy => { copy.identities.after = {}; }, /no unit identity after the rehearsal/],
    [copy => { copy.errors = ['observe: lost']; }, /observe: lost/],
  ]) {
    const result = strip(edit);
    assert.notEqual(result.verdict, 'passed', String(pattern));
    assert.ok(result.missing.some(line => pattern.test(line)), `${pattern}: ${result.missing}`);
  }
  // A successful mesh ping the clocks cannot place is never counted as a pass.
  const unplaced = strip(copy => {
    for (const row of copy.pings) if (row.stage === 'resumed' && row.from === 'cnv-lab-h2' && row.kind === 'overlay') row.received = 5;
    delete copy.clocks['cnv-lab-h2'].after;
  });
  assert.equal(unplaced.verdict, 'inconclusive');
  assert.ok(unplaced.missing.some(line => /succeeded at a time the clocks cannot place/.test(line)));
  // Cleanup: a failed resume without a gone fixture is unconfirmed.
  const kept = structuredClone(evidence);
  kept.fixture.healed.listeners = [{ pid: 9, cgroup: executionScope(execution) }];
  assert.equal(pauseExpiryCleanup(kept).pause, 'unconfirmed');
});

test('phase1 pause expiry heals the cut on interruption, never resumes the VM itself and grades the run inconclusive', async () => {
  const { io, evidence } = await run({}, { interruptAtRound: 4 });
  assert.equal(evidence.interrupted.signal, 'SIGTERM');
  assert.equal(evidence.status, 'inconclusive');
  assert.ok(evidence.result.missing.includes('Interrupted by SIGTERM.'));
  assert.deepEqual(labCalls(io).map(call => call[0] === 'fault' ? call[3] : call[0]), ['fault-group', 'vm-pause', 'fault-heal']);
  assert.equal(evidence.cleanup.cut, 'confirmed');
  assert.ok(!io.calls.some(call => call[0] === 'guest' && call[2] === 'ping' && io.calls.indexOf(call) >
    io.calls.findIndex(other => other[0] === 'lab' && other[1] === 'fault-heal')));
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
});

test('phase1 pause expiry QMP resume after the watchdog removed the VM starts nothing', t => {
  const directory = mkdtempSync('/tmp/cnv-pause-qmp.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const mock = join(directory, 'qmp.cjs');
  const marker = join(directory, 'marker');
  const transcript = join(directory, 'transcript');
  writeFileSync(marker, identity);
  const faultGuest = readFileSync(fileURLToPath(new URL('./fault-guest.sh', import.meta.url)), 'utf8');
  const [, qmp] = /<<'JS'\n([\s\S]*?)\nJS/.exec(faultGuest);
  // The halted VM's socket is gone, stale with no listener, or a new one.
  writeFileSync(mock, `
    const fs = require('node:fs');
    const net = require('node:net');
    const childProcess = require('node:child_process');
    const { PassThrough } = require('node:stream');
    const { syncBuiltinESMExports } = require('node:module');
    const env = process.env;
    for (const name of ['spawn', 'spawnSync', 'exec', 'execSync', 'execFile', 'execFileSync', 'fork']) {
      childProcess[name] = () => { fs.appendFileSync(env.TEST_TRANSCRIPT, 'launch\\n'); throw new Error('no launch'); };
    }
    const originalStat = fs.lstatSync;
    fs.lstatSync = (path, options) => {
      if (path === '/run/canaveral-lab-qemu') return { isDirectory: () => true, uid: 0, mode: 0o700 };
      if (path === '/run/canaveral-lab-qemu/qmp.sock') {
        if (env.TEST_SOCKET === 'gone') { const error = new Error('ENOENT'); error.code = 'ENOENT'; throw error; }
        return { isSocket: () => true, uid: 0n, dev: 64768n, ino: env.TEST_SOCKET === 'new' ? 78n : 77n };
      }
      return originalStat(path, options);
    };
    net.createConnection = () => {
      const stream = new PassThrough();
      stream.write = line => { fs.appendFileSync(env.TEST_TRANSCRIPT, JSON.parse(line).execute + '\\n'); return true; };
      queueMicrotask(() => stream.destroy(Object.assign(new Error('ECONNREFUSED'), { code: 'ECONNREFUSED' })));
      fs.appendFileSync(env.TEST_TRANSCRIPT, 'connect\\n');
      return stream;
    };
    syncBuiltinESMExports();
  `);
  for (const socket of ['gone', 'stale', 'new']) {
    writeFileSync(transcript, '');
    const result = spawnSync(process.execPath, ['--require', mock, '--input-type=module', '-', 'resume', marker], {
      input: qmp, encoding: 'utf8', env: { ...process.env, TEST_SOCKET: socket, TEST_TRANSCRIPT: transcript } });
    assert.notEqual(result.status, 0, socket);
    const seen = readFileSync(transcript, 'utf8');
    assert.doesNotMatch(seen, /cont|launch/, socket);
    assert.equal(seen.includes('connect'), socket === 'stale', socket);
  }
});

function guestFixture(t) {
  const root = mkdtempSync('/tmp/cnv-pause-guest.');
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const guest = join(root, 'g');
  const bin = join(root, 'bin');
  const pin = 'a'.repeat(64);
  const scope = join(guest, 'sys/fs/cgroup', executionScope(execution));
  for (const dir of [bin, join(guest, 'opt/canaveral-lab-managed'), join(guest, 'proc/sys/kernel/random'), join(guest, 'etc'),
    join(guest, 'run/canaveral-lab-qemu'), join(guest, 'run/canaveral-core'), join(guest, 'proc/321'), scope,
    join(guest, 'run/canaveral-lab-fault.AbCd1234')]) mkdirSync(dir, { recursive: true });
  writeFileSync(join(guest, 'proc/sys/kernel/random/boot_id'), boot(4) + '\n');
  writeFileSync(join(guest, 'proc/uptime'), '1234.56 10.00\n');
  writeFileSync(join(guest, 'etc/canaveral-lab-guest'), '');
  writeFileSync(join(scope, 'cgroup.events'), 'populated 1\nfrozen 0\n');
  writeFileSync(join(guest, 'proc/321/cgroup'), `0::${executionScope(execution)}\n`);
  writeFileSync(join(guest, 'proc/321/comm'), 'qemu-system-aar\n');
  writeFileSync(join(guest, 'proc/321/stat'), `321 (qemu system) S 1 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 3 0 9876 0 0\n`);
  writeFileSync(join(root, 'qemu-system-aarch64'), '');
  symlinkSync(join(root, 'qemu-system-aarch64'), join(guest, 'proc/321/exe'));
  writeFileSync(join(guest, 'run/canaveral-lab-fault.AbCd1234/qmp-id'), identity);
  writeFileSync(join(guest, 'run/canaveral-core/mesh-status.json'), JSON.stringify({
    stateDirectory: '/var/lib/canaveral-core/mesh', observedAt: 1766000000, gate: 'open', condition: 'mesh_enforced',
    peers: [], kernelDeadline: [boot(4), { secs: 1300, nanos: 250000000 }], grantRevision: 7 }));
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  stub('stat', `#!/bin/bash
case $2 in
  '%u %a') echo "0 700" ;;
  '%d %i %u') echo "64768 77 0" ;;
  '%s') wc -c < "$3" ;;
  *) exit 9 ;;
esac
`);
  stub('ss', `#!/bin/sh\necho "u_str LISTEN 0 1 ${join(guest, 'run/canaveral-lab-qemu/qmp.sock')} 5555 * 0 users:((\\"qemu-system-aar\\",pid=321,fd=9))"\necho "u_str LISTEN 0 1 /other.sock 5556 * 0 users:((\\"x\\",pid=7,fd=3))"\n`);
  stub('systemctl', `#!/bin/bash
case $2 in
  --property=LoadState) echo not-found ;;
  --property=ActiveState) echo inactive ;;
  --property=SubState) echo dead ;;
esac
`);
  stub('journalctl', `#!/bin/sh
echo "$@" > "${join(root, 'journal-args')}"
echo "2026-12-20T00:00:01.000000000Z uptime=1000.25 id=${pauseId} applied"
echo "2026-12-20T00:03:01.000000000Z uptime=1180.30 id=${pauseId} cleanup_failed state=$LAB_GUEST/run/canaveral-lab-fault.AbCd1234"
echo "2026-12-20T00:03:01.000000000Z uptime=1180.31 id=${'0'.repeat(32)} cleanup_finished"
echo "2026-12-20T00:03:02.000000000Z uptime=1180.40 id=${pauseId} cleanup_failed state=/etc/passwd"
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
  stub('ip', `#!/bin/bash\n[[ $1 == netns && $2 == exec && $3 == cnv-mesh ]] || exit 9\nshift 3\nprintf 'netns ' >> "${join(root, 'ping-args')}"\nexec "$@"\n`);
  const script = readFileSync(fileURLToPath(new URL('./pause-expiry-guest.sh', import.meta.url)), 'utf8')
    .replaceAll('$EUID != 0', '1 == 0')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc|sys)\//g, match => '$LAB_GUEST' + match);
  const owner = slot => writeFileSync(join(guest, 'opt/canaveral-lab-managed/owner'),
    JSON.stringify({ build_sha256: pin, guest: 'cnv-lab-' + slot, address: '192.168.104.6' }));
  const endpoint = slot => (slot === 'h1' ? '198.18.124.5' : slot === 'h2' ? '198.18.124.6' : `198.18.124.${slot.slice(1)}`);
  const call = (slot, operation, args = [], env = {}) => {
    owner(env.OWNER ?? slot);
    return spawnSync('/bin/bash', ['-c', script, 'pause-expiry-guest', pin, 'cnv-lab-' + slot, endpoint(slot), operation, ...args],
      { cwd: guest, encoding: 'utf8', env: { ...process.env, PATH: bin + ':' + process.env.PATH, LAB_GUEST: guest, ...env } });
  };
  return { root, guest, call };
}

test('phase1 pause expiry guest reports the fixture listener, its scope and the pause unit without touching either', async t => {
  const { root, guest, call } = guestFixture(t);
  const server = createServer();
  await new Promise(resolve => server.listen(join(guest, 'run/canaveral-lab-qemu/qmp.sock'), resolve));
  t.after(() => server.close());
  const fixture = call('h1', 'fixture', [execution]);
  assert.equal(fixture.status, 0, fixture.stderr);
  const read = JSON.parse(fixture.stdout);
  assert.equal(read.boot, boot(4));
  assert.equal(read.sampled_boottime_ns, '1234560000000');
  assert.deepEqual(read.scope, { path: executionScope(execution), populated: true });
  assert.deepEqual({ ...read.socket, path: undefined }, { path: undefined, present: true, directory_private: true, identity, uid: 0 });
  assert.deepEqual(read.listeners, [{ pid: 321, cgroup: executionScope(execution), comm: 'qemu-system-aar', exe: 'qemu-system-aarch64', start_ticks: '9876' }]);
  assert.equal(fixtureBinding(read, execution, boot(4)).bound, true);
  const unit = call('h1', 'pause-unit', [pauseId]);
  assert.equal(unit.status, 0, unit.stderr);
  assert.deepEqual(JSON.parse(unit.stdout), { boot: boot(4), sampled_boottime_ns: '1234560000000', id: pauseId,
    unit: { load: 'not-found', active: 'inactive', sub: 'dead' }, applied_boottime_ns: '1000250000000', cleanup: 'failed',
    cleanup_boottime_ns: '1180300000000', retained_state: join(guest, 'run/canaveral-lab-fault.AbCd1234'), retained_identity: identity });
  assert.match(readFileSync(join(root, 'journal-args'), 'utf8'), new RegExp(`-b --no-pager -o cat -u canaveral-lab-fault-${pauseId}.service`));
  assert.ok(existsSync(join(guest, 'run/canaveral-lab-fault.AbCd1234/qmp-id')));
  assert.match(call('c1', 'fixture', [execution]).stderr, /host slot only/);
  assert.match(call('h1', 'fixture', ['x']).stderr, /invalid execution/);
  assert.match(call('h1', 'pause-unit', ['nothex']).stderr, /invalid fault ID/);
  assert.match(call('h1', 'fixture', [execution], { OWNER: 'h2' }).stderr, /owner differs/);
  assert.match(call('h1', 'resume', []).stderr, /unknown pause-expiry operation/);
});

test('phase1 pause expiry guest reads the mesh kernel deadline and classifies pings without their text', t => {
  const { root, call } = guestFixture(t);
  const mesh = call('h1', 'mesh');
  assert.equal(mesh.status, 0, mesh.stderr);
  assert.deepEqual(JSON.parse(mesh.stdout), { boot: boot(4), sampled_boottime_ns: '1234560000000', gate: 'open',
    condition: 'mesh_enforced', observed_at: 1766000000, grant_revision: 7,
    kernel_deadline: { boot: boot(4), secs: '1300', nanos: '250000000' } });
  const ping = (kind, address, mode) => {
    const result = call('h1', 'ping', [kind, address, '5'], { LAB_PING: mode });
    assert.equal(result.status, 0, result.stderr);
    const { sent, received, error, started_boottime_ns: started } = JSON.parse(result.stdout);
    assert.equal(started, '1234560000000');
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
  const args = ['--receipt=r.json', `--workload=${workload}`, '--target=cnv-lab-h1', join(root, 'run')];
  const env = { ...process.env, PATH: bin + ':' + process.env.PATH };
  delete env.CANAVERAL_LAB_PROFILE;
  const unprofiled = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env });
  assert.equal(unprofiled.status, 1);
  assert.match(unprofiled.stderr, /Set CANAVERAL_LAB_PROFILE=phase1/);
  const empty = spawnSync(process.execPath, [script, ...args], { encoding: 'utf8',
    env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1', CANAVERAL_LAB_HOME: join(root, 'home') } });
  assert.equal(empty.status, 1);
  assert.match(empty.stderr, /lab pause-expiry: Unexpected lab list output/);
  assert.ok(!existsSync(join(root, 'run')) && !existsSync(join(root, 'lima-called')));
});
