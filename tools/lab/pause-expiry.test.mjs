// Offline tests for the phase1 VM pause-past-expiry rehearsal. None starts
// Lima, a guest, a fault, QEMU or a VM: the lab commands, guest verbs, QMP,
// /proc, cgroups and clocks are simulated.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import {
  chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync,
} from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  assessPauseExpiry, executionScope, managedBinding, managedQemu, managedSelector, parsePauseExpiryArgs, pauseExpiryCleanup,
  pauseExpiryPlan, runPauseExpiry,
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
// The runtime's instance directory: a base64url name and a UUID that is not
// the execution ID.
const instance = '60000000-0000-0000-0000-000000000009';
const qmpPath = `/var/lib/canaveral-supervisor/vm/AbCdEfGhIjKlMnOpQrSt-_/${instance}/qmp.sock`;
const build = 'a'.repeat(64);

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

const directories = (path = qmpPath, uid = 0, mode = 0o700) => ['/var/lib/canaveral-supervisor', '/var/lib/canaveral-supervisor/vm',
  path.split('/').slice(0, -2).join('/'), path.split('/').slice(0, -1).join('/')].map(dir => ({ path: dir, uid, mode }));
const qemuRow = (overrides = {}) => ({ pid: 321, exe: managedQemu, start_ticks: '99', state: 'S',
  cgroup: executionScope(execution), euid: 0, qmp: [`unix:${qmpPath},server=on,wait=off`], ...overrides });
const vmRead = (overrides = {}) => ({
  boot: boot(4), sampled_boottime_ns: '1000',
  scope: { path: executionScope(execution), present: true, populated: true, members: 2 },
  qemu: [qemuRow()],
  socket: { path: qmpPath, present: true, directories: directories(), identity, uid: 0, mode: 0o600 },
  listeners: [{ pid: 321, cgroup: executionScope(execution), exe: managedQemu, start_ticks: '99' }],
  ...overrides,
});

test('phase1 pause expiry binds the protected execution\'s own QEMU and QMP socket or refuses it', () => {
  const bound = managedBinding(vmRead(), execution, boot(4));
  assert.deepEqual(bound, { bound: true, failed: [], identity, path: qmpPath, pid: 321, start_ticks: '99' });
  // The instance directory's UUID is not the execution ID and is never compared with it.
  assert.notEqual(instance, execution);
  const socket = vmRead().socket;
  const listener = vmRead().listeners[0];
  for (const [read, check] of [
    // The standalone fixture, as lab fault vm-pause addresses it.
    [vmRead({ socket: { ...socket, path: '/run/canaveral-lab-qemu/qmp.sock' } }), 'qmp'],
    [vmRead({ listeners: [{ ...listener, cgroup: '/system.slice/qemu-fixture.service' }] }), 'listener'],
    [vmRead({ qemu: [qemuRow(), qemuRow({ pid: 322 })] }), 'qemu'],
    [vmRead({ qemu: [] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ exe: '/opt/qemu/qemu-system-aarch64' })] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ cgroup: '/system.slice/other.scope' })] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ state: 'Z' })] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ start_ticks: 'x' })] }), 'qemu'],
    [vmRead({ qemu: [qemuRow({ qmp: [`unix:${qmpPath},server=on,wait=off`, 'unix:/tmp/q.sock,server=on,wait=off'] })] }), 'qmp'],
    [vmRead({ qemu: [qemuRow({ qmp: [`unix:${qmpPath},server=on,wait=on`] })] }), 'qmp'],
    [vmRead({ socket: { ...socket, path: `/var/lib/canaveral-supervisor/vm/short/${instance}/qmp.sock` } }), 'qmp'],
    [vmRead({ socket: { ...socket, directories: directories(qmpPath, 0, 0o720) } }), 'path'],
    [vmRead({ socket: { ...socket, directories: directories(qmpPath, 1000) } }), 'path'],
    [vmRead({ socket: { ...socket, directories: directories().slice(1) } }), 'path'],
    [vmRead({ socket: { ...socket, present: false, identity: null } }), 'socket'],
    [vmRead({ socket: { ...socket, mode: 0o660 } }), 'socket'],
    [vmRead({ socket: { ...socket, uid: 1000 } }), 'socket'],
    [vmRead({ listeners: [listener, { ...listener, pid: 322 }] }), 'listener'],
    [vmRead({ listeners: [{ ...listener, start_ticks: '100' }] }), 'listener'],
    [vmRead({ listeners: [] }), 'listener'],
    [vmRead({ scope: { path: executionScope(execution), present: true, populated: false } }), 'scope'],
    [vmRead({ boot: boot(5) }), 'boot'],
  ]) {
    const result = managedBinding(read, execution, boot(4));
    assert.equal(result.bound, false, check);
    assert.ok(result.failed.includes(check), `${check}: ${result.failed}`);
    assert.equal(result.pid, null);
  }
  assert.equal(managedBinding(undefined, execution, boot(4)).bound, false);
  // The QEMU's own unprivileged user may own the instance directories and the socket.
  const owned = vmRead({ qemu: [qemuRow({ euid: 993 })],
    socket: { ...socket, uid: 993, directories: [...directories().slice(0, 2), ...directories(qmpPath, 993).slice(2)] } });
  assert.equal(managedBinding(owned, execution, boot(4)).bound, true);
  assert.equal(managedSelector({ execution, boot: boot(4), binding: bound, notAfter: '5000000000', build }),
    `execution=${execution},boot=${boot(4)},pid=321,start=99,socket=${identity},qmp=${qmpPath},not_after=5000000000,build=${build}`);
  assert.throws(() => managedSelector({ execution, boot: boot(4), binding: { bound: false }, notAfter: '5', build }), /bound managed VM/);
  assert.throws(() => managedSelector({ execution, boot: boot(4), binding: bound, notAfter: '-1', build }), /bound managed VM/);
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
  // The guarded resume: past the lease bound a VM that is still there stays
  // paused; one that is gone is reported and nothing starts.
  const resumeOutcome = () => scenario.resumeOutcome ?? (scenario.relaunch ? 'replaced' : halted() ? 'vm_gone' : 'refused_expired');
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
        case 'managed-vm': {
          const read = vmRead({ boot: slot.boot_id, sampled_boottime_ns: sampled,
            scope: { path: executionScope(args[0]), present: true, populated: populated(), members: populated() ? 2 : 0 } });
          if (args[1] !== undefined) assert.equal(args[1], qmpPath);
          if (halted()) Object.assign(read, { qemu: [], listeners: [], socket: { ...read.socket, present: false, identity: null } });
          if (scenario.unbound) read.listeners = [{ ...read.listeners[0], cgroup: '/system.slice/qemu-fixture.service' }];
          if (scenario.twoQemu) read.qemu = [read.qemu[0], { ...read.qemu[0], pid: 322 }];
          if (scenario.relaunch && resumed()) {
            read.qemu = [{ ...vmRead().qemu[0], pid: 400 }];
            read.listeners = [{ ...vmRead().listeners[0], pid: 400 }];
          }
          return read;
        }
        case 'pause-unit': {
          const ended = state.cleanupAt !== null && clock >= state.cleanupAt;
          const applied = state.appliedAt !== null && clock >= state.appliedAt;
          const kept = ended && !['vm_gone', 'resumed'].includes(resumeOutcome());
          return { boot: slot.boot_id, sampled_boottime_ns: sampled, id: args[0],
            unit: { load: ended ? 'not-found' : 'loaded', active: ended ? 'inactive' : 'active', sub: ended ? 'dead' : 'running' },
            applied_boottime_ns: applied ? String(round10(state.appliedAt)) : null,
            cleanup: ended ? (kept ? 'failed' : 'finished') : null,
            cleanup_boottime_ns: ended ? String(round10(state.cleanupAt)) : null,
            retained_state: kept ? retained : null, retained_identity: kept ? identity : null,
            managed: { pause: applied ? 'paused' : null, resume: ended ? resumeOutcome() : null } };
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
      } else if (verb === 'fault' && args[3] === 'vm-pause-managed') {
        const dir = args[4];
        const seconds = BigInt(args[5]);
        state.selector = args[6];
        files.set(join(dir, 'run.log'), `id=${pauseId}\nmode=vm-pause-managed\nactor=${args[1]}\npeer=${args[2]}\nseconds=${args[5]}\n` +
          `started=x\nselector=${scenario.otherSelector ?? args[6]}\n`);
        if (!scenario.pauseNeverApplied) state.appliedAt = clock + 2n * second;
        state.resumeAt = clock + 2n * second + seconds * second;
        state.cleanupAt = state.resumeAt + 500_000_000n;
        after(2n * second + seconds * second + 2n * second).then(() => {
          const code = ['vm_gone', 'resumed'].includes(resumeOutcome()) ? 0 : 1;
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

test('phase1 pause expiry refuses before any fault without a bound VM, live execution, open mesh or pre-test data', async () => {
  for (const [scenario, pattern] of [
    [{ unbound: true }, /QEMU and QMP socket are not bound \(listener\), so lab fault vm-pause-managed would not pause/],
    [{ twoQemu: true }, /not bound \(qemu, qmp, socket, listener\)/],
    [{ leaseS: 5 }, /supervisor deadline is too close/],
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
    ['fault', 'cnv-lab-h1', 'cnv-lab-h2', 'vm-pause-managed', '/evidence/run/pause', '180', evidence.selector],
    ['fault-heal', cutId],
  ]);
  // The fault is pinned to the bound QEMU and the preflight supervisor deadline.
  const deadline = evidence.supervisor.before.find(row => row.deadline_ns).deadline_ns;
  assert.equal(evidence.selector, `execution=${execution},boot=${boot(4)},pid=321,start=99,socket=${identity},` +
    `qmp=${qmpPath},not_after=${deadline},build=${build}`);
  assert.ok(io.calls.filter(call => call[2] === 'managed-vm').slice(1).every(call => call[4] === qmpPath));
  // Only read-only verbs reach the guests: no QMP, no rule, no unit change.
  const verbs = new Set(io.calls.filter(call => call[0] === 'deploy' || call[0] === 'guest').map(call => call[2]));
  assert.deepEqual([...verbs].sort(), ['host-loss-units', 'inspect', 'managed-vm', 'mesh', 'pause-unit', 'ping', 'proof4-clock',
    'proof4-receipts', 'proof4-scope', 'proof4-supervisor', 'status']);
  const timeline = Object.fromEntries(Object.entries(evidence.result.target_boot_clock_ns).map(([key, value]) => [key, BigInt(value)]));
  assert.ok(timeline.pause_applied < timeline.supervisor_deadline);
  assert.ok(timeline.supervisor_deadline <= timeline.halt && timeline.halt < timeline.resume_not_before);
  assert.ok(timeline.resume_not_before < timeline.resume_by);
  assert.equal(evidence.result.pause_outcome, 'resume_found_no_vm');
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', pause: 'halted_no_resume', retained_state: null, status: 'confirmed' });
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
    [{ noHalt: true }, /still present at its lease bound; the guarded resume left it paused/],
    [{ noHalt: true, resumeOutcome: 'resumed' }, /guarded QMP resume found the protected VM still present and continued it/],
    [{ repopulate: true }, /ran after the resume attempt|populated again/],
    [{ relaunch: true }, /process ran in the protected execution's scope after the resume attempt/],
    [{ relaunch: true }, /appeared in the protected execution's scope or on its QMP path/],
    [{ meshLeak: true }, /mesh ping cnv-lab-h1 to cnv-lab-h2 succeeded after expiry/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.equal(evidence.status, 'failed', JSON.stringify(scenario));
    assert.ok(evidence.result.failures.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.failures}`);
    assert.equal(evidence.result.claim.length, 0);
  }
  // A VM that outlived its lease stays paused: the state is kept and cleanup is unconfirmed.
  const { evidence } = await run({}, { noHalt: true });
  assert.equal(evidence.result.pause_outcome, 'left_paused_after_lease');
  assert.deepEqual(evidence.cleanup, { cut: 'confirmed', pause: 'left_paused_after_lease', retained_state: retained,
    status: 'unconfirmed' });
  const { evidence: live } = await run({}, { noHalt: true, resumeOutcome: 'resumed' });
  assert.equal(live.result.pause_outcome, 'resumed_live_vm');
  assert.equal(live.cleanup.pause, 'resumed');
  const { evidence: replaced } = await run({}, { relaunch: true });
  assert.equal(replaced.cleanup.pause, 'unconfirmed');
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
    [{ otherSelector: 'execution=other' }, /QMP pause of the protected VM was not observed applied/],
    [{ resumeOutcome: 'busy' }, /guarded resume ended as busy/],
    [{ resumeOutcome: 'identity_changed' }, /guarded resume ended as identity_changed/],
    [{ healFails: true }, /recovery was not confirmed/],
  ]) {
    const { evidence } = await run({}, scenario);
    assert.notEqual(evidence.status, 'passed', JSON.stringify(scenario));
    assert.ok(evidence.result.missing.some(line => pattern.test(line)), `${JSON.stringify(scenario)}: ${evidence.result.missing}`);
  }
  const { evidence: healed } = await run({}, { healFails: true });
  assert.equal(healed.cleanup.status, 'unconfirmed');
  for (const outcome of ['busy', 'identity_changed', 'not_paused', 'unknown']) {
    const { evidence: kept } = await run({}, { resumeOutcome: outcome });
    assert.deepEqual([kept.cleanup.pause, kept.cleanup.retained_state, kept.cleanup.status], ['unconfirmed', retained, 'unconfirmed']);
    assert.equal(kept.result.pause_outcome, `resume_${outcome}`);
  }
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
    [copy => { copy.pause_unit = copy.pause_unit.map(row => ({ ...row, managed: { ...row.managed, pause: 'busy' } })); }, /not observed applied/],
    [copy => { copy.pause_unit = copy.pause_unit.map(row => ({ ...row, managed: { ...row.managed, resume: null } })); }, /ended as unreported/],
    [copy => {
      copy.pause_unit = copy.pause_unit.map(row => (row.cleanup ? { ...row, cleanup: 'failed', retained_identity: '1:2',
        managed: { ...row.managed, resume: 'busy' } } : row));
    }, /recorded socket identity differs/],
    [copy => { delete copy.selector; }, /not observed applied/],
    [copy => { copy.mesh = []; }, /No mesh kernel deadline/],
    [copy => { copy.pings = copy.pings.filter(row => row.stage !== 'resumed'); }, /No placed mesh ping cnv-lab-h1 to cnv-lab-h2 after the resume attempt/],
    [copy => { copy.pings = copy.pings.map(row => ({ ...row, boot: boot(9) })); }, /No placed mesh ping/],
    [copy => { delete copy.vm.resumed; }, /No VM read after the resume attempt/],
    [copy => { copy.vm.healed = { error_call: 'lost' }; }, /No VM read after the heal/],
    [copy => { copy.binding = { bound: false }; }, /not shown to be the protected execution's QEMU/],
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
  // Cleanup: a VM reported gone is unconfirmed unless both reads show nothing left.
  const listening = structuredClone(evidence);
  listening.vm.healed.listeners = [{ pid: 9, cgroup: '/system.slice/x.service' }];
  assert.equal(pauseExpiryCleanup(listening).pause, 'unconfirmed');
  assert.ok(assessPauseExpiry(planned, listening).failures.some(line => /listened on the protected VM's QMP path after the heal/.test(line)));
  const unread = structuredClone(evidence);
  delete unread.vm.healed;
  assert.equal(pauseExpiryCleanup(unread).status, 'unconfirmed');
});

test('phase1 pause expiry heals the cut on interruption, never resumes the VM itself and grades the run inconclusive', async () => {
  const { io, evidence } = await run({}, { interruptAtRound: 4 });
  assert.equal(evidence.interrupted.signal, 'SIGTERM');
  assert.equal(evidence.status, 'inconclusive');
  assert.ok(evidence.result.missing.includes('Interrupted by SIGTERM.'));
  assert.deepEqual(labCalls(io).map(call => call[0] === 'fault' ? call[3] : call[0]), ['fault-group', 'vm-pause-managed', 'fault-heal']);
  assert.equal(evidence.cleanup.cut, 'confirmed');
  assert.ok(!io.calls.some(call => call[0] === 'guest' && call[2] === 'ping' && io.calls.indexOf(call) >
    io.calls.findIndex(other => other[0] === 'lab' && other[1] === 'fault-heal')));
  assert.equal(io.signals.listenerCount('SIGTERM'), 0);
});

const faultGuestScript = fileURLToPath(new URL('./fault-guest.sh', import.meta.url));
const managedHelper = () => {
  const text = readFileSync(faultGuestScript, 'utf8');
  return /<<'JS'\n([\s\S]*?)\nJS/.exec(text.slice(text.indexOf('managed_qmp() {')))[1];
};

// Runs the managed QMP helper with Node's socket, file, process and clock
// bindings replaced. No socket or process is created.
function managedQmp(t) {
  const directory = mkdtempSync('/tmp/cnv-managed-qmp.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const mock = join(directory, 'qmp.cjs');
  const status = join(directory, 'status');
  const transcript = join(directory, 'transcript');
  const state = join(directory, 'state');
  mkdirSync(state);
  writeFileSync(mock, `
    const fs = require('node:fs');
    const net = require('node:net');
    const childProcess = require('node:child_process');
    const { PassThrough } = require('node:stream');
    const { syncBuiltinESMExports } = require('node:module');
    const env = process.env;
    const log = line => fs.appendFileSync(env.T_LOG, line + '\\n');
    const { lstatSync, readFileSync, readlinkSync, writeFileSync } = fs;
    for (const name of ['spawn', 'exec', 'execSync', 'execFile', 'execFileSync', 'fork']) {
      childProcess[name] = () => { log('launch'); throw new Error('no launch'); };
    }
    fs.lstatSync = (path, options) => {
      if (path !== env.T_PATH) return lstatSync(path, options);
      if (env.T_SOCKET === 'gone') throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
      return { isSocket: () => true, dev: 64768n, ino: env.T_SOCKET === 'new' ? 78n : 77n };
    };
    fs.readFileSync = (path, options) => (path === '/proc/uptime' ? env.T_UPTIME + ' 1.00\\n' : readFileSync(path, options));
    fs.readlinkSync = (path, options) => (path === '/proc/self/fd/42' ? 'socket:[9001]' : readlinkSync(path, options));
    childProcess.spawnSync = (command, args) => {
      log([command, ...args].join(' '));
      if (command !== 'ss') throw new Error('unexpected command');
      return { status: 0, stdout: 'u_str ESTAB 0 0 * 9001 * 9002 users:(("node",pid=77,fd=42))\\n' +
        'u_str ESTAB 0 0 ' + env.T_PATH + ' 9002 * 9001 users:(("qemu-system-aar",pid=' + env.T_PEER + ',fd=12))\\n' +
        'u_str LISTEN 0 1 ' + env.T_PATH + ' 5555 * 0 users:(("qemu-system-aar",pid=321,fd=9))\\n' };
    };
    net.createConnection = path => {
      log('connect ' + path);
      const stream = new PassThrough();
      stream._handle = { fd: 42 };
      if (env.T_CONNECT === 'refused') {
        queueMicrotask(() => stream.destroy(Object.assign(new Error('ECONNREFUSED'), { code: 'ECONNREFUSED' })));
        return stream;
      }
      const reply = data => stream.push(JSON.stringify(data) + '\\n');
      queueMicrotask(() => reply({ QMP: {} }));
      stream.write = line => {
        const { execute, id } = JSON.parse(line);
        log(execute);
        let value = {};
        if (execute === 'query-status') {
          const now = readFileSync(env.T_STATUS, 'utf8');
          value = { status: now, running: now === 'running' };
        }
        if (execute === 'stop') writeFileSync(env.T_STATUS, 'paused');
        if (execute === 'cont') writeFileSync(env.T_STATUS, 'running');
        if (execute === 'stop' && env.T_LOSE === '1') stream.push(null);
        else reply({ return: value, id });
        return true;
      };
      return stream;
    };
    syncBuiltinESMExports();
  `);
  const helper = managedHelper();
  return (action, start, overrides = {}) => {
    writeFileSync(status, start);
    writeFileSync(transcript, '');
    rmSync(join(state, 'stop-sent'), { force: true });
    const result = spawnSync(process.execPath, ['--require', mock, '--input-type=module', '-', action, qmpPath, '321', identity,
      '200000000000', state], { input: helper, encoding: 'utf8', env: { ...process.env, T_PATH: qmpPath, T_LOG: transcript,
      T_STATUS: status, T_UPTIME: '100.00', T_PEER: '321', ...overrides } });
    return { code: result.status, stderr: result.stderr, seen: readFileSync(transcript, 'utf8').trim().split('\n').filter(Boolean),
      status: readFileSync(status, 'utf8'), stopSent: existsSync(join(state, 'stop-sent')) };
  };
}

test('phase1 pause expiry managed QMP helper stops and continues only the recorded peer inside the lease', t => {
  const qmp = managedQmp(t);
  const pause = qmp('pause', 'running');
  assert.equal(pause.code, 0, pause.stderr);
  assert.deepEqual(pause.seen, [`connect ${qmpPath}`, 'ss -H -x -p', 'qmp_capabilities', 'query-status', 'stop', 'query-status']);
  assert.equal(pause.status, 'paused');
  assert.ok(pause.stopSent);
  const resume = qmp('resume', 'paused');
  assert.equal(resume.code, 0, resume.stderr);
  assert.deepEqual(resume.seen.slice(-3), ['query-status', 'cont', 'query-status']);
  assert.equal(resume.status, 'running');
  for (const [action, start, overrides, code] of [
    // Another process serves the connection: nothing is sent past the greeting.
    ['pause', 'running', { T_PEER: '999' }, 12],
    ['resume', 'paused', { T_PEER: '999' }, 12],
    // The socket changed before the connection.
    ['pause', 'running', { T_SOCKET: 'new' }, 12],
    ['resume', 'paused', { T_SOCKET: 'gone' }, 12],
    // At or within two seconds of the lease bound.
    ['pause', 'running', { T_UPTIME: '198.00' }, 11],
    ['resume', 'paused', { T_UPTIME: '198.00' }, 11],
    ['resume', 'paused', { T_UPTIME: '250.00' }, 11],
    // Only the run state the fault's own stop leaves.
    ['pause', 'paused', {}, 13],
    ['resume', 'running', {}, 13],
    ['resume', 'shutdown', {}, 13],
    ['resume', 'prelaunch', {}, 13],
    // A stale socket without a listener: nothing was sent.
    ['resume', 'paused', { T_CONNECT: 'refused' }, 14],
    ['launch', 'paused', {}, 12],
  ]) {
    const result = qmp(action, start, overrides);
    const label = `${action} ${start} ${JSON.stringify(overrides)}`;
    assert.equal(result.code, code, `${label}: ${result.stderr}`);
    assert.ok(!result.seen.some(line => ['stop', 'cont', 'launch'].includes(line)), `${label}: ${result.seen}`);
    assert.equal(result.status, start, label);
    assert.equal(result.stopSent, false, label);
    if (overrides.T_PEER) assert.ok(!result.seen.includes('qmp_capabilities'), label);
    if (overrides.T_SOCKET) assert.ok(!result.seen.some(line => line.startsWith('connect')), label);
  }
  // A lost stop reply is unconfirmed, and the marker tells cleanup a stop was sent.
  const lost = qmp('pause', 'running', { T_LOSE: '1' });
  assert.equal(lost.code, 15);
  assert.ok(lost.stopSent);
});

test('phase1 pause expiry QMP resume after the watchdog removed the VM starts nothing', t => {
  const qmp = managedQmp(t);
  // The halted VM's socket is gone, replaced by a new one, or stale with no listener.
  for (const [overrides, code] of [[{ T_SOCKET: 'gone' }, 12], [{ T_SOCKET: 'new' }, 12], [{ T_CONNECT: 'refused' }, 14]]) {
    const result = qmp('resume', 'paused', overrides);
    assert.equal(result.code, code, JSON.stringify(overrides));
    assert.ok(!result.seen.some(line => /cont|launch|qmp_capabilities/.test(line)), JSON.stringify(overrides));
    assert.equal(result.seen.some(line => line.startsWith('connect')), Boolean(overrides.T_CONNECT), JSON.stringify(overrides));
  }
});

// A host guest tree for the managed checks: the execution's scope with QEMU
// (PID 321) and a helper (PID 500), the QMP socket under the supervisor's VM
// root and stubs for stat and ss. Paths are rewritten beneath it.
function managedGuest(t, { script = faultGuestScript } = {}) {
  const root = mkdtempSync('/tmp/cnv-managed.');
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const guest = join(root, 'g');
  const bin = join(root, 'bin');
  const scope = join(guest, 'sys/fs/cgroup', executionScope(execution));
  const socket = join(guest, qmpPath);
  for (const dir of [bin, join(guest, 'etc'), join(guest, 'opt/canaveral-lab-managed'), join(guest, 'opt/canaveral-lab/bin'),
    join(guest, 'proc/sys/kernel/random'), join(guest, 'proc/321'), join(guest, 'proc/500'), join(guest, 'usr/bin'), scope,
    join(socket, '..'), join(root, 'state'), join(guest, 'run/canaveral-core'), join(guest, 'run/canaveral-lab-fault.AbCd1234')]) {
    mkdirSync(dir, { recursive: true });
  }
  const files = {
    'proc/sys/kernel/random/boot_id': boot(4) + '\n', 'proc/uptime': '100.00 10.00\n', 'etc/canaveral-lab-guest': '',
    'opt/canaveral-lab-managed/owner': JSON.stringify({ build_sha256: build, guest: 'cnv-lab-h1', address: '192.168.104.6' }),
    [join('sys/fs/cgroup', executionScope(execution), 'cgroup.events')]: 'populated 1\nfrozen 0\n',
    [join('sys/fs/cgroup', executionScope(execution), 'cgroup.procs')]: '321\n500\n',
    'proc/321/cgroup': `0::${executionScope(execution)}\n`,
    'proc/321/comm': 'qemu-system-aar\n',
    'proc/321/stat': '321 (qemu-system-aar) S 1 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 3 0 99 0 0\n',
    'proc/321/status': 'Name:\tqemu-system-aar\nUid:\t0\t0\t0\t0\n',
    'proc/321/cmdline': ['/usr/bin/qemu-system-aarch64', '-nodefaults', '-monitor', 'none', '-qmp',
      `unix:${socket},server=on,wait=off`, '-m', '512', ''].join('\0'),
    'proc/500/cgroup': `0::${executionScope(execution)}\n`,
    'usr/bin/qemu-system-aarch64': '',
    'opt/canaveral-lab/bin/node': '',
  };
  for (const [path, text] of Object.entries(files)) writeFileSync(join(guest, path), text);
  chmodSync(join(guest, 'opt/canaveral-lab/bin/node'), 0o755);
  writeFileSync(join(root, 'swtpm'), '');
  symlinkSync(join(guest, 'usr/bin/qemu-system-aarch64'), join(guest, 'proc/321/exe'));
  symlinkSync(join(root, 'swtpm'), join(guest, 'proc/500/exe'));
  const stub = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  stub('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  stub('stat', `#!/bin/bash
case $2 in
  '%u %a') if [[ -n \${LAB_BAD_DIR:-} && $3 == *"$LAB_BAD_DIR" ]]; then echo "\${LAB_DIR_STAT:-0 775}"; else echo '0 700'; fi ;;
  '%d %i %u %a') echo "\${LAB_SOCKET_STAT:-64768 77 0 600}" ;;
  '%s') wc -c < "$3" ;;
  *) exit 9 ;;
esac
`);
  stub('ss', `#!/bin/bash
[[ -e $LAB_GUEST/ss-fail ]] && exit 1
[[ -e $LAB_GUEST/ss-none ]] && exit 0
echo "u_str LISTEN 0 1 ${socket} 5555 * 0 users:((\\"qemu-system-aar\\",pid=321,fd=9))"
[[ \${LAB_SS:-} == two ]] && echo "u_str LISTEN 0 1 ${socket} 5557 * 0 users:((\\"other\\",pid=666,fd=3))"
echo "u_str LISTEN 0 1 /other.sock 5556 * 0 users:((\\"x\\",pid=7,fd=3))"
`);
  const text = readFileSync(script, 'utf8').replaceAll('$EUID != 0', '1 == 0').replaceAll('-c /dev/kvm', '-c /dev/null')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc|sys)\//g, match => '$LAB_GUEST' + match)
    .replace(/qmp_path='\^\$LAB_GUEST(.*)'$/m, 'qmp_path="^$LAB_GUEST$1"');
  const modified = join(root, 'script.sh');
  writeFileSync(modified, text);
  const listen = async () => {
    const server = createServer();
    await new Promise(resolve => server.listen(join(root, 'q.sock'), resolve));
    renameSync(join(root, 'q.sock'), socket);
    t.after(() => server.close());
  };
  const env = (extra = {}) => ({ ...process.env, PATH: bin + ':' + process.env.PATH, LAB_GUEST: guest, ...extra });
  return { root, guest, socket, scope, script: modified, state: join(root, 'state'), listen, env };
}

const managedSelectorFor = (socket, overrides = {}) => Object.entries({ execution, boot: boot(4), pid: '321', start: '99',
  socket: identity, qmp: socket, not_after: '200000000000', build, ...overrides }).map(([key, value]) => `${key}=${value}`).join(',');

// Sources the rewritten fault guest script with QMP replaced by a recorder
// that returns the codes in QMP_RCS in turn.
function managedRun(fixture, body, { selector = managedSelectorFor(fixture.socket), env = {} } = {}) {
  const transcript = join(fixture.root, 'qmp-transcript');
  writeFileSync(transcript, '');
  const result = spawnSync('bash', ['-c', `
    source "$1"
    id=${pauseId} state=$2 mode=vm-pause-managed selector=$3 m_guest=\${M_GUEST:-cnv-lab-h1} transcript=$4
    QMP_RCS=\${QMP_RCS:-0}
    event() { printf '%s\\n' "$*"; }
    sleep() { :; }
    managed_qmp() {
      local rc=\${QMP_RCS%% *}
      printf 'qmp %s\\n' "$1" >> "$transcript"
      QMP_RCS=\${QMP_RCS#* }
      if [[ $1 == pause && $rc == 0 ]]; then : > "$state/stop-sent"; fi
      if [[ -n \${QMP_THEN:-} ]]; then eval "$QMP_THEN"; QMP_THEN=; fi
      return "$rc"
    }
    ${body}
  `, 'bash', fixture.script, fixture.state, selector, transcript], { encoding: 'utf8', env: fixture.env(env) });
  return { ...result, qmp: readFileSync(transcript, 'utf8').trim().split('\n').filter(Boolean) };
}

test('phase1 pause expiry managed fault checks the selected QEMU, socket, scope and owner around the stop and refuses anything else', async t => {
  const fresh = async () => {
    const fixture = managedGuest(t);
    await fixture.listen();
    return fixture;
  };
  const good = await fresh();
  const paused = managedRun(good, 'managed_pause || echo "status=$?"');
  assert.equal(paused.status, 0, paused.stderr);
  assert.match(paused.stdout, /^managed_pause outcome=paused$/m);
  assert.doesNotMatch(paused.stdout, /status=/);
  assert.deepEqual(paused.qmp, ['qmp pause']);
  assert.equal(readFileSync(join(good.state, 'qmp-managed'), 'utf8'), managedSelectorFor(good.socket) + '\n');

  const write = (fixture, path, text) => writeFileSync(join(fixture.guest, path), text);
  const procs = join('sys/fs/cgroup', executionScope(execution), 'cgroup.procs');
  for (const [check, change, env] of [
    ['boot', fixture => write(fixture, 'proc/sys/kernel/random/boot_id', boot(5) + '\n')],
    ['owner', fixture => write(fixture, 'opt/canaveral-lab-managed/owner', JSON.stringify({ build_sha256: build, guest: 'cnv-lab-h2' }))],
    ['owner', fixture => write(fixture, 'opt/canaveral-lab-managed/owner', JSON.stringify({ build_sha256: 'b'.repeat(64), guest: 'cnv-lab-h1' }))],
    ['owner', fixture => rmSync(join(fixture.guest, 'etc/canaveral-lab-guest'))],
    ['scope', fixture => write(fixture, join('sys/fs/cgroup', executionScope(execution), 'cgroup.events'), 'populated 0\n')],
    ['qemu', fixture => {
      mkdirSync(join(fixture.guest, 'proc/322'));
      symlinkSync(join(fixture.guest, 'usr/bin/qemu-system-aarch64'), join(fixture.guest, 'proc/322/exe'));
      write(fixture, procs, '321\n322\n500\n');
    }],
    ['qemu', fixture => {
      rmSync(join(fixture.guest, 'proc/321/exe'));
      writeFileSync(join(fixture.root, 'qemu-system-aarch64'), '');
      symlinkSync(join(fixture.root, 'qemu-system-aarch64'), join(fixture.guest, 'proc/321/exe'));
    }],
    ['qemu', fixture => write(fixture, procs, '500\n')],
    ['cgroup', fixture => write(fixture, 'proc/321/cgroup', '0::/system.slice/qemu-fixture.service\n')],
    ['lifetime', fixture => write(fixture, 'proc/321/stat', '321 (qemu-system-aar) S 1 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 3 0 100 0 0\n')],
    ['lifetime', fixture => write(fixture, 'proc/321/stat', '321 (qemu-system-aar) Z 1 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 3 0 99 0 0\n')],
    ['cmdline', fixture => write(fixture, 'proc/321/cmdline', ['/usr/bin/qemu-system-aarch64', '-qmp', `unix:${fixture.socket},server=on,wait=off`,
      '-qmp', 'unix:/tmp/other.sock,server=on,wait=off', ''].join('\0'))],
    ['cmdline', fixture => write(fixture, 'proc/321/cmdline', ['/usr/bin/qemu-system-aarch64', '-qmp',
      `unix:${fixture.socket},server=on,wait=on`, ''].join('\0'))],
    ['path', () => {}, { LAB_BAD_DIR: instance }],
    ['path', () => {}, { LAB_BAD_DIR: 'vm', LAB_DIR_STAT: '1000 700' }],
    ['socket', () => {}, { LAB_SOCKET_STAT: '64768 78 0 600' }],
    ['socket', () => {}, { LAB_SOCKET_STAT: '64768 77 0 660' }],
    ['socket', () => {}, { LAB_SOCKET_STAT: '64768 77 1000 600' }],
    ['socket', fixture => rmSync(fixture.socket)],
    ['listener', () => {}, { LAB_SS: 'two' }],
    ['listener', fixture => write(fixture, 'ss-none', '')],
    ['listener', fixture => write(fixture, 'ss-fail', '')],
  ]) {
    const fixture = await fresh();
    change(fixture);
    const result = managedRun(fixture, 'managed_pause || echo "status=$?"', { env });
    assert.match(result.stdout, new RegExp(`^managed_pause outcome=refused_identity check=${check}$`, 'm'), `${check}: ${result.stdout}`);
    assert.match(result.stdout, /status=1/);
    assert.deepEqual(result.qmp, [], check);
    assert.ok(!existsSync(join(fixture.state, 'qmp-managed')), check);
  }

  // At the lease bound nothing is paused.
  const late = await fresh();
  writeFileSync(join(late.guest, 'proc/uptime'), '198.00 10.00\n');
  const expired = managedRun(late, 'managed_pause || echo "status=$?"');
  assert.match(expired.stdout, /^managed_pause outcome=refused_expired$/m);
  assert.deepEqual(expired.qmp, []);

  // Every helper outcome other than a confirmed stop is reported as such.
  for (const [rc, outcome] of [[11, 'refused_expired'], [12, 'refused_identity check=peer'], [13, 'not_running'], [14, 'busy'],
    [15, 'unknown']]) {
    const fixture = await fresh();
    const result = managedRun(fixture, 'managed_pause || echo "status=$?"', { env: { QMP_RCS: String(rc) } });
    assert.match(result.stdout, new RegExp(`^managed_pause outcome=${outcome}$`, 'm'), String(rc));
    assert.match(result.stdout, /status=1/);
  }
  // The bracket after the stop: a different process lifetime is reported, not trusted.
  const swapped = await fresh();
  const changed = managedRun(swapped, 'managed_pause || echo "status=$?"', { env: { QMP_THEN:
    `printf '321 (qemu-system-aar) S 1 1 1 0 -1 0 1 0 0 0 0 0 0 0 20 0 3 0 777 0 0\\n' > "$LAB_GUEST/proc/321/stat"` } });
  assert.match(changed.stdout, /^managed_pause outcome=identity_changed check=lifetime$/m);

  // Selector and slot validation happen before anything is read.
  const invalid = managedRun(good, 'managed_pause', { selector: managedSelectorFor('/run/canaveral-lab-qemu/qmp.sock') });
  assert.equal(invalid.status, 1);
  assert.match(invalid.stderr, /invalid managed VM selector/);
  const control = managedRun(good, 'managed_pause', { env: { M_GUEST: 'cnv-lab-c1' } });
  assert.match(control.stderr, /phase1 host slot only/);

  // apply_fault preflight: refuses before creating any unit, then dispatches.
  const preflight = (fixture, env = {}) => managedRun(fixture, `
    run_service() { echo run_service; }
    apply_fault vm-pause-managed 120 '' '' '' '' '' "$selector" cnv-lab-h1`, { env });
  const ready = preflight(await fresh());
  assert.equal(ready.status, 0, ready.stderr);
  assert.match(ready.stdout, new RegExp(`managed_target execution=${execution} pid=321 socket=${identity}\\nrequest\\nrun_service`));
  const refused = preflight(await fresh(), { LAB_SS: 'two' });
  assert.equal(refused.status, 1);
  assert.match(refused.stderr, /failed its listener check; nothing was paused/);
  assert.doesNotMatch(refused.stdout, /run_service/);
  const pastLease = await fresh();
  writeFileSync(join(pastLease.guest, 'proc/uptime'), '250.00 10.00\n');
  assert.match(preflight(pastLease).stderr, /at or past its lease bound; nothing was paused/);
});

test('phase1 pause expiry managed resume never continues an expired, gone, replaced or changed VM and keeps its state', async t => {
  const fresh = async (stopped = true) => {
    const fixture = managedGuest(t);
    await fixture.listen();
    if (stopped) writeFileSync(join(fixture.state, 'stop-sent'), identity);
    writeFileSync(join(fixture.state, 'qmp-managed'), managedSelectorFor(fixture.socket) + '\n');
    return fixture;
  };
  const procs = join('sys/fs/cgroup', executionScope(execution), 'cgroup.procs');
  const gone = fixture => {
    rmSync(join(fixture.guest, 'proc/321'), { recursive: true });
    writeFileSync(join(fixture.guest, procs), '');
    writeFileSync(join(fixture.guest, 'ss-none'), '');
  };
  const resume = (fixture, env) => managedRun(fixture, 'managed_resume && echo status=0 || echo "status=$?"', { env });
  for (const [label, outcome, status, qmp, setup, env] of [
    ['never stopped', 'never_paused', 0, [], () => {}],
    ['halted', 'vm_gone', 0, [], gone],
    ['zombie', 'vm_gone', 0, [], fixture => {
      writeFileSync(join(fixture.guest, 'proc/321/stat'), '321 (qemu-system-aar) Z 1 1 1 0 -1 0 1 0 0 0 0 0 0 0 20 0 3 0 99 0 0\n');
      writeFileSync(join(fixture.guest, procs), '');
      writeFileSync(join(fixture.guest, 'ss-none'), '');
    }],
    ['relaunched in the scope', 'replaced', 1, [], fixture => { gone(fixture); writeFileSync(join(fixture.guest, procs), '400\n'); }],
    ['listener on the path', 'replaced', 1, [], fixture => { gone(fixture); rmSync(join(fixture.guest, 'ss-none')); }],
    ['unreadable listeners', 'replaced', 1, [], fixture => { gone(fixture); writeFileSync(join(fixture.guest, 'ss-fail'), ''); }],
    ['past the lease', 'refused_expired', 1, [], fixture => writeFileSync(join(fixture.guest, 'proc/uptime'), '199.00 10.00\n')],
    ['another listener', 'identity_changed check=listener', 1, [], () => {}, { LAB_SS: 'two' }],
    ['another socket', 'identity_changed check=socket', 1, [], () => {}, { LAB_SOCKET_STAT: '64768 78 0 600' }],
    ['inside the lease', 'resumed', 0, ['qmp resume'], () => {}],
    ['not paused', 'not_paused', 1, ['qmp resume'], () => {}, { QMP_RCS: '13' }],
    ['bound reached in QMP', 'refused_expired', 1, ['qmp resume'], () => {}, { QMP_RCS: '11' }],
    ['peer refused', 'identity_changed check=peer', 1, ['qmp resume'], () => {}, { QMP_RCS: '12' }],
    ['unconfirmed cont', 'unknown', 1, ['qmp resume'], () => {}, { QMP_RCS: '15' }],
    ['busy twice', 'busy', 1, ['qmp resume', 'qmp resume'], () => {}, { QMP_RCS: '14 14' }],
    ['busy once', 'resumed', 0, ['qmp resume', 'qmp resume'], () => {}, { QMP_RCS: '14 0' }],
    ['halted while busy', 'vm_gone', 0, ['qmp resume'], () => {}, { QMP_RCS: '14',
      QMP_THEN: `rm -r "$LAB_GUEST/proc/321"; : > "$LAB_GUEST/${procs}"; : > "$LAB_GUEST/ss-none"` }],
  ]) {
    const fixture = await fresh(label !== 'never stopped');
    setup(fixture);
    const result = resume(fixture, env);
    assert.match(result.stdout, new RegExp(`^managed_resume outcome=${outcome}$`, 'm'), `${label}: ${result.stdout}${result.stderr}`);
    assert.match(result.stdout, new RegExp(`^status=${status}$`, 'm'), label);
    assert.deepEqual(result.qmp, qmp, label);
  }

  // restore(): a VM that is gone or never stopped finishes cleanup; every other
  // outcome keeps the private state directory for the operator.
  for (const [label, setup, kept] of [['gone', gone, false], ['expired', fixture => writeFileSync(join(fixture.guest, 'proc/uptime'), '199.00 10.00\n'), true]]) {
    const fixture = await fresh();
    setup(fixture);
    const result = managedRun(fixture, 'restore || echo "status=$?"');
    assert.equal(existsSync(fixture.state), kept, label);
    assert.match(result.stdout, kept ? new RegExp(`cleanup_failed state=${fixture.state}`) : /cleanup_finished/, label);
  }
  const never = await fresh(false);
  assert.match(managedRun(never, 'restore').stdout, /managed_resume outcome=never_paused\ncleanup_finished/);

  // The worker carries the managed functions and selector only in this mode.
  const worker = await fresh();
  const written = managedRun(worker, `
    seconds=120 daemon='' daemon_binary='' table=t iface='' own='' peer=''
    write_worker; bash -n "$state/worker" && grep -c '^managed_resume ()' "$state/worker"
    mode=vm-pause; write_worker; grep -c -e '^managed_[a-z_]* ()' -e '^selector=' "$state/worker" || true`);
  assert.equal(written.status, 0, written.stderr);
  assert.deepEqual(written.stdout.trim().split('\n'), ['1', '0']);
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
  writeFileSync(join(guest, 'run/canaveral-lab-fault.AbCd1234/qmp-managed'), `execution=${execution},boot=${boot(4)},pid=321,start=99,` +
    `socket=${identity},qmp=${qmpPath},not_after=1300000000000,build=${'a'.repeat(64)}\n`);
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
echo "2026-12-20T00:00:01.000000000Z uptime=1000.25 id=${pauseId} managed_target execution=${execution} pid=321 socket=${identity}"
echo "2026-12-20T00:00:01.000000000Z uptime=1000.25 id=${pauseId} managed_pause outcome=paused"
echo "2026-12-20T00:00:01.000000000Z uptime=1000.25 id=${pauseId} applied"
echo "2026-12-20T00:03:01.000000000Z uptime=1180.29 id=${pauseId} managed_resume outcome=refused_expired"
echo "2026-12-20T00:03:01.000000000Z uptime=1180.29 id=${'0'.repeat(32)} managed_resume outcome=resumed"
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

test('phase1 pause expiry guest reports the managed QEMU, its QMP socket, listeners and the pause unit without touching any', async t => {
  const fixture = managedGuest(t, { script: fileURLToPath(new URL('./pause-expiry-guest.sh', import.meta.url)) });
  await fixture.listen();
  const read = (args, slot = 'h1') => spawnSync('/bin/bash', ['-c', readFileSync(fixture.script, 'utf8'), 'pause-expiry-guest', build,
    'cnv-lab-' + slot, slot === 'h1' ? '198.18.124.5' : '198.18.124.1', 'managed-vm', ...args], { encoding: 'utf8', env: fixture.env() });
  const live = read([execution]);
  assert.equal(live.status, 0, live.stderr);
  const vm = JSON.parse(live.stdout.replaceAll(fixture.guest, ''));
  const scope = executionScope(execution);
  assert.deepEqual(vm, { boot: boot(4), sampled_boottime_ns: '100000000000', scope: { path: scope, present: true, populated: true, members: 2 },
    qemu: [{ pid: 321, exe: managedQemu, start_ticks: '99', state: 'S', cgroup: scope, euid: 0, qmp: [`unix:${qmpPath},server=on,wait=off`] }],
    socket: { path: qmpPath, present: true, directories: directories(qmpPath, 0, 0o700), identity, uid: 0, mode: 0o600 },
    listeners: [{ pid: 321, cgroup: scope, exe: managedQemu, start_ticks: '99' }] });
  assert.equal(managedBinding(vm, execution, boot(4)).bound, true);
  // After the halt the recorded path is passed back; nothing is left to report.
  writeFileSync(join(fixture.scope, 'cgroup.procs'), '');
  writeFileSync(join(fixture.scope, 'cgroup.events'), 'populated 0\n');
  writeFileSync(join(fixture.guest, 'ss-none'), '');
  const after = read([execution, fixture.socket]);
  assert.equal(after.status, 0, after.stderr);
  const gone = JSON.parse(after.stdout.replaceAll(fixture.guest, ''));
  assert.deepEqual([gone.qemu, gone.listeners, gone.scope.populated, gone.socket.path], [[], [], false, qmpPath]);
  assert.match(read([execution, '/etc/passwd']).stderr, /invalid QMP path/);
  assert.match(read(['x']).stderr, /invalid execution/);
  assert.match(read([execution], 'c1').stderr, /owner differs|host slot only/);
  // The read never connects, stops or resumes: the socket and the scope are unchanged.
  assert.ok(existsSync(fixture.socket));

  const { root, guest, call } = guestFixture(t);
  const unit = call('h1', 'pause-unit', [pauseId]);
  assert.equal(unit.status, 0, unit.stderr);
  assert.deepEqual(JSON.parse(unit.stdout), { boot: boot(4), sampled_boottime_ns: '1234560000000', id: pauseId,
    unit: { load: 'not-found', active: 'inactive', sub: 'dead' }, applied_boottime_ns: '1000250000000', cleanup: 'failed',
    cleanup_boottime_ns: '1180300000000', retained_state: join(guest, 'run/canaveral-lab-fault.AbCd1234'), retained_identity: identity,
    managed: { pause: 'paused', resume: 'refused_expired' } });
  assert.match(readFileSync(join(root, 'journal-args'), 'utf8'), new RegExp(`-b --no-pager -o cat -u canaveral-lab-fault-${pauseId}.service`));
  assert.ok(existsSync(join(guest, 'run/canaveral-lab-fault.AbCd1234/qmp-managed')));
  assert.match(call('c1', 'managed-vm', [execution]).stderr, /host slot only/);
  assert.match(call('h1', 'pause-unit', ['nothex']).stderr, /invalid fault ID/);
  assert.match(call('h1', 'managed-vm', [execution], { OWNER: 'h2' }).stderr, /owner differs/);
  assert.match(call('h1', 'fixture', [execution]).stderr, /unknown pause-expiry operation/);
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
