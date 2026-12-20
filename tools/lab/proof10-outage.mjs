// Phase 1 item 10, unplanned outage arm, as a managed guest rehearsal (D106).
// On the one-voter phase1 lab with ordinary renewal, protected host failover
// and production timing (no lab loss timing and no profile), lab fault
// freezes the sole control daemon past the protected VM's last ordinary
// lease. The runner shows from the target supervisor and the execution scope
// that the VM stopped at its own deadline while control was absent, then
// waits for the same workload to start again once control returns, with no
// overlap. The deadline is the one the watchdog enforces, from the
// supervisor's lab-only `armed` record: the placement `deadline` and `stop`
// records name the grant deadline, sent plus duration, which is later by the
// host's clock-loss allowance and timer rounding, so a halt on time is
// confirmed before it. Guests are read only through read-only verbs. The planned
// maintenance arm and the crash before activation are separate runs. See
// tools/lab/cluster.md#prove-an-unplanned-control-outage-proof-10.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, constants, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { read, transfer } from './phase1-transfer.mjs';

export const proof10OutageLimits = Object.freeze({
  lease_s: 90, halt_bound_ns: 2_200_000_000, pause_min_s: 120, pause_max_s: 300, pause_default_s: 180,
  resume_min_s: 60, resume_max_s: 900, resume_default_s: 300, round_s: 3, settle_s: 6, ready_s: 60,
  child_margin_s: 30,
});
export const proof10OutageExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-one-voter-outage';
const scope = 'D106 Linux rehearsal on one Mac: one control voter and two VM hosts in nested-KVM guests. ' +
  'The outage is a systemd freeze of the sole control daemon inside its guest.';
export const proof10OutageClaim = Object.freeze({
  proves: [
    'With the sole control voter\'s daemon frozen past the last ordinary lease, the protected VM\'s own supervisor ' +
      'confirmed it stopped no earlier than the deadline its watchdog had armed and within the 2.2 s halt bound ' +
      'after it, while control was still absent. The execution scope was observed empty independently before ' +
      'control returned, never before that deadline, and was never seen populated after the halt bound.',
    'Nothing else started while control was absent, and no loss was recorded.',
    'After control returned, the same workload started again as one new execution whose first authority request ' +
      'came after the original\'s confirmed stop, and it renewed.',
  ],
  does_not_prove: [
    'The planned maintenance arm of item 10, or a crash before the maintenance lease is committed or acknowledged.',
    'A control node that powers off, crashes or restarts. A freeze keeps the daemon\'s memory, Raft store and guest ' +
      'running, so it returns without recovery.',
    'Any stated restart time. The run reports the elapsed times and holds them to no bound.',
    'The last guest instruction. The stop time is when the supervisor confirmed the scope empty, so the halt came ' +
      'no later; the armed deadline is read from a record that only a lab build writes.',
    'Real machines, real clocks or a home network (D106).',
  ],
});
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const slots = ['cvl-lab-c1', 'cvl-lab-h1', 'cvl-lab-h2'];
const endpoints = ['198.18.124.1', '198.18.124.5', '198.18.124.6'];
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;

function requireOutage(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['receipt', 'workload', 'target', 'witness', 'pause-s', 'resume-s'];

export function parseProof10OutageArgs(argv) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    requireOutage(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  requireOutage(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of options.slice(0, 4)) requireOutage(flags[name], `--${name} is required.`);
  const count = name => {
    if (!Object.hasOwn(flags, name)) return undefined;
    requireOutage(/^[1-9][0-9]{0,3}$/.test(flags[name]), `--${name} takes whole seconds.`);
    return Number(flags[name]);
  };
  return { receiptPath: flags.receipt, workload: flags.workload, target: flags.target, witness: flags.witness,
    pauseS: count('pause-s'), resumeS: count('resume-s'), output: positional[0] };
}

const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh?.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;
const revisionRecord = value => Number.isSafeInteger(value?.term) && Number.isSafeInteger(value.index) &&
  typeof value.leader === 'string' && uuid.test(value.leader);
const sameRevision = (a, b) => revisionRecord(a) && revisionRecord(b) && a.term === b.term && a.index === b.index &&
  a.leader === b.leader;

// The deployment must be the one-voter topology with ordinary protected
// execution and production timing: no lab loss timing, no lab profile and no
// lab Raft cuts.
export function proof10OutagePlan(receipt, { workload, target, witness, pauseS, resumeS, receiptPath }) {
  requireOutage(receipt?.voters === 1, 'Proof 10 needs a deployed receipt that records one voter (--voters=1).');
  requireOutage(receipt.status === 'deployed' && /^[a-f0-9]{64}$/.test(receipt.build_sha256 ?? '') &&
    /^[a-f0-9]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < 1 ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/.test(slot.management_ipv4 ?? '') &&
      slot.mesh?.endpoint === endpoints[i] && meshRecord(slot.mesh) &&
      (i < 1 ? Number.isSafeInteger(slot.raft_port) && slot.raft_port > 0 && slot.raft_port <= 65535
        : slot.raft_port === null)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed receipt with exactly cvl-lab-c1, h1 and h2.');
  const guests = receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint, placement: slot.placement,
  }));
  const [control, ...hosts] = guests;
  const set = receipt.roster?.membership?.voterSets;
  requireOutage(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === 1 &&
    set[0][0] === control.node_id, 'The receipt roster is not exactly the one voter on cvl-lab-c1.');
  requireOutage(receipt.raft_leader?.status === 'known' && receipt.raft_leader.nodeId === control.node_id &&
    Number.isSafeInteger(receipt.raft_leader.term), 'The receipt does not name cvl-lab-c1 as the leader.');
  const flags = receipt.bootstrap_options;
  requireOutage(flags?.ordinaryRenewal === true && flags.protectedHostFailover === true,
    'Proof 10 needs a deployment with --ordinary-renewal and --protected-host-failover.');
  requireOutage(flags.labLossTiming === false,
    'Proof 10 uses production timing: deploy without --lab-loss-timing.');
  requireOutage(receipt.lab_controls?.raftCuts === false && receipt.lab_controls.lossTimingProfile === false,
    'Proof 10 uses production timing: the receipt must record no lab Raft cuts and no lab loss profile.');
  const pins = receipt.renewal_pins;
  requireOutage(revisionRecord(pins?.revision) && Array.isArray(pins.voters) && pins.voters.length === 1 &&
    pins.voters[0].guest === control.guest && pins.voters[0].node_id === control.node_id &&
    pins.voters[0].membership_changed === false && sameRevision(pins.voters[0].revision, pins.revision),
  'The receipt must record the voter\'s settled renewal roster pin.');
  requireOutage(hosts.every(slot => slot.placement?.roster_loaded === true),
    'Both hosts must have loaded VM placement, so the workload can start again on either.');
  const host = hosts.find(slot => slot.guest === target);
  requireOutage(host, 'The target must be cvl-lab-h1 or cvl-lab-h2.');
  const observer = hosts.find(slot => slot.guest === witness);
  requireOutage(observer, 'The witness must be cvl-lab-h1 or cvl-lab-h2, a guest of this deployment other than c1.');
  requireOutage(typeof workload === 'string' && uuid.test(workload), 'Expected the replica reservation UUID from workloadId.');
  pauseS ??= proof10OutageLimits.pause_default_s;
  requireOutage(Number.isSafeInteger(pauseS) && pauseS >= proof10OutageLimits.pause_min_s &&
    pauseS <= proof10OutageLimits.pause_max_s,
  `--pause-s is ${proof10OutageLimits.pause_min_s} to ${proof10OutageLimits.pause_max_s} seconds.`);
  resumeS ??= proof10OutageLimits.resume_default_s;
  requireOutage(Number.isSafeInteger(resumeS) && resumeS >= proof10OutageLimits.resume_min_s &&
    resumeS <= proof10OutageLimits.resume_max_s,
  `--resume-s is ${proof10OutageLimits.resume_min_s} to ${proof10OutageLimits.resume_max_s} seconds.`);
  requireOutage(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  return {
    guests, control, hosts, target: host, other: hosts.find(slot => slot !== host), witness: observer, workload,
    pauseS, resumeS, receiptPath, rosterRevision: pins.revision,
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id },
  };
}

// The guest verbs are read-only helpers: phase1-deploy-guest for identity,
// status, units and clocks; drain-move-guest for host scopes, supervisor
// placement records, receipts, permits and conditions; proof10-outage-guest
// for the supervisor's lab sleep records, which carry the armed deadline. The
// only fault is lab fault daemon-pause on c1, which thaws itself.
export function defaultIo(receipt) {
  const pin = receipt.build_sha256;
  return {
    sleepRecords: (slot, execution, since) => transfer(slot.guest, 'proof10-outage-guest',
      [pin, slot.guest, slot.endpoint, 'sleep-records', execution, since], [], 30_000, 4 << 20),
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [pin, slot.guest, slot.endpoint, operation, ...args], [], operation === 'inspect' ? 30_000 : 10_000, 4 << 20),
    guest: (slot, operation, ...args) => transfer(slot.guest, 'drain-move-guest',
      [pin, slot.guest, slot.management_ipv4, receipt.installation_id, slot.node_id, operation, ...args], [],
      ['supervisor', 'receipts', 'permits', 'conditions'].includes(operation) ? 30_000 : 20_000, 4 << 20),
    lab(args, base) {
      const out = openSync(base + '.stdout', 'wx', 0o600);
      const err = openSync(base + '.stderr', 'wx', 0o600);
      try {
        // The managed deployment's daemon, whatever the operator's shell holds.
        const child = spawn(labPath, args, { stdio: ['ignore', out, err], env: { ...process.env,
          CANAVERAL_LAB_FAULT_DAEMON_UNIT: 'canaveral-core.service',
          CANAVERAL_LAB_FAULT_DAEMON_BINARY: '/usr/lib/canaveral-core/canaverald' } });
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

// Only these status fields leave the runner's memory for the evidence file.
const statusRecord = state => ({
  boot_id: state?.boot_id ?? null, service_state: state?.service_state ?? null,
  raftLeader: state?.raftLeader ?? null, renewalRosterPin: state?.renewalRosterPin ?? null,
  bootstrapOptions: state?.bootstrapOptions ?? null, lossTiming: state?.lossTiming ?? null,
  lossPins: state?.lossPins ?? null,
});

// Why the voter's status differs from the planned production deployment, or
// null when it matches.
export function controlDeviation(state, plan) {
  if (state?.boot_id !== plan.control.boot_id || state.service_state !== 'active') return 'boot or service differs';
  const leader = state.raftLeader;
  if (leader?.status !== 'known' || leader.nodeId !== plan.control.node_id) return 'c1 is not the known leader';
  const flags = state.bootstrapOptions;
  if (flags?.ordinaryRenewal !== true || flags.protectedHostFailover !== true || flags.labLossTiming !== false) {
    return 'bootstrap options differ from ordinary renewal and failover with production timing';
  }
  if (state.lossTiming?.status !== 'absent') return 'a loss timing profile is applied or unreported';
  const pin = state.renewalRosterPin;
  if (pin?.membershipChanged !== false || !sameRevision(pin.revision, plan.rosterRevision)) {
    return 'the renewal roster pin differs from the deployed revision';
  }
  if (state.lossPins?.status !== 'none') return 'an unresolved loss pin is held or unreported';
  return null;
}

// What a status read reports against the plan, ignoring fields it does not
// report: another boot or leader, other options, an applied profile, another
// pin or a held loss pin. Null when nothing contradicts it.
export function controlContradiction(state, plan) {
  if (state?.boot_id != null && state.boot_id !== plan.control.boot_id) return 'boot changed';
  const leader = state?.raftLeader;
  if (leader?.status === 'known' && leader.nodeId !== plan.control.node_id) return 'another node leads';
  const flags = state?.bootstrapOptions;
  if (flags && (flags.ordinaryRenewal !== true || flags.protectedHostFailover !== true || flags.labLossTiming !== false)) {
    return 'bootstrap options changed';
  }
  if (state?.lossTiming && state.lossTiming.status !== 'absent') return 'a loss timing profile is applied';
  const pin = state?.renewalRosterPin;
  if (pin && (pin.membershipChanged !== false || !sameRevision(pin.revision, plan.rosterRevision))) {
    return 'the renewal roster pin changed';
  }
  if (state?.lossPins && state.lossPins.status !== 'none') return 'a loss pin is held';
  return null;
}

// A host read's view of one execution's scope: true, false, or null when the
// read failed or came from another boot. An absent scope is empty.
export function scopeState(read, slot, execution) {
  if (!read || read.error || !Array.isArray(read.scopes) || read.before?.boot !== slot.boot_id ||
      read.after?.boot !== slot.boot_id) return null;
  return read.scopes.some(row => row.execution === execution && row.populated === true);
}
const populatedScopes = read => (Array.isArray(read?.scopes) ? read.scopes : [])
  .filter(row => row.populated === true && uuid.test(row.execution ?? '')).map(row => row.execution);

// One execution's lab sleep records on a host's boot: its `armed` records in
// announcement order and any record of a rehearsal acting on it. Null when the
// read failed, came from another boot, dropped malformed records or was truncated.
export function sleepRecords(read, slot, execution) {
  if (!read || read.error || read.boot !== slot.boot_id || !Array.isArray(read.records) ||
      read.rejected !== 0 || read.truncated !== false) {
    return null;
  }
  const own = read.records.filter(row => row.execution === execution && row.boot === slot.boot_id);
  const armed = own.filter(row => row.event === 'armed' && ns.test(row.deadline_ns ?? '') && ns.test(row.boot_ns ?? ''))
    .sort((a, b) => (BigInt(a.boot_ns) < BigInt(b.boot_ns) ? -1 : BigInt(a.boot_ns) > BigInt(b.boot_ns) ? 1 : 0));
  return { armed, acted: own.filter(row => row.event !== 'armed') };
}

// The installed configuration of every managed guest names no lab control.
const productionLab = settings => settings?.lab_raft_cuts === false && settings.lab_loss_timing_profile === false &&
  Object.keys(settings).length === 2;

export async function runProof10Outage(plan, io, output) {
  const { guests, control, hosts, target, other, witness, workload } = plan;
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, claim: proof10OutageClaim, run_id: io.id(), revision: plan.receipt.commit,
    build_sha256: plan.receipt.build_sha256, installation_id: plan.receipt.installation_id,
    receipt_path: plan.receiptPath, workload, control: control.guest, target: target.guest, other: other.guest,
    witness: witness.guest, pause_s: plan.pauseS, resume_s: plan.resumeS, roster_revision: plan.rosterRevision,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, statuses: { before: {} }, baseline: {}, faults: {}, outage_rounds: [],
    resume_rounds: [], receipts: null, permits: null, supervisor: {}, sleep: null, conditions: {}, clocks: {}, errors: [],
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
  const settledValue = result => (result.error ? { error: result.error } : result.value);
  const calibrate = async slot => {
    const { discipline } = await io.deploy(slot, 'proof4-clock');
    const capture = phase1ClockCapture(slot.boot_id, discipline, io.hrtime);
    for (;;) {
      let pending;
      capture.request(() => { pending = io.deploy(slot, 'proof4-clock'); });
      const sample = await pending;
      requireOutage(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const since = {};
  const startFault = (key, args) => {
    const record = { command: ['tools/lab/lab', ...args], mac_spawned_ns: String(io.hrtime()), utc_spawned: io.utc() };
    evidence.faults[key] = record;
    const done = io.lab(args, join(output, key)).done.then(result => result, error => ({ code: null, error: error.message }))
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
  // Ends the bound's timer with the wait, so it cannot hold the process open.
  const within = async (done, ms) => {
    const settled = new AbortController();
    try { await Promise.race([done, io.sleep(ms, settled.signal)]); }
    finally { settled.abort(); }
  };

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  let pause;
  try {
    // Owned, active deployment: each guest's lab owner stamp names this build
    // and address, and its identity is the receipt's installation and node.
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => requireOutage(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    // Production timing in each guest's installed configuration, not only the receipt.
    inspected.forEach((row, i) => requireOutage(productionLab(row.lab_settings),
      `${guests[i].guest}: the installed configuration names lab Raft cuts or a lab loss timing profile.`));
    evidence.lab_settings = Object.fromEntries(guests.map((slot, i) => [slot.guest, inspected[i].lab_settings]));
    const states = await Promise.all(guests.map(slot => io.deploy(slot, 'status')));
    const units = await Promise.all(guests.map(slot => io.deploy(slot, 'host-loss-units')));
    guests.forEach((slot, i) => {
      requireOutage(states[i]?.boot_id === slot.boot_id && states[i].service_state === 'active' &&
        units[i]?.boot_id === slot.boot_id && units[i].core?.active === 'active' && invocation.test(units[i].core.invocation ?? '') &&
        (slot.role !== 'host' || (units[i].supervisor?.active === 'active' && invocation.test(units[i].supervisor.invocation ?? ''))) &&
        ns.test(units[i].realtime_ns ?? ''), `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.statuses.before[slot.guest] = statusRecord(states[i]);
      evidence.identities.before[slot.guest] = { boot_id: units[i].boot_id, realtime_ns: units[i].realtime_ns,
        core: units[i].core, supervisor: units[i].supervisor };
      since[slot.guest] = sinceOf(units[i].realtime_ns);
    });
    const deviation = controlDeviation(states[0], plan);
    requireOutage(!deviation, `cvl-lab-c1: ${deviation}.`);
    requireOutage(units[0].core.freezer === 'running', 'The control daemon unit is not running unfrozen.');

    // Exactly one live execution of this workload, granted to the target.
    const rows = await io.guest(control, 'receipts', workload, since[control.guest]);
    requireOutage(Array.isArray(rows), 'The voter returned no heartbeat receipts.');
    const grant = rows.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      row.sender?.nodeId === target.node_id && row.hostBootId === target.boot_id && uuid.test(row.executionId ?? ''));
    requireOutage(grant, 'The voter has no renewal grant for this workload from the target host.');
    requireOutage(!rows.some(row => row.outcome === 'granted' &&
      (row.executionId !== grant.executionId || row.sender?.nodeId !== target.node_id)),
    'Another execution or host holds a recent grant for this workload, so the target is ambiguous.');
    evidence.execution = grant.executionId;
    const supervised = await io.guest(target, 'supervisor', since[target.guest]);
    requireOutage(Array.isArray(supervised) && supervised.some(row => row.execution === grant.executionId &&
      row.boot === target.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !supervised.some(row => row.execution === grant.executionId && row.stopped_ns != null),
    'The target supervisor has no live deadline for the execution.');
    // The watchdog's armed deadline is announced only by a lab build's
    // supervisor; without it the halt cannot be timed, so refuse before any fault.
    const announced = await io.sleepRecords(target, grant.executionId, since[target.guest]);
    evidence.baseline_sleep = announced;
    const sleeping = sleepRecords(announced, target, grant.executionId);
    requireOutage(sleeping?.armed.length > 0, 'The target supervisor announced no armed deadline for the execution: ' +
      'deploy a lab build with lab-sleep-rehearsal.');
    requireOutage(sleeping.acted.length === 0, 'A lab sleep rehearsal already acted on the execution.');
    const reads = await Promise.all(hosts.map(slot => io.guest(slot, 'host')));
    hosts.forEach((slot, i) => { evidence.baseline[slot.guest] = { scopes: reads[i]?.scopes ?? null,
      before: reads[i]?.before ?? null, after: reads[i]?.after ?? null }; });
    requireOutage(scopeState(reads[hosts.indexOf(target)], target, grant.executionId) === true &&
      scopeState(reads[hosts.indexOf(other)], other, grant.executionId) === false,
    'The execution\'s scope is not populated on the target alone.');
    for (const slot of guests) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    // The last grant before the fault must fall inside the calibration.
    await io.sleep(proof10OutageLimits.settle_s * 1000, abort.signal);
    requireOutage(!abort.signal.aborted, 'Interrupted before any fault.');

    phase = 'fault';
    evidence.started_utc = io.utc();
    pause = startFault('pause', ['fault', control.guest, witness.guest, 'daemon-pause', join(output, 'pause'),
      String(plan.pauseS)]);
    pause.record.seconds = plan.pauseS;
    await waitFor(async () => {
      if (pause.settled()) throw new Error('The daemon pause ended before it was observed.');
      return (await io.deploy(control, 'host-loss-units')).core?.freezer === 'frozen';
    }, proof10OutageLimits.ready_s * 1000, 'The control daemon unit was not observed frozen.');
    pause.record.mac_confirmed_ns = String(io.hrtime());

    // While c1 is frozen, read only systemd identities and host scopes. Its
    // local status needs the frozen daemon.
    phase = 'outage';
    const outageEnd = BigInt(pause.record.mac_spawned_ns) + seconds(plan.pauseS + proof10OutageLimits.child_margin_s);
    for (let index = 0; !abort.signal.aborted && !pause.settled(); index++) {
      requireOutage(io.hrtime() < outageEnd, 'The daemon pause did not end within its bound.');
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()), units: {}, hosts: {} };
      const samples = await Promise.all([...guests.map(slot => timed(() => io.deploy(slot, 'host-loss-units'))),
        ...hosts.map(slot => timed(() => io.guest(slot, 'host')))]);
      guests.forEach((slot, i) => { round.units[slot.guest] = settledValue(samples[i]); });
      hosts.forEach((slot, i) => {
        const sample = samples[guests.length + i];
        round.hosts[slot.guest] = sample.error ? { error: sample.error } : { scopes: sample.value?.scopes ?? null,
          before: sample.value?.before ?? null, after: sample.value?.after ?? null,
          mac_sent_ns: sample.mac_sent_ns, mac_received_ns: sample.mac_received_ns };
      });
      round.mac_received_ns = String(io.hrtime());
      evidence.outage_rounds.push(round);
      await io.sleep(proof10OutageLimits.round_s * 1000, abort.signal);
    }
    if (abort.signal.aborted) throw new Error('Interrupted during the outage.');

    // Control is back: wait for one new execution of the same workload that
    // runs in a host scope and has renewed.
    phase = 'resume';
    const resumeEnd = io.hrtime() + seconds(plan.resumeS);
    for (let index = 0; !abort.signal.aborted && io.hrtime() < resumeEnd; index++) {
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()), status: {}, units: {}, hosts: {} };
      const samples = await Promise.all([...guests.map(slot => timed(() => io.deploy(slot, 'status'))),
        ...guests.map(slot => timed(() => io.deploy(slot, 'host-loss-units'))),
        ...hosts.map(slot => timed(() => io.guest(slot, 'host'))),
        timed(() => io.guest(control, 'receipts', workload, since[control.guest]))]);
      guests.forEach((slot, i) => {
        round.status[slot.guest] = samples[i].error ? { error: samples[i].error } : statusRecord(samples[i].value);
        round.units[slot.guest] = settledValue(samples[guests.length + i]);
      });
      hosts.forEach((slot, i) => {
        const sample = samples[2 * guests.length + i];
        round.hosts[slot.guest] = sample.error ? { error: sample.error } : { scopes: sample.value?.scopes ?? null,
          before: sample.value?.before ?? null, after: sample.value?.after ?? null,
          mac_sent_ns: sample.mac_sent_ns, mac_received_ns: sample.mac_received_ns };
      });
      const found = samples.at(-1);
      const fresh = Array.isArray(found.value) ? [...new Set(found.value.map(row => row.executionId)
        .filter(id => uuid.test(id ?? '') && id !== evidence.execution))] : [];
      round.receipts = found.error ? { error: found.error } : { rows: found.value?.length ?? null, new_executions: fresh };
      round.mac_received_ns = String(io.hrtime());
      evidence.resume_rounds.push(round);
      if (fresh.length > 1) break;
      if (fresh.length === 1) {
        const mine = found.value.filter(row => row.executionId === fresh[0]);
        const running = hosts.some(slot => scopeState(round.hosts[slot.guest], slot, fresh[0]) === true);
        if (running && mine.some(row => row.stage === 'initial_authority' && row.outcome === 'granted') &&
            mine.some(row => row.stage === 'renewal' && row.outcome === 'granted')) break;
      }
      await io.sleep(proof10OutageLimits.round_s * 1000, abort.signal);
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
      const collect = async fn => settledValue(await timed(fn));
      // The pause thaws itself. Wait for it before reading c1, so its journal
      // and status describe the returned daemon.
      if (pause && !pause.settled()) {
        await within(pause.done, (plan.pauseS + proof10OutageLimits.child_margin_s) * 1000);
      }
      for (const slot of guests) {
        const unit = await collect(() => io.deploy(slot, 'host-loss-units'));
        evidence.identities.after[slot.guest] = unit.error ? unit : { boot_id: unit.boot_id, core: unit.core,
          supervisor: unit.supervisor };
      }
      if (!evidence.interrupted) {
        evidence.receipts = await collect(() => io.guest(control, 'receipts', workload, since[control.guest]));
        evidence.permits = await collect(() => io.guest(control, 'permits', workload, since[control.guest]));
        for (const slot of hosts) evidence.supervisor[slot.guest] = await collect(() => io.guest(slot, 'supervisor', since[slot.guest]));
        if (evidence.execution) {
          evidence.sleep = await collect(() => io.sleepRecords(target, evidence.execution, since[target.guest]));
        }
        for (const slot of guests) evidence.conditions[slot.guest] = await collect(() => io.guest(slot, 'conditions', since[slot.guest]));
        // Second anchors after the journal reads, so every collected event
        // since the first anchor lies inside the calibration.
        for (const slot of guests) {
          if (!evidence.clocks[slot.guest]?.before) continue;
          try { evidence.clocks[slot.guest].after = await calibrate(slot); }
          catch (error) { evidence.clocks[slot.guest].error = error.message; }
        }
      }
    }
  } finally {
    const bound = proof10OutageLimits.child_margin_s * 1000 + (pause ? plan.pauseS * 1000 : 0);
    if (children.length) await within(Promise.all(children), bound);
    for (const [key, record] of Object.entries(evidence.faults)) {
      record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log?.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (evidence.status !== 'refused') {
      evidence.result = assessProof10Outage(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    // A pause that the lab did not confirm thawed keeps the run open.
    const fault = evidence.faults.pause;
    const thawed = evidence.identities.after[control.guest]?.core?.freezer === 'running';
    evidence.cleanup = !fault ? 'none'
      : fault.exit_code === 0 && fault.run_log?.status === '0' && thawed ? 'confirmed' : 'unconfirmed';
    evidence.finished_utc = io.utc();
    io.write(join(output, 'proof10-outage.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

// Maps an interval on a guest's clock to the Mac's monotonic timeline.
function mappings(plan, evidence, missing) {
  const clocks = {};
  for (const slot of plan.guests) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      requireOutage(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  return (slot, boot, value) => {
    try { return clocks[slot.guest]?.map(boot, value) ?? null; } catch { return null; }
  };
}

const roundsOf = evidence => [...(evidence.outage_rounds ?? []).map(round => ({ ...round, stage: 'outage' })),
  ...(evidence.resume_rounds ?? []).map(round => ({ ...round, stage: 'resume' }))];

// Definite failures first, then any missing or unproven evidence makes the run
// inconclusive. A pass needs every check. Times are Mac monotonic nanoseconds
// unless named as a guest clock.
export function assessProof10Outage(plan, evidence) {
  const { guests, control, hosts, target } = plan;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const map = mappings(plan, evidence, missing);
  const execution = evidence.execution;
  const before = evidence.identities?.before ?? {};
  const after = evidence.identities?.after ?? {};
  const rounds = roundsOf(evidence);

  // The outage: c1's daemon unit frozen from the confirmation until at least
  // the requested duration after the fault was spawned.
  const pause = evidence.faults?.pause;
  let frozen = null;
  const seenFrozen = (evidence.outage_rounds ?? []).some(round => round.units?.[control.guest]?.core?.freezer === 'frozen');
  if (pause?.mac_confirmed_ns && seenFrozen && pause.exit_code === 0 && pause.run_log?.status === '0' &&
      pause.run_log.mode === 'daemon-pause' && pause.run_log.actor === control.guest &&
      String(pause.run_log.seconds) === String(plan.pauseS) && big(pause.mac_spawned_ns) && big(pause.mac_exited_ns)) {
    frozen = { from: BigInt(pause.mac_spawned_ns), confirmed: BigInt(pause.mac_confirmed_ns),
      thaw_earliest: BigInt(pause.mac_spawned_ns) + seconds(plan.pauseS), thaw_latest: BigInt(pause.mac_exited_ns) };
  } else {
    missing.push('The freeze of the sole voter\'s daemon was not observed applied and completed.');
  }
  if (!sameUnit(before[control.guest]?.core, after[control.guest]?.core)) {
    missing.push('The control daemon restarted, so the outage was not a pause of the same daemon.');
  }
  if (after[control.guest]?.core?.freezer !== 'running') missing.push('The control daemon was not observed thawed.');

  // Identities: no reboot and no other daemon or supervisor restart.
  for (const slot of guests) {
    const was = before[slot.guest];
    const now = after[slot.guest];
    if (!was || !now || now.error) { missing.push(`${slot.guest}: no unit identity after the run.`); continue; }
    if (was.boot_id !== slot.boot_id || now.boot_id !== slot.boot_id) missing.push(`${slot.guest}: guest boot changed.`);
    if (slot.role === 'host' && !sameUnit(was.core, now.core)) missing.push(`${slot.guest}: daemon restarted.`);
    if (slot.role === 'host' && !sameUnit(was.supervisor, now.supervisor)) missing.push(`${slot.guest}: supervisor restarted.`);
  }
  for (const round of rounds) {
    for (const [guest, unit] of Object.entries(round.units ?? {})) {
      const slot = guests.find(other => other.guest === guest);
      if (!slot || (unit?.boot_id !== undefined && unit.boot_id !== slot.boot_id)) {
        missing.push(`Round ${round.stage} ${round.index}: ${guest} boot changed.`);
      }
    }
  }

  // The voter after it returned. A read just after the thaw may not know its
  // leader yet, so every read must not contradict the plan and the last one
  // must match it in full.
  const returned = (evidence.resume_rounds ?? []).map(round => round.status?.[control.guest]).filter(state => state && !state.error);
  if (!returned.length) missing.push('The sole voter\'s status was not read after it returned.');
  else {
    const contradiction = returned.map(state => controlContradiction(state, plan)).find(Boolean);
    const deviation = controlDeviation(returned.at(-1), plan);
    if (contradiction) missing.push(`After the outage, cvl-lab-c1: ${contradiction}.`);
    else if (deviation) missing.push(`After the outage, cvl-lab-c1 last reported: ${deviation}.`);
  }

  // Heartbeat receipts on the voter, with receive times mapped from its clock.
  const receipts = [];
  if (!Array.isArray(evidence.receipts)) missing.push('No heartbeat receipts from the voter.');
  else {
    for (const row of evidence.receipts) {
      if (row.workloadId !== evidence.workload) continue;
      const at = row.received?.boot_id === control.boot_id ? map(control, control.boot_id, row.received.boot_ns) : null;
      receipts.push({ row, at });
    }
  }
  if (frozen) {
    const during = receipts.find(({ at }) => at && BigInt(at.earliest_ns) > frozen.confirmed &&
      BigInt(at.latest_ns) < frozen.thaw_earliest);
    if (during) missing.push('The voter recorded a heartbeat decision while it was frozen, so the outage is not shown.');
  }
  // No decision is recorded while frozen, so the last grant before the thaw
  // is the last ordinary lease before the outage.
  const lastGrant = receipts.filter(({ row, at }) => at && row.executionId === execution && row.stage === 'renewal' &&
    row.outcome === 'granted' && row.hostBootId === target.boot_id &&
    (!frozen || BigInt(at.earliest_ns) < frozen.thaw_earliest)).at(-1) ?? null;
  if (!lastGrant) missing.push('No ordinary grant to the original before the outage lies inside the voter calibration.');

  // Original stop: the target supervisor's confirmation that the scope
  // emptied, on the target's boot clock, mapped to the Mac. The halt came no
  // later than `stopped_ns`.
  const rows = evidence.supervisor?.[target.guest];
  const mine = Array.isArray(rows) ? rows.filter(row => row.execution === execution && row.boot === target.boot_id) : [];
  const stops = mine.filter(row => row.event === 'stop' && ns.test(row.stopped_ns ?? ''));
  const stopRow = stops.length === 1 ? stops[0] : null;
  if (stops.length > 1) missing.push('The target supervisor recorded more than one stop of the original.');
  // The placement records carry grant deadlines, sent plus duration.
  const placed = [...new Set(mine.filter(row => row.event === 'deadline' && ns.test(row.deadline_ns ?? ''))
    .map(row => row.deadline_ns))].map(BigInt).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  const deadline = big(stopRow?.deadline_ns ?? '') ?? placed.at(-1) ?? null;
  const earlier = deadline === null ? null : placed.filter(value => value < deadline).at(-1) ?? null;

  // The watchdog's own deadline, from the last `armed` record announced before
  // the stop. It lies before the grant deadline by the clock-loss allowance
  // and timer rounding, and after the previous grant deadline, or it names an
  // older arm.
  const halt = BigInt(proof10OutageLimits.halt_bound_ns);
  const sleep = sleepRecords(evidence.sleep, target, execution);
  let due = null;
  let armed = null;
  if (!sleep) missing.push('No complete lab sleep records of this boot from the target, so the armed deadline is unknown.');
  else {
    if (sleep.acted.length) {
      missing.push(`A lab sleep rehearsal acted on the original (${[...new Set(sleep.acted.map(row => row.event))].join(', ')}), ` +
        'so its stop is not shown as an outage halt.');
    }
    armed = sleep.armed.filter(row => !stopRow || BigInt(row.boot_ns) <= BigInt(stopRow.stopped_ns)).at(-1) ?? null;
    const value = big(armed?.deadline_ns ?? '');
    if (value === null) missing.push('The target supervisor announced no armed deadline for the original before its stop.');
    else if (stopRow && armed.permit !== stopRow.permit) missing.push('The armed record names another permit than the stop.');
    else if (deadline !== null && value > deadline) missing.push('The armed deadline lies past the supervisor\'s grant deadline.');
    else if (earlier !== null && value <= earlier) missing.push('The last armed record names an older arm than the last grant deadline.');
    else due = value;
  }

  let stop = null;
  if (!Array.isArray(rows)) missing.push('No supervisor records from the target.');
  else if (!stopRow) {
    if (!stops.length) missing.push('The target supervisor recorded no stop of the original execution.');
  } else {
    const stopped = BigInt(stopRow.stopped_ns);
    if (stopRow.cause !== 'unrequested') {
      missing.push(`The original stop was ${stopRow.cause ?? 'of unknown cause'}, not shown as the supervisor's own deadline halt.`);
    }
    if (deadline === null) missing.push('No supervisor deadline for the original execution.');
    if (due !== null && stopped < due) {
      missing.push('The scope was confirmed empty before the armed deadline, so the stop is not shown to be the deadline halt.');
    } else if (due !== null && stopped - due > halt) {
      missing.push('The scope was confirmed empty later than the 2.2 s bound after the armed deadline.');
    }
    // The grant deadline the supervisor holds cannot lie past the last
    // ordinary grant's deadline on the same clock.
    const granted = big(lastGrant?.row.grantDeadlineHostBootNs ?? '');
    if (deadline !== null && granted !== null && deadline > granted) {
      missing.push('The supervisor deadline lies past the last ordinary grant before the outage.');
    }
    const interval = map(target, target.boot_id, stopRow.stopped_ns);
    if (!interval) missing.push('The original stop lies outside the target clock calibration.');
    else {
      stop = { ...interval, stopped_host_boot_ns: stopRow.stopped_ns, armed_due_host_boot_ns: due === null ? null : String(due),
        grant_deadline_host_boot_ns: deadline === null ? null : String(deadline),
        confirmed_before_grant_deadline_ns: deadline === null ? null : String(deadline - stopped),
        confirmed_after_due_ns: due === null ? null : String(stopped - due),
        source: 'target supervisor confirmed the original scope empty' };
      // Only after the freeze was observed is control certainly absent.
      if (frozen && BigInt(stop.earliest_ns) <= frozen.confirmed) missing.push('The original stop is not shown after the freeze was confirmed.');
      if (frozen && BigInt(stop.latest_ns) >= frozen.thaw_earliest) missing.push('The original stop is not shown while control was absent.');
    }
  }

  // Independent scope evidence on the target, bracketed by its boot clock in
  // the 10 ms steps of /proc/uptime. Without a trusted armed deadline the
  // later grant deadline bounds a late run, which can only be more lenient.
  const quantum = 10_000_000n;
  const late = (due ?? deadline) === null ? null : (due ?? deadline) + halt;
  let emptied = null;
  for (const round of rounds) {
    const read = round.hosts?.[target.guest];
    const state = scopeState(read, target, execution);
    if (state === true && late !== null && big(read.before?.boottime_ns) !== null && BigInt(read.before.boottime_ns) > late) {
      failures.push(`The original was observed running in its scope after its deadline and halt bound (${round.stage} round ${round.index}).`);
    }
    if (state === true && emptied) {
      failures.push(`The original's scope was populated again after it emptied (${round.stage} round ${round.index}).`);
    }
    if (state === false && due !== null && big(read.after?.boottime_ns) !== null &&
        BigInt(read.after.boottime_ns) + quantum <= due) {
      missing.push(`The original's scope was observed empty before its armed deadline (${round.stage} round ${round.index}).`);
    }
    if (state === false && !emptied && frozen && round.stage === 'outage' && BigInt(read.mac_sent_ns) > frozen.confirmed &&
        BigInt(read.mac_received_ns) < frozen.thaw_earliest) emptied = { stage: round.stage, index: round.index, read };
  }
  if (!emptied) missing.push('The original\'s scope was never observed empty while control was absent.');

  // Nothing new may run while control is absent.
  for (const round of evidence.outage_rounds ?? []) {
    if (frozen && BigInt(round.mac_sent_ns) >= frozen.thaw_earliest) continue;
    for (const slot of hosts) {
      const read = round.hosts?.[slot.guest];
      if (read?.error) continue;
      const baseline = new Set(populatedScopes(evidence.baseline?.[slot.guest]));
      for (const id of populatedScopes(read)) {
        if (!baseline.has(id)) failures.push(`Execution ${id} ran on ${slot.guest} while the voter was frozen (outage round ${round.index}).`);
      }
    }
  }

  // Loss conditions: production timing cannot record a loss.
  const loss = { recorded: [], refused: [], suspect: [], profiles: [] };
  for (const slot of guests) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen)) {
      if (slot === control) missing.push('No daemon conditions from the voter.');
      continue;
    }
    const from = big(before[slot.guest]?.realtime_ns ?? '');
    for (const row of seen) {
      const at = /^[1-9][0-9]*$/.test(String(row.realtime_us ?? '')) ? BigInt(row.realtime_us) * 1000n : null;
      if (from !== null && at !== null && at < from) continue;
      if (row.condition === 'protected_host_loss_recorded') loss.recorded.push(`${slot.guest}: ${row.node}`);
      else if (row.condition === 'no_qualified_timing_profile') loss.refused.push(`${slot.guest}: ${row.node}`);
      else if (row.condition === 'protected_host_suspect') loss.suspect.push(`${slot.guest}: ${row.node}`);
      else if (row.condition === 'loss_timing_profile_committed') loss.profiles.push(slot.guest);
    }
  }
  if (loss.recorded.length) failures.push(`A loss was recorded without a qualified timing profile: ${loss.recorded.join(', ')}.`);
  if (loss.profiles.length) {
    missing.push(`A loss timing profile was committed during the run (${[...new Set(loss.profiles)].join(', ')}), so it did not use production timing.`);
  }
  if (loss.refused.length) notes.push(`The voter refused a loss for want of a qualified profile: ${[...new Set(loss.refused)].join(', ')}.`);

  // The same workload started again: one new execution on a deployment host.
  const fresh = new Map();
  for (const entry of receipts) {
    const id = entry.row.executionId;
    if (uuid.test(id ?? '') && id !== execution) fresh.set(id, [...(fresh.get(id) ?? []), entry]);
  }
  if (fresh.size > 1) failures.push(`More than one new execution: ${[...fresh.keys()].join(', ')}.`);
  let restart = null;
  let start = null;
  let runningAt = null;
  let launch = null;
  let permit = null;
  if (fresh.size === 1) {
    const [id, entries] = [...fresh][0];
    const senders = [...new Set(entries.map(entry => entry.row.sender?.nodeId))];
    const host = senders.length === 1 ? hosts.find(slot => slot.node_id === senders[0]) : null;
    if (!host) failures.push(`Execution ${id} ran on unexpected host ${senders.join(', ')}.`);
    else {
      restart = { execution: id, host: host.guest, node_id: host.node_id, boot_id: host.boot_id };
      const own = entries.filter(({ row }) => row.hostBootId === host.boot_id);
      if (!own.some(({ row }) => row.stage === 'initial_authority' && row.outcome === 'granted')) {
        missing.push('No initial authority grant for the new execution.');
      }
      if (!own.some(({ row }) => row.stage === 'renewal' && row.outcome === 'granted')) {
        missing.push('The new execution was not shown renewing.');
      }
      if (entries.some(({ at }) => !at)) missing.push('A request of the new execution lies outside the voter calibration.');
      else {
        start = { ...entries.map(({ at }) => at).reduce((a, b) => (BigInt(a.earliest_ns) < BigInt(b.earliest_ns) ? a : b)),
          source: 'earliest voter receipt of a new execution request' };
      }
      const seen = rounds.find(round => scopeState(round.hosts?.[host.guest], host, id) === true);
      if (seen) runningAt = BigInt(seen.hosts[host.guest].mac_received_ns);
      else missing.push('The new execution was never observed running in a host scope.');
      const records = evidence.supervisor?.[host.guest];
      const ownRecords = Array.isArray(records) ? records.filter(row => row.execution === id && row.boot === host.boot_id) : [];
      if (!ownRecords.some(row => ns.test(row.deadline_ns ?? ''))) missing.push('The new execution\'s supervisor never applied a deadline.');
      const launched = ownRecords.find(row => row.event === 'launch' && ns.test(row.dispatched_ns ?? ''));
      const launchAt = launched && map(host, host.boot_id, launched.dispatched_ns);
      if (launchAt) launch = { ...launchAt, permit: launched.permit ?? null, dispatched_host_boot_ns: launched.dispatched_ns };
      else notes.push('No launch record of the new execution inside its host calibration.');
      const committed = launch?.permit && Array.isArray(evidence.permits) ? evidence.permits.find(row =>
        row.permit === launch.permit && row.boot === control.boot_id && ns.test(row.boot_ns ?? '')) : null;
      const permitAt = committed && map(control, control.boot_id, committed.boot_ns);
      if (permitAt) permit = { ...permitAt, permit: committed.permit, node: committed.node ?? null };
      else notes.push('No permit commit record of the new execution inside the voter calibration.');
    }
  } else if (fresh.size === 0) {
    missing.push('No new execution of the workload was observed after control returned.');
  }

  // Ordering: the original's stop before the new execution's first request,
  // and, where recorded, before its permit and launch.
  let separation = null;
  if (stop && start) {
    const gap = BigInt(start.earliest_ns) - BigInt(stop.latest_ns);
    separation = { status: gap > 0n ? 'pass' : 'inconclusive', minimum_gap_ns: String(gap),
      original_last_execution_by: stop, restart_not_before: start };
    if (BigInt(start.latest_ns) < BigInt(stop.earliest_ns)) failures.push('The new execution asked for authority before the original stopped.');
    else if (gap <= 0n) missing.push('The original stop and the new execution\'s first request intervals touch or overlap.');
    if (permit && BigInt(permit.earliest_ns) <= BigInt(stop.latest_ns)) missing.push('The new permit is not shown committed after the original stop.');
    if (launch && BigInt(launch.earliest_ns) <= BigInt(stop.latest_ns)) missing.push('The new launch is not shown after the original stop.');
  }
  if (frozen && start && BigInt(start.latest_ns) < frozen.thaw_earliest) {
    failures.push('The new execution asked for authority while the voter was frozen.');
  }
  if (restart) {
    for (const round of rounds) {
      const host = hosts.find(slot => slot.guest === restart.host);
      if (scopeState(round.hosts?.[target.guest], target, execution) === true &&
          scopeState(round.hosts?.[host.guest], host, restart.execution) === true) {
        failures.push(`The original and the new execution were observed running together (${round.stage} round ${round.index}).`);
      }
    }
  }

  const elapsed = {
    outage_ns: frozen ? String(frozen.thaw_earliest - frozen.confirmed) : null,
    last_grant_received: lastGrant?.at ?? null,
    stop_after_last_grant_max_ns: stop && lastGrant?.at ? String(BigInt(stop.latest_ns) - BigInt(lastGrant.at.earliest_ns)) : null,
    running_after_thaw_max_ns: frozen && runningAt !== null ? String(runningAt - frozen.thaw_earliest) : null,
  };
  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  return {
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes, loss,
    original: { execution, host: target.guest, node_id: target.node_id, boot_id: target.boot_id, stop,
      armed: armed && { deadline_ns: armed.deadline_ns, announced_ns: armed.boot_ns, permit: armed.permit, trusted: due !== null },
      scope_empty: emptied ? { stage: emptied.stage, round: emptied.index, before: emptied.read.before, after: emptied.read.after,
        mac_received_ns: emptied.read.mac_received_ns } : null },
    restart: restart && { ...restart, observed_running_mac_ns: runningAt === null ? null : String(runningAt), start, launch, permit },
    outage: frozen && Object.fromEntries(Object.entries(frozen).map(([key, value]) => [key + '_ns', String(value)])),
    separation, elapsed,
  };
}

async function main(argv) {
  const options = parseProof10OutageArgs(argv);
  requireOutage(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  requireOutage(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  // The lab validates the home and reports harness ownership of each slot.
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  requireOutage(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout, slots);
  // As tools/lab/lab does, Lima sees no LIMA_* or LIMACTL_* setting but the home.
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receipt = JSON.parse(read(options.receiptPath, 262144));
  const plan = proof10OutagePlan(receipt, { ...options, receiptPath: realpathSync(options.receiptPath) });
  const evidence = await runProof10Outage(plan, defaultIo(receipt), options.output);
  const { verdict, failures, missing, separation, elapsed } = evidence.result;
  console.log(JSON.stringify({ label, proof: 10, arm: 'unplanned-outage', status: evidence.status,
    cleanup: evidence.cleanup, failures, missing, separation: separation && { status: separation.status,
      minimum_gap_ns: separation.minimum_gap_ns }, elapsed, evidence: join(options.output, 'proof10-outage.json') }));
  if (evidence.cleanup === 'unconfirmed') {
    console.error('lab proof10-outage: the lab did not confirm the control daemon thawed; check the pause evidence log ' +
      'and the canaveral-core.service freezer state on cvl-lab-c1.');
    return 1;
  }
  return proof10OutageExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab proof10-outage:', error.message);
    process.exitCode = 1;
  });
}
