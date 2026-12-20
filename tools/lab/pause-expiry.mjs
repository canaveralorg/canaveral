// Non-disruptive pause-past-expiry rehearsal on the managed phase1 Linux VM
// lab (D106). Inside one host guest, lab fault vm-pause-managed stops the
// protected VM's vCPUs through its own QMP monitor while lab fault-group cuts that host's direct and
// WireGuard paths to every voter, so neither renewal nor mesh renewal gets
// through. The path to the other host stays open for mesh and underlay pings.
// It never sleeps or pauses a whole machine and never touches the Mac's own
// settings. Guests are read only through read-only verbs. See
// tools/lab/cluster.md#rehearse-a-vm-pause-past-expiry.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, constants, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { read, transfer } from './phase1-transfer.mjs';

export const pauseExpiryLimits = Object.freeze({
  pause_min_s: 120, pause_max_s: 240, pause_default_s: 180, cut_after_pause_min_s: 45, cut_after_pause_default_s: 60,
  cut_max_s: 300, deadline_margin_s: 30, round_s: 3, settle_s: 6, ready_s: 60, after_resume_rounds: 3,
  cut_end_margin_s: 10, heal_wait_s: 90, child_margin_s: 30, ping_count: 5, halt_bound_ns: '2200000000',
  lease_ahead_s: 10,
});
export const pauseExpiryExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-vm-pause';
const scope = 'D106 Linux VM rehearsal on one Mac: the protected VM is paused through QMP inside a nested-KVM host guest. ' +
  'VM pause is Linux VM evidence only.';
// What a pass can and cannot stand for. Item 3 also needs real machines.
export const pauseExpiryClaim = Object.freeze({
  proves: [
    'The host supervisor halted the protected VM at its deadline while its vCPUs were paused through QMP and the host had no path to any voter.',
    'The guarded QMP resume that followed the deadline found no VM to continue and started nothing.',
    'After the lease ran out, the host\'s mesh carried no traffic in either direction with the other host while their direct path stayed available.',
  ],
  does_not_prove: [
    'Physical, ACPI or kernel suspend of a Linux machine.',
    'macOS sleep. Item 3 on a Mac needs real machines (D106).',
    'A whole-host pause or freeze: the host guest\'s kernel, daemon, supervisor and clocks kept running.',
    'That Canaveral pauses workloads before sleep: the pause came from the lab fault, not from a supervisor hook.',
    'Real hardware clocks, wake latency or behaviour after the link returns.',
    'Anything about traffic a workload sends straight to the internet.',
  ],
});
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const overlay = /^[0-9a-f:]{2,39}$/;
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const quantum = 10_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const maxOf = values => values.reduce((a, b) => (a > b ? a : b));
export const executionScope = execution => `/canaveral.slice/canaveral-vm.slice/canaveral-vm-${execution}.scope`;
const endpointOf = guest => (guest === 'cnv-lab-h1' ? '198.18.124.5' : guest === 'cnv-lab-h2' ? '198.18.124.6'
  : `198.18.124.${guest.slice('cnv-lab-c'.length)}`);

function requirePause(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['receipt', 'workload', 'target', 'pause-s', 'cut-s'];

export function parsePauseExpiryArgs(argv) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    requirePause(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  requirePause(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of options.slice(0, 3)) requirePause(flags[name], `--${name} is required.`);
  const count = name => {
    if (!Object.hasOwn(flags, name)) return undefined;
    requirePause(/^[1-9][0-9]{0,3}$/.test(flags[name]), `--${name} takes whole seconds.`);
    return Number(flags[name]);
  };
  return { receiptPath: flags.receipt, workload: flags.workload, target: flags.target,
    pauseS: count('pause-s'), cutS: count('cut-s'), output: positional[0] };
}

const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh?.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;

export function pauseExpiryPlan(receipt, { target, workload, pauseS, cutS, receiptPath }) {
  const voterCount = receipt?.voters;
  requirePause(Number.isSafeInteger(voterCount) && voterCount >= 1 && voterCount <= 4,
    'Expected a deployed receipt that records 1 to 4 voters.');
  const slots = [...Array.from({ length: voterCount }, (_, i) => `cnv-lab-c${i + 1}`), 'cnv-lab-h1', 'cnv-lab-h2'];
  requirePause(receipt.status === 'deployed' && /^[a-f0-9]{64}$/.test(receipt.build_sha256 ?? '') &&
    /^[a-f0-9]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < voterCount ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/.test(slot.management_ipv4 ?? '') &&
      slot.mesh?.endpoint === endpointOf(slots[i]) && meshRecord(slot.mesh) &&
      (i < voterCount ? Number.isSafeInteger(slot.raft_port) && slot.raft_port > 0 && slot.raft_port <= 65535
        : slot.raft_port === null)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed receipt with exactly cnv-lab-c1 to cN, h1 and h2.');
  const guests = receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint, placement: slot.placement,
  }));
  const voters = guests.filter(slot => slot.role === 'control');
  const set = receipt.roster?.membership?.voterSets;
  requirePause(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === voters.length &&
    voters.every(slot => set[0].includes(slot.node_id)), 'The receipt roster is not exactly the control slots.');
  requirePause(receipt.bootstrap_options?.ordinaryRenewal === true, 'The rehearsal needs ordinary renewal.');
  const host = guests.find(slot => slot.guest === target && slot.role === 'host');
  const peer = guests.find(slot => slot.role === 'host' && slot !== host);
  requirePause(host?.placement?.roster_loaded === true,
    'The target must be cnv-lab-h1 or h2 with the VM placement roster loaded.');
  requirePause(typeof workload === 'string' && uuid.test(workload), 'Expected the replica reservation UUID from workloadId.');
  pauseS ??= pauseExpiryLimits.pause_default_s;
  requirePause(pauseS >= pauseExpiryLimits.pause_min_s && pauseS <= pauseExpiryLimits.pause_max_s,
    `--pause-s is ${pauseExpiryLimits.pause_min_s} to ${pauseExpiryLimits.pause_max_s} seconds.`);
  cutS ??= Math.min(pauseExpiryLimits.cut_max_s, pauseS + pauseExpiryLimits.cut_after_pause_default_s);
  requirePause(cutS - pauseS >= pauseExpiryLimits.cut_after_pause_min_s && cutS <= pauseExpiryLimits.cut_max_s,
    `--cut-s must outlast the pause by at least ${pauseExpiryLimits.cut_after_pause_min_s} seconds, ` +
    `up to ${pauseExpiryLimits.cut_max_s}.`);
  requirePause(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  return {
    guests, voters, target: host, peer, workload, pauseS, cutS, receiptPath,
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id },
  };
}

export const managedQemu = '/usr/bin/qemu-system-aarch64';
const qmpPath = /^\/var\/lib\/canaveral-supervisor\/vm\/[A-Za-z0-9_-]{22}\/[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\/qmp\.sock$/;
const parentOf = path => path.slice(0, path.lastIndexOf('/'));

// lab fault vm-pause-managed may only address the protected VM: exactly one
// QEMU in the execution's scope, alive on this boot, with one QMP monitor on
// a private path under the supervisor's VM root, and that QEMU the only
// listener on it. The directory under vm/ is the runtime's instance ID, not
// the execution ID, so it is never compared with the execution. The fault
// checks all of this again in the guest, around its stop and its cont.
export function managedBinding(read, execution, boot) {
  const scope = executionScope(execution);
  const qemus = Array.isArray(read?.qemu) ? read.qemu : [];
  const listeners = Array.isArray(read?.listeners) ? read.listeners : [];
  const vm = qemus.length === 1 ? qemus[0] : null;
  const path = read?.socket?.path;
  const monitor = Array.isArray(vm?.qmp) && vm.qmp.length === 1 ? vm.qmp[0] : null;
  const directories = Array.isArray(read?.socket?.directories) ? read.socket.directories : [];
  const private_ = (row, mask) => Number.isSafeInteger(row?.mode) && (row.mode & mask) === 0;
  const owner = uid => Number.isSafeInteger(uid) && (uid === 0 || uid === vm?.euid);
  const checks = {
    boot: read?.boot === boot,
    scope: read?.scope?.path === scope && read.scope.populated === true,
    qemu: vm !== null && vm.exe === managedQemu && vm.cgroup === scope && Number.isSafeInteger(vm.pid) && vm.pid > 0 &&
      ns.test(vm.start_ticks ?? '') && !['Z', 'X'].includes(vm.state) && Number.isSafeInteger(vm.euid),
    qmp: typeof path === 'string' && qmpPath.test(path) && monitor === `unix:${path},server=on,wait=off`,
    path: typeof path === 'string' && directories.length === 4 &&
      ['/var/lib/canaveral-supervisor', '/var/lib/canaveral-supervisor/vm', parentOf(parentOf(path)), parentOf(path)]
        .every((dir, i) => directories[i]?.path === dir && owner(directories[i].uid) && private_(directories[i], 0o022)),
    socket: read?.socket?.present === true && /^[0-9]+:[0-9]+$/.test(read.socket.identity ?? '') &&
      read.socket.uid === vm?.euid && private_(read.socket, 0o077),
    listener: listeners.length === 1 && listeners[0].pid === vm?.pid && listeners[0].start_ticks === vm?.start_ticks &&
      listeners[0].cgroup === scope,
  };
  const failed = Object.keys(checks).filter(key => !checks[key]);
  const bound = failed.length === 0;
  return { bound, failed, identity: read?.socket?.identity ?? null, path: bound ? path : null,
    pid: bound ? vm.pid : null, start_ticks: bound ? vm.start_ticks : null };
}

// The exact VM the fault may stop, and the lease bound at or after which it
// neither pauses nor resumes it.
export function managedSelector({ execution, boot, binding, notAfter, build }) {
  requirePause(binding?.bound === true && uuid.test(execution ?? '') && uuid.test(boot ?? '') && ns.test(String(notAfter)) &&
    /^[0-9a-f]{64}$/.test(build ?? ''), 'Expected a bound managed VM and its lease bound.');
  return `execution=${execution},boot=${boot},pid=${binding.pid},start=${binding.start_ticks},socket=${binding.identity},` +
    `qmp=${binding.path},not_after=${notAfter},build=${build}`;
}

export function defaultIo(receipt) {
  const call = (receiver, slot, operation, args, timeout) => transfer(slot.guest, receiver,
    [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [], timeout, 4 << 20);
  return {
    deploy: (slot, operation, ...args) => call('phase1-deploy-guest', slot, operation, args,
      ['proof4-receipts', 'proof4-supervisor', 'inspect'].includes(operation) ? 30_000 : 10_000),
    guest: (slot, operation, ...args) => call('pause-expiry-guest', slot, operation, args, operation === 'ping' ? 30_000 : 15_000),
    lab(args, base) {
      const out = openSync(base + '.stdout', 'wx', 0o600);
      const err = openSync(base + '.stderr', 'wx', 0o600);
      try {
        const child = spawn(labPath, args, { stdio: ['ignore', out, err] });
        return { done: new Promise(resolve => {
          child.once('error', error => resolve({ code: null, error: error.message }));
          child.once('close', (code, signal) => resolve({ code, signal }));
        }) };
      } finally {
        closeSync(out);
        closeSync(err);
      }
    },
    readText(path) {
      let fd;
      try { fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW); } catch { return ''; }
      try {
        const size = Math.min(fstatSync(fd).size, 1 << 20);
        const bytes = Buffer.alloc(size);
        const n = readSync(fd, bytes, 0, size, 0);
        return bytes.subarray(0, n).toString('utf8');
      } finally {
        closeSync(fd);
      }
    },
    hrtime: () => process.hrtime.bigint(),
    utc: () => new Date().toISOString(),
    sleep: (ms, signal) => sleep(ms, undefined, { signal }).catch(() => {}),
    mkdir: path => mkdirSync(path, { mode: 0o700 }),
    write: (path, text) => writeFileSync(path, text, { mode: 0o600, flag: 'wx' }),
    id: () => randomBytes(16).toString('hex'),
    signals: process,
  };
}

const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const meshDeadline = (read, boot) => (read?.kernel_deadline?.boot === boot && ns.test(read.kernel_deadline.secs ?? '') &&
  ns.test(read.kernel_deadline.nanos ?? '') ? seconds(read.kernel_deadline.secs) + BigInt(read.kernel_deadline.nanos) : null);
const supervisorDeadline = (rows, execution, boot) => {
  const deadlines = (Array.isArray(rows) ? rows : []).filter(row => row.execution === execution && row.boot === boot &&
    ns.test(row.deadline_ns ?? '')).map(row => BigInt(row.deadline_ns));
  return deadlines.length ? maxOf(deadlines) : null;
};

export async function runPauseExpiry(plan, io, output) {
  const { guests, voters, target, peer, workload } = plan;
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, claim: pauseExpiryClaim, run_id: io.id(), revision: plan.receipt.commit,
    build_sha256: plan.receipt.build_sha256, installation_id: plan.receipt.installation_id, receipt_path: plan.receiptPath,
    workload, target: target.guest, peer: peer.guest, voters: voters.map(slot => slot.guest),
    pause_s: plan.pauseS, cut_s: plan.cutS, halt_bound_ns: pauseExpiryLimits.halt_bound_ns,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, vm: {}, mesh: [], pings: [], pause_unit: [], faults: {}, rounds: [],
    receipts: {}, supervisor: {}, clocks: {}, errors: [],
  };
  const onSignal = signal => {
    evidence.interrupted ??= { signal, utc: io.utc(), mac_ns: String(io.hrtime()) };
    abort.abort();
  };
  const onInt = () => onSignal('SIGINT');
  const onTerm = () => onSignal('SIGTERM');
  const timed = async fn => {
    const mac_sent_ns = String(io.hrtime());
    try {
      const value = await fn();
      return { mac_sent_ns, mac_received_ns: String(io.hrtime()), value };
    } catch (error) {
      return { mac_sent_ns, mac_received_ns: String(io.hrtime()), error: error.message };
    }
  };
  const calibrate = async slot => {
    const { discipline } = await io.deploy(slot, 'proof4-clock');
    const capture = phase1ClockCapture(slot.boot_id, discipline, io.hrtime);
    for (;;) {
      let pending;
      capture.request(() => { pending = io.deploy(slot, 'proof4-clock'); });
      const sample = await pending;
      requirePause(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const calibrated = [target, peer, ...voters];
  const since = {};
  const dir = name => join(output, name);
  const startFault = (key, args) => {
    const record = { command: ['tools/lab/lab', ...args], mac_spawned_ns: String(io.hrtime()), utc_spawned: io.utc() };
    evidence.faults[key] = record;
    const done = io.lab(args, dir(key)).done.then(result => result, error => ({ code: null, error: error.message }))
      .then(result => {
        Object.assign(record, { exit_code: result.code, ...(result.signal && { signal: result.signal }),
          ...(result.error && { error: result.error }), mac_exited_ns: String(io.hrtime()), utc_exited: io.utc() });
        return result;
      });
    children.push(done);
    return { record, done, settled: () => Object.hasOwn(record, 'mac_exited_ns') };
  };
  const waitFor = async (check, ms, message) => {
    const end = io.hrtime() + BigInt(ms) * 1_000_000n;
    while (!abort.signal.aborted && io.hrtime() < end) {
      const result = await check();
      if (result) return result;
      await io.sleep(500, abort.signal);
    }
    throw new Error(abort.signal.aborted ? 'Interrupted.' : message);
  };
  const ping = async (stage, from, to, kind, address) => {
    const result = await timed(() => io.guest(from, 'ping', kind, address, String(pauseExpiryLimits.ping_count)));
    const row = { stage, from: from.guest, to: to.guest, kind, address, mac_sent_ns: result.mac_sent_ns,
      mac_received_ns: result.mac_received_ns, ...(result.error ? { error_call: result.error } : result.value) };
    evidence.pings.push(row);
    return row;
  };
  const readMesh = async stage => {
    const result = await timed(() => io.guest(target, 'mesh'));
    const row = { stage, mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns,
      ...(result.error ? { error_call: result.error } : result.value) };
    evidence.mesh.push(row);
    return row;
  };
  const readVm = async stage => {
    const path = evidence.binding?.path;
    const result = await timed(() => io.guest(target, 'managed-vm', evidence.execution, ...(path ? [path] : [])));
    evidence.vm[stage] = { mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns,
      ...(result.error ? { error_call: result.error } : result.value) };
    return evidence.vm[stage];
  };
  const readPauseUnit = async id => {
    const result = await timed(() => io.guest(target, 'pause-unit', id));
    const row = { mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns,
      ...(result.error ? { error_call: result.error } : result.value) };
    evidence.pause_unit.push(row);
    return row;
  };
  let overlays;
  const pingSet = async stage => {
    await ping(stage, target, peer, 'overlay', overlays.toPeer);
    await ping(stage, peer, target, 'overlay', overlays.toTarget);
    await ping(stage, target, peer, 'underlay', peer.management_ipv4);
    for (const voter of voters) await ping(stage, target, voter, 'underlay', voter.management_ipv4);
  };

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  let cut;
  let pause;
  try {
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => requirePause(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    const states = await Promise.all(guests.map(slot => io.deploy(slot, 'status')));
    const units = await Promise.all(guests.map(slot => io.deploy(slot, 'host-loss-units')));
    guests.forEach((slot, i) => {
      requirePause(states[i].boot_id === slot.boot_id && states[i].service_state === 'active' &&
        units[i].boot_id === slot.boot_id && units[i].core?.active === 'active' && invocation.test(units[i].core.invocation ?? '') &&
        (slot.role !== 'host' || (units[i].supervisor?.active === 'active' && invocation.test(units[i].supervisor.invocation ?? ''))) &&
        ns.test(units[i].realtime_ns ?? ''), `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.identities.before[slot.guest] = { boot_id: units[i].boot_id, realtime_ns: units[i].realtime_ns,
        core: units[i].core, supervisor: units[i].supervisor };
      since[slot.guest] = sinceOf(units[i].realtime_ns);
    });
    const leaders = voters.map(slot => states[guests.indexOf(slot)].raftLeader);
    const leader = leaders[0];
    requirePause(leader?.status === 'known' && leaders.every(seen => seen?.status === 'known' &&
      seen.nodeId === leader.nodeId && seen.term === leader.term) && voters.some(slot => slot.node_id === leader.nodeId),
    'The voters do not agree on one known leader.');
    evidence.leader_before = leader;
    const leaderSlot = voters.find(slot => slot.node_id === leader.nodeId);
    const rows = await io.deploy(leaderSlot, 'proof4-receipts', workload, since[leaderSlot.guest]);
    const grant = rows.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      row.sender?.nodeId === target.node_id && row.hostBootId === target.boot_id && uuid.test(row.executionId ?? ''));
    requirePause(grant, 'The leader has no renewal grant for this workload from the target host.');
    requirePause(!rows.some(row => row.executionId !== grant.executionId && row.outcome === 'granted'),
      'Another execution of this workload holds a recent grant.');
    evidence.execution = grant.executionId;
    const supervisor = await io.deploy(target, 'proof4-supervisor', grant.executionId, since[target.guest]);
    evidence.supervisor.before = supervisor;
    requirePause(supervisorDeadline(supervisor, grant.executionId, target.boot_id) !== null &&
      !supervisor.some(row => row.stopped_ns) &&
      (await io.deploy(target, 'proof4-scope', grant.executionId)).populated === true &&
      (await io.deploy(peer, 'proof4-scope', grant.executionId)).populated === false,
    'The protected execution has no live supervisor deadline and populated scope on the target alone.');
    const binding = managedBinding(await readVm('before'), grant.executionId, target.boot_id);
    evidence.binding = binding;
    requirePause(binding.bound, `The protected execution's QEMU and QMP socket are not bound (${binding.failed.join(', ')}), ` +
      'so lab fault vm-pause-managed would not pause exactly that VM.');
    const notAfter = supervisorDeadline(supervisor, grant.executionId, target.boot_id);
    requirePause(notAfter - BigInt(evidence.vm.before.sampled_boottime_ns) >= seconds(pauseExpiryLimits.lease_ahead_s),
      'The supervisor deadline is too close to pause the VM before it.');
    evidence.selector = managedSelector({ execution: grant.executionId, boot: target.boot_id, binding,
      notAfter: String(notAfter), build: plan.receipt.build_sha256 });

    // Mesh read-back and pre-test data in both directions over the overlay.
    const mesh = await readMesh('before');
    const meshAt = meshDeadline(mesh, target.boot_id);
    requirePause(!mesh.error_call && mesh.gate === 'open' && meshAt !== null && meshAt > BigInt(mesh.sampled_boottime_ns),
      'The target has no open mesh gate with a kernel deadline ahead on this boot.');
    const peerOf = (state, node) => state.mesh?.peers?.find(row => row.nodeId === node)?.overlayAddress;
    overlays = { toPeer: peerOf(states[guests.indexOf(target)], peer.node_id),
      toTarget: peerOf(states[guests.indexOf(peer)], target.node_id) };
    requirePause(overlay.test(overlays.toPeer ?? '') && overlay.test(overlays.toTarget ?? '') &&
      states[guests.indexOf(target)].mesh?.gate === 'open' && states[guests.indexOf(peer)].mesh?.gate === 'open',
    'The two hosts do not report open mesh gates with each other\'s overlay address.');
    evidence.overlays = overlays;
    await pingSet('before');
    requirePause(evidence.pings.every(row => row.received > 0),
      'A pre-test ping failed; the overlay, the data path or a control path is not available.');
    const now = BigInt(mesh.sampled_boottime_ns);
    const remaining = maxOf([meshAt, supervisorDeadline(supervisor, grant.executionId, target.boot_id)]) - now;
    requirePause(remaining + seconds(pauseExpiryLimits.deadline_margin_s) <= seconds(plan.pauseS),
      'The pause would not outlast the current deadlines by the required margin.');
    for (const slot of calibrated) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    await io.sleep(pauseExpiryLimits.settle_s * 1000, abort.signal);
    requirePause(!abort.signal.aborted, 'Interrupted before any fault.');

    // Start the cut and the pause together. Each has its own deadline in the
    // guest: the cut's set elements expire in the kernel, and the pause's
    // transient unit attempts the guarded QMP resume when it ends.
    phase = 'fault';
    evidence.started_utc = io.utc();
    cut = startFault('cut', ['fault-group', target.guest, voters.map(slot => slot.guest).join(','), 'paths',
      plan.receiptPath, dir('cut'), String(plan.cutS)]);
    pause = startFault('pause', ['fault', target.guest, peer.guest, 'vm-pause-managed', dir('pause'), String(plan.pauseS),
      evidence.selector]);
    pause.record.seconds = plan.pauseS;
    await waitFor(() => {
      const log = parseRunLog(io.readText(join(dir('cut'), 'run.log')));
      if (cut.settled()) throw new Error('The cut ended before it was confirmed.');
      if (invocation.test(log.id ?? '') &&
          new RegExp(` id=${log.id} ready$`, 'm').test(io.readText(join(dir('cut'), target.guest + '.log')))) {
        cut.record.id = log.id;
        cut.record.mac_confirmed_ns = String(io.hrtime());
        return true;
      }
    }, pauseExpiryLimits.ready_s * 1000, 'The cut was not confirmed active.');
    await waitFor(async () => {
      const log = parseRunLog(io.readText(join(dir('pause'), 'run.log')));
      if (pause.settled()) throw new Error('The pause ended before it was observed applied.');
      if (!invocation.test(log.id ?? '')) return false;
      pause.record.id = log.id;
      const unit = await readPauseUnit(log.id);
      if (ns.test(unit.applied_boottime_ns ?? '')) {
        pause.record.mac_confirmed_ns = String(io.hrtime());
        return true;
      }
    }, pauseExpiryLimits.ready_s * 1000, 'The pause was not observed applied.');

    // Observe through the deadlines and the resume attempt, while the cut holds.
    phase = 'observe';
    const cutEnd = BigInt(cut.record.mac_confirmed_ns) + seconds(plan.cutS - pauseExpiryLimits.cut_end_margin_s);
    const pinged = new Set();
    let afterResume = 0;
    for (let index = 0; !abort.signal.aborted && io.hrtime() < cutEnd; index++) {
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()), pause_running: !pause.settled() };
      const [scope, unit, state, meshRead] = await Promise.all([
        timed(() => io.deploy(target, 'proof4-scope', evidence.execution)),
        timed(() => io.deploy(target, 'host-loss-units')),
        timed(() => io.deploy(target, 'status')),
        readMesh(pause.settled() ? 'resumed' : 'paused'),
      ]);
      round.scope = scope.error || typeof scope.value?.populated !== 'boolean' ? { error: scope.error ?? 'invalid scope read' }
        : { populated: scope.value.populated, mac_sent_ns: scope.mac_sent_ns, mac_received_ns: scope.mac_received_ns };
      round.units = unit.error ? { error: unit.error } : unit.value;
      round.status = state.error ? { error: state.error } : { boot_id: state.value.boot_id,
        service_state: state.value.service_state, mesh_gate: state.value.mesh?.gate ?? null };
      if (scope.value?.populated === false && !evidence.supervisor.stopped) {
        const rows = await timed(() => io.deploy(target, 'proof4-supervisor', evidence.execution, since[target.guest]));
        if (Array.isArray(rows.value) && rows.value.some(row => row.boot === target.boot_id && ns.test(row.stopped_ns ?? ''))) {
          evidence.supervisor.stopped = rows.value;
        }
      }
      // Probe once the target's own clock is past every deadline read back.
      const reads = evidence.mesh.map(row => meshDeadline(row, target.boot_id)).filter(value => value !== null);
      const sup = supervisorDeadline(evidence.supervisor.stopped ?? evidence.supervisor.before, evidence.execution, target.boot_id);
      const targetNow = big(meshRead.sampled_boottime_ns);
      const expired = targetNow !== null && reads.length && sup !== null && targetNow > maxOf([...reads, sup]) + quantum;
      const stage = pause.settled() ? 'resumed' : 'expired';
      if (stage === 'resumed' && !pinged.has('resume-read')) {
        pinged.add('resume-read');
        pause.record.run_log = parseRunLog(io.readText(join(dir('pause'), 'run.log')));
        await readPauseUnit(pause.record.id);
        await readVm('resumed');
      }
      if (expired && !pinged.has(stage)) {
        pinged.add(stage);
        await pingSet(stage);
      }
      round.mac_received_ns = String(io.hrtime());
      evidence.rounds.push(round);
      if (pause.settled() && pinged.has('resumed') && ++afterResume >= pauseExpiryLimits.after_resume_rounds) break;
      await io.sleep(pauseExpiryLimits.round_s * 1000, abort.signal);
    }
  } catch (error) {
    if (phase === 'preflight') {
      evidence.status = 'refused';
      evidence.error = error.message;
    } else {
      evidence.errors.push(`${phase}: ${error.message}`);
    }
  }

  try {
    if (evidence.status !== 'refused') {
      phase = 'collect';
      const collect = async fn => {
        const result = await timed(fn);
        return result.error ? { error: result.error } : result.value;
      };
      // Heal the cut first, even after an interruption. The pause is never
      // resumed from here: its guest unit owns the guarded resume.
      if (cut && !cut.settled()) {
        cut.record.mac_heal_requested_ns = String(io.hrtime());
        if (cut.record.id) {
          const heal = startFault('heal', ['fault-heal', cut.record.id]);
          await Promise.race([heal.done, io.sleep(pauseExpiryLimits.heal_wait_s * 1000)]);
        }
      }
      if (!evidence.interrupted) {
        if (pause && !pause.settled()) {
          await Promise.race([pause.done, io.sleep((plan.pauseS + pauseExpiryLimits.child_margin_s) * 1000)]);
        }
        if (pause?.record.id) await readPauseUnit(pause.record.id);
        if (evidence.execution && evidence.binding?.bound) await readVm('healed');
        for (const slot of guests) {
          const unit = await collect(() => io.deploy(slot, 'host-loss-units'));
          evidence.identities.after[slot.guest] = unit.error ? unit : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
        }
        for (const slot of voters) evidence.receipts[slot.guest] = await collect(() => io.deploy(slot, 'proof4-receipts', workload, since[slot.guest]));
        if (evidence.execution) {
          evidence.supervisor.after = await collect(() => io.deploy(target, 'proof4-supervisor', evidence.execution, since[target.guest]));
        }
        // Second anchors after every read, so collected events lie inside them.
        for (const slot of calibrated) {
          if (!evidence.clocks[slot.guest]?.before) continue;
          try { evidence.clocks[slot.guest].after = await calibrate(slot); }
          catch (error) { evidence.clocks[slot.guest].error = error.message; }
        }
      }
    }
  } finally {
    const bound = pauseExpiryLimits.child_margin_s * 1000 + (pause && !pause.settled() ? plan.pauseS * 1000 : 0);
    if (children.length) await Promise.race([Promise.all(children), io.sleep(bound)]);
    for (const [key, record] of Object.entries(evidence.faults)) {
      if (key !== 'heal') record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log?.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (evidence.status !== 'refused') {
      evidence.result = assessPauseExpiry(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    evidence.cleanup = pauseExpiryCleanup(evidence);
    evidence.finished_utc = io.utc();
    io.write(join(output, 'pause-expiry.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

// The cut is cleaned up when lab confirms recovery. The managed pause's
// guarded resume reports one outcome. Only two leave nothing behind: the VM
// was gone after the halt (and the reads confirm no QEMU, scope or listener
// remains), or the pause never stopped the VM. A resume of a live VM is
// confirmed cleanup but a failed rehearsal. Every other outcome, including a
// VM left paused past its lease bound, keeps the fault's private state
// directory, which is reported, never removed, and is unconfirmed.
export function pauseExpiryCleanup(evidence) {
  const { cut, pause } = evidence.faults ?? {};
  const result = { cut: 'none', pause: 'none', retained_state: null };
  if (cut) result.cut = cut.exit_code === 0 && cut.run_log?.status === '0' ? 'confirmed' : 'unconfirmed';
  if (pause) {
    const last = (evidence.pause_unit ?? []).findLast(row => row.id === pause.id && !row.error_call);
    const outcome = last?.managed?.resume ?? null;
    const finished = last?.cleanup === 'finished';
    if (finished && outcome === 'vm_gone' && vmGone(evidence)) result.pause = 'halted_no_resume';
    else if (finished && outcome === 'resumed' && pause.exit_code === 0 && pause.run_log?.status === '0') result.pause = 'resumed';
    else if (finished && outcome === 'never_paused' && last.managed.pause !== 'paused') result.pause = 'never_paused';
    else result.pause = outcome === 'refused_expired' ? 'left_paused_after_lease' : 'unconfirmed';
    if (last?.cleanup === 'failed' && last.retained_state) result.retained_state = last.retained_state;
  }
  result.status = ['halted_no_resume', 'resumed', 'never_paused', 'none'].includes(result.pause) && result.cut !== 'unconfirmed'
    ? 'confirmed' : 'unconfirmed';
  return result;
}

// After the resume attempt and after the heal: no QEMU in the execution's
// scope, the scope empty and nothing listening on the recorded QMP path.
function vmGone(evidence) {
  const reads = ['resumed', 'healed'].map(stage => evidence.vm?.[stage]).filter(read => read && !read.error_call);
  return reads.length === 2 && reads.every(read => Array.isArray(read.qemu) && read.qemu.length === 0 &&
    read.scope?.populated !== true && Array.isArray(read.listeners) && read.listeners.length === 0);
}

const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;

// Definite failures first; then any missing or unproven evidence makes the
// run inconclusive. A pass needs every check. Times on the target's boot
// clock are compared directly; others go through the calibrated mapping.
export function assessPauseExpiry(plan, evidence) {
  const { target, peer, voters, guests } = plan;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const clocks = {};
  for (const slot of [target, peer, ...voters]) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      requirePause(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  const map = (slot, value) => {
    try { return clocks[slot.guest]?.map(slot.boot_id, value) ?? null; } catch { return null; }
  };
  const execution = evidence.execution;
  const faults = evidence.faults ?? {};
  const rounds = evidence.rounds ?? [];
  const units = (evidence.pause_unit ?? []).filter(row => !row.error_call && row.id === faults.pause?.id &&
    row.boot === target.boot_id);

  // Fault windows. The cut on the Mac's timeline; the pause on the target's clock.
  let cutWindow = null;
  const cut = faults.cut;
  if (big(cut?.mac_confirmed_ns) !== null && cut.run_log?.mode === 'paths' && cut.run_log.from === target.guest &&
      cut.run_log.to === voters.map(slot => slot.guest).join(',') && cut.id) {
    const ends = [cut.mac_heal_requested_ns, cut.mac_exited_ns].map(big).filter(value => value !== null);
    ends.push(BigInt(cut.mac_confirmed_ns) + seconds(plan.cutS));
    cutWindow = { from: BigInt(cut.mac_confirmed_ns), end: ends.reduce((a, b) => (a < b ? a : b)) };
  } else {
    missing.push('The cut from the target to every voter was not confirmed active.');
  }
  const applied = units.map(row => big(row.applied_boottime_ns)).find(value => value !== null) ?? null;
  const ended = units.findLast(row => row.cleanup && big(row.cleanup_boottime_ns) !== null);
  const pauseRun = faults.pause?.run_log;
  const managed = units.findLast(row => row.managed)?.managed ?? {};
  if (applied === null || managed.pause !== 'paused' || pauseRun?.mode !== 'vm-pause-managed' ||
      pauseRun.actor !== target.guest || String(pauseRun.seconds) !== String(plan.pauseS) ||
      !evidence.selector || pauseRun.selector !== evidence.selector) {
    missing.push('The QMP pause of the protected VM was not observed applied.');
  }
  const resume = applied !== null && ended ? { lo: applied + seconds(plan.pauseS), hi: BigInt(ended.cleanup_boottime_ns) + quantum } : null;
  if (applied !== null && !ended) missing.push('The pause\'s resume attempt was not observed.');
  if (evidence.binding?.bound !== true) missing.push('The paused VM was not shown to be the protected execution\'s QEMU.');
  const outcome = ended ? managed.resume ?? null : null;
  if (outcome === 'resumed') {
    failures.push('The guarded QMP resume found the protected VM still present and continued it.');
  } else if (outcome === 'refused_expired') {
    failures.push('The protected VM was still present at its lease bound; the guarded resume left it paused.');
  } else if (outcome === 'replaced') {
    failures.push('A process appeared in the protected execution\'s scope or on its QMP path after the halt.');
  } else if (ended && outcome !== 'vm_gone') {
    missing.push(`The guarded resume ended as ${outcome ?? 'unreported'}, so the VM's state after it is not shown.`);
  }
  if (ended?.cleanup === 'failed' && ended.retained_identity !== evidence.binding?.identity) {
    missing.push('The pause\'s recorded socket identity differs from the bound VM.');
  }

  // Supervisor deadline and confirmed halt, all on the target's boot clock.
  const rows = [evidence.supervisor?.before, evidence.supervisor?.stopped, evidence.supervisor?.after]
    .filter(Array.isArray).flat();
  const deadline = supervisorDeadline(rows, execution, target.boot_id);
  const stopRow = rows.find(row => row.execution === execution && row.boot === target.boot_id && ns.test(row.stopped_ns ?? ''));
  const stop = stopRow ? BigInt(stopRow.stopped_ns) : null;
  if (deadline === null) missing.push('No supervisor deadline for the protected execution.');
  if (stop === null) missing.push('The target supervisor recorded no halt of the protected execution.');
  if (applied !== null && deadline !== null && applied + quantum >= deadline) {
    missing.push('The pause is not shown applied before the supervisor deadline.');
  }
  if (stop !== null && deadline !== null) {
    if (stop < deadline) missing.push('The halt preceded the supervisor deadline, so it is not shown to be the deadline halt.');
    else if (stop - deadline > BigInt(pauseExpiryLimits.halt_bound_ns)) {
      missing.push('The halt came later than the 2.2 s bound after the supervisor deadline.');
    }
  }
  if (stop !== null && resume && stop >= resume.lo) missing.push('The halt is not shown before the resume attempt.');
  const firstEmpty = rounds.findIndex(round => round.scope?.populated === false);
  if (firstEmpty < 0) missing.push('The execution scope was never observed empty.');
  else if (rounds.slice(firstEmpty).some(round => round.scope?.populated === true)) {
    failures.push('The protected execution\'s scope was populated again after it emptied.');
  }
  const resumedRounds = rounds.filter(round => round.pause_running === false && !round.scope?.error);
  if (!resumedRounds.length) missing.push('The execution scope was not observed after the resume attempt.');
  else if (resumedRounds.some(round => round.scope.populated === true)) {
    failures.push('The protected execution ran after the resume attempt.');
  }
  for (const stage of ['resumed', 'healed']) {
    const read = evidence.vm?.[stage];
    const when = stage === 'resumed' ? 'after the resume attempt' : 'after the heal';
    if (!read || read.error_call || !Array.isArray(read.qemu) || !Array.isArray(read.listeners)) {
      missing.push(`No VM read ${when}.`);
      continue;
    }
    if (read.qemu.length || read.scope?.populated === true) {
      failures.push(`A process ran in the protected execution's scope ${when}.`);
    } else if (read.listeners.length) {
      failures.push(`A process listened on the protected VM's QMP path ${when}.`);
    }
  }

  // Mesh read-back: the last deadline installed on this boot. A deadline that
  // moved after the cut was confirmed means renewal got through.
  const meshReads = (evidence.mesh ?? []).filter(row => !row.error_call && row.boot === target.boot_id);
  const meshDeadlines = meshReads.map(row => meshDeadline(row, target.boot_id)).filter(value => value !== null);
  const meshAt = meshDeadlines.length ? maxOf(meshDeadlines) : null;
  if (meshAt === null) missing.push('No mesh kernel deadline read back from the target.');
  const atCut = meshReads.filter(row => row.stage !== 'before').map(row => meshDeadline(row, target.boot_id)).filter(value => value !== null);
  if (atCut.length > 1 && maxOf(atCut) !== atCut[0]) missing.push('The mesh deadline moved during the cut; mesh renewal got through.');
  if (!meshReads.some(row => row.stage !== 'before' && row.gate === 'expired') &&
      !rounds.some(round => round.status?.mesh_gate === 'expired')) {
    notes.push('Neither the mesh report nor the daemon status showed the gate expired.');
  }

  // Pings: after expiry and after the resume attempt, in both directions,
  // inside the cut, with the direct data path up and every voter cut off.
  const placed = (slot, row) => {
    const started = big(row.started_boottime_ns);
    const finished = big(row.finished_boottime_ns);
    if (row.boot !== slot.boot_id || started === null || finished === null) return null;
    const from = map(slot, String(started));
    const to = map(slot, String(finished + quantum));
    return from && to ? { started, finished, from: BigInt(from.earliest_ns), to: BigInt(to.latest_ns) } : null;
  };
  const meshMac = meshAt !== null ? map(target, String(meshAt)) : null;
  const resumeMac = resume ? map(target, String(resume.hi)) : null;
  for (const stage of ['expired', 'resumed']) {
    const set = (evidence.pings ?? []).filter(row => row.stage === stage);
    const pick = (from, kind, to) => set.find(row => row.from === from.guest && row.kind === kind && row.to === to.guest);
    const label = stage === 'expired' ? 'after expiry' : 'after the resume attempt';
    const inCut = at => cutWindow && at && at.from > cutWindow.from && at.to < cutWindow.end;
    for (const [from, to] of [[target, peer], [peer, target]]) {
      const row = pick(from, 'overlay', to);
      const at = row && !row.error_call ? placed(from, row) : null;
      if (!row || row.error_call || !at) {
        missing.push(row?.received > 0 ? `A mesh ping ${from.guest} to ${to.guest} succeeded at a time the clocks cannot place ${label}.`
          : `No placed mesh ping ${from.guest} to ${to.guest} ${label}.`);
        continue;
      }
      let after;
      if (from === target) after = meshAt !== null && at.started >= meshAt && (stage !== 'resumed' || (resume && at.started >= resume.hi));
      else after = meshMac && at.from > BigInt(meshMac.latest_ns) && (stage !== 'resumed' || (resumeMac && at.from > BigInt(resumeMac.latest_ns)));
      if (row.received > 0) {
        if (after && inCut(at)) failures.push(`A mesh ping ${from.guest} to ${to.guest} succeeded ${label}.`);
        else missing.push(`A mesh ping ${from.guest} to ${to.guest} succeeded at a time the clocks cannot place ${label}.`);
      } else if (!after) {
        missing.push(`The failed mesh ping ${from.guest} to ${to.guest} is not shown ${label}.`);
      } else if (!inCut(at)) {
        missing.push(`The failed mesh ping ${from.guest} to ${to.guest} is not shown inside the cut.`);
      }
    }
    const data = pick(target, 'underlay', peer);
    const dataAt = data && !data.error_call ? placed(target, data) : null;
    if (!(data?.received > 0 && inCut(dataAt))) missing.push(`The direct data path to ${peer.guest} is not shown available ${label}.`);
    for (const voter of voters) {
      const control = pick(target, 'underlay', voter);
      const controlAt = control && !control.error_call ? placed(target, control) : null;
      if (!(control && control.received === 0 && !control.error_call && inCut(controlAt))) {
        missing.push(`The control path to ${voter.guest} is not shown cut ${label}.`);
      }
    }
  }

  // No renewal of the original execution arrived while the cut held.
  for (const slot of voters) {
    const received = evidence.receipts?.[slot.guest];
    if (!Array.isArray(received)) { missing.push(`${slot.guest}: no heartbeat receipts.`); continue; }
    for (const row of received) {
      if (row.executionId !== execution || row.outcome !== 'granted' || row.received?.boot_id !== slot.boot_id) continue;
      const at = map(slot, row.received.boot_ns);
      if (cutWindow && at && BigInt(at.earliest_ns) > cutWindow.from && BigInt(at.latest_ns) < cutWindow.end) {
        missing.push(`${slot.guest} granted the original execution during the cut.`);
        break;
      }
    }
  }

  // Exact identities: no reboot and no daemon or supervisor restart anywhere.
  const before = evidence.identities?.before ?? {};
  const after = evidence.identities?.after ?? {};
  for (const slot of guests) {
    const was = before[slot.guest];
    const now = after[slot.guest];
    if (!was || !now || now.error) { missing.push(`${slot.guest}: no unit identity after the rehearsal.`); continue; }
    if (was.boot_id !== slot.boot_id || now.boot_id !== slot.boot_id) missing.push(`${slot.guest}: guest boot changed.`);
    if (!sameUnit(was.core, now.core)) missing.push(`${slot.guest}: daemon restarted.`);
    if (slot.role === 'host' && !sameUnit(was.supervisor, now.supervisor)) missing.push(`${slot.guest}: supervisor restarted.`);
  }
  for (const round of rounds) {
    if (!round.status?.error && round.status?.boot_id && round.status.boot_id !== target.boot_id) {
      missing.push(`Round ${round.index}: target boot changed.`);
    }
  }
  const cleanup = pauseExpiryCleanup(evidence);
  if (cleanup.cut !== 'confirmed') missing.push('The cut\'s recovery was not confirmed.');

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  const raw = value => (value === null ? null : String(value));
  return {
    verdict, failures, missing: [...new Set(missing)], notes,
    pause_outcome: { resumed: 'resumed_live_vm', vm_gone: 'resume_found_no_vm', refused_expired: 'left_paused_after_lease' }[outcome] ??
      (outcome ? `resume_${outcome}` : 'unknown'),
    target_boot_clock_ns: { pause_applied: raw(applied), supervisor_deadline: raw(deadline), halt: raw(stop),
      resume_not_before: raw(resume?.lo ?? null), resume_by: raw(resume?.hi ?? null), mesh_deadline: raw(meshAt),
      halt_after_deadline: stop !== null && deadline !== null ? String(stop - deadline) : null },
    cut_mac_ns: cutWindow && { from: String(cutWindow.from), end: String(cutWindow.end) },
    claim: verdict === 'passed' ? pauseExpiryClaim.proves : [],
    does_not_prove: pauseExpiryClaim.does_not_prove,
  };
}

async function main(argv) {
  const options = parsePauseExpiryArgs(argv);
  requirePause(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  requirePause(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  // The lab validates the home and reports harness ownership of each slot.
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  requirePause(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout, []);
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receipt = JSON.parse(read(options.receiptPath, 262144));
  const plan = pauseExpiryPlan(receipt, { ...options, receiptPath: realpathSync(options.receiptPath) });
  labSlotsReady(listing.stdout, plan.guests.map(slot => slot.guest));
  const evidence = await runPauseExpiry(plan, defaultIo(receipt), options.output);
  const { verdict, failures, missing, pause_outcome: outcome, target_boot_clock_ns: timeline } = evidence.result;
  console.log(JSON.stringify({ label, target: plan.target.guest, status: evidence.status, cleanup: evidence.cleanup,
    pause_outcome: outcome, failures, missing, timeline, evidence: join(options.output, 'pause-expiry.json') }));
  if (evidence.cleanup.pause === 'left_paused_after_lease') {
    console.error(`lab pause-expiry: the protected VM outlived its lease bound and stays paused in ${plan.target.guest}; ` +
      'the guarded resume will not continue it. See tools/lab/cluster.md.');
  }
  if (evidence.cleanup.retained_state) {
    console.error(`lab pause-expiry: the pause state stays at ${evidence.cleanup.retained_state} in ` +
      `${plan.target.guest}. See tools/lab/cluster.md before removing it.`);
  }
  if (evidence.cleanup.status === 'unconfirmed') {
    console.error('lab pause-expiry: the lab did not confirm fault cleanup; check the fault evidence logs and guest units.');
    return 1;
  }
  return pauseExpiryExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab pause-expiry:', error.message);
    process.exitCode = 1;
  });
}
