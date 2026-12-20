// Workload VM pause rehearsal past expiry on the managed phase1 Linux VM lab
// (D106). lab fault-group first cuts one host's direct and WireGuard paths to
// every voter, so neither renewal nor mesh renewal gets through; the path to
// the other host stays open for mesh and underlay pings. With the supervisor's
// deadline then fixed, the runner asks the host supervisor to pause the
// protected VM through its own sleep path: the guest helper writes one lab
// sleep request naming the armed due from the supervisor's `armed` record
// (the placement `deadline` record carries the later grant deadline, which
// the supervisor refuses), the supervisor applies Event::PrepareSleep, its
// watchdog halts the VM at the due and it applies Event::Wake ten seconds
// later. The placement `stop` record then follows the wake; the `empty`
// record marks the halt.
// Nothing here sends QMP, signals a process or sleeps or pauses a machine,
// and the Mac's own settings are untouched. See
// tools/lab/cluster.md#rehearse-a-vm-pause-past-expiry.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { closeSync, constants, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { read, transfer } from './phase1-transfer.mjs';

export const pauseExpiryLimits = Object.freeze({
  cut_min_s: 180, cut_default_s: 240, cut_max_s: 300, observe_margin_s: 60, request_lead_s: 40,
  round_s: 3, settle_s: 6, ready_s: 60, after_wake_rounds: 3, cut_end_margin_s: 10, heal_wait_s: 90,
  child_margin_s: 30, ping_count: 5, halt_bound_ns: '2200000000', wake_after_ns: '10000000000', wake_bound_ns: '5000000000',
  arm_lead_max_ns: '1000000000',
});
export const pauseExpiryExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-vm-pause';
const scope = 'D106 Linux VM rehearsal on one Mac: the host supervisor pauses the protected VM through its own sleep path ' +
  'on a lab request inside a nested-KVM host guest. Workload VM pause rehearsal only; no operating system sleeps.';
// What a pass can and cannot stand for. Item 3 also needs real machines.
export const pauseExpiryClaim = Object.freeze({
  proves: [
    'On a lab sleep request, the host supervisor paused the protected VM through its own sleep path, kept the same QEMU ' +
      'while paused, and halted it at its deadline while the host had no path to any voter.',
    'Its wake ten seconds after the deadline resumed nothing: no QEMU ran in the execution scope after the deadline, ' +
      'the wake or the heal.',
    'After the lease ran out, the host\'s mesh carried no traffic in either direction with the other host while their direct path stayed available.',
  ],
  does_not_prove: [
    'Physical, ACPI or kernel suspend of a Linux machine: no operating system slept; only the workload VM was paused.',
    'macOS sleep. Item 3 on a Mac needs real machines (D106).',
    'A whole-host pause or freeze: the host guest\'s kernel, daemon, supervisor and clocks kept running.',
    'That a real sleep notification reaches the supervisor: the lab request stood in for it.',
    'Real hardware clocks, wake latency or behaviour after the link returns.',
    'Anything about traffic a workload sends straight to the internet.',
  ],
});
export const managedQemu = '/usr/bin/qemu-system-aarch64';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const uuidV4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const overlay = /^[0-9a-f:]{2,39}$/;
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const quantum = 10_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const maxOf = values => values.reduce((a, b) => (a > b ? a : b));
export const executionScope = execution => `/canaveral.slice/canaveral-vm.slice/canaveral-vm-${execution}.scope`;
export const sleepRequestPath = execution => `/run/canaveral-lab-sleep/${execution}.json`;
const endpointOf = guest => (guest === 'cvl-lab-h1' ? '198.18.124.5' : guest === 'cvl-lab-h2' ? '198.18.124.6'
  : `198.18.124.${guest.slice('cvl-lab-c'.length)}`);

function requirePause(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['receipt', 'workload', 'target', 'cut-s', 'clear-request'];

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
  for (const name of ['receipt', 'target']) requirePause(flags[name], `--${name} is required.`);
  // Remove a request a killed run left behind: only the one with this nonce.
  if (Object.hasOwn(flags, 'clear-request')) {
    const [execution, nonce, ...rest] = flags['clear-request'].split(',');
    requirePause(uuid.test(execution ?? '') && uuidV4.test(nonce ?? '') && !rest.length,
      '--clear-request takes EXECUTION,NONCE from pause-expiry.json.');
    requirePause(!positional.length && !flags.workload && !flags['cut-s'],
      '--clear-request takes only --receipt and --target.');
    return { receiptPath: flags.receipt, target: flags.target, clear: { execution, nonce } };
  }
  requirePause(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  requirePause(flags.workload, '--workload is required.');
  let cutS;
  if (Object.hasOwn(flags, 'cut-s')) {
    requirePause(/^[1-9][0-9]{0,3}$/.test(flags['cut-s']), '--cut-s takes whole seconds.');
    cutS = Number(flags['cut-s']);
  }
  return { receiptPath: flags.receipt, workload: flags.workload, target: flags.target, cutS, output: positional[0] };
}

const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh?.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;

function receiptGuests(receipt) {
  const voterCount = receipt?.voters;
  requirePause(Number.isSafeInteger(voterCount) && voterCount >= 1 && voterCount <= 4,
    'Expected a deployed receipt that records 1 to 4 voters.');
  const slots = [...Array.from({ length: voterCount }, (_, i) => `cvl-lab-c${i + 1}`), 'cvl-lab-h1', 'cvl-lab-h2'];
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
  'Expected a deployed receipt with exactly cvl-lab-c1 to cN, h1 and h2.');
  return receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint, placement: slot.placement,
  }));
}

export function pauseExpiryPlan(receipt, { target, workload, cutS, receiptPath }) {
  const guests = receiptGuests(receipt);
  const voters = guests.filter(slot => slot.role === 'control');
  const set = receipt.roster?.membership?.voterSets;
  requirePause(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === voters.length &&
    voters.every(slot => set[0].includes(slot.node_id)), 'The receipt roster is not exactly the control slots.');
  requirePause(receipt.bootstrap_options?.ordinaryRenewal === true, 'The rehearsal needs ordinary renewal.');
  const host = guests.find(slot => slot.guest === target && slot.role === 'host');
  const peer = guests.find(slot => slot.role === 'host' && slot !== host);
  requirePause(host?.placement?.roster_loaded === true,
    'The target must be cvl-lab-h1 or h2 with the VM placement roster loaded.');
  requirePause(typeof workload === 'string' && uuid.test(workload), 'Expected the replica reservation UUID from workloadId.');
  cutS ??= pauseExpiryLimits.cut_default_s;
  requirePause(cutS >= pauseExpiryLimits.cut_min_s && cutS <= pauseExpiryLimits.cut_max_s,
    `--cut-s is ${pauseExpiryLimits.cut_min_s} to ${pauseExpiryLimits.cut_max_s} seconds.`);
  requirePause(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  return {
    guests, voters, target: host, peer, workload, cutS, receiptPath,
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id },
  };
}

// The protected VM the request names: exactly one QEMU in the execution's
// populated scope on this boot, the deployed binary, alive. Other members of
// the scope are counted, never taken for the VM.
export function vmBinding(read, execution, boot) {
  const qemus = Array.isArray(read?.qemu) ? read.qemu : [];
  const vm = qemus.length === 1 ? qemus[0] : null;
  const checks = {
    boot: read?.boot === boot,
    scope: read?.scope?.path === executionScope(execution) && read.scope.populated === true,
    qemu: vm !== null && vm.exe === managedQemu && vm.cgroup === executionScope(execution) && Number.isSafeInteger(vm.pid) &&
      vm.pid > 0 && ns.test(vm.start_ticks ?? '') && !['Z', 'X'].includes(vm.state),
    request: read?.request?.present === false,
  };
  const failed = Object.keys(checks).filter(key => !checks[key]);
  const bound = failed.length === 0;
  return { bound, failed, pid: bound ? vm.pid : null, start_ticks: bound ? vm.start_ticks : null };
}

// The supervisor's armed state for the execution: its only launch on this
// boot and that launch's permit, the last placement deadline it applied (the
// grant deadline, sent + duration), the `armed` record announced after it
// with the due the watchdog enforces, a little earlier, and neither a stop
// nor another lab sleep record yet. `deadline_ns` is that due: the only
// deadline the supervisor accepts in a request.
export function armedState(records, execution, boot) {
  const launches = Array.isArray(records?.launches) ? records.launches : [];
  const deadlines = Array.isArray(records?.deadlines) ? records.deadlines : [];
  const arms = Array.isArray(records?.armed) ? records.armed : [];
  const last = deadlines.at(-1);
  const arm = arms.at(-1);
  const permit = launches.length === 1 && launches[0].boot === boot && ns.test(launches[0].permit ?? '') ? launches[0].permit : null;
  const lead = big(last?.deadline_ns) !== null && big(arm?.deadline_ns) !== null
    ? BigInt(last.deadline_ns) - BigInt(arm.deadline_ns) : null;
  const checks = {
    boot: records?.boot === boot && records.invalid === 0,
    launch: permit !== null,
    deadline: last?.boot === boot && ns.test(last.deadline_ns ?? '') && Number.isSafeInteger(records.deadline_count) &&
      Number.isSafeInteger(last.seq),
    arm: arm?.boot === boot && ns.test(arm.permit ?? '') && (permit === null || arm.permit === permit) && ns.test(arm.deadline_ns ?? '') &&
      Number.isSafeInteger(records.armed_count) && Number.isSafeInteger(arm.seq) && Number.isSafeInteger(last?.seq) &&
      arm.seq > last.seq && lead !== null && lead > 0n && lead <= BigInt(pauseExpiryLimits.arm_lead_max_ns),
    stopped: Array.isArray(records?.stops) && records.stops.length === 0,
    sleep: Array.isArray(records?.sleep) && records.sleep.length === 0,
  };
  const failed = Object.keys(checks).filter(key => !checks[key]);
  const armed = checks.deadline && checks.arm;
  return { armed: failed.length === 0, failed, execution, permit,
    deadline_ns: armed ? arm.deadline_ns : null, grant_deadline_ns: armed ? last.deadline_ns : null,
    deadline_count: armed ? records.deadline_count : null, armed_count: armed ? records.armed_count : null };
}

export function defaultIo(receipt) {
  const call = (receiver, slot, operation, args, timeout) => transfer(slot.guest, receiver,
    [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [], timeout, 4 << 20);
  return {
    deploy: (slot, operation, ...args) => call('phase1-deploy-guest', slot, operation, args,
      ['proof4-receipts', 'proof4-supervisor', 'inspect'].includes(operation) ? 30_000 : 10_000),
    guest: (slot, operation, ...args) => call('pause-expiry-guest', slot, operation, args,
      ['ping', 'supervisor', 'sleep-request'].includes(operation) ? 30_000 : 15_000),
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
    nonce: () => randomUUID(),
    signals: process,
  };
}

const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const meshDeadline = (read, boot) => (read?.kernel_deadline?.boot === boot && ns.test(read.kernel_deadline.secs ?? '') &&
  ns.test(read.kernel_deadline.nanos ?? '') ? seconds(read.kernel_deadline.secs) + BigInt(read.kernel_deadline.nanos) : null);
const lastOf = (rows, boot) => {
  const last = Array.isArray(rows) ? rows.at(-1) : null;
  return last?.boot === boot ? last : null;
};

export async function runPauseExpiry(plan, io, output) {
  const { guests, voters, target, peer, workload } = plan;
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, claim: pauseExpiryClaim, run_id: io.id(), revision: plan.receipt.commit,
    build_sha256: plan.receipt.build_sha256, installation_id: plan.receipt.installation_id, receipt_path: plan.receiptPath,
    workload, target: target.guest, peer: peer.guest, voters: voters.map(slot => slot.guest), cut_s: plan.cutS,
    limits: pauseExpiryLimits,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, vm: [], records: {}, mesh: [], pings: [], faults: {}, rounds: [],
    receipts: {}, clocks: {}, errors: [],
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
  // Race a promise against a timer that is cancelled once either settles.
  const bounded = async (promise, ms) => {
    const stop = new AbortController();
    try { return await Promise.race([promise, io.sleep(ms, stop.signal)]); } finally { stop.abort(); }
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
  const row = (stage, result) => ({ stage, mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns,
    ...(result.error ? { error_call: result.error } : result.value) });
  const ping = async (stage, from, to, kind, address) => {
    const result = await timed(() => io.guest(from, 'ping', kind, address, String(pauseExpiryLimits.ping_count)));
    const entry = { from: from.guest, to: to.guest, kind, address, ...row(stage, result) };
    evidence.pings.push(entry);
    return entry;
  };
  const readMesh = async stage => {
    const entry = row(stage, await timed(() => io.guest(target, 'mesh')));
    evidence.mesh.push(entry);
    return entry;
  };
  const readVm = async stage => {
    const entry = row(stage, await timed(() => io.guest(target, 'vm', evidence.execution)));
    evidence.vm.push(entry);
    return entry;
  };
  const readRecords = async () => row('records', await timed(() => io.guest(target, 'supervisor', evidence.execution)));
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
  try {
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((entry, i) => requirePause(entry?.build_sha256 === plan.receipt.build_sha256 &&
      entry.address === guests[i].management_ipv4 && entry.boot_id === guests[i].boot_id && entry.active === true &&
      entry.identity?.installation_id === plan.receipt.installation_id && entry.identity?.node_id === guests[i].node_id &&
      entry.pending === false && entry.replacing_build === false,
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
    const grant = rows.findLast(entry => entry.stage === 'renewal' && entry.outcome === 'granted' &&
      entry.sender?.nodeId === target.node_id && entry.hostBootId === target.boot_id && uuid.test(entry.executionId ?? ''));
    requirePause(grant, 'The leader has no renewal grant for this workload from the target host.');
    requirePause(!rows.some(entry => entry.executionId !== grant.executionId && entry.outcome === 'granted'),
      'Another execution of this workload holds a recent grant.');
    evidence.execution = grant.executionId;
    requirePause((await io.deploy(target, 'proof4-scope', grant.executionId)).populated === true &&
      (await io.deploy(peer, 'proof4-scope', grant.executionId)).populated === false,
    'The protected execution\'s scope is not populated on the target alone.');
    const records = await readRecords();
    evidence.records.before = records;
    const armed = armedState(records, grant.executionId, target.boot_id);
    requirePause(armed.armed, `The target supervisor has no single launch with a permit, a live deadline and its armed ` +
      `due for the execution, or already stopped or rehearsed it (${armed.failed.join(', ')}).`);
    const binding = vmBinding(await readVm('before'), grant.executionId, target.boot_id);
    evidence.binding = binding;
    requirePause(binding.bound, `The protected execution's QEMU is not bound (${binding.failed.join(', ')}), ` +
      'so a sleep request would not name exactly that VM.');

    // Mesh read-back and pre-test data in both directions over the overlay.
    const mesh = await readMesh('before');
    const meshAt = meshDeadline(mesh, target.boot_id);
    requirePause(!mesh.error_call && mesh.gate === 'open' && meshAt !== null && meshAt > BigInt(mesh.sampled_boottime_ns),
      'The target has no open mesh gate with a kernel deadline ahead on this boot.');
    const peerOf = (state, node) => state.mesh?.peers?.find(entry => entry.nodeId === node)?.overlayAddress;
    overlays = { toPeer: peerOf(states[guests.indexOf(target)], peer.node_id),
      toTarget: peerOf(states[guests.indexOf(peer)], target.node_id) };
    requirePause(overlay.test(overlays.toPeer ?? '') && overlay.test(overlays.toTarget ?? '') &&
      states[guests.indexOf(target)].mesh?.gate === 'open' && states[guests.indexOf(peer)].mesh?.gate === 'open',
    'The two hosts do not report open mesh gates with each other\'s overlay address.');
    evidence.overlays = overlays;
    await pingSet('before');
    requirePause(evidence.pings.every(entry => entry.received > 0),
      'A pre-test ping failed; the overlay, the data path or a control path is not available.');
    // Both deadlines can only move earlier once the cut holds. The cut must
    // outlast them, the wake ten seconds later and the checks after it.
    const remaining = maxOf([meshAt, BigInt(armed.grant_deadline_ns)]) - BigInt(mesh.sampled_boottime_ns);
    requirePause(remaining + BigInt(pauseExpiryLimits.wake_after_ns) + seconds(pauseExpiryLimits.observe_margin_s) <=
      seconds(plan.cutS - pauseExpiryLimits.cut_end_margin_s),
    'The cut would not outlast the current deadlines, the wake and the checks after it.');
    for (const slot of calibrated) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    await io.sleep(pauseExpiryLimits.settle_s * 1000, abort.signal);
    requirePause(!abort.signal.aborted, 'Interrupted before any fault.');

    // Cut first. Its set elements expire in the kernel even if this runner dies.
    phase = 'cut';
    evidence.started_utc = io.utc();
    cut = startFault('cut', ['fault-group', target.guest, voters.map(slot => slot.guest).join(','), 'paths',
      plan.receiptPath, dir('cut'), String(plan.cutS)]);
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

    // With renewal cut, sample the armed deadline twice and the exact VM,
    // then ask for the pause. Nothing is requested unless all still hold.
    phase = 'arm';
    await io.sleep(pauseExpiryLimits.settle_s * 1000, abort.signal);
    const first = await readRecords();
    await io.sleep(pauseExpiryLimits.round_s * 1000, abort.signal);
    const second = await readRecords();
    evidence.records.armed = [first, second];
    const [a, b] = [first, second].map(entry => armedState(entry, evidence.execution, target.boot_id));
    requirePause(!abort.signal.aborted, 'Interrupted.');
    requirePause(a.armed && b.armed && a.permit === armed.permit && b.permit === armed.permit &&
      a.deadline_ns === b.deadline_ns && a.grant_deadline_ns === b.grant_deadline_ns &&
      a.deadline_count === b.deadline_count && a.armed_count === b.armed_count,
    'The supervisor deadline was not stable under the cut, or its launch, stop or sleep records changed; no request was sent.');
    const vm = await readVm('armed');
    const now = vmBinding(vm, evidence.execution, target.boot_id);
    requirePause(now.bound && now.pid === binding.pid && now.start_ticks === binding.start_ticks,
      'The protected execution\'s QEMU changed before the request; no request was sent.');
    requirePause(BigInt(b.deadline_ns) - BigInt(vm.sampled_boottime_ns) >= seconds(pauseExpiryLimits.request_lead_s),
      'The armed deadline is too close for a sleep request; no request was sent.');
    const unit = evidence.identities.before[target.guest];
    const request = { execution: evidence.execution, permit: b.permit, boot: target.boot_id, nonce: io.nonce(),
      not_after_ns: b.deadline_ns };
    requirePause(uuidV4.test(request.nonce), 'Expected a version 4 UUID nonce.');
    evidence.request = { path: sleepRequestPath(evidence.execution), body: request, grant_deadline_ns: b.grant_deadline_ns,
      deadline_count: b.deadline_count, armed_count: b.armed_count,
      qemu: { pid: binding.pid, start_ticks: binding.start_ticks }, attempted: true };
    phase = 'request';
    const sent = await timed(() => io.guest(target, 'sleep-request', request.execution, request.permit, request.boot,
      request.nonce, request.not_after_ns, plan.receipt.installation_id, target.node_id, unit.core.invocation,
      unit.supervisor.invocation, String(binding.pid), binding.start_ticks));
    Object.assign(evidence.request, { mac_sent_ns: sent.mac_sent_ns, mac_received_ns: sent.mac_received_ns,
      ...(sent.error ? { error_call: sent.error } : { result: sent.value }) });
    // The helper renamed the exact body into place and read it back with a
    // single link: a second link would make the supervisor refuse it.
    const published = sent.value?.published;
    requirePause(!sent.error && JSON.stringify(sent.value?.request) === JSON.stringify(request) &&
      sent.value.path === evidence.request.path && sent.value.boot === target.boot_id &&
      ns.test(sent.value.sampled_boottime_ns ?? '') && ns.test(sent.value.written_boottime_ns ?? '') &&
      published?.owner === 0 && published.mode === '640' && published.group === 'canaveral-supervisor' && published.links === 1 &&
      published.size === Buffer.byteLength(JSON.stringify(request)),
    `The sleep request was not confirmed written${sent.error ? `: ${sent.error}` : ''}.`);
    evidence.request.created = true;

    // Observe through the pause, the deadline halt and the wake while the
    // cut holds.
    phase = 'observe';
    const cutEnd = BigInt(cut.record.mac_confirmed_ns) + seconds(plan.cutS - pauseExpiryLimits.cut_end_margin_s);
    const deadline = BigInt(request.not_after_ns);
    const pinged = new Set();
    let afterWake = 0;
    for (let index = 0; !abort.signal.aborted && io.hrtime() < cutEnd; index++) {
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()) };
      const [vmRead, recordRead, unitRead, state, meshRead] = await Promise.all([
        readVm('round'), readRecords(), timed(() => io.deploy(target, 'host-loss-units')),
        timed(() => io.deploy(target, 'status')), readMesh('cut'),
      ]);
      round.vm = evidence.vm.length - 1;
      round.records = recordRead.error_call ? { error_call: recordRead.error_call } : { sleep: recordRead.sleep,
        stops: recordRead.stops, deadline_count: recordRead.deadline_count, last_deadline: recordRead.deadlines?.at(-1) ?? null,
        armed_count: recordRead.armed_count, last_armed: recordRead.armed?.at(-1) ?? null,
        sampled_boottime_ns: recordRead.sampled_boottime_ns };
      if (!recordRead.error_call) evidence.records.latest = recordRead;
      round.units = unitRead.error ? { error: unitRead.error } : unitRead.value;
      round.status = state.error ? { error: state.error } : { boot_id: state.value.boot_id,
        service_state: state.value.service_state, mesh_gate: state.value.mesh?.gate ?? null };
      // Probe once the target's own clock is past every deadline read back.
      const reads = evidence.mesh.map(entry => meshDeadline(entry, target.boot_id)).filter(value => value !== null);
      const targetNow = big(meshRead.sampled_boottime_ns) ?? big(vmRead.sampled_boottime_ns);
      const expired = targetNow !== null && reads.length && targetNow > maxOf([...reads, deadline]) + quantum;
      const woke = (evidence.records.latest?.sleep ?? []).find(entry => entry.nonce === request.nonce && entry.event === 'woke');
      if (expired && !pinged.has('expired')) {
        pinged.add('expired');
        await pingSet('expired');
      }
      if (expired && woke && targetNow > BigInt(woke.boot_ns ?? '0') && !pinged.has('woke')) {
        pinged.add('woke');
        await pingSet('woke');
      }
      round.mac_received_ns = String(io.hrtime());
      evidence.rounds.push(round);
      if (pinged.has('woke') && ++afterWake >= pauseExpiryLimits.after_wake_rounds) break;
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
      // Heal the cut first, then remove the request, also after an
      // interruption. The runner never resumes or stops the VM itself.
      if (cut && !cut.settled()) {
        cut.record.mac_heal_requested_ns = String(io.hrtime());
        if (cut.record.id) {
          const heal = startFault('heal', ['fault-heal', cut.record.id]);
          await bounded(heal.done, pauseExpiryLimits.heal_wait_s * 1000);
        }
      }
      if (evidence.request?.attempted) {
        evidence.request.clear = await collect(() => io.guest(target, 'sleep-clear', evidence.execution,
          evidence.request.body.nonce));
      }
      if (evidence.binding?.bound) await readVm('healed');
      if (evidence.execution && evidence.records.before) {
        const after = await readRecords();
        evidence.records.after = after;
      }
      if (!evidence.interrupted) {
        for (const slot of guests) {
          const unit = await collect(() => io.deploy(slot, 'host-loss-units'));
          evidence.identities.after[slot.guest] = unit.error ? unit : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
        }
        for (const slot of voters) evidence.receipts[slot.guest] = await collect(() => io.deploy(slot, 'proof4-receipts', workload, since[slot.guest]));
        // Second anchors after every read, so collected events lie inside them.
        for (const slot of calibrated) {
          if (!evidence.clocks[slot.guest]?.before) continue;
          try { evidence.clocks[slot.guest].after = await calibrate(slot); }
          catch (error) { evidence.clocks[slot.guest].error = error.message; }
        }
      }
    }
  } finally {
    if (children.length) await bounded(Promise.all(children), pauseExpiryLimits.child_margin_s * 1000);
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

// The supervisor's records as last read: after the heal, else the last round.
const finalRecords = evidence => [evidence.records?.after, evidence.records?.latest]
  .find(read => read && !read.error_call && Array.isArray(read.sleep)) ?? null;

// The lab sleep records the request explains: those with its nonce, and a
// refusal or failure that names none.
function sleepRecords(evidence, boot) {
  const nonce = evidence.request?.body?.nonce;
  const rows = (finalRecords(evidence)?.sleep ?? []).filter(entry => entry.boot === boot || entry.boot === null);
  return {
    ours: rows.filter(entry => entry.nonce === nonce),
    anonymous: rows.filter(entry => entry.nonce === null),
    foreign: rows.filter(entry => entry.nonce !== null && entry.nonce !== nonce),
  };
}

// The request existed if the helper confirmed it or the clear removed it.
// The supervisor never removes it, so an absent request after a failed
// create was never there.
const requestExisted = evidence => evidence.request?.created === true || evidence.request?.clear?.outcome === 'removed';

// The cut is cleaned up when lab confirms recovery. The request is cleaned
// up when the helper removed it or confirmed it absent. The supervisor's
// sleep is settled when it woke (every failure after an accepted request
// but `empty_before_due` wakes it at once, and that one at the planned
// wake), refused the request outright, or no request ever existed. A wake
// that left the VM running (`failed` with `resumed`), a pause or failure
// without a wake, a request without any record, or a request left behind is
// unconfirmed. Removing the request after the supervisor read it changes
// nothing: it reads one request per execution and never removes it.
export function pauseExpiryCleanup(evidence) {
  const result = { cut: 'none', request: 'none', sleep: 'none' };
  const { cut } = evidence.faults ?? {};
  if (cut) result.cut = cut.exit_code === 0 && cut.run_log?.status === '0' ? 'confirmed' : 'unconfirmed';
  if (evidence.request?.attempted) {
    const clear = evidence.request.clear;
    result.request = !clear || clear.error ? 'unconfirmed'
      : ['removed', 'absent'].includes(clear.outcome) && clear.present_after === false ? clear.outcome
        : clear.outcome === 'foreign' ? 'foreign' : 'unconfirmed';
    if (requestExisted(evidence)) {
      const boot = evidence.guests?.find(slot => slot.guest === evidence.target)?.boot_id;
      const { ours, anonymous } = sleepRecords(evidence, boot);
      const rows = [...ours, ...anonymous];
      const has = (event, reason) => rows.some(entry => entry.event === event && (reason === undefined || entry.reason === reason));
      if (!finalRecords(evidence)) result.sleep = 'unread';
      else if (has('failed', 'resumed')) result.sleep = 'resumed';
      else if (has('woke')) result.sleep = 'woke';
      else if (has('paused')) result.sleep = 'paused_unwoken';
      else if (has('failed')) result.sleep = 'failed';
      else if (has('refused')) result.sleep = 'refused';
      else result.sleep = 'unreported';
    }
  }
  result.status = ['none', 'confirmed'].includes(result.cut) && ['none', 'removed', 'absent'].includes(result.request) &&
    ['none', 'woke', 'refused'].includes(result.sleep) ? 'confirmed' : 'unconfirmed';
  return result;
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
  const halt = BigInt(pauseExpiryLimits.halt_bound_ns);
  const wakeAfter = BigInt(pauseExpiryLimits.wake_after_ns);

  // The cut, on the Mac's timeline.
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

  // The request: written after the cut, naming the launch permit and the
  // deadline the supervisor armed, for the bound QEMU.
  const request = evidence.request;
  const body = request?.body;
  const written = request?.created === true ? request.result : null;
  // The armed due the watchdog enforces, and the grant deadline the
  // placement records carry for the same arm.
  const deadline = big(body?.not_after_ns ?? null);
  const grant = big(request?.grant_deadline_ns ?? null);
  const pid = request?.qemu?.pid;
  const start = request?.qemu?.start_ticks;
  if (evidence.binding?.bound !== true) missing.push('The protected execution\'s QEMU was not bound before the request.');
  if (!written || deadline === null || body.execution !== execution || body.boot !== target.boot_id || !uuidV4.test(body.nonce ?? '')) {
    missing.push('The sleep request was not confirmed written for the protected execution.');
  } else if (cutWindow && big(request.mac_sent_ns) !== null && BigInt(request.mac_sent_ns) <= cutWindow.from) {
    missing.push('The sleep request was not sent after the cut was confirmed.');
  }
  const requested = big(written?.sampled_boottime_ns ?? null);

  // The supervisor's records: launch permit, deadline, stop and sleep.
  const records = finalRecords(evidence);
  if (!records || records.boot !== target.boot_id) missing.push('No supervisor records read from the target after the rehearsal.');
  const launches = (records?.launches ?? []).filter(entry => entry.boot === target.boot_id);
  if (body && !(launches.length === 1 && launches[0].permit === body.permit)) {
    missing.push('The request\'s permit is not the execution\'s only launch permit.');
  }
  // No new arm after the request: the same last placement deadline and
  // armed due, and neither count moved, so neither a renewal nor a relaunch
  // reached the supervisor.
  const lastPlaced = lastOf(records?.deadlines, target.boot_id);
  const lastArmed = lastOf(records?.armed, target.boot_id);
  if (records && deadline !== null && (grant === null || big(lastPlaced?.deadline_ns) !== grant ||
      big(lastArmed?.deadline_ns) !== deadline || records.deadline_count !== request.deadline_count ||
      records.armed_count !== request.armed_count)) {
    missing.push('The supervisor applied another deadline after the request; renewal got through.');
  }

  const { ours, anonymous, foreign } = records ? sleepRecords(evidence, target.boot_id) : { ours: [], anonymous: [], foreign: [] };
  for (const entry of [...ours, ...anonymous].filter(item => ['refused', 'failed'].includes(item.event))) {
    missing.push(`The supervisor reported the lab sleep ${entry.event}${entry.reason ? `: ${entry.reason}` : ''}.`);
  }
  if (foreign.length) missing.push('A lab sleep record names another nonce for this execution.');
  const sequence = ours.map(entry => entry.event);
  if (sequence.join() !== 'paused,empty,woke') {
    missing.push(`The lab sleep records were ${sequence.join(' → ') || 'none'}, not paused → empty → woke.`);
  }
  // Each event's time, also when the sequence is wrong, so the VM reads can
  // still be placed against a wake that came without an empty scope.
  const at = {};
  for (const entry of body ? ours.filter(item => ['paused', 'empty', 'woke'].includes(item.event)) : []) {
    if (entry.execution !== execution || entry.permit !== body.permit || entry.boot !== target.boot_id ||
        entry.deadline_ns !== body.not_after_ns || big(entry.boot_ns) === null) {
      missing.push(`The ${entry.event} record does not name the request's execution, permit, boot and deadline.`);
    } else {
      at[entry.event] ??= BigInt(entry.boot_ns);
    }
  }
  if (at.paused !== undefined && deadline !== null) {
    if (requested === null || at.paused < requested) missing.push('The pause is not shown after the request was written.');
    if (at.paused + quantum >= deadline) missing.push('The pause is not shown before the supervisor deadline.');
  }
  // A paused supervisor gets no tick and refuses renewal, so no placement
  // deadline or armed record may fall between its pause and its wake.
  const pausedRow = ours.find(entry => entry.event === 'paused');
  const wokeRow = ours.find(entry => entry.event === 'woke');
  if (Number.isSafeInteger(pausedRow?.seq)) {
    const end = Number.isSafeInteger(wokeRow?.seq) ? wokeRow.seq : Infinity;
    const fresh = [...(records?.deadlines ?? []), ...(records?.armed ?? [])]
      .some(entry => Number.isSafeInteger(entry.seq) && entry.seq > pausedRow.seq && entry.seq < end);
    if (fresh) failures.push('The supervisor armed a new deadline while paused.');
  }
  if (at.empty !== undefined && deadline !== null) {
    if (at.empty < deadline) missing.push('The scope emptied before the deadline, so it is not shown to be the deadline halt.');
    else if (at.empty - deadline > halt) missing.push('The empty scope was confirmed later than 2.2 s after the deadline.');
  }
  if (at.woke !== undefined && deadline !== null) {
    if (at.woke < deadline + wakeAfter || at.woke - deadline - wakeAfter > BigInt(pauseExpiryLimits.wake_bound_ns) ||
        (at.empty !== undefined && at.woke <= at.empty)) {
      missing.push('The wake is not shown ten seconds after the deadline and after the empty scope.');
    }
  }

  // The placement stop: one, unrequested, under the same arm (its
  // deadline_ns is the grant deadline). A sleeping run loop reads an
  // unchanged report, so the stop is usually written just after the wake;
  // the `empty` record above, not the stop, bounds the halt. It may not
  // precede the deadline or the empty scope, nor trail the wake.
  const stops = (records?.stops ?? []).filter(entry => entry.boot === target.boot_id);
  const stop = stops.length === 1 && stops[0].permit === body?.permit ? stops[0] : null;
  const stopped = big(stop?.stopped_ns ?? null);
  if (!stop) missing.push('The target supervisor recorded no single stop of the protected execution.');
  else if (deadline !== null) {
    if (stop.cause !== 'unrequested' || grant === null || big(stop.deadline_ns) !== grant) {
      missing.push('The stop is not recorded as the supervisor\'s own halt under the requested arm.');
    }
    const latest = (at.woke ?? deadline + wakeAfter) + BigInt(pauseExpiryLimits.wake_bound_ns);
    if (stopped < deadline || (at.empty !== undefined && stopped < at.empty)) {
      missing.push('The stop preceded the deadline or the empty scope, so it is not shown to be the deadline halt.');
    } else if (stopped > latest) {
      missing.push('The stop was recorded later than 5 s after the wake.');
    }
  }

  // The VM reads after the request, on the target's clock. Only a QEMU
  // counts as the VM: a helper process left in the scope is not a
  // replacement, but it leaves the scope not shown empty.
  // Without a confirmed request there is no observed QEMU to compare.
  const reads = written ? (evidence.vm ?? []).filter(entry => ['round', 'healed'].includes(entry.stage)) : [];
  const usable = reads.filter(entry => !entry.error_call && entry.boot === target.boot_id && Array.isArray(entry.qemu) &&
    big(entry.sampled_boottime_ns) !== null);
  const observed = q => q.pid === pid && q.start_ticks === start;
  const wakeAt = at.woke ?? null;
  let whilePaused = 0;
  let emptyAfter = 0;
  let afterWake = 0;
  let helperOnly = false;
  for (const entry of usable) {
    const t = BigInt(entry.sampled_boottime_ns);
    const when = entry.stage === 'healed' ? 'after the heal' : wakeAt !== null && t >= wakeAt ? 'after the wake'
      : deadline !== null && t > deadline + halt ? 'after the deadline' : 'before the deadline';
    const other = entry.qemu.find(q => !observed(q));
    if (other) failures.push(`A QEMU other than the observed one (PID ${other.pid}) was in the execution scope ${when}.`);
    const same = entry.qemu.some(observed);
    if (same && deadline !== null && t > deadline + halt) failures.push(`The observed QEMU was still in the execution scope ${when}.`);
    if (at.paused !== undefined && deadline !== null && t > at.paused && t < deadline) {
      if (same && entry.qemu.length === 1 && entry.scope?.populated === true) whilePaused++;
      else missing.push('A read while paused did not show the observed QEMU in the populated scope.');
    }
    if (deadline !== null && t > deadline + halt && !entry.qemu.length) {
      if (entry.scope?.populated === true) helperOnly = true;
      else {
        emptyAfter++;
        if (when !== 'after the deadline') afterWake++;
      }
    }
  }
  if (helperOnly) missing.push('A non-QEMU process stayed in the execution scope after the deadline, so the scope is not shown empty.');
  if (written && at.paused !== undefined && !whilePaused) missing.push('The same QEMU was not shown in the scope while paused.');
  if (written && deadline !== null && !emptyAfter) missing.push('The execution scope was not observed empty after the deadline.');
  if (written && wakeAt !== null && !afterWake) missing.push('The execution scope was not observed empty after the wake.');
  const healed = (evidence.vm ?? []).findLast(entry => entry.stage === 'healed');
  if (!healed || healed.error_call || healed.boot !== target.boot_id || !Array.isArray(healed.qemu)) missing.push('No VM read after the heal.');
  else if (healed.qemu.length === 0 && healed.scope?.populated === true) {
    missing.push('A non-QEMU process stayed in the execution scope after the heal.');
  }

  // Mesh read-back: the last deadline installed on this boot. A deadline that
  // moved after the cut was confirmed means renewal got through.
  const meshReads = (evidence.mesh ?? []).filter(entry => !entry.error_call && entry.boot === target.boot_id);
  const meshDeadlines = meshReads.map(entry => meshDeadline(entry, target.boot_id)).filter(value => value !== null);
  const meshAt = meshDeadlines.length ? maxOf(meshDeadlines) : null;
  if (meshAt === null) missing.push('No mesh kernel deadline read back from the target.');
  const atCut = meshReads.filter(entry => entry.stage !== 'before').map(entry => meshDeadline(entry, target.boot_id))
    .filter(value => value !== null);
  if (atCut.length > 1 && maxOf(atCut) !== atCut[0]) missing.push('The mesh deadline moved during the cut; mesh renewal got through.');
  if (!meshReads.some(entry => entry.stage !== 'before' && entry.gate === 'expired') &&
      !rounds.some(round => round.status?.mesh_gate === 'expired')) {
    notes.push('Neither the mesh report nor the daemon status showed the gate expired.');
  }

  // Pings: after expiry and after the wake, in both directions, inside the
  // cut, with the direct data path up and every voter cut off.
  const placed = (slot, entry) => {
    const started = big(entry.started_boottime_ns);
    const finished = big(entry.finished_boottime_ns);
    if (entry.boot !== slot.boot_id || started === null || finished === null) return null;
    const from = map(slot, String(started));
    const to = map(slot, String(finished + quantum));
    return from && to ? { started, finished, from: BigInt(from.earliest_ns), to: BigInt(to.latest_ns) } : null;
  };
  const meshMac = meshAt !== null ? map(target, String(meshAt)) : null;
  const wakeMac = wakeAt !== null ? map(target, String(wakeAt)) : null;
  for (const stage of ['expired', 'woke']) {
    const set = (evidence.pings ?? []).filter(entry => entry.stage === stage);
    const pick = (from, kind, to) => set.find(entry => entry.from === from.guest && entry.kind === kind && entry.to === to.guest);
    const when = stage === 'expired' ? 'after expiry' : 'after the wake';
    const inCut = span => cutWindow && span && span.from > cutWindow.from && span.to < cutWindow.end;
    for (const [from, to] of [[target, peer], [peer, target]]) {
      const entry = pick(from, 'overlay', to);
      const span = entry && !entry.error_call ? placed(from, entry) : null;
      if (!entry || entry.error_call || !span) {
        missing.push(entry?.received > 0 ? `A mesh ping ${from.guest} to ${to.guest} succeeded at a time the clocks cannot place ${when}.`
          : `No placed mesh ping ${from.guest} to ${to.guest} ${when}.`);
        continue;
      }
      let after;
      if (from === target) after = meshAt !== null && span.started >= meshAt && (stage !== 'woke' || (wakeAt !== null && span.started >= wakeAt));
      else after = meshMac && span.from > BigInt(meshMac.latest_ns) && (stage !== 'woke' || (wakeMac && span.from > BigInt(wakeMac.latest_ns)));
      if (entry.received > 0) {
        if (after && inCut(span)) failures.push(`A mesh ping ${from.guest} to ${to.guest} succeeded ${when}.`);
        else missing.push(`A mesh ping ${from.guest} to ${to.guest} succeeded at a time the clocks cannot place ${when}.`);
      } else if (!after) {
        missing.push(`The failed mesh ping ${from.guest} to ${to.guest} is not shown ${when}.`);
      } else if (!inCut(span)) {
        missing.push(`The failed mesh ping ${from.guest} to ${to.guest} is not shown inside the cut.`);
      }
    }
    const data = pick(target, 'underlay', peer);
    const dataAt = data && !data.error_call ? placed(target, data) : null;
    if (!(data?.received > 0 && inCut(dataAt))) missing.push(`The direct data path to ${peer.guest} is not shown available ${when}.`);
    for (const voter of voters) {
      const control = pick(target, 'underlay', voter);
      const controlAt = control && !control.error_call ? placed(target, control) : null;
      if (!(control && control.received === 0 && !control.error_call && inCut(controlAt))) {
        missing.push(`The control path to ${voter.guest} is not shown cut ${when}.`);
      }
    }
  }

  // No renewal of the original execution arrived while the cut held.
  for (const slot of voters) {
    const received = evidence.receipts?.[slot.guest];
    if (!Array.isArray(received)) { missing.push(`${slot.guest}: no heartbeat receipts.`); continue; }
    for (const entry of received) {
      if (entry.executionId !== execution || entry.outcome !== 'granted' || entry.received?.boot_id !== slot.boot_id) continue;
      const when = map(slot, entry.received.boot_ns);
      if (cutWindow && when && BigInt(when.earliest_ns) > cutWindow.from && BigInt(when.latest_ns) < cutWindow.end) {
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
  if (!['removed', 'absent'].includes(cleanup.request)) missing.push('The sleep request was not confirmed removed.');

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  const raw = value => (value === null || value === undefined ? null : String(value));
  return {
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes,
    sleep_sequence: sequence,
    target_boot_clock_ns: { request_written: raw(requested), paused: raw(at.paused), supervisor_deadline: raw(deadline),
      grant_deadline: raw(grant), empty: raw(at.empty), woke: raw(at.woke), stop: raw(stopped), mesh_deadline: raw(meshAt),
      empty_after_deadline: at.empty !== undefined && deadline !== null ? String(at.empty - deadline) : null },
    cut_mac_ns: cutWindow && { from: String(cutWindow.from), end: String(cutWindow.end) },
    claim: verdict === 'passed' ? pauseExpiryClaim.proves : [],
    does_not_prove: pauseExpiryClaim.does_not_prove,
  };
}

// Remove a request that a killed run left behind, by its nonce only.
export async function clearPauseExpiryRequest(receipt, { target, clear }, io) {
  const slot = receiptGuests(receipt).find(entry => entry.guest === target && entry.role === 'host');
  requirePause(slot, 'The target must be cvl-lab-h1 or h2.');
  return io.guest(slot, 'sleep-clear', clear.execution, clear.nonce);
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
  if (options.clear) {
    labSlotsReady(listing.stdout, [options.target]);
    const result = await clearPauseExpiryRequest(receipt, options, defaultIo(receipt));
    console.log(JSON.stringify({ label, target: options.target, clear: result }));
    return ['removed', 'absent'].includes(result.outcome) && result.present_after === false ? 0 : 1;
  }
  const plan = pauseExpiryPlan(receipt, { ...options, receiptPath: realpathSync(options.receiptPath) });
  labSlotsReady(listing.stdout, plan.guests.map(slot => slot.guest));
  const evidence = await runPauseExpiry(plan, defaultIo(receipt), options.output);
  const { verdict, failures, missing, sleep_sequence: sequence, target_boot_clock_ns: timeline } = evidence.result;
  console.log(JSON.stringify({ label, target: plan.target.guest, status: evidence.status, cleanup: evidence.cleanup,
    sleep_sequence: sequence, failures, missing, timeline, evidence: join(options.output, 'pause-expiry.json') }));
  if (!['none', 'removed', 'absent'].includes(evidence.cleanup.request)) {
    console.error(`lab pause-expiry: the sleep request may remain in ${plan.target.guest}; remove it with --clear-request=` +
      `${evidence.execution},${evidence.request.body.nonce} --receipt=... --target=${plan.target.guest}. See tools/lab/cluster.md.`);
  }
  if (['resumed', 'paused_unwoken', 'failed', 'unreported', 'unread'].includes(evidence.cleanup.sleep)) {
    console.error(`lab pause-expiry: the supervisor's lab sleep did not end in a wake (${evidence.cleanup.sleep}); check ` +
      `the protected VM in ${plan.target.guest}. See tools/lab/cluster.md.`);
  }
  if (evidence.cleanup.status === 'unconfirmed') {
    console.error('lab pause-expiry: the lab did not confirm cleanup; check the fault evidence logs and the guest.');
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
