// Phase 1 item 7, the repeat with a pin, as a managed guest rehearsal (D106):
// two control voters split from each other while the leader holds a durable
// pin for one host's pending loss. On the two-voter phase1 lab with ordinary
// renewal, protected host failover and a committed measured-lab loss timing
// profile, one protected VM runs on each host. The runner drives the real
// production path of the pinned case, as the two-voter fixture in
// renewal_replication_tests/promise/loss_pin.rs does without a lab:
//
// 1. Cut the target host from the leader A. A's detector observes the silence.
// 2. Near +70 s, before A's loss wait can complete, cut A from the follower B
//    until B signs a real reserved promise for the target and the target's
//    supervisor installs the continuation. B now holds a live reservation.
// 3. Heal A to B first where the lab Raft cut hook is deployed and hold B to A
//    cut for 10 s more, then heal it and require A to stay leader in the same
//    term. B cannot report A during the hold: its status confirms a leader
//    through a read barrier, which needs its own request to A.
// 4. A's completed loss wait appends and pins its confirmation; B defers it
//    behind its reservation. The runner polls every two seconds until A shows
//    exactly that pin, B none, and neither has applied the confirmation.
// 5. At once: split A from B, disconnect both hosts from B, and only then
//    restore the target to A. Only A is reachable from either host. The
//    target must stop within the halt bound after the installed due of its
//    last applied deadline and stay stopped; the bystander must continue on
//    A's promises past its last ordinary grant plus the loss margin.
//
// Faults go only through lab fault-group and fault-heal; guests are read only
// through read-only verbs. Every fault is healed on error or signal. See
// tools/lab/cluster.md#rehearse-the-two-voter-split-with-a-pin-proof-7.
import { spawnSync } from 'node:child_process';
import { realpathSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { read } from './phase1-transfer.mjs';
import {
  authorityChange, confirmedFaultWindow, defaultIo as splitIo, proof7SplitLossPins, proof7SplitPlan, proof7SplitStatusFresh,
} from './proof7-split.mjs';

export const proof7PinLimits = Object.freeze({
  lease_s: 90, loss_margin_s: 15, loss_due_s: 105, halt_bound_ns: '2200000000',
  split_at_min_s: 45, split_at_max_s: 80, split_at_default_s: 70, heal_by_s: 100,
  silence_guest_s: 300, silence_spare_s: 30, voter_guest_s: 45, voter_reverse_guest_s: 60, hold_s: 10,
  leader_s: 20, stable_reads: 2,
  pin_by_s: 150, reservation_guard_s: 25, pin_poll_s: 2,
  final_min_s: 130, final_max_s: 280, final_default_s: 160, final_guest_margin_s: 15, cut_end_margin_s: 10,
  round_s: 2, settle_s: 6, ready_s: 60, heal_wait_s: 90, child_margin_s: 30, ping_count: 5,
  pin_reads: 4, pin_gap_s: 3, after_reads: 2, retain_s: 10, clock_margin_s: 1, mesh_recovery_s: 45,
});
export const proof7PinExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-two-voter-split-with-pin';
const scope = 'D106 Linux rehearsal on one Mac: two control voters and two VM hosts in nested-KVM guests. ' +
  'Every cut is a lab packet or Raft request cut inside the guests.';
export const proof7PinClaim = Object.freeze({
  proves: [
    'The leader A pinned its own appended loss confirmation for the silent target host while the follower B, ' +
      'holding a real reservation for that host from a promise it signed during an earlier voter cut, reported no ' +
      'pin and neither voter had applied the confirmation; A stayed leader in the same term across that heal.',
    'With A split from B, both hosts cut from B and the target restored to A, A kept exactly that pin and B none ' +
      'in every fresh report, and no loss was committed and nothing replaced either execution before the heal.',
    'The target host\'s own supervisor stopped the target execution within the halt bound after the installed due ' +
      'of its last applied deadline, and it stayed stopped.',
    'The bystander host kept its execution running past its last ordinary grant plus the loss margin on ' +
      'continuations its supervisor verified and installed from A\'s reserved promises alone.',
  ],
  does_not_prove: [
    'That no pin or leader change occurred between two status samples, about two seconds apart.',
    'That the target stops because of the pin rather than a lack of any other promise: B was unreachable, so the ' +
      'only voter the target reached was A. The pin is shown directly in A\'s status, not inferred from the stop.',
    'That no replacement could start: each host has the budget of one lab VM, so a replacement had no room.',
    'The power-off, recovery by approval or the rejoin in item 7.',
    'Real machines, real clocks or a home network (D106).',
  ],
});
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const hex64 = /^[0-9a-f]{64}$/;
const invocation = /^[0-9a-f]{32}$/;
const overlay = /^[0-9a-f:]{2,39}$/;
const slots = ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-h1', 'cnv-lab-h2'];
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const maxOf = values => values.reduce((a, b) => (a > b ? a : b));
const minOf = values => values.reduce((a, b) => (a < b ? a : b));
const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

function need(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['receipt', 'workload', 'bystander-workload', 'split-at-s', 'final-s'];

export function parseProof7PinArgs(argv) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    need(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  need(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of options.slice(0, 3)) need(flags[name], `--${name} is required.`);
  const whole = name => {
    if (!Object.hasOwn(flags, name)) return undefined;
    need(/^[1-9][0-9]{0,3}$/.test(flags[name]), `--${name} takes whole seconds.`);
    return Number(flags[name]);
  };
  return { receiptPath: flags.receipt, workload: flags.workload, bystander: flags['bystander-workload'],
    splitAtS: whole('split-at-s'), finalS: whole('final-s'), output: positional[0] };
}

// The proof 7 split receipt checks, plus the lab loss timing bootstrap and
// the lab timing profile control the pair profile needs, and one protected
// workload for each host.
export function proof7PinPlan(receipt, { workload, bystander, splitAtS, finalS, receiptPath }) {
  const base = proof7SplitPlan(receipt, { workload, receiptPath });
  need(receipt.bootstrap_options?.labLossTiming === true,
    'The pinned case needs a qualified loss: deploy with --lab-loss-timing and apply the pair profile.');
  const controls = receipt.lab_controls;
  need(controls !== null && typeof controls === 'object' && controls.lossTimingProfile === true &&
    typeof controls.raftCuts === 'boolean',
  'The receipt must record lab_controls with lossTimingProfile true; deploy with --lab-loss-profile.');
  need(typeof bystander === 'string' && uuid.test(bystander) && bystander !== workload,
    'Expected a second, different replica reservation UUID for the bystander host\'s VM.');
  splitAtS ??= proof7PinLimits.split_at_default_s;
  need(Number.isSafeInteger(splitAtS) && splitAtS >= proof7PinLimits.split_at_min_s &&
    splitAtS <= proof7PinLimits.split_at_max_s,
  `--split-at-s is ${proof7PinLimits.split_at_min_s} to ${proof7PinLimits.split_at_max_s} seconds.`);
  finalS ??= proof7PinLimits.final_default_s;
  need(Number.isSafeInteger(finalS) && finalS >= proof7PinLimits.final_min_s && finalS <= proof7PinLimits.final_max_s,
    `--final-s is ${proof7PinLimits.final_min_s} to ${proof7PinLimits.final_max_s} seconds.`);
  const { cutS, ...rest } = base;
  return { ...rest, bystander, splitAtS, finalS,
    voterCut: controls.raftCuts ? 'raft-requests-one-way' : 'paths' };
}

export const defaultIo = splitIo;

// Only these status fields leave the runner's memory for the evidence file.
export const proof7PinStatusRecord = state => ({
  boot_id: state?.boot_id ?? null, service_state: state?.service_state ?? null,
  daemonRunning: state?.daemonRunning ?? null, raftRunning: state?.raftRunning ?? null,
  raftLeader: state?.raftLeader ?? null, renewalRosterPin: state?.renewalRosterPin ?? null,
  bootstrapOptions: state?.bootstrapOptions ?? null, observedAt: state?.observedAt ?? null,
  mesh_gate: state?.mesh?.gate ?? null,
  lastApplied: state?.lastApplied ?? null, sampled_realtime_ns: state?.sampled_realtime_ns ?? null,
  ...(state && Object.hasOwn(state, 'lossTiming') && { lossTiming: state.lossTiming }),
  ...(state && Object.hasOwn(state, 'lossPins') && { lossPins: state.lossPins }),
});

// A committed measured-lab profile summary as status --local reports it.
export function proof7PinTiming(value) {
  return value !== null && typeof value === 'object' && value.status === 'applied' &&
    Object.keys(value).sort().join(' ') === 'meshDrain provenance sha256 status version' &&
    value.provenance === 'measured-lab' && typeof value.version === 'string' && ns.test(value.version) &&
    typeof value.sha256 === 'string' && hex64.test(value.sha256) && typeof value.meshDrain === 'boolean';
}

// Exactly one unresolved pin, for the named host incarnation, or null.
export function proof7PinExact(value, host, incarnation) {
  if (proof7SplitLossPins(value) !== 'pinned' || value.count !== 1 || !Array.isArray(value.oldest) ||
      value.oldest.length !== 1) return null;
  const [pin] = value.oldest;
  if (!Number.isSafeInteger(pin?.index) || pin.index <= 0 || pin.nodeId !== host ||
      !Number.isSafeInteger(pin.incarnation) || String(pin.incarnation) !== String(incarnation)) return null;
  return { index: pin.index, nodeId: pin.nodeId, incarnation: pin.incarnation };
}

const agreedLeader = (states, voters) => {
  const [a, b] = voters.map(slot => states?.[slot.guest]?.raftLeader);
  return a?.status === 'known' && b?.status === 'known' && a.nodeId === b.nodeId && a.term === b.term ? a : null;
};
// A known leader any fresh status names that is not A in its original term.
const otherLeader = (states, voters, leader) => {
  for (const slot of voters) {
    const state = states?.[slot.guest];
    if (!proof7SplitStatusFresh(state, slot)) continue;
    const seen = state.raftLeader;
    if (seen?.status === 'known' && (seen.nodeId !== leader.nodeId || seen.term !== leader.term)) {
      return `${slot.guest} reported leader ${seen.nodeId} in term ${seen.term}`;
    }
  }
  return null;
};
const heartbeatKeys = ['installation', 'host', 'workload', 'execution', 'epoch', 'incarnation', 'generation', 'supervisor',
  'challenge', 'sent_ns', 'duration_ns', 'deadline_ns'];
const recordKey = row => `${row?.challenge}/${row?.sent_ns}`;
const countOf = (rows, condition, node) => (Array.isArray(rows) ? rows.filter(row => row.condition === condition &&
  row.node === node).length : 0);

// The pings each stage takes and what each must show. 'open' needs replies
// and 'cut' none.
export function proof7PinPings(roles, stage) {
  const { a, b, target, bystander } = roles;
  const rows = [];
  const add = (from, to, kind, expect) => rows.push({ from, to, kind, expect });
  const pair = expect => {
    add(a, b, 'underlay', expect);
    add(b, a, 'underlay', expect);
    add(a, b, 'overlay', expect);
    add(b, a, 'overlay', expect);
  };
  switch (stage) {
    case 'before':
    case 'healed':
      pair('open');
      for (const host of [target, bystander]) for (const voter of [a, b]) add(host, voter, 'underlay', 'open');
      break;
    case 'silence':
      add(target, a, 'underlay', 'cut');
      add(target, b, 'underlay', 'open');
      add(bystander, a, 'underlay', 'open');
      add(bystander, b, 'underlay', 'open');
      add(a, b, 'underlay', 'open');
      break;
    case 'voter':
      // Kept short: the voter cut may heal seconds after it starts.
      pair('cut');
      add(target, b, 'underlay', 'open');
      break;
    case 'final':
    case 'final-late':
      pair('cut');
      for (const host of [target, bystander]) {
        add(host, a, 'underlay', 'open');
        add(host, b, 'underlay', 'cut');
        add(b, host, 'underlay', 'cut');
      }
      break;
    default: throw new Error('unknown ping stage ' + stage);
  }
  return rows;
}

export async function runProof7Pin(plan, io, output) {
  const { guests, voters, hosts } = plan;
  const limits = proof7PinLimits;
  const abort = new AbortController();
  const children = [];
  const faults = {};
  const evidence = {
    label, scope, claim: proof7PinClaim, run_id: io.id(),
    revision: plan.receipt.commit, build_sha256: plan.receipt.build_sha256, installation_id: plan.receipt.installation_id,
    receipt_path: plan.receiptPath, workloads: { target: plan.workload, bystander: plan.bystander },
    split_at_s: plan.splitAtS, final_s: plan.finalS, voter_cut: plan.voterCut, roster_revision: plan.rosterRevision,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, statuses: { before: {}, before_cut: {}, after: [] }, scopes: { before: {}, after: {} },
    baseline: {}, pings: [], faults: {}, rounds: [], sequence: {}, receipts: {}, supervisor: { before: {} }, conditions: {},
    promises: {}, continuations: {}, clocks: {}, errors: [],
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
  const settled = async fn => {
    const result = await timed(fn);
    return result.error ? { error: result.error } : result.value;
  };
  const calibrate = async slot => {
    const { discipline } = await io.deploy(slot, 'proof4-clock');
    const capture = phase1ClockCapture(slot.boot_id, discipline, io.hrtime);
    for (;;) {
      let pending;
      capture.request(() => { pending = io.deploy(slot, 'proof4-clock'); });
      const sample = await pending;
      need(same(sample.discipline, discipline), 'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const since = {};
  const dir = name => join(output, name);
  const now = () => io.hrtime();
  const interrupted = () => need(!abort.signal.aborted, 'Interrupted.');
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
    const fault = { key, record, done, settled: () => Object.hasOwn(record, 'mac_exited_ns') };
    if (!key.startsWith('heal-')) faults[key] = fault;
    return fault;
  };
  const waitFor = async (check, ms, message) => {
    const end = now() + BigInt(ms) * 1_000_000n;
    while (!abort.signal.aborted && now() < end) {
      const result = await check();
      if (result) return result;
      await io.sleep(500, abort.signal);
    }
    throw new Error(abort.signal.aborted ? 'Interrupted.' : message);
  };
  // Ends the bound's timer with the wait, so it cannot hold the process open.
  const within = async (done, ms) => {
    const ended = new AbortController();
    try { await Promise.race([done, io.sleep(ms, ended.signal)]); }
    finally { ended.abort(); }
  };
  // A cut is confirmed once its run log names its ID and every actor's
  // guest log reports that ID ready.
  const confirm = async (fault, actors) => {
    await waitFor(() => {
      const log = parseRunLog(io.readText(join(dir(fault.key), 'run.log')));
      if (fault.settled()) throw new Error(`The ${fault.key} cut ended before it was confirmed.`);
      if (invocation.test(log.id ?? '') && actors.every(slot =>
        new RegExp(` id=${log.id} ready$`, 'm').test(io.readText(join(dir(fault.key), slot.guest + '.log'))))) {
        fault.record.id = log.id;
        fault.record.mac_confirmed_ns = String(io.hrtime());
        return true;
      }
    }, limits.ready_s * 1000, `The ${fault.key} cut was not confirmed active.`);
    return BigInt(fault.record.mac_confirmed_ns);
  };
  // Heal one cut by its ID and wait for the lab to confirm it. A cut whose
  // ID never appeared ends at its own guest deadline.
  const heal = async key => {
    const fault = faults[key];
    if (!fault || fault.settled() || fault.record.mac_heal_requested_ns) return;
    fault.record.mac_heal_requested_ns = String(io.hrtime());
    const id = fault.record.id ?? parseRunLog(io.readText(join(dir(key), 'run.log'))).id;
    if (!invocation.test(id ?? '')) return;
    const healing = startFault(`heal-${key}`, ['fault-heal', id]);
    await within(healing.done, limits.heal_wait_s * 1000);
    await within(fault.done, limits.heal_wait_s * 1000);
  };
  const roles = {};
  let overlays;
  const addressOf = (from, to, kind) => (kind === 'underlay' ? to.management_ipv4 : overlays?.[from.guest]?.[to.guest]);
  const pingSet = async stage => {
    // A ping begun as soon as the Mac sees the cut can map back across its
    // start on the guest's calibrated clock. Keep the full interval check.
    if (['silence', 'voter', 'final'].includes(stage)) await io.sleep(limits.clock_margin_s * 1000, abort.signal);
    for (const row of proof7PinPings(roles, stage)) {
      const address = addressOf(row.from, row.to, row.kind);
      const result = await timed(() => io.ping(row.from, row.kind, address, limits.ping_count));
      evidence.pings.push({ stage, from: row.from.guest, to: row.to.guest, kind: row.kind, expect: row.expect, address,
        mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns,
        ...(result.error ? { error_call: result.error } : result.value) });
    }
  };
  const readStatuses = async () => Object.fromEntries(await Promise.all(voters.map(async slot => {
    const result = await timed(() => io.split(slot, 'status'));
    return [slot.guest, result.error ? { error: result.error, mac_sent_ns: result.mac_sent_ns }
      : { ...proof7PinStatusRecord(result.value), mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns }];
  })));
  const readScopes = async () => Object.fromEntries(await Promise.all(hosts.map(async slot => {
    const result = await timed(() => io.guest(slot, 'host'));
    const value = result.value;
    return [slot.guest, result.error || !Array.isArray(value?.scopes) ? { error: result.error ?? 'invalid host read' }
      : { scopes: value.scopes, before: value.before, after: value.after, mac_sent_ns: result.mac_sent_ns,
        mac_received_ns: result.mac_received_ns }];
  })));
  const readConditions = async list => Object.fromEntries(await Promise.all(list.map(async slot =>
    [slot.guest, await settled(() => io.guest(slot, 'conditions', since[slot.guest]))])));
  // One observation round of a phase; extra reads join the status reads.
  const round = async (phase, extra = {}) => {
    const row = { phase, index: evidence.rounds.filter(r => r.phase === phase).length, utc: io.utc(),
      mac_sent_ns: String(now()) };
    const names = Object.keys(extra);
    const [status, scopes, ...rest] = await Promise.all([readStatuses(), readScopes(), ...names.map(name => extra[name]())]);
    Object.assign(row, { status, scopes }, Object.fromEntries(names.map((name, i) => [name, rest[i]])));
    row.mac_received_ns = String(now());
    evidence.rounds.push(row);
    return row;
  };
  // Sleep the rest of one polling period after a round.
  const pace = async (row, period) => {
    const spent = (now() - BigInt(row.mac_sent_ns)) / 1_000_000n;
    const rest = BigInt(period * 1000) - spent;
    if (rest > 0n) await io.sleep(Number(rest), abort.signal);
  };

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  try {
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => need(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    const states = await Promise.all(guests.map(slot => (slot.role === 'control' ? io.split(slot, 'status')
      : io.deploy(slot, 'status'))));
    const units = await Promise.all(guests.map(slot => io.deploy(slot, 'host-loss-units')));
    guests.forEach((slot, i) => {
      need(states[i].boot_id === slot.boot_id && states[i].service_state === 'active' &&
        units[i].boot_id === slot.boot_id && units[i].core?.active === 'active' && invocation.test(units[i].core.invocation ?? '') &&
        (slot.role !== 'host' || (units[i].supervisor?.active === 'active' && invocation.test(units[i].supervisor.invocation ?? ''))) &&
        ns.test(units[i].realtime_ns ?? ''), `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.identities.before[slot.guest] = { boot_id: units[i].boot_id, realtime_ns: units[i].realtime_ns,
        core: units[i].core, supervisor: units[i].supervisor };
      since[slot.guest] = sinceOf(units[i].realtime_ns);
    });
    const voterStates = Object.fromEntries(voters.map(slot => [slot.guest, states[guests.indexOf(slot)]]));
    for (const slot of voters) {
      const state = voterStates[slot.guest];
      evidence.statuses.before[slot.guest] = proof7PinStatusRecord(state);
      need(state.bootstrapOptions?.ordinaryRenewal === true && state.bootstrapOptions.protectedHostFailover === true &&
        state.bootstrapOptions.labLossTiming === true,
      `${slot.guest}: local status does not show ordinary renewal, protected host failover and lab loss timing.`);
      need(state.renewalRosterPin != null && authorityChange(state, plan.rosterRevision) === null,
        `${slot.guest}: the renewal roster pin is not the receipt's settled revision.`);
      need(proof7SplitLossPins(state.lossPins) !== 'pinned', `${slot.guest} already holds a loss pin; the run needs none.`);
      need(proof7PinTiming(state.lossTiming), `${slot.guest}: status does not report a committed measured-lab loss ` +
        'timing profile; apply the pair profile first.');
    }
    const [c1, c2] = voters;
    need(same(voterStates[c1.guest].lossTiming, voterStates[c2.guest].lossTiming),
      'The voters report different committed loss timing profiles.');
    evidence.loss_timing = voterStates[c1.guest].lossTiming;
    const leader = agreedLeader(voterStates, voters);
    need(leader && voters.some(slot => slot.node_id === leader.nodeId), 'c1 and c2 do not agree on one known leader.');
    evidence.leader_before = leader;
    const a = voters.find(slot => slot.node_id === leader.nodeId);
    const b = voters.find(slot => slot !== a);
    // Each workload's execution from A's own grants: one host each.
    const grantOf = (rows, workload) => {
      const grant = rows.findLast(row => row.workloadId === workload && row.stage === 'renewal' && row.outcome === 'granted' &&
        hosts.some(host => row.sender?.nodeId === host.node_id && row.hostBootId === host.boot_id) && uuid.test(row.executionId ?? ''));
      need(grant, `The leader has no renewal grant for workload ${workload} from either host.`);
      need(!rows.some(row => row.workloadId === workload && row.executionId !== grant.executionId && row.outcome === 'granted'),
        `Another execution of workload ${workload} holds a recent grant.`);
      return grant;
    };
    const targetRows = await io.guest(a, 'receipts', plan.workload, since[a.guest]);
    const bystanderRows = await io.guest(a, 'receipts', plan.bystander, since[a.guest]);
    need(Array.isArray(targetRows) && Array.isArray(bystanderRows), 'The leader\'s heartbeat receipts are unreadable.');
    const targetGrant = grantOf(targetRows, plan.workload);
    const bystanderGrant = grantOf(bystanderRows, plan.bystander);
    const target = hosts.find(host => host.node_id === targetGrant.sender.nodeId);
    const bystander = hosts.find(host => host.node_id === bystanderGrant.sender.nodeId);
    need(target !== bystander, 'Both workloads run on one host; the pinned case needs one protected VM on each host.');
    Object.assign(roles, { a, b, target, bystander });
    evidence.roles = { leader: a.guest, follower: b.guest, target: target.guest, bystander: bystander.guest };
    evidence.executions = { target: targetGrant.executionId, bystander: bystanderGrant.executionId };
    for (const [slot, execution] of [[target, targetGrant.executionId], [bystander, bystanderGrant.executionId]]) {
      const supervised = await io.guest(slot, 'supervisor', since[slot.guest]);
      evidence.supervisor.before[slot.guest] = supervised;
      need(Array.isArray(supervised) && supervised.some(row => row.event === 'deadline' && row.execution === execution &&
        row.boot === slot.boot_id && ns.test(row.deadline_ns ?? '')) &&
        !supervised.some(row => row.event === 'stop' && row.execution === execution),
      `${slot.guest}: the supervisor has no live deadline for its protected execution.`);
    }
    const scopes = await readScopes();
    evidence.scopes.before = scopes;
    const populated = (scopeRead, execution) => scopeRead?.scopes?.some(row => row.execution === execution && row.populated === true);
    need(populated(scopes[target.guest], targetGrant.executionId) && populated(scopes[bystander.guest], bystanderGrant.executionId) &&
      !populated(scopes[bystander.guest], targetGrant.executionId) && !populated(scopes[target.guest], bystanderGrant.executionId),
    'Each protected execution must be populated on its own host alone.');
    const conditions = await readConditions(voters);
    evidence.baseline.conditions = conditions;
    for (const slot of voters) {
      need(Array.isArray(conditions[slot.guest]), `${slot.guest}: loss conditions are unreadable.`);
      const settledLoss = conditions[slot.guest].find(row => ['protected_host_loss_recorded', 'protected_vm_replacement']
        .includes(row.condition));
      need(!settledLoss, `${slot.guest} journalled ${settledLoss?.condition} for node ${settledLoss?.node}; the run needs ` +
        'no recorded loss.');
    }
    evidence.baseline.suspects = countOf(conditions[a.guest], 'protected_host_suspect', target.node_id);
    overlays = {};
    for (const slot of [a, b]) {
      const state = voterStates[slot.guest];
      const peer = slot === a ? b : a;
      overlays[slot.guest] = { [peer.guest]: state.mesh?.peers?.find(row => row.nodeId === peer.node_id)?.overlayAddress };
    }
    need(overlay.test(overlays[a.guest][b.guest] ?? '') && overlay.test(overlays[b.guest][a.guest] ?? ''),
      'The voters do not report each other\'s overlay addresses.');
    evidence.overlays = overlays;
    await pingSet('before');
    need(evidence.pings.every(row => row.received > 0), 'A pre-test ping failed; a voter or host path is not available.');
    for (const slot of guests) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    await io.sleep(limits.settle_s * 1000, abort.signal);
    need(!abort.signal.aborted, 'Interrupted before any fault.');
    for (let attempt = 0; ; attempt++) {
      const status = await readStatuses();
      evidence.statuses.before_cut = status;
      for (const slot of voters) {
        need(!(proof7SplitStatusFresh(status[slot.guest], slot) && proof7SplitLossPins(status[slot.guest].lossPins) === 'pinned'),
          `${slot.guest} reported a loss pin before the first cut; the run needs none.`);
      }
      if (voters.every(slot => proof7SplitStatusFresh(status[slot.guest], slot) &&
          proof7SplitLossPins(status[slot.guest].lossPins) === 'none') && same(agreedLeader(status, voters), leader)) break;
      need(attempt + 1 < limits.pin_reads, 'A voter gave no fresh status with lossPins none and the same leader before ' +
        'the first cut.');
      await io.sleep(limits.pin_gap_s * 1000, abort.signal);
      need(!abort.signal.aborted, 'Interrupted before any fault.');
    }

    // 1. Silence: cut the target host from A on both paths.
    phase = 'silence';
    evidence.started_utc = io.utc();
    const silence = startFault('silence', ['fault-group', target.guest, a.guest, 'paths', plan.receiptPath, dir('silence'),
      String(limits.silence_guest_s)]);
    const t0 = await confirm(silence, [target]);
    await pingSet('silence');
    for (;;) {
      interrupted();
      const row = await round('silence', { conditions: () => readConditions([a]) });
      const other = otherLeader(row.status, voters, leader);
      need(!other, `${other} before the voter cut.`);
      need(!voters.some(slot => proof7SplitStatusFresh(row.status[slot.guest], slot) &&
        proof7SplitLossPins(row.status[slot.guest].lossPins) === 'pinned'), 'A voter reported a pin before the voter cut.');
      if (!evidence.sequence.suspect_mac_ns &&
          countOf(row.conditions[a.guest], 'protected_host_suspect', target.node_id) > evidence.baseline.suspects) {
        evidence.sequence.suspect_mac_ns = row.mac_received_ns;
      }
      if (evidence.sequence.suspect_mac_ns && now() >= t0 + seconds(plan.splitAtS)) break;
      need(now() < t0 + seconds(limits.split_at_max_s), `${a.guest} journalled no new suspect for ${target.guest} within ` +
        `${limits.split_at_max_s} s of the silence cut.`);
      await pace(row, limits.round_s);
    }

    // 2. Voter cut, held until B signs a reserved promise for the target and
    // the target's supervisor installs the continuation.
    phase = 'voter-cut';
    const execution = evidence.executions.target;
    const [promisesBefore, continuationsBefore] = await Promise.all([
      settled(() => io.split(b, 'promises', plan.workload, since[b.guest])),
      settled(() => io.split(target, 'continuations', plan.workload, since[target.guest])),
    ]);
    need(Array.isArray(promisesBefore?.records) && Array.isArray(continuationsBefore?.records),
      'The follower\'s promise records or the target\'s continuation records are unreadable before the voter cut.');
    evidence.baseline.promises = promisesBefore;
    evidence.baseline.continuations = continuationsBefore;
    const seenPromises = new Set(promisesBefore.records.map(recordKey));
    const seenContinuations = new Set(continuationsBefore.records.map(recordKey));
    let t1;
    if (plan.voterCut === 'raft-requests-one-way') {
      // A's requests to B, then B's requests to A: healing A to B first lets
      // B accept A's term before it can campaign.
      // Both start together, so the voter cut is in place well before A's
      // loss wait can complete.
      const forward = startFault('voter-a', ['fault-group', a.guest, b.guest, 'raft-requests-one-way', plan.receiptPath,
        dir('voter-a'), String(limits.voter_guest_s)]);
      const reverse = startFault('voter-b', ['fault-group', b.guest, a.guest, 'raft-requests-one-way', plan.receiptPath,
        dir('voter-b'), String(limits.voter_reverse_guest_s)]);
      t1 = maxOf(await Promise.all([confirm(forward, [a]), confirm(reverse, [b])]));
    } else {
      const cut = startFault('voter', ['fault-group', a.guest, b.guest, 'paths', plan.receiptPath, dir('voter'),
        String(limits.voter_guest_s)]);
      t1 = await confirm(cut, [a]);
      await pingSet('voter');
    }
    let sentFrom = null;
    for (;;) {
      interrupted();
      const row = await round('voter', {
        promises: () => settled(() => io.split(b, 'promises', plan.workload, since[b.guest])),
        continuations: () => settled(() => io.split(target, 'continuations', plan.workload, since[target.guest])),
      });
      // A retry can carry the heartbeat recorded when silence first began.
      // Its due can precede the pin even if B signs it inside the voter cut.
      // Wait for a request made since the first host read under this cut.
      const sample = row.scopes[target.guest]?.before;
      if (sentFrom === null && sample?.boot === target.boot_id && big(sample.boottime_ns) !== null) {
        sentFrom = BigInt(sample.boottime_ns) + 10_000_000n; // /proc/uptime truncates to 10 ms
      }
      const promise = (row.promises?.records ?? []).findLast(record => !seenPromises.has(recordKey(record)) &&
        sentFrom !== null && big(record.sent_ns) !== null && BigInt(record.sent_ns) >= sentFrom &&
        record.issuer === b.node_id && record.host === target.node_id && record.execution === execution &&
        record.host_boot === target.boot_id);
      const continuation = promise && (row.continuations?.records ?? []).find(record => !seenContinuations.has(recordKey(record)) &&
        record.execution === execution && record.challenge === promise.challenge && record.sent_ns === promise.sent_ns &&
        ns.test(record.installed_ns ?? '') && String(record.issuers).split(',').includes(b.node_id));
      if (continuation) {
        evidence.sequence.reservation = { promise, continuation, mac_ns: row.mac_received_ns };
        // The last ping, signature and installation must all map inside
        // the cut. Allow for calibration error on the trailing edge too.
        await io.sleep(limits.clock_margin_s * 1000, abort.signal);
        interrupted();
        need(now() < t0 + seconds(limits.heal_by_s), 'The reservation arrived too late to heal the voter cut in time.');
        break;
      }
      need(now() < t0 + seconds(limits.heal_by_s), `${b.guest} signed no new reserved promise for ${target.guest} that its ` +
        `supervisor installed on a new heartbeat within ${limits.heal_by_s} s of the silence cut.`);
      await pace(row, limits.round_s);
    }

    const incarnation = evidence.sequence.reservation.promise.incarnation;
    // What no sample from here to the pin may show. Returns A's exact pin once
    // A reports it.
    const gate = (row, when) => {
      const other = otherLeader(row.status, voters, leader);
      need(!other, `${other} ${when}.`);
      for (const slot of voters) {
        need(countOf(row.conditions[slot.guest], 'protected_host_loss_recorded', target.node_id) === 0,
          `${slot.guest} recorded ${target.guest} lost before A's pin was observed.`);
      }
      const [seenA, seenB] = [row.status[a.guest], row.status[b.guest]];
      need(!(proof7SplitStatusFresh(seenB, b) && proof7SplitLossPins(seenB.lossPins) === 'pinned'),
        `${b.guest}, which holds the reservation, reported a loss pin.`);
      if (!(proof7SplitStatusFresh(seenA, a) && proof7SplitLossPins(seenA.lossPins) === 'pinned')) return null;
      const pin = proof7PinExact(seenA.lossPins, target.node_id, incarnation);
      need(pin, `${a.guest} reported a pin that is not exactly one for ${target.guest} incarnation ${incarnation}.`);
      return pin;
    };

    // 3. Heal the voters, A to B first where the Raft cut allows it.
    phase = 'voter-heal';
    if (plan.voterCut === 'raft-requests-one-way') {
      await heal('voter-a');
      need(faults['voter-a'].settled() && faults['voter-a'].record.exit_code === 0,
        'The lab did not confirm that A to B was open.');
      // Only A's requests pass now, so B takes A's appends but cannot confirm
      // A as its leader. Hold that for a fixed time instead of waiting for B.
      phase = 'hold';
      const reverse = faults['voter-b'];
      const reverseEnd = BigInt(reverse.record.mac_spawned_ns) + seconds(limits.voter_reverse_guest_s);
      const holdEnd = now() + seconds(limits.hold_s);
      for (;;) {
        interrupted();
        const row = await round('hold', { conditions: () => readConditions(voters) });
        gate(row, 'during the one-way hold');
        need(!reverse.settled() && now() < reverseEnd, 'The B to A cut ended before the one-way hold did.');
        const rest = (holdEnd - now() + 999_999n) / 1_000_000n;
        if (rest <= 0n) break;
        await io.sleep(Math.min(Number(rest), limits.round_s * 1000), abort.signal);
      }
      phase = 'voter-heal';
      await heal('voter-b');
    } else {
      await heal('voter');
    }
    let stable = 0;
    const leaderEnd = now() + seconds(limits.leader_s);
    for (;;) {
      interrupted();
      const row = await round('heal');
      const other = otherLeader(row.status, voters, leader);
      need(!other, `${other} after the voter heal; A did not stay leader in its term.`);
      stable = voters.every(slot => proof7SplitStatusFresh(row.status[slot.guest], slot)) &&
        same(agreedLeader(row.status, voters), leader) ? stable + 1 : 0;
      if (stable >= limits.stable_reads) break;
      need(now() < leaderEnd, 'The voters did not agree on A as leader in its term after the voter heal.');
      await pace(row, limits.round_s);
    }

    // 4. A's exact pin, B none, neither applied, polled every two seconds,
    // and bounded before B's reservation can drain.
    phase = 'pin';
    const pinEnd = minOf([t0 + seconds(limits.pin_by_s), t1 + seconds(limits.lease_s - limits.reservation_guard_s)]);
    for (;;) {
      interrupted();
      const row = await round('pin', { conditions: () => readConditions(voters) });
      const pin = gate(row, 'while waiting for the pin');
      if (pin) {
        const [seenA, seenB] = [row.status[a.guest], row.status[b.guest]];
        if (proof7SplitStatusFresh(seenB, b) && proof7SplitLossPins(seenB.lossPins) === 'none' &&
            Number.isSafeInteger(seenA.lastApplied) && Number.isSafeInteger(seenB.lastApplied) &&
            seenA.lastApplied < pin.index && seenB.lastApplied < pin.index &&
            voters.every(slot => Array.isArray(row.conditions[slot.guest]))) {
          evidence.sequence.pin = { ...pin, round: row.index, mac_ns: row.mac_received_ns,
            last_applied: { [a.guest]: seenA.lastApplied, [b.guest]: seenB.lastApplied } };
          break;
        }
      }
      need(now() < pinEnd, `${a.guest} showed no exact pin for ${target.guest} with ${b.guest} unpinned before B's ` +
        'reservation could drain.');
      await pace(row, limits.pin_poll_s);
    }

    // 5. The pinned topology at once: split A from B and both hosts from B,
    // then restore the target to A.
    phase = 'final';
    need(now() < BigInt(silence.record.mac_spawned_ns) + seconds(limits.silence_guest_s - limits.silence_spare_s),
      'The silence cut is too close to its guest deadline to start the final split.');
    const final = startFault('final', ['fault-group', [a, target, bystander].map(slot => slot.guest).join(','), b.guest,
      'paths', plan.receiptPath, dir('final'), String(plan.finalS + limits.final_guest_margin_s)]);
    const t2 = await confirm(final, [a, target, bystander]);
    need(!silence.settled() && t2 < BigInt(silence.record.mac_spawned_ns) + seconds(limits.silence_guest_s),
      'The silence cut was not shown active when the final split was confirmed.');
    await heal('silence');
    need(silence.settled() && silence.record.exit_code === 0, 'The lab did not confirm that the target was restored to A.');
    await pingSet('final');
    const finalEnd = minOf([t2 + seconds(plan.finalS - limits.cut_end_margin_s),
      BigInt(final.record.mac_spawned_ns) + seconds(plan.finalS + limits.final_guest_margin_s - limits.cut_end_margin_s)]);
    let late = false;
    while (!abort.signal.aborted && now() < finalEnd) {
      const row = await round('final', {
        units: () => Promise.all(guests.map(slot => settled(() => io.deploy(slot, 'host-loss-units')))),
        conditions: () => readConditions(voters),
      });
      row.units = Object.fromEntries(guests.map((slot, i) => [slot.guest, row.units[i].error ? row.units[i]
        : { boot_id: row.units[i].boot_id, core: row.units[i].core, supervisor: row.units[i].supervisor }]));
      if (!late && now() > t2 + seconds(limits.lease_s + limits.loss_margin_s)) {
        late = true;
        await pingSet('final-late');
      }
      await pace(row, limits.round_s);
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
      // Heal every cut still in place, newest first, even after an error or
      // a signal.
      const reached = phase;
      phase = 'heal';
      for (const key of ['final', 'voter-b', 'voter-a', 'voter', 'silence']) {
        try { await heal(key); } catch (error) { evidence.errors.push(`heal ${key}: ${error.message}`); }
      }
      if (!evidence.interrupted && evidence.executions && reached !== 'preflight') {
        phase = 'collect';
        // A healed network can carry Raft before both mesh gates reopen.
        // Observe recovery first, then test every route even on timeout.
        const end = now() + seconds(limits.mesh_recovery_s);
        while (!abort.signal.aborted && now() < end) {
          const status = await readStatuses();
          evidence.statuses.after.push({ utc: io.utc(), mac_sent_ns: String(now()), status });
          if (evidence.statuses.after.length >= limits.after_reads && agreedLeader(status, voters) &&
              voters.every(slot => proof7SplitStatusFresh(status[slot.guest], slot) &&
                status[slot.guest].mesh_gate === 'open')) break;
          await io.sleep(limits.pin_gap_s * 1000, abort.signal);
        }
        if (overlays) await pingSet('healed');
        for (const slot of guests) {
          const unit = await settled(() => io.deploy(slot, 'host-loss-units'));
          evidence.identities.after[slot.guest] = unit.error ? unit
            : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
        }
        evidence.scopes.after = await readScopes();
        for (const slot of voters) {
          evidence.receipts[slot.guest] = {};
          evidence.promises[slot.guest] = {};
          for (const workload of [plan.workload, plan.bystander]) {
            evidence.receipts[slot.guest][workload] = await settled(() => io.guest(slot, 'receipts', workload, since[slot.guest]));
            evidence.promises[slot.guest][workload] = await settled(() => io.split(slot, 'promises', workload, since[slot.guest]));
          }
          evidence.conditions[slot.guest] = await settled(() => io.guest(slot, 'conditions', since[slot.guest]));
        }
        for (const [slot, workload] of [[roles.target, plan.workload], [roles.bystander, plan.bystander]]) {
          evidence.supervisor[slot.guest] = await settled(() => io.guest(slot, 'supervisor', since[slot.guest]));
          evidence.continuations[slot.guest] = await settled(() => io.split(slot, 'continuations', workload, since[slot.guest]));
        }
        for (const slot of guests) {
          if (!evidence.clocks[slot.guest]?.before) continue;
          try { evidence.clocks[slot.guest].after = await calibrate(slot); }
          catch (error) { evidence.clocks[slot.guest].error = error.message; }
        }
      }
    }
  } catch (error) {
    evidence.errors.push(`${phase}: ${error.message}`);
  } finally {
    if (children.length) await within(Promise.all(children), limits.child_margin_s * 1000);
    for (const [key, record] of Object.entries(evidence.faults)) {
      if (!key.startsWith('heal-')) record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log?.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (evidence.status !== 'refused') {
      evidence.result = assessProof7Pin(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    evidence.cleanup = proof7PinCleanup(evidence);
    evidence.finished_utc = io.utc();
    io.write(join(output, 'proof7-pin.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

// Every cut the run started must have exited 0 with a run log reporting
// status 0, which the lab writes only after each guest confirmed cleanup.
export function proof7PinCleanup(evidence) {
  const result = { cuts: {} };
  for (const [key, record] of Object.entries(evidence.faults ?? {})) {
    if (key.startsWith('heal-')) continue;
    result.cuts[key] = record.exit_code === 0 && record.run_log?.status === '0' ? 'confirmed' : 'unconfirmed';
  }
  result.status = Object.values(result.cuts).includes('unconfirmed') ? 'unconfirmed' : 'confirmed';
  return result;
}

// A cut on the Mac's timeline: from the Mac's confirmation to the first of
// its heal request, its exit and its own guest deadline.
export function proof7PinWindow(evidence, key, { mode = 'paths', from, to } = {}) {
  const cut = evidence.faults?.[key];
  if (!(cut?.id && cut.run_log?.mode === mode && (from === undefined || cut.run_log.from === from) &&
      (to === undefined || cut.run_log.to === to))) return null;
  return confirmedFaultWindow(cut);
}

// Definite failures first; then any missing or unproven evidence makes the
// run inconclusive. A pass needs every check.
export function assessProof7Pin(plan, evidence) {
  const limits = proof7PinLimits;
  const { voters, hosts, guests } = plan;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const slotOf = guest => guests.find(slot => slot.guest === guest);
  const a = slotOf(evidence.roles?.leader);
  const b = slotOf(evidence.roles?.follower);
  const target = slotOf(evidence.roles?.target);
  const bystander = slotOf(evidence.roles?.bystander);
  const leader = evidence.leader_before;
  const execution = evidence.executions?.target;
  const witness = evidence.executions?.bystander;
  const result = (verdict, extra = {}) => ({
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes, ...extra,
    claim: verdict === 'passed' ? proof7PinClaim.proves : [], does_not_prove: proof7PinClaim.does_not_prove,
  });
  if (!(a && b && target && bystander && voters.includes(a) && voters.includes(b) && hosts.includes(target) &&
      hosts.includes(bystander) && leader && execution && witness)) {
    missing.push('The roles, leader or executions were never established.');
    return result(failures.length ? 'failed' : 'inconclusive');
  }
  const clocks = {};
  for (const slot of guests) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      need(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  const map = (slot, value, clock = 'boottime_ns') => {
    try { return value == null ? null : clocks[slot.guest]?.map(slot.boot_id, String(value), clock) ?? null; } catch { return null; }
  };
  const mapCondition = (slot, row) => (row?.boot === slot.boot_id.replaceAll('-', '') && big(row.monotonic_us) !== null
    ? map(slot, String(BigInt(row.monotonic_us) * 1000n), 'monotonic_ns') : null);
  const rounds = evidence.rounds ?? [];
  const phaseRounds = name => rounds.filter(row => row.phase === name);

  // Windows on the Mac's timeline.
  const silence = proof7PinWindow(evidence, 'silence', { from: target.guest, to: a.guest });
  if (!silence) missing.push(`The silence cut of ${target.guest} from ${a.guest} was not confirmed active.`);
  let voter = null;
  if (plan.voterCut === 'raft-requests-one-way') {
    const forward = proof7PinWindow(evidence, 'voter-a', { mode: 'raft-requests-one-way', from: a.guest, to: b.guest });
    const reverse = proof7PinWindow(evidence, 'voter-b', { mode: 'raft-requests-one-way', from: b.guest, to: a.guest });
    if (forward && reverse) voter = { from: maxOf([forward.from, reverse.from]), end: minOf([forward.end, reverse.end]) };
    // From the lab confirming A to B open to the heal request for a B to A cut
    // that was still in place.
    const opened = evidence.faults?.['voter-a']?.exit_code === 0 ? big(evidence.faults['voter-a'].mac_exited_ns) : null;
    const closing = big(evidence.faults?.['voter-b']?.mac_heal_requested_ns);
    if (!(reverse && opened !== null && closing === reverse.end && closing >= opened + seconds(limits.hold_s))) {
      missing.push(`A to B alone is not shown open for ${limits.hold_s} s before B to A healed.`);
    }
  } else {
    voter = proof7PinWindow(evidence, 'voter', { from: a.guest, to: b.guest });
  }
  if (!voter || voter.from >= voter.end) {
    missing.push(`The voter cut between ${a.guest} and ${b.guest} was not confirmed active.`);
    voter = null;
  }
  const finalCut = proof7PinWindow(evidence, 'final', { from: [a, target, bystander].map(slot => slot.guest).join(','),
    to: b.guest });
  if (!finalCut) missing.push('The final split was not confirmed active.');
  // Only A is reachable once the final split holds and the target is restored.
  const restored = big(evidence.faults?.silence?.mac_exited_ns);
  const healRequested = big(evidence.faults?.silence?.mac_heal_requested_ns);
  const final = finalCut && silence && silence.end > finalCut.from && healRequested !== null &&
    healRequested > finalCut.from && restored !== null && restored >= healRequested && restored < finalCut.end &&
    evidence.faults.silence.exit_code === 0
    ? { from: restored, end: finalCut.end } : null;
  if (finalCut && !final) missing.push('The target was not shown restored to A only after the final split held.');
  const inside = (window, at) => window && at && BigInt(at.earliest_ns) > window.from && BigInt(at.latest_ns) < window.end;
  const roundIn = (window, row) => window && big(row.mac_sent_ns) > window.from && big(row.mac_received_ns) < window.end;
  const finalHeal = big(evidence.faults?.final?.mac_heal_requested_ns) ?? big(evidence.faults?.final?.mac_exited_ns);

  // Topology, from pings placed inside each window on the sender's clock.
  const placedPing = (slot, row) => {
    if (!row || row.error_call || row.boot !== slot.boot_id) return null;
    const from = map(slot, row.started_boottime_ns);
    const to = big(row.finished_boottime_ns) === null ? null : map(slot, String(BigInt(row.finished_boottime_ns) + 10_000_000n));
    return from && to ? { earliest_ns: from.earliest_ns, latest_ns: to.latest_ns } : null;
  };
  const roles = { a, b, target, bystander };
  const topology = (stage, window, required = true) => {
    for (const expected of proof7PinPings(roles, stage)) {
      const row = (evidence.pings ?? []).find(ping => ping.stage === stage && ping.from === expected.from.guest &&
        ping.to === expected.to.guest && ping.kind === expected.kind);
      const shown = row && !row.error_call && (expected.expect === 'open' ? row.received > 0 : row.received === 0) &&
        (!window || inside(window, placedPing(expected.from, row)));
      if (row && !row.error_call && expected.expect === 'cut' && row.received > 0 && inside(window, placedPing(expected.from, row))) {
        missing.push(`A ${expected.kind} ping ${expected.from.guest} to ${expected.to.guest} succeeded during the ${stage} ` +
          'cut; the cut did not hold.');
      } else if (!shown && required) {
        missing.push(`The ${expected.kind} path ${expected.from.guest} to ${expected.to.guest} is not shown ` +
          `${expected.expect} during the ${stage} stage.`);
      }
    }
  };
  topology('silence', silence);
  if (plan.voterCut === 'paths') topology('voter', voter);
  else notes.push('The voter cut suppressed Raft requests only, so no ping can show it; B\'s signed promise shows it lacked ' +
    'fresh majority evidence.');
  topology('final', final);
  topology('final-late', final);
  topology('healed', null);
  if (finalCut && healRequested !== null && healRequested < finalCut.from) {
    missing.push('The target was restored to A before the final split held.');
  }

  // Heartbeat receipts on both voters, placed on the deciding voter's clock.
  const grants = { [execution]: [], [witness]: [] };
  const replacements = [];
  for (const slot of voters) {
    for (const workload of [plan.workload, plan.bystander]) {
      const rows = evidence.receipts?.[slot.guest]?.[workload];
      if (!Array.isArray(rows)) { missing.push(`${slot.guest}: no heartbeat receipts for workload ${workload}.`); continue; }
      for (const row of rows) {
        if (row.workloadId !== workload) continue;
        const at = row.received?.boot_id === slot.boot_id ? map(slot, row.received.boot_ns) : null;
        const own = workload === plan.workload ? execution : witness;
        if (row.executionId !== own) {
          if (['granted', 'ready'].includes(row.outcome)) replacements.push({ slot, row, at });
          continue;
        }
        if (row.outcome === 'granted') grants[own].push({ slot, row, at, deadline: big(row.grantDeadlineHostBootNs) });
      }
    }
  }
  for (const { slot, row, at } of replacements) {
    const text = `${slot.guest} answered ${row.stage} ${row.outcome} for execution ${row.executionId}`;
    if (!at) missing.push(`${text}, which is not placed on the run's timeline.`);
    else if (finalHeal === null || BigInt(at.earliest_ns) < finalHeal) failures.push(`${text} before the final heal.`);
    else notes.push(`${text} after the final heal.`);
  }
  for (const grant of grants[execution]) {
    if (inside(final, grant.at) || inside(finalCut, grant.at)) failures.push(`${grant.slot.guest} granted the pinned target ` +
      'during the final split.');
    else if (silence && grant.at && BigInt(grant.at.earliest_ns) > silence.from && (finalHeal === null ||
        BigInt(grant.at.earliest_ns) < finalHeal)) missing.push(`${grant.slot.guest} granted the target while it was cut ` +
      'from the leader; the silence is not shown.');
  }
  for (const grant of grants[witness]) {
    if (inside(final, grant.at)) failures.push(`${grant.slot.guest} granted the bystander during the final split, without a quorum.`);
  }
  const lastGrant = (own, host, before) => {
    const rows = grants[own].filter(grant => grant.at && before !== null && BigInt(grant.at.latest_ns) < before &&
      grant.deadline !== null && grant.row.hostBootId === host.boot_id);
    return rows.length ? rows.reduce((x, y) => (y.deadline > x.deadline ? y : x)) : null;
  };
  const targetGrant = lastGrant(execution, target, silence?.from ?? null);
  if (!targetGrant) missing.push('No ordinary grant to the target placed before the silence cut.');
  const bystanderGrant = lastGrant(witness, bystander, finalCut?.from ?? null);
  if (!bystanderGrant) missing.push('No ordinary grant to the bystander placed before the final split.');

  // A observed the silence before the voter cut, which began before A's
  // loss wait could complete.
  const suspects = (Array.isArray(evidence.conditions?.[a.guest]) ? evidence.conditions[a.guest] : []).filter(row => row.condition === 'protected_host_suspect' &&
    row.node === target.node_id).map(row => mapCondition(a, row)).filter(at => at && silence && BigInt(at.earliest_ns) > silence.from);
  if (!Array.isArray(evidence.conditions?.[a.guest])) missing.push(`${a.guest}: no loss conditions.`);
  else if (!suspects.length) missing.push(`${a.guest} is not shown journalling ${target.guest} suspect after the silence cut.`);
  else if (voter && !suspects.some(at => BigInt(at.latest_ns) < voter.from)) {
    missing.push(`${a.guest}'s suspect record is not placed before the voter cut.`);
  }
  if (voter && targetGrant?.at && voter.from >= BigInt(targetGrant.at.earliest_ns) + seconds(limits.loss_due_s)) {
    missing.push(`The voter cut began ${limits.loss_due_s} s or more after the target's last grant, when A's loss wait ` +
      'could already have completed.');
  }

  // Promise and continuation journals.
  const journal = (slot, readValue, what) => {
    if (!readValue || readValue.error || !Array.isArray(readValue.records) || readValue.boot !== slot.boot_id ||
        !Number.isSafeInteger(readValue.rejected) || typeof readValue.truncated !== 'boolean') {
      missing.push(`${slot.guest}: no ${what} read from this boot.`);
      return [];
    }
    if (readValue.truncated) missing.push(`${slot.guest}: the ${what} were truncated.`);
    if (readValue.rejected) notes.push(`${slot.guest}: ${readValue.rejected} malformed ${what} were not used.`);
    return readValue.records;
  };
  const voterIds = new Map(voters.map(slot => [slot.node_id, slot]));
  const supervised = (host, own) => {
    const rows = [evidence.supervisor?.before?.[host.guest], evidence.supervisor?.[host.guest]].filter(Array.isArray).flat()
      .filter(row => row.execution === own && row.boot === host.boot_id);
    if (!Array.isArray(evidence.supervisor?.[host.guest])) missing.push(`${host.guest}: no supervisor records after the run.`);
    return rows;
  };
  // Continuation records of one execution, each checked against its issuers'
  // reserved promise records as the proof 7 split does.
  const verify = (host, own, workload, lastDeadline, deadlines) => {
    const promises = Object.fromEntries(voters.map(slot =>
      [slot.guest, journal(slot, evidence.promises?.[slot.guest]?.[workload], `reserved promise records of ${workload}`)]));
    const records = journal(host, evidence.continuations?.[host.guest], 'continuation records');
    const checked = [];
    for (const row of records) {
      if (row.execution !== own) {
        failures.push(`${host.guest} installed a continuation for another execution ${row.execution} of its workload.`);
        continue;
      }
      const problems = [];
      if (row.boot !== host.boot_id || row.journal_boot !== host.boot_id) problems.push('another host boot');
      if (row.installation !== plan.receipt.installation_id || row.host !== host.node_id || row.workload !== workload) {
        problems.push('another installation, host or workload');
      }
      const [sent, duration, deadline, due] = [row.sent_ns, row.duration_ns, row.deadline_ns, row.due_ns].map(big);
      if ([sent, duration, deadline, due].includes(null) || duration === 0n || sent + duration !== deadline) {
        problems.push('its deadline is not its send time plus its duration');
      } else {
        if (due <= sent || due > deadline) problems.push('its installed due is outside its send time and deadline');
        if (lastDeadline === null || deadline <= lastDeadline) problems.push('its deadline is not later than the last grant');
      }
      if (!deadlines.has(row.deadline_ns)) problems.push('no supervisor deadline record names its deadline');
      const issuers = typeof row.issuers === 'string' ? row.issuers.split(',') : [];
      if (!issuers.length || !issuers.every(id => uuid.test(id)) || new Set(issuers).size !== issuers.length) {
        problems.push('its issuer list is empty or malformed');
      }
      for (const id of issuers.filter(issuer => uuid.test(issuer) && !voterIds.has(issuer))) {
        failures.push(`${host.guest}'s supervisor credited a promise from ${id}, which is not a deployed voter.`);
      }
      const installed = big(row.installed_ns) !== null && row.boot === host.boot_id ? map(host, row.installed_ns) : null;
      if (!installed) problems.push('its installation time is absent or not placed on the run\'s timeline');
      const signed = [];
      for (const id of issuers.filter(issuer => voterIds.has(issuer))) {
        const slot = voterIds.get(id);
        const matching = (promises[slot.guest] ?? []).filter(promise => promise.issuer === id && promise.host_boot === row.boot &&
          heartbeatKeys.every(key => promise[key] === row[key]));
        const placed = matching.map(promise => ({ promise, at: promise.boot === slot.boot_id && promise.journal_boot === slot.boot_id
          ? map(slot, promise.boot_ns) : null })).filter(({ at }) => at);
        const ordered = placed.filter(({ at }) => !installed || BigInt(at.earliest_ns) <= BigInt(installed.latest_ns));
        if (!matching.length) problems.push(`${slot.guest} journalled no reserved promise for this heartbeat`);
        else if (!placed.length) problems.push(`${slot.guest}'s reserved promise is not placed on the run's timeline`);
        else if (!ordered.length) problems.push(`${slot.guest}'s reserved promise was signed only after the installation`);
        else signed.push({ voter: slot.guest, signed_mac: ordered.at(-1).at, list: ordered.at(-1).promise.list });
      }
      checked.push({ challenge: row.challenge ?? null, sent_ns: row.sent_ns ?? null, deadline_ns: row.deadline_ns ?? null,
        due_ns: row.due_ns ?? null, installed_ns: row.installed_ns ?? null, issuers: issuers.map(id => voterIds.get(id)?.guest ?? id),
        installed_mac: installed, promises: signed, problems });
    }
    return checked;
  };

  // The reservation: B signed a reserved promise inside the voter cut and the
  // target's supervisor installed its continuation inside the cut too.
  const targetRows = supervised(target, execution);
  const targetDeadlines = new Set(targetRows.filter(row => row.event === 'deadline' && big(row.deadline_ns) !== null)
    .map(row => row.deadline_ns));
  const targetChecked = verify(target, execution, plan.workload, targetGrant?.deadline ?? null, targetDeadlines);
  // Every verified continuation B signed inside the voter cut counts; at
  // least one must also be installed inside it, as the run waited for.
  const reservations = targetChecked.filter(row => !row.problems.length && row.issuers.includes(b.guest) &&
    row.promises.some(promise => promise.voter === b.guest && inside(voter, promise.signed_mac)));
  const confirmed = reservations.some(row => inside(voter, row.installed_mac));
  for (const row of targetChecked) {
    if (row.problems.length && (!row.installed_mac || inside(voter, row.installed_mac) || inside(final, row.installed_mac))) {
      missing.push(`A target continuation (challenge ${row.challenge}) failed verification: ${row.problems.join('; ')}.`);
    }
    if (row.issuers.includes(a.guest) && silence && row.installed_mac && BigInt(row.installed_mac.latest_ns) > silence.from) {
      if (inside(final, row.installed_mac)) failures.push(`The target installed a continuation naming the pinned ${a.guest}.`);
      else missing.push(`The target installed a continuation from ${a.guest} while cut from it; the silence is not shown.`);
    } else if (inside(final, row.installed_mac) || inside(finalCut, row.installed_mac)) {
      missing.push(`The target installed a continuation during the final split from ${row.issuers.join(', ')}; the ` +
        `cut from ${b.guest} did not hold.`);
    }
  }
  const reservation = confirmed ? reservations.reduce((x, y) => (BigInt(y.deadline_ns) > BigInt(x.deadline_ns) ? y : x))
    : null;
  if (!reservation) {
    missing.push(`No verified continuation shows ${b.guest} signing a reserved promise for the target inside the voter cut ` +
      'and the target installing it inside the cut.');
  }
  const reservationEnd = reservation ? map(target, reservation.deadline_ns) : null;

  // A stayed leader in its term across the voter heal and until the final
  // split; any other known leader makes the pin unshown.
  if (plan.voterCut === 'raft-requests-one-way') {
    notes.push(`${b.guest} cannot confirm ${a.guest} as leader while its own requests are cut; the term is reconfirmed ` +
      'only after both directions healed.');
  }
  const heals = phaseRounds('heal');
  const steady = heals.slice(-limits.stable_reads);
  if (steady.length < limits.stable_reads || !steady.every(row => voters.every(slot => proof7SplitStatusFresh(row.status?.[slot.guest], slot)) &&
      same(agreedLeader(row.status, voters), leader))) {
    missing.push('Both voters are not shown agreeing on A as leader in its original term after the voter heal.');
  }
  for (const row of [...phaseRounds('silence'), ...phaseRounds('voter'), ...phaseRounds('hold'), ...heals,
    ...phaseRounds('pin'), ...phaseRounds('final')]) {
    const other = otherLeader(row.status, voters, leader);
    if (other) missing.push(`${other} in ${row.phase} round ${row.index}; the leader or term changed while the pin had to persist.`);
  }

  // The pin: in one round, A fresh with exactly one pin for the target, B
  // fresh with none, neither having applied it, before any loss committed.
  const incarnation = evidence.sequence?.reservation?.promise?.incarnation ?? null;
  const pinRound = phaseRounds('pin').find(row => row.index === evidence.sequence?.pin?.round) ?? null;
  let pin = null;
  if (!pinRound) missing.push(`${a.guest}'s pin for the target with ${b.guest} unpinned was never observed.`);
  else {
    const [seenA, seenB] = [pinRound.status?.[a.guest], pinRound.status?.[b.guest]];
    pin = proof7SplitStatusFresh(seenA, a) ? proof7PinExact(seenA.lossPins, target.node_id, incarnation) : null;
    if (!pin) missing.push(`${a.guest}'s status in pin round ${pinRound.index} does not show exactly one pin for the target.`);
    else if (!(proof7SplitStatusFresh(seenB, b) && proof7SplitLossPins(seenB.lossPins) === 'none')) {
      missing.push(`${b.guest}'s status in pin round ${pinRound.index} does not show lossPins none.`);
    } else if (!(Number.isSafeInteger(seenA.lastApplied) && Number.isSafeInteger(seenB.lastApplied) &&
        seenA.lastApplied < pin.index && seenB.lastApplied < pin.index)) {
      missing.push(`A voter had applied the pinned index ${pin.index} when the pin was observed.`);
    }
    if (voter && !(big(pinRound.mac_sent_ns) > voter.end)) missing.push('The pin was observed before the voter heal.');
    if (finalCut && !(big(pinRound.mac_received_ns) < finalCut.from)) missing.push('The pin was not observed before the final split.');
  }
  // No fresh report may name any pin other than A's exact pin once seen.
  const reports = [['before', evidence.statuses?.before], ['before the first cut', evidence.statuses?.before_cut],
    ...rounds.map(row => [`${row.phase} round ${row.index}`, row.status, row])];
  const pinSeenAt = big(pinRound?.mac_sent_ns ?? '');
  for (const [when, status, row] of reports) {
    for (const slot of voters) {
      const state = status?.[slot.guest];
      if (!proof7SplitStatusFresh(state, slot) && !(when === 'before' && state)) continue;
      const pins = proof7SplitLossPins(state.lossPins);
      if (pins !== 'pinned') continue;
      const exact = slot === a && pin && same(proof7PinExact(state.lossPins, target.node_id, incarnation), pin);
      if (!exact) missing.push(`${slot.guest} reported a different or unexpected loss pin ${when}.`);
      else if (row && pinSeenAt !== null && big(row.mac_sent_ns) < pinSeenAt) notes.push(`${a.guest} already showed the pin ${when}.`);
      else if (!row) missing.push(`${a.guest} reported the pin ${when}.`);
    }
  }

  // The final split: every round fresh on both voters, A with exactly the
  // same pin, B with none, and the same measured profile throughout.
  const finals = phaseRounds('final').filter(row => roundIn(final, row));
  if (final && !finals.length) missing.push('No observation round ran while only A was reachable.');
  for (const row of finals) {
    for (const slot of voters) {
      const state = row.status?.[slot.guest];
      if (!proof7SplitStatusFresh(state, slot)) { missing.push(`Final round ${row.index}: ${slot.guest} gave no fresh status.`); continue; }
      if (slot === a && !(pin && same(proof7PinExact(state.lossPins, target.node_id, incarnation), pin))) {
        missing.push(`Final round ${row.index}: ${a.guest} did not report exactly the observed pin.`);
      }
      if (slot === b && proof7SplitLossPins(state.lossPins) !== 'none') {
        missing.push(`Final round ${row.index}: ${b.guest} did not report lossPins none.`);
      }
    }
  }
  for (const [when, status] of reports) {
    for (const slot of voters) {
      const state = status?.[slot.guest];
      if (!state || state.error) continue;
      const changed = authorityChange(state, plan.rosterRevision);
      if (changed) failures.push(`${slot.guest} reported ${changed} ${when}.`);
      if (proof7SplitStatusFresh(state, slot) && !same(state.lossTiming, evidence.loss_timing)) {
        missing.push(`${slot.guest} reported another loss timing profile ${when}.`);
      }
    }
  }

  // Committed loss and replacement. Before the final heal a loss can commit
  // only if B accepted it during its own reservation or A committed it alone;
  // after the heal B's drained reservation lets the deferred loss commit.
  for (const slot of voters) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen)) { missing.push(`${slot.guest}: no loss conditions.`); continue; }
    for (const row of seen) {
      const at = mapCondition(slot, row);
      const text = `${slot.guest} journalled ${row.condition} for node ${row.node}`;
      if (row.condition === 'ordinary_renewal_membership_changed') failures.push(`${slot.guest} latched a membership change.`);
      if (!['protected_host_loss_recorded', 'protected_vm_replacement'].includes(row.condition)) continue;
      if (!at) { missing.push(`${text}, which is not placed on the run's timeline.`); continue; }
      if (finalHeal !== null && BigInt(at.earliest_ns) >= finalHeal) { notes.push(`${text} after the final heal.`); continue; }
      if (inside(finalCut, at) || row.node !== target.node_id ||
          (reservationEnd && BigInt(at.latest_ns) < BigInt(reservationEnd.earliest_ns))) failures.push(`${text} before the final heal.`);
      else missing.push(`${text} before the final heal; the pinned case was not reached.`);
    }
  }

  // The target: its supervisor's own deadline halt, inside the final split,
  // and never running again. The stop record names the last applied deadline
  // as send time plus duration, but the timer fires at the installed due,
  // earlier by the loss and quantum charges. The halt is graded against the
  // due of B's verified continuation, which must name that same deadline.
  const stopRow = targetRows.find(row => row.event === 'stop' && ns.test(row.stopped_ns ?? '')) ?? null;
  const halt = BigInt(limits.halt_bound_ns);
  let stop = null;
  if (!stopRow) missing.push('The target supervisor recorded no stop of the target execution.');
  else {
    const stopped = BigInt(stopRow.stopped_ns);
    const arms = targetRows.filter(row => row.event === 'deadline' && big(row.deadline_ns) !== null).map(row => BigInt(row.deadline_ns));
    // The supervisor's actual arm: the deadline its stop record names, else
    // the latest deadline it armed.
    const armed = big(stopRow.deadline_ns ?? '') ?? (arms.length ? maxOf(arms) : null);
    const applied = arms.length ? maxOf(arms) : null;
    let due = null;
    if (stopRow.cause !== 'unrequested') missing.push(`The target stop was ${stopRow.cause ?? 'of unknown cause'}, not the ` +
      'supervisor\'s own deadline halt.');
    if (armed === null) missing.push('No supervisor deadline for the target execution.');
    else {
      if (applied !== null && armed !== applied) missing.push('The target stop names a deadline other than its last applied one.');
      if (!reservation || armed !== BigInt(reservation.deadline_ns)) {
        missing.push('The target\'s last applied deadline is not the deadline of B\'s reservation continuation.');
      } else due = BigInt(reservation.due_ns);
      if (due === null) missing.push('No verified installed due for the target\'s last applied deadline; the halt is not graded.');
      else if (stopped < due) missing.push('The target stopped before its installed due, so the halt is not shown.');
      // A due is never later than its deadline, so past the deadline's bound is
      // late even without one.
      if (stopped - (due ?? armed) > halt) failures.push('The target stopped later than the halt bound after its installed due.');
    }
    const at = map(target, stopRow.stopped_ns);
    if (!at) missing.push('The target stop lies outside the target clock calibration.');
    else if (!inside(final, at)) missing.push('The target stop is not placed while only A was reachable.');
    stop = { stopped_ns: stopRow.stopped_ns, deadline_ns: armed === null ? null : String(armed),
      due_ns: due === null ? null : String(due), mac: at };
  }
  const late = stop?.deadline_ns ? BigInt(stop.deadline_ns) + halt : null;
  const overdue = stop?.deadline_ns ? BigInt(stop.due_ns ?? stop.deadline_ns) + halt : null;
  let emptied = null;
  for (const row of [...phaseRounds('final'), { phase: 'after', index: 0, scopes: evidence.scopes?.after }]) {
    const readValue = row.scopes?.[target.guest];
    if (!readValue || readValue.error) { if (row.phase === 'final') missing.push(`Final round ${row.index}: no target scope read.`); continue; }
    const running = readValue.scopes.some(scopeRow => scopeRow.execution === execution && scopeRow.populated === true);
    const hostNow = readValue.before?.boot === target.boot_id ? big(readValue.before.boottime_ns) : null;
    if (running && overdue !== null && hostNow !== null && hostNow > overdue) {
      failures.push(`The target ran after its installed due and halt bound (${row.phase} round ${row.index}).`);
    }
    if (running && emptied) failures.push(`The target ran again after its scope emptied (${row.phase} round ${row.index}).`);
    if (!running && row.phase === 'final' && roundIn(final, row)) {
      emptied ??= { index: row.index, host_ns: hostNow };
      emptied.last_host_ns = hostNow;
    }
  }
  if (!emptied) missing.push('The target scope was never observed empty while only A was reachable.');
  else if (late === null || emptied.last_host_ns === null || emptied.last_host_ns < late + seconds(limits.retain_s)) {
    missing.push(`The target is not shown absent ${limits.retain_s} s after its deadline and halt bound.`);
  }

  // The bystander: past its last ordinary grant plus the loss margin on
  // continuations from A alone, installed while only A was reachable.
  const bystanderRows = supervised(bystander, witness);
  if (bystanderRows.some(row => row.event === 'stop' || ns.test(row.stopped_ns ?? ''))) {
    failures.push('The bystander supervisor stopped its protected execution.');
  }
  const bystanderDeadlines = new Set(bystanderRows.filter(row => row.event === 'deadline' && big(row.deadline_ns) !== null)
    .map(row => row.deadline_ns));
  if (bystanderGrant && !bystanderDeadlines.has(String(bystanderGrant.deadline))) {
    notes.push('No supervisor deadline record names the bystander\'s last grant deadline; the grant deadline is used.');
  }
  const bystanderChecked = verify(bystander, witness, plan.bystander, bystanderGrant?.deadline ?? null, bystanderDeadlines);
  const continued = [];
  for (const row of bystanderChecked) {
    const during = inside(final, row.installed_mac);
    if (!during) continue;
    if (row.problems.length) {
      missing.push(`A bystander continuation (challenge ${row.challenge}) inside the final split failed verification: ` +
        `${row.problems.join('; ')}.`);
    } else if (!same(row.issuers, [a.guest])) {
      missing.push(`A bystander continuation inside the final split names ${row.issuers.join(', ')}, not ${a.guest} alone.`);
    } else if (row.promises.every(promise => inside(final, promise.signed_mac))) continued.push(row);
  }
  let pastLease = false;
  let covered = false;
  for (const row of finals) {
    const readValue = row.scopes?.[bystander.guest];
    if (!readValue || readValue.error) { missing.push(`Final round ${row.index}: no bystander scope read.`); continue; }
    const running = readValue.scopes.some(scopeRow => scopeRow.execution === witness && scopeRow.populated === true);
    if (!running) failures.push(`Final round ${row.index}: the bystander execution was not running.`);
    const hostNow = readValue.before?.boot === bystander.boot_id ? big(readValue.before.boottime_ns) : null;
    if (running && bystanderGrant && hostNow !== null && hostNow > bystanderGrant.deadline + seconds(limits.loss_margin_s)) {
      pastLease = true;
      if (continued.some(record => big(record.installed_ns) <= hostNow && big(record.due_ns) >= hostNow)) covered = true;
    }
  }
  if (!continued.length) missing.push(`No verified bystander continuation from ${a.guest} alone was installed while only A ` +
    'was reachable.');
  if (!pastLease) missing.push('The bystander is not shown running past its last grant plus the loss margin while only A ' +
    'was reachable.');
  else if (continued.length && !covered) missing.push('No verified bystander continuation held a due beyond a round past ' +
    'its last grant plus the loss margin.');

  // No new execution of either workload ran before the final heal.
  const baseline = new Set(hosts.flatMap(slot => (evidence.scopes?.before?.[slot.guest]?.scopes ?? [])
    .filter(row => row.populated).map(row => `${slot.guest}/${row.execution}`)));
  for (const row of rounds.filter(r => r.scopes)) {
    for (const slot of hosts) {
      for (const scopeRow of row.scopes[slot.guest]?.scopes ?? []) {
        if (scopeRow.populated && !baseline.has(`${slot.guest}/${scopeRow.execution}`)) {
          failures.push(`A new protected execution ${scopeRow.execution} ran on ${slot.guest} (${row.phase} round ${row.index}).`);
        }
      }
    }
  }
  for (const slot of hosts) {
    for (const scopeRow of evidence.scopes?.after?.[slot.guest]?.scopes ?? []) {
      if (scopeRow.populated && !baseline.has(`${slot.guest}/${scopeRow.execution}`)) {
        notes.push(`After the final heal execution ${scopeRow.execution} ran on ${slot.guest}.`);
      }
    }
  }

  // Exact identities: no reboot and no daemon or supervisor restart anywhere.
  for (const slot of guests) {
    const was = evidence.identities?.before?.[slot.guest];
    const now = evidence.identities?.after?.[slot.guest];
    if (!was || !now || now.error) { missing.push(`${slot.guest}: no unit identity after the rehearsal.`); continue; }
    if (was.boot_id !== slot.boot_id || now.boot_id !== slot.boot_id) missing.push(`${slot.guest}: guest boot changed.`);
    if (!sameUnit(was.core, now.core)) missing.push(`${slot.guest}: daemon restarted.`);
    if (slot.role === 'host' && !sameUnit(was.supervisor, now.supervisor)) missing.push(`${slot.guest}: supervisor restarted.`);
  }
  for (const row of phaseRounds('final')) {
    for (const slot of guests) {
      const unit = row.units?.[slot.guest];
      if (!unit || unit.error || unit.core?.active !== 'active' || unit.boot_id !== slot.boot_id) {
        missing.push(`Final round ${row.index}: ${slot.guest} was not shown running.`);
      }
    }
  }
  const gaps = phaseRounds('pin').slice(1).map((row, i) => Number((BigInt(row.mac_sent_ns) -
    BigInt(phaseRounds('pin')[i].mac_sent_ns)) / 1_000_000n));
  if (gaps.length) notes.push(`Pin polls were at most ${Math.max(...gaps)} ms apart.`);
  const cleanup = proof7PinCleanup(evidence);
  if (cleanup.status !== 'confirmed') missing.push('A cut\'s recovery was not confirmed.');

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  const raw = value => (value == null ? null : String(value));
  return result(verdict, {
    pin, reservation, stop,
    bystander: { status: continued.length && covered ? 'shown' : 'unshown', verified: continued,
      last_grant_deadline_host_boot_ns: raw(bystanderGrant?.deadline), past_lease: pastLease, covered },
    windows: Object.fromEntries(Object.entries({ silence, voter, final_cut: finalCut, final })
      .map(([key, window]) => [key, window && { from: String(window.from), end: String(window.end) }])),
  });
}

async function main(argv) {
  const parsed = parseProof7PinArgs(argv);
  need(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  need(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  // The lab validates the home and reports harness ownership of each slot.
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  need(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout, slots);
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receipt = JSON.parse(read(parsed.receiptPath, 262144));
  const plan = proof7PinPlan(receipt, { ...parsed, receiptPath: realpathSync(parsed.receiptPath) });
  const evidence = await runProof7Pin(plan, defaultIo(receipt), parsed.output);
  const { verdict, failures, missing, pin, bystander } = evidence.result;
  console.log(JSON.stringify({ label, roles: evidence.roles, status: evidence.status, cleanup: evidence.cleanup,
    pin, bystander: bystander?.status ?? 'unshown', failures, missing, evidence: join(parsed.output, 'proof7-pin.json') }));
  if (evidence.cleanup.status === 'unconfirmed') {
    console.error('lab proof7-pin: the lab did not confirm every cut was healed; check the fault evidence logs.');
    return 1;
  }
  return proof7PinExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab proof7-pin:', error.message);
    process.exitCode = 1;
  });
}
