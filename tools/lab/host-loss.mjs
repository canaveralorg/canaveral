// Phase 1 proofs 1 and 2 on the managed three-voter phase1 lab. A protected
// stateless VM's host is powered off (proof 1), or cut off from the cluster
// with its daemon running, paused or killed (proof 2). Faults go only through
// tools/lab/lab fault and fault-group; guests are read through read-only
// verbs. See tools/lab/cluster.md#prove-host-loss-proofs-1-and-2.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync, constants } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { matchesProfile, parseLossTimingProfile, timingSummary } from './loss-timing.mjs';
import { digest, read, transfer } from './phase1-transfer.mjs';

export const hostLossLimits = Object.freeze({
  round_s: 3, settle_s: 6, cut_min_s: 120, cut_max_s: 300, cut_default_s: 300, within_max_s: 600,
  after_within_s: 60, pause_margin_s: 20, ready_s: 60, heal_wait_s: 90, child_margin_s: 30,
});
export const hostLossExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-vm';
const scope = 'D106 VM rehearsal on one Mac: Linux voters and hosts in nested-KVM guests, faults injected inside the guests.';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const slots = ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-c3', 'cnv-lab-h1', 'cnv-lab-h2'];
const endpoints = ['198.18.124.1', '198.18.124.2', '198.18.124.3', '198.18.124.5', '198.18.124.6'];
const variants = { 1: ['power-off'], 2: ['cut', 'pause', 'kill'] };
const lossRefusals = new Set(['no_qualified_timing_profile', 'loss_timing_profile_lab_only',
  'loss_timing_profile_incomplete', 'loss_raft_admission_refused']);
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);

function requireHostLoss(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['proof', 'variant', 'target', 'witness', 'receipt', 'workload', 'timing-profile', 'within-s', 'cut-s'];

export function parseHostLossArgs(argv) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    requireHostLoss(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  requireHostLoss(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of options.slice(0, 7)) requireHostLoss(flags[name], `--${name} is required.`);
  const count = name => {
    if (!Object.hasOwn(flags, name)) return undefined;
    requireHostLoss(/^[1-9][0-9]{0,3}$/.test(flags[name]), `--${name} takes whole seconds.`);
    return Number(flags[name]);
  };
  return {
    proof: flags.proof, variant: flags.variant, target: flags.target, witness: flags.witness,
    receiptPath: flags.receipt, workload: flags.workload, profilePath: flags['timing-profile'],
    withinS: count('within-s'), cutS: count('cut-s'), output: positional[0],
  };
}

// A managed VM run can use only measured-lab timings. A deployment
// without the bootstrap opt-in is ineligible, even with a matching file.
export function hostLossProfile(profile, labLossTiming) {
  requireHostLoss(labLossTiming, 'Host loss requires --lab-loss-timing on these VM guests.');
  const measured = parseLossTimingProfile(Buffer.from(JSON.stringify(profile)));
  requireHostLoss(measured.meshDrain, 'Host loss requires measured mesh drain bounds.');
  return { version: measured.version, provenance: measured.provenance, evidence: measured.evidence,
    executions: Object.keys(measured.executions).sort(), applied: timingSummary(measured) };
}

// The fields lab fault-group reads from the receipt as its cut topology.
const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;

export function hostLossPlan(receipt, { proof, variant, target, witness, workload, withinS, cutS, profile, profileSha256, receiptPath }) {
  requireHostLoss(['1', '2'].includes(proof) && variants[proof].includes(variant),
    'Expected --proof=1 --variant=power-off, or --proof=2 with --variant=cut, pause or kill.');
  requireHostLoss(receipt?.status === 'deployed' && receipt.voters === 3 && /^[a-f0-9]{64}$/.test(receipt.build_sha256) &&
    /^[a-f0-9]{40}$/.test(receipt.commit) && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < 3 ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/.test(slot.management_ipv4 ?? '') &&
      slot.mesh?.endpoint === endpoints[i] && meshRecord(slot.mesh) &&
      (i < 3 ? Number.isSafeInteger(slot.raft_port) && slot.raft_port > 0 && slot.raft_port <= 65535 : slot.raft_port === null)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    !['192.168.104.1', '192.168.104.2'].every(gateway => receipt.guests.some(slot => slot.management_ipv4 === gateway)) &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed three-voter receipt with exactly cnv-lab-c1 to c3, h1 and h2.');
  const guests = receipt.guests.map((slot, i) => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: endpoints[i], placement: slot.placement,
  }));
  const voters = guests.slice(0, 3);
  const set = receipt.roster?.membership?.voterSets;
  requireHostLoss(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === 3 &&
    voters.every(slot => set[0].includes(slot.node_id)), 'The receipt roster is not exactly the three control slots.');
  requireHostLoss(voters.some(slot => slot.node_id === receipt.raft_leader?.nodeId) &&
    Number.isSafeInteger(receipt.raft_leader?.term), 'The receipt names no leader among the three voters.');
  const flags = receipt.bootstrap_options;
  requireHostLoss(flags?.ordinaryRenewal === true && flags?.protectedHostFailover === true &&
    typeof flags.labLossTiming === 'boolean', 'Host loss needs ordinary renewal and protected host failover.');
  const host = guests.find(slot => slot.guest === target && slot.role === 'host');
  const survivor = guests.find(slot => slot.role === 'host' && slot !== host);
  requireHostLoss(host?.placement?.roster_loaded === true && survivor?.placement?.roster_loaded === true,
    'The target must be cnv-lab-h1 or h2, and both hosts must have loaded VM placement.');
  const observer = guests.find(slot => slot.guest === witness && slot !== host);
  requireHostLoss(observer, 'The witness must be another guest of this deployment.');
  requireHostLoss(typeof workload === 'string' && uuid.test(workload), 'Expected the replica reservation UUID from workloadId.');
  if (proof === '1') {
    requireHostLoss(Number.isSafeInteger(withinS) && withinS >= 1 && withinS <= hostLossLimits.within_max_s,
      `Proof 1 needs the stated replacement bound as --within-s, 1 to ${hostLossLimits.within_max_s} seconds.`);
    requireHostLoss(cutS === undefined, 'Proof 1 takes no --cut-s.');
  } else {
    requireHostLoss(withinS === undefined || (withinS >= 1 && withinS <= hostLossLimits.within_max_s),
      `--within-s is 1 to ${hostLossLimits.within_max_s} seconds.`);
    cutS ??= hostLossLimits.cut_default_s;
    requireHostLoss(cutS >= hostLossLimits.cut_min_s && cutS <= hostLossLimits.cut_max_s,
      `--cut-s is ${hostLossLimits.cut_min_s} to ${hostLossLimits.cut_max_s} seconds.`);
  }
  requireHostLoss(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  return {
    proof: Number(proof), variant, guests, voters, target: host, survivor, witness: observer, workload,
    withinS: withinS ?? null, cutS: cutS ?? null, receiptPath, labLossTiming: flags.labLossTiming,
    profile: { sha256: profileSha256, ...hostLossProfile(profile, flags.labLossTiming) },
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id,
      raft_leader: receipt.raft_leader },
  };
}

// lab list output: every slot must be owned by this lab home, ready and running.
export function labSlotsReady(listing, required = slots) {
  const lines = String(listing).split('\n').filter(Boolean);
  requireHostLoss(lines[0] === 'NAME\tOWNER\tSTATE\tSTATUS', 'Unexpected lab list output.');
  const rows = new Map(lines.slice(1).map(line => {
    const [name, owner, state, status] = line.split('\t');
    return [name, { owner, state, status }];
  }));
  for (const guest of required) {
    const row = rows.get(guest);
    requireHostLoss(row?.owner === 'lab' && row.state === 'ready' && row.status === 'Running',
      `${guest} is not a ready, running guest owned by this lab home.`);
  }
}

export function parseRunLog(text) {
  const fields = {};
  for (const line of String(text ?? '').split('\n')) {
    const match = /^([a-z_]+)=(.*)$/.exec(line);
    if (match) fields[match[1]] = match[2];
  }
  return fields;
}

const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const leaderOf = (states, voters) => {
  const seen = voters.map(slot => states[slot.guest]?.leader);
  const first = seen[0];
  return first?.status === 'known' && seen.every(leader => leader?.status === 'known' &&
    leader.nodeId === first.nodeId && leader.term === first.term) ? first : null;
};

export function defaultIo(receipt) {
  return {
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [],
      ['proof4-receipts', 'proof4-supervisor', 'inspect'].includes(operation) ? 30_000 : 10_000, 4 << 20),
    conditions: (slot, since) => transfer(slot.guest, 'soak-guest',
      [receipt.build_sha256, slot.guest, 'conditions', since], [], 30_000, 4 << 20),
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

export async function runHostLoss(plan, io, output) {
  const { proof, variant, guests, voters, target, survivor, witness, workload } = plan;
  const reachable = () => (proof === 1 && evidence.faults.power ? guests.filter(slot => slot !== target) : guests);
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, proof, variant, run_id: io.id(), revision: plan.receipt.commit, build_sha256: plan.receipt.build_sha256,
    installation_id: plan.receipt.installation_id, receipt_path: plan.receiptPath, workload,
    target: target.guest, survivor: survivor.guest, witness: witness.guest, voters: voters.map(slot => slot.guest),
    timing_profile: plan.profile, lab_loss_timing: plan.labLossTiming,
    stated_bound: plan.withinS ? { seconds: plan.withinS, source: 'operator --within-s' } : null, cut_s: plan.cutS,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, faults: {}, rounds: [], receipts: {}, supervisor: {}, conditions: {},
    clocks: {}, errors: [],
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
      requireHostLoss(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const calibrated = proof === 1 ? voters : [...voters, target];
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
  let cut;
  let pause;
  try {
    // Owned, active deployment: each guest's lab owner stamp names this build
    // and address, and its identity is the receipt's installation and node.
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => requireHostLoss(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    const states = await Promise.all(guests.map(slot => io.deploy(slot, 'status')));
    const units = await Promise.all(guests.map(slot => io.deploy(slot, 'host-loss-units')));
    guests.forEach((slot, i) => {
      requireHostLoss(states[i].boot_id === slot.boot_id && states[i].service_state === 'active' &&
        units[i].boot_id === slot.boot_id && units[i].core?.active === 'active' && invocation.test(units[i].core.invocation ?? '') &&
        (slot.role !== 'host' || (units[i].supervisor?.active === 'active' && invocation.test(units[i].supervisor.invocation ?? ''))) &&
        ns.test(units[i].realtime_ns ?? ''), `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.identities.before[slot.guest] = { boot_id: units[i].boot_id, realtime_ns: units[i].realtime_ns,
        core: units[i].core, supervisor: units[i].supervisor };
      since[slot.guest] = sinceOf(units[i].realtime_ns);
    });
    requireHostLoss(units[guests.indexOf(target)].core.freezer === 'running', 'The target daemon unit is frozen.');
    const leader = leaderOf(Object.fromEntries(guests.map((slot, i) => [slot.guest, { leader: states[i].raftLeader }])), voters);
    requireHostLoss(leader && voters.some(slot => slot.node_id === leader.nodeId), 'The three voters do not agree on one known leader.');
    evidence.leader_before = leader;
    evidence.applied_profiles = Object.fromEntries(voters.map((slot, i) => [slot.guest, states[i].lossTiming ?? null]));
    for (const [i, slot] of voters.entries()) {
      const flags = states[i].bootstrapOptions;
      requireHostLoss(flags?.ordinaryRenewal === true && flags.protectedHostFailover === true &&
        flags.labLossTiming === true && matchesProfile(states[i].lossTiming, plan.profile.applied),
      `${slot.guest}: the applied loss profile or failover settings differ from the plan.`);
    }
    const leaderSlot = voters.find(slot => slot.node_id === leader.nodeId);
    const rows = await io.deploy(leaderSlot, 'proof4-receipts', workload, since[leaderSlot.guest]);
    const grant = rows.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      row.sender?.nodeId === target.node_id && row.hostBootId === target.boot_id && uuid.test(row.executionId ?? ''));
    requireHostLoss(grant, 'The leader has no renewal grant for this workload from the target host.');
    requireHostLoss(!rows.some(row => row.executionId !== grant.executionId && row.outcome === 'granted'),
      'Another execution of this workload holds a recent grant.');
    evidence.execution = grant.executionId;
    requireHostLoss(plan.profile.executions.includes(grant.executionId),
      'The loss timing profile has no bounds for the running execution.');
    const supervisor = await io.deploy(target, 'proof4-supervisor', grant.executionId, since[target.guest]);
    requireHostLoss(supervisor.some(row => row.boot === target.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !supervisor.some(row => row.stopped_ns) &&
      (await io.deploy(target, 'proof4-scope', grant.executionId)).populated === true &&
      (await io.deploy(survivor, 'proof4-scope', grant.executionId)).populated === false,
    'The protected execution has no live supervisor deadline and populated scope on the target alone.');
    for (const slot of calibrated) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    // The last heartbeat before the fault must fall inside the calibration.
    await io.sleep(hostLossLimits.settle_s * 1000, abort.signal);
    requireHostLoss(!abort.signal.aborted, 'Interrupted before any fault.');

    phase = 'fault';
    evidence.started_utc = io.utc();
    const dir = name => join(output, name);
    let deadline;
    if (proof === 1) {
      const power = startFault('power', ['fault', target.guest, witness.guest, 'guest-power-off', dir('power')]);
      await power.done;
      power.record.run_log = parseRunLog(io.readText(join(dir('power'), 'run.log')));
      requireHostLoss(power.record.exit_code === 0 && power.record.run_log.stopped, 'Lima did not confirm the power-off.');
      deadline = BigInt(power.record.mac_exited_ns) + seconds(plan.withinS + hostLossLimits.after_within_s);
    } else {
      const peers = [...voters, survivor].map(slot => slot.guest).join(',');
      cut = startFault('cut', ['fault-group', target.guest, peers, 'paths', plan.receiptPath, dir('cut'), String(plan.cutS)]);
      await waitFor(() => {
        const log = parseRunLog(io.readText(join(dir('cut'), 'run.log')));
        if (cut.settled()) throw new Error('The cut ended before it was confirmed.');
        if (/^[0-9a-f]{32}$/.test(log.id ?? '') &&
            new RegExp(` id=${log.id} ready$`, 'm').test(io.readText(join(dir('cut'), target.guest + '.log')))) {
          cut.record.id = log.id;
          cut.record.mac_confirmed_ns = String(io.hrtime());
          return true;
        }
      }, hostLossLimits.ready_s * 1000, 'The cut was not confirmed active.');
      deadline = BigInt(cut.record.mac_confirmed_ns) + seconds(plan.cutS - hostLossLimits.pause_margin_s);
      const units = () => io.deploy(target, 'host-loss-units');
      if (variant === 'pause') {
        const duration = plan.cutS - hostLossLimits.pause_margin_s;
        pause = startFault('daemon', ['fault', target.guest, witness.guest, 'daemon-pause', dir('daemon'), String(duration)]);
        pause.record.seconds = duration;
        await waitFor(async () => {
          if (pause.settled()) throw new Error('The daemon pause ended before it was observed.');
          return (await units()).core?.freezer === 'frozen';
        }, hostLossLimits.ready_s * 1000, 'The daemon unit was not observed frozen.');
        pause.record.mac_confirmed_ns = String(io.hrtime());
      } else if (variant === 'kill') {
        const kill = startFault('daemon', ['fault', target.guest, witness.guest, 'daemon-kill', dir('daemon')]);
        await kill.done;
        requireHostLoss(kill.record.exit_code === 0, 'The daemon kill failed.');
      }
    }

    phase = 'observe';
    let leaderNow = leaderSlot;
    let replacement = null;
    let running = false;
    let emptied = false;
    let stopped = false;
    for (let index = 0; !abort.signal.aborted && io.hrtime() < deadline; index++) {
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()), status: {}, units: {} };
      const live = reachable();
      const samples = await Promise.all([...live.map(slot => timed(() => io.deploy(slot, 'status'))),
        ...live.map(slot => timed(() => io.deploy(slot, 'host-loss-units')))]);
      live.forEach((slot, i) => {
        const state = samples[i];
        const unit = samples[live.length + i];
        round.status[slot.guest] = state.error ? { error: state.error } : { boot_id: state.value.boot_id,
          service_state: state.value.service_state, leader: state.value.raftLeader ?? null,
          ...(slot.role === 'control' && { lossTiming: state.value.lossTiming ?? null }) };
        round.units[slot.guest] = unit.error ? { error: unit.error } : { ...unit.value, mac_sent_ns: unit.mac_sent_ns,
          mac_received_ns: unit.mac_received_ns };
      });
      const agreed = leaderOf(round.status, voters);
      leaderNow = voters.find(slot => slot.node_id === agreed?.nodeId) ?? leaderNow;
      const found = await timed(() => io.deploy(leaderNow, 'proof4-receipts', workload, since[leaderNow.guest]));
      round.receipts = { from: leaderNow.guest, ...(found.error ? { error: found.error } : { rows: found.value.length }) };
      if (!found.error) {
        const fresh = found.value.find(row => uuid.test(row.executionId ?? '') && row.executionId !== evidence.execution);
        if (fresh && !replacement) replacement = { execution: fresh.executionId, node: fresh.sender?.nodeId };
        round.receipts.replacement = replacement;
        round.receipts.mac_sent_ns = found.mac_sent_ns;
      }
      if (proof === 2) {
        const scope = await timed(() => io.deploy(target, 'proof4-scope', evidence.execution));
        round.target_scope = scope.error ? { error: scope.error } : { populated: scope.value.populated,
          mac_sent_ns: scope.mac_sent_ns, mac_received_ns: scope.mac_received_ns };
        if (scope.value?.populated === false) emptied = true;
        if (emptied && !stopped) {
          const rows = await timed(() => io.deploy(target, 'proof4-supervisor', evidence.execution, since[target.guest]));
          stopped = Array.isArray(rows.value) && rows.value.some(row => row.boot === target.boot_id && row.stopped_ns);
        }
      }
      if (replacement?.node === survivor.node_id) {
        const scope = await timed(() => io.deploy(survivor, 'proof4-scope', replacement.execution));
        round.replacement_scope = scope.error ? { error: scope.error } : { execution: replacement.execution,
          populated: scope.value.populated, mac_sent_ns: scope.mac_sent_ns, mac_received_ns: scope.mac_received_ns };
        if (scope.value?.populated === true) running = true;
      }
      round.mac_received_ns = String(io.hrtime());
      evidence.rounds.push(round);
      if (replacement && replacement.node !== survivor.node_id) break;
      if (running && (proof === 1 || (emptied && stopped))) break;
      await io.sleep(hostLossLimits.round_s * 1000, abort.signal);
    }
    evidence.replacement = replacement;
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
      // End the cut first. The target stays reachable over Lima management.
      if (cut && !cut.settled()) {
        cut.record.mac_heal_requested_ns = String(io.hrtime());
        if (cut.record.id) {
          const heal = startFault('heal', ['fault-heal', cut.record.id]);
          await within(heal.done, hostLossLimits.heal_wait_s * 1000);
        }
      }
      if (!evidence.interrupted) {
        for (const slot of reachable()) {
          const unit = await collect(() => io.deploy(slot, 'host-loss-units'));
          evidence.identities.after[slot.guest] = unit.error ? unit : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
        }
        for (const slot of voters) evidence.receipts[slot.guest] = await collect(() => io.deploy(slot, 'proof4-receipts', workload, since[slot.guest]));
        if (!evidence.replacement) {
          const rows = Object.values(evidence.receipts).filter(Array.isArray).flat();
          const fresh = rows.find(row => uuid.test(row.executionId ?? '') && row.executionId !== evidence.execution);
          if (fresh) evidence.replacement = { execution: fresh.executionId, node: fresh.sender?.nodeId };
        }
        if (proof === 2 && evidence.execution) {
          evidence.supervisor.target = await collect(() => io.deploy(target, 'proof4-supervisor', evidence.execution, since[target.guest]));
        }
        if (evidence.replacement?.node === survivor.node_id) {
          evidence.supervisor.survivor = await collect(() =>
            io.deploy(survivor, 'proof4-supervisor', evidence.replacement.execution, since[survivor.guest]));
        }
        for (const slot of reachable()) evidence.conditions[slot.guest] = await collect(() => io.conditions(slot, since[slot.guest]));
        // Second anchors after the journal reads, so every collected event
        // since the first anchor lies inside the calibration.
        for (const slot of calibrated) {
          if (!evidence.clocks[slot.guest]?.before) continue;
          try { evidence.clocks[slot.guest].after = await calibrate(slot); }
          catch (error) { evidence.clocks[slot.guest].error = error.message; }
        }
      }
    }
  } finally {
    const bound = hostLossLimits.child_margin_s * 1000 + (pause ? pause.record.seconds * 1000 : 0);
    if (children.length) await within(Promise.all(children), bound);
    for (const [key, record] of Object.entries(evidence.faults)) {
      if (key !== 'heal') record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log?.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (evidence.status !== 'refused') {
      evidence.result = assessHostLoss(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    // A cut or pause whose cleanup the lab did not confirm keeps the run open.
    const pending = ['cut', 'daemon'].filter(key => evidence.faults[key] &&
      (evidence.faults[key].exit_code !== 0 || evidence.faults[key].run_log?.status !== '0'));
    evidence.cleanup = !evidence.faults.cut && !evidence.faults.daemon ? 'none' : pending.length ? 'unconfirmed' : 'confirmed';
    evidence.finished_utc = io.utc();
    io.write(join(output, 'host-loss.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

// Maps an interval on a guest's clock to the Mac's monotonic timeline.
function mappings(plan, evidence, missing) {
  const clocks = {};
  const required = plan.proof === 1 ? plan.voters : [...plan.voters, plan.target];
  for (const slot of required) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      requireHostLoss(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  return (slot, boot, value) => {
    try { return clocks[slot.guest]?.map(boot, value) ?? null; } catch { return null; }
  };
}

const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;

// Definite failures first, then any missing or unproven evidence makes the run
// inconclusive. A pass needs every check. Times are Mac monotonic nanoseconds.
export function assessHostLoss(plan, evidence) {
  const { proof, variant, target, survivor, voters, guests } = plan;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const map = mappings(plan, evidence, missing);
  const faults = evidence.faults ?? {};
  const execution = evidence.execution;
  const before = evidence.identities?.before ?? {};
  const after = evidence.identities?.after ?? {};
  const rounds = evidence.rounds ?? [];

  // The fault ran as requested.
  let window = null;
  if (proof === 1) {
    const power = faults.power;
    if (power?.exit_code === 0 && power.run_log?.stopped && power.run_log.status === '0' &&
        power.run_log.mode === 'guest-power-off' && power.run_log.actor === target.guest && big(power.mac_exited_ns)) {
      window = { from: BigInt(power.mac_spawned_ns), confirmed: BigInt(power.mac_exited_ns) };
    } else {
      missing.push('Lima did not confirm the requested power-off of the target.');
    }
  } else {
    const cut = faults.cut;
    if (cut?.mac_confirmed_ns && cut.run_log?.mode === 'paths' && cut.run_log.from === target.guest && cut.id) {
      const end = [cut.mac_heal_requested_ns, cut.mac_exited_ns].map(big).filter(value => value !== null);
      window = { from: BigInt(cut.mac_spawned_ns), confirmed: BigInt(cut.mac_confirmed_ns),
        end: end.length ? end.reduce((a, b) => (a < b ? a : b)) : null };
    } else {
      missing.push('The cut was not confirmed active on the target.');
    }
    const daemon = faults.daemon;
    const core = [before[target.guest]?.core, after[target.guest]?.core];
    if (variant === 'pause') {
      const frozen = rounds.some(round => round.units?.[target.guest]?.core?.freezer === 'frozen');
      if (!daemon?.mac_confirmed_ns || !frozen || daemon.exit_code !== 0 || daemon.run_log?.status !== '0' ||
          daemon.run_log?.mode !== 'daemon-pause') missing.push('The daemon pause was not observed and completed.');
      if (!sameUnit(core[0], core[1])) missing.push('The target daemon restarted during the pause.');
      if (window && daemon?.seconds && big(daemon.mac_spawned_ns)) {
        window.thaw = BigInt(daemon.mac_spawned_ns) + seconds(daemon.seconds);
      }
    } else if (variant === 'kill') {
      if (daemon?.exit_code !== 0 || daemon.run_log?.status !== '0' || daemon.run_log?.mode !== 'daemon-kill') {
        missing.push('The daemon kill did not complete.');
      }
      if (!core[0]?.invocation || !core[1]?.invocation || sameUnit(core[0], core[1])) {
        missing.push('No new daemon invocation was observed after the kill.');
      }
    } else if (!sameUnit(core[0], core[1])) {
      missing.push('The target daemon restarted during a cut with the daemon running.');
    }
  }

  for (const slot of voters) {
    if (!matchesProfile(evidence.applied_profiles?.[slot.guest], plan.profile.applied)) {
      missing.push(`${slot.guest}: applied timing profile unconfirmed before the fault.`);
    }
    if (rounds.some(round => !matchesProfile(round.status?.[slot.guest]?.lossTiming, plan.profile.applied))) {
      missing.push(`${slot.guest}: applied timing profile unconfirmed during the fault.`);
    }
  }

  // Identities: no other reboot or systemd restart.
  for (const slot of guests) {
    if (proof === 1 && slot === target) continue;
    const was = before[slot.guest];
    const now = after[slot.guest];
    if (!was || !now || now.error) { missing.push(`${slot.guest}: no unit identity after the fault.`); continue; }
    if (was.boot_id !== slot.boot_id || now.boot_id !== slot.boot_id) missing.push(`${slot.guest}: guest boot changed.`);
    if (slot !== target && !sameUnit(was.core, now.core)) missing.push(`${slot.guest}: daemon restarted.`);
    if (slot.role === 'host' && !sameUnit(was.supervisor, now.supervisor)) missing.push(`${slot.guest}: supervisor restarted.`);
  }
  const killSent = variant === 'kill' ? big(faults.daemon?.mac_spawned_ns) : null;
  for (const round of rounds) {
    const sampled = big(round.mac_sent_ns);
    for (const [guest, state] of Object.entries(round.status ?? {})) {
      const slot = guests.find(other => other.guest === guest);
      const unit = round.units?.[guest];
      // During the requested kill, status reports only the service state
      // while systemd restarts it. The independent unit probe still reads
      // the guest boot and the same live supervisor. Never mask a mismatch.
      const restarting = proof === 2 && slot === target &&
        killSent !== null && sampled !== null && sampled >= killSent &&
        state.boot_id === undefined && state.service_state === 'activating' &&
        !unit?.error && unit?.core?.active === 'activating' && unit.core.sub === 'auto-restart' &&
        unit.boot_id === target.boot_id && sameUnit(before[guest]?.supervisor, unit.supervisor);
      if (!slot || (unit?.boot_id !== undefined && unit.boot_id !== slot.boot_id) ||
          (!state.error && state.boot_id !== slot.boot_id && !restarting)) {
        missing.push(`Round ${round.index}: ${guest} boot changed or could not be verified.`);
      }
    }
  }

  // Heartbeat receipts from every voter.
  const receipts = [];
  for (const slot of voters) {
    const rows = evidence.receipts?.[slot.guest];
    if (!Array.isArray(rows)) { missing.push(`${slot.guest}: no heartbeat receipts.`); continue; }
    for (const row of rows) {
      if (row.workloadId !== evidence.workload) continue;
      const at = row.received?.boot_id === slot.boot_id ? map(slot, slot.boot_id, row.received.boot_ns) : null;
      receipts.push({ voter: slot.guest, row, at });
    }
  }
  const executions = new Map();
  for (const entry of receipts) {
    const id = entry.row.executionId;
    if (uuid.test(id ?? '') && id !== execution) {
      executions.set(id, [...(executions.get(id) ?? []), entry]);
    }
  }
  if (executions.size > 1) failures.push(`More than one replacement execution: ${[...executions.keys()].join(', ')}.`);
  for (const [id, entries] of executions) {
    const hosts = [...new Set(entries.map(entry => entry.row.sender?.nodeId))];
    if (hosts.some(node => node !== survivor.node_id)) failures.push(`Execution ${id} ran on unexpected host ${hosts.join(', ')}.`);
  }
  const [replacementId, replacementRows = []] = executions.size === 1 ? [...executions][0] : [];

  // Loss and replacement conditions logged by the voters.
  const loss = { recorded: [], refused: [], replacement_steps: [] };
  for (const slot of proof === 1 ? guests.filter(slot => slot !== target) : guests) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen?.core)) {
      if (slot.role === 'control') missing.push(`${slot.guest}: no daemon loss conditions.`);
      continue;
    }
    const from = big(before[slot.guest]?.realtime_ns ?? '') ?? null;
    for (const row of seen.core) {
      const at = /^[1-9][0-9]*$/.test(String(row.realtime_us ?? '')) ? BigInt(row.realtime_us) * 1000n : null;
      if (from !== null && at !== null && at < from) continue;
      if (row.condition === 'protected_host_loss_recorded') {
        if (row.node === target.node_id) loss.recorded.push(slot.guest);
        else failures.push(`${slot.guest}: loss recorded for node ${row.node}, not the target.`);
      } else if (lossRefusals.has(row.condition) && row.node === target.node_id) {
        loss.refused.push(`${slot.guest}: ${row.condition}`);
      } else if (row.condition === 'protected_vm_replacement' && row.node === target.node_id) {
        loss.replacement_steps.push(`${slot.guest}: ${row.step}`);
      }
    }
  }

  // Survivor start: the replacement cannot launch before its initial authority
  // grant, so the earliest receipt received for that execution bounds it.
  let start = null;
  let runningAt = null;
  if (replacementId && !failures.length) {
    const initial = replacementRows.filter(({ row }) => row.stage === 'initial_authority' && row.outcome === 'granted' &&
      row.hostBootId === survivor.boot_id);
    if (!initial.length) missing.push('No initial authority grant for the replacement execution.');
    // Later rows on one voter's clock are later in fact; each voter's first
    // receipt for the replacement must map.
    const first = new Map();
    for (const entry of replacementRows) {
      const at = big(entry.row.received?.boot_ns);
      const seen = first.get(entry.voter);
      if (at === null) first.set(entry.voter, { ...entry, at: null, raw: -1n });
      else if (!seen || (seen.raw >= 0n && at < seen.raw)) first.set(entry.voter, { ...entry, raw: at });
    }
    if ([...first.values()].some(entry => !entry.at)) {
      missing.push('A first replacement receipt lies outside the voter clock calibration.');
    } else if (initial.length) {
      start = [...first.values()].map(entry => entry.at).reduce((a, b) =>
        (BigInt(a.earliest_ns) < BigInt(b.earliest_ns) ? a : b));
    }
    const armed = Array.isArray(evidence.supervisor?.survivor) && evidence.supervisor.survivor.some(row =>
      row.execution === replacementId && row.boot === survivor.boot_id && ns.test(row.deadline_ns ?? ''));
    if (!armed) missing.push('The survivor supervisor never applied a deadline for the replacement.');
    const seen = rounds.find(round => round.replacement_scope?.execution === replacementId && round.replacement_scope.populated === true);
    if (seen) runningAt = BigInt(seen.replacement_scope.mac_received_ns);
    else missing.push('The replacement was never observed running on the survivor.');
  } else if (!replacementId && !failures.length) {
    missing.push(loss.refused.length ? `No replacement; the leader refused the loss: ${loss.refused.join(', ')}.`
      : 'No replacement execution was observed.');
  }
  if (replacementId && !loss.recorded.length) missing.push('No voter logged the loss of the target.');

  // Original stop: power-off confirmed by Lima, or the target supervisor's
  // confirmation that the execution's scope is empty.
  let stop = null;
  if (proof === 1) {
    if (window) stop = { earliest_ns: String(window.from), latest_ns: String(window.confirmed), source: 'lab fault guest-power-off' };
  } else if (execution) {
    const rows = evidence.supervisor?.target;
    const row = Array.isArray(rows) ? rows.find(row => row.execution === execution && row.boot === target.boot_id &&
      ns.test(row.stopped_ns ?? '')) : null;
    const interval = row && map(target, target.boot_id, row.stopped_ns);
    if (!Array.isArray(rows)) missing.push('No supervisor records from the target.');
    else if (!row) missing.push('The target supervisor recorded no stop of the original execution.');
    else if (!interval) missing.push('The target stop lies outside its clock calibration.');
    else stop = { ...interval, stopped_host_boot_ns: row.stopped_ns, source: 'target supervisor scope confirmed empty' };
    if (!rounds.some(round => round.target_scope?.populated === false)) missing.push('The target scope was never observed empty.');
    if (stop && window && window.end !== null && BigInt(stop.latest_ns) >= window.end) {
      missing.push('The target stop is not shown while the cut was active.');
    }
    if (stop && window?.thaw && BigInt(stop.latest_ns) >= window.thaw) {
      missing.push('The target stop is not shown while the daemon was paused.');
    }
    if (window) {
      for (const { row, at } of receipts) {
        if (row.executionId === execution && row.outcome === 'granted' && at && BigInt(at.earliest_ns) > window.confirmed &&
            (window.end === null || BigInt(at.latest_ns) < window.end)) {
          missing.push('The target still renewed during the cut.');
          break;
        }
      }
    }
    if (runningAt !== null) {
      const both = rounds.find(round => round.target_scope?.populated === true && BigInt(round.target_scope.mac_sent_ns) >= runningAt);
      if (both) failures.push(`The original and the replacement were observed running together in round ${both.index}.`);
      if (stop && BigInt(stop.earliest_ns) > runningAt) failures.push('The target stopped only after the replacement ran.');
    }
  }
  if (proof === 1 && runningAt !== null && window && runningAt < window.from) {
    failures.push('The replacement ran before the target was powered off.');
  }

  let separation = null;
  if (stop && start) {
    const gap = BigInt(start.earliest_ns) - BigInt(stop.latest_ns);
    separation = { status: gap > 0n ? 'pass' : 'inconclusive', minimum_gap_ns: String(gap),
      original_last_execution_by: stop, replacement_start_not_before: start };
    if (gap <= 0n) missing.push('The original stop and replacement start intervals touch or overlap.');
  }

  // Elapsed time from the target's last heartbeat received by any voter.
  const original = receipts.filter(({ row, at }) => row.executionId === execution && row.sender?.nodeId === target.node_id &&
    row.hostBootId === target.boot_id && at);
  const reference = window ? original.filter(({ at }) => BigInt(at.earliest_ns) <= window.confirmed) : original;
  const lastHeartbeat = reference.length ? {
    earliest_ns: String(reference.map(({ at }) => BigInt(at.earliest_ns)).reduce((a, b) => (a > b ? a : b))),
    latest_ns: String(reference.map(({ at }) => BigInt(at.latest_ns)).reduce((a, b) => (a > b ? a : b))),
  } : null;
  const elapsed = { last_heartbeat_received: lastHeartbeat, bound_ns: plan.withinS ? String(seconds(plan.withinS)) : null };
  if (lastHeartbeat && runningAt !== null) elapsed.max_ns = String(runningAt - BigInt(lastHeartbeat.earliest_ns));
  if (lastHeartbeat && start) elapsed.min_ns = String(BigInt(start.earliest_ns) - BigInt(lastHeartbeat.latest_ns));
  if (window && runningAt !== null) elapsed.since_fault_max_ns = String(runningAt - window.from);
  if (proof === 1) {
    const bound = seconds(plan.withinS);
    if (!lastHeartbeat) missing.push('No heartbeat from the target inside the voter clock calibration.');
    else if (elapsed.min_ns && BigInt(elapsed.min_ns) > bound) failures.push('The replacement ran later than the stated bound.');
    else if (!replacementId && !failures.length) {
      const last = rounds.findLast(round => round.receipts && !round.receipts.error && round.receipts.mac_sent_ns);
      if (last && BigInt(last.receipts.mac_sent_ns) - BigInt(lastHeartbeat.latest_ns) > bound) {
        failures.push('No replacement within the stated bound.');
      }
    } else if (!elapsed.max_ns || BigInt(elapsed.max_ns) > bound) {
      missing.push('The replacement is not shown running within the stated bound.');
    }
  } else if (!lastHeartbeat) {
    notes.push('No heartbeat from the target inside the voter clock calibration; elapsed time not reported.');
  }

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  return {
    verdict, failures, missing: [...new Set(missing)], notes, loss,
    original: { execution, host: target.guest, node_id: target.node_id, boot_id: target.boot_id },
    replacement: replacementId ? { execution: replacementId, host: survivor.guest, node_id: survivor.node_id,
      boot_id: survivor.boot_id, observed_running_mac_ns: runningAt === null ? null : String(runningAt) } : null,
    separation, elapsed,
  };
}

async function main(argv) {
  const options = parseHostLossArgs(argv);
  requireHostLoss(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  requireHostLoss(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  // The lab validates the home and reports harness ownership of each slot.
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  requireHostLoss(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout);
  // As tools/lab/lab does, Lima sees no LIMA_* or LIMACTL_* setting but the home.
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receiptBytes = read(options.receiptPath, 262144);
  const profileBytes = read(options.profilePath, 1 << 20);
  const receipt = JSON.parse(receiptBytes);
  const plan = hostLossPlan(receipt, { ...options, profile: JSON.parse(profileBytes), profileSha256: digest(profileBytes),
    receiptPath: realpathSync(options.receiptPath) });
  const evidence = await runHostLoss(plan, defaultIo(receipt), options.output);
  const { verdict, failures, missing, separation, elapsed } = evidence.result;
  console.log(JSON.stringify({ label, proof: plan.proof, variant: plan.variant, status: evidence.status,
    cleanup: evidence.cleanup, failures, missing, separation: separation && { status: separation.status,
      minimum_gap_ns: separation.minimum_gap_ns }, elapsed, evidence: join(options.output, 'host-loss.json') }));
  if (evidence.cleanup === 'unconfirmed') {
    console.error('lab host-loss: the lab did not confirm fault cleanup; check the fault evidence logs and guest timers.');
    return 1;
  }
  return hostLossExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab host-loss:', error.message);
    process.exitCode = 1;
  });
}
