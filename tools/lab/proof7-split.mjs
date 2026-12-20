// Phase 1 item 7, first part, as a managed guest rehearsal (D106): two
// control voters split from each other with no pending loss pin. On the
// two-voter phase1 lab with ordinary renewal and protected host failover,
// lab fault-group cuts c1 from c2 on their direct user-v2 and routed
// WireGuard paths. Both hosts keep their paths to both voters and the Mac
// keeps its management access. The runner watches past the 90 s lease, heals
// the cut and waits for renewed grants. The no-pin premise comes from each
// voter's lossPins report before, inside and after the split, and
// continuation from the supervisor's continuation records cross-checked
// against each issuer's reserved_promise_signed record. A voter signs a
// reserved promise only under a committed, qualified loss timing profile
// that covers the execution, so the run binds the exact measured-lab profile
// lab apply-pair-timing applied and refuses before any fault unless both
// voters report it committed and it covers the execution. Guests are read
// only through read-only verbs. See
// tools/lab/cluster.md#rehearse-a-two-voter-split-proof-7.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, constants, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';
import { pairDeployment } from './loss-apply-pair.mjs';
import { classifyTiming, parseLossTimingProfile, timingSummary } from './loss-timing.mjs';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { digest, read, transfer } from './phase1-transfer.mjs';

export const proof7SplitLimits = Object.freeze({
  cut_min_s: 150, cut_max_s: 300, cut_default_s: 240, lease_s: 90, loss_margin_s: 15, round_s: 3, settle_s: 6,
  ready_s: 60, heal_wait_s: 90, renew_wait_s: 90, cut_end_margin_s: 10, child_margin_s: 30, ping_count: 5,
  status_live_s: 10, pin_reads: 4, pin_gap_s: 3,
});
export const proof7SplitExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-two-voter-split';
const scope = 'D106 Linux rehearsal on one Mac: two control voters and two VM hosts in nested-KVM guests. ' +
  'The split is a lab packet cut inside the guests.';
export const proof7SplitClaim = Object.freeze({
  proves: [
    'With the two control voters cut from each other on their direct and mesh paths and both hosts still reaching ' +
      'both voters, the host kept its running protected execution past its last ordinary grant on continuations ' +
      'its supervisor verified and installed inside the split. Each continuation names its promise issuers, and ' +
      'each issuer journalled signing a reserved promise for the same heartbeat inside the split.',
    'Both voters reported no unresolved loss pin in fresh local status before the cut, in reports made after the ' +
      'cut began and after the lease, and after the heal.',
    'Both voters reported the bound measured-lab loss timing profile committed, covering the execution, in every ' +
      'status read from preflight to the last read after the heal.',
    'Neither voter recorded a loss, no replacement execution started, every protected execution populated before ' +
      'the cut stayed populated on its host, and both voters kept the deployed renewal roster pin with no ' +
      'membership change.',
    'After the heal, a leader granted the same execution an ordinary renewal again.',
  ],
  does_not_prove: [
    'That no pin existed between two status samples. lossPins is a point-in-time sample every two seconds; a pin ' +
      'stored and released between two samples is not seen, although without a committing quorum a stored pin ' +
      'cannot be released.',
    'The repeat with a pin, the power-off, recovery by approval or the rejoin in item 7.',
    'Real machines, real clocks or a home network (D106).',
    'That the measured-lab bounds hold outside this lab. The profile qualifies promises only because the ' +
      'installation committed lab loss timing (D111).',
  ],
});
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const overlay = /^[0-9a-f:]{2,39}$/;
const slots = ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-h1', 'cvl-lab-h2'];
const endpoints = ['198.18.124.1', '198.18.124.2', '198.18.124.5', '198.18.124.6'];
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const maxOf = values => values.reduce((a, b) => (a > b ? a : b));
const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;

function requireSplit(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['receipt', 'workload', 'timing-profile', 'cut-s'];

export function parseProof7SplitArgs(argv) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    requireSplit(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  requireSplit(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of options.slice(0, 3)) requireSplit(flags[name], `--${name} is required.`);
  let cutS;
  if (Object.hasOwn(flags, 'cut-s')) {
    requireSplit(/^[1-9][0-9]{0,3}$/.test(flags['cut-s']), '--cut-s takes whole seconds.');
    cutS = Number(flags['cut-s']);
  }
  return { receiptPath: flags.receipt, workload: flags.workload, profilePath: flags['timing-profile'], cutS,
    output: positional[0] };
}

const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh?.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;
const revisionRecord = value => Number.isSafeInteger(value?.term) && Number.isSafeInteger(value.index) &&
  typeof value.leader === 'string' && uuid.test(value.leader);

export function proof7SplitPlan(receipt, { workload, cutS, receiptPath }) {
  requireSplit(receipt?.voters === 2, 'Proof 7 needs a deployed receipt that records two voters (--voters=2).');
  requireSplit(receipt.status === 'deployed' && /^[a-f0-9]{64}$/.test(receipt.build_sha256 ?? '') &&
    /^[a-f0-9]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < 2 ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/.test(slot.management_ipv4 ?? '') &&
      slot.mesh?.endpoint === endpoints[i] && meshRecord(slot.mesh) &&
      (i < 2 ? Number.isSafeInteger(slot.raft_port) && slot.raft_port > 0 && slot.raft_port <= 65535
        : slot.raft_port === null)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed receipt with exactly cvl-lab-c1, c2, h1 and h2.');
  const guests = receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint,
  }));
  const voters = guests.slice(0, 2);
  const hosts = guests.slice(2);
  const set = receipt.roster?.membership?.voterSets;
  requireSplit(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === 2 &&
    voters.every(slot => set[0].includes(slot.node_id)), 'The receipt roster is not exactly c1 and c2.');
  requireSplit(receipt.bootstrap_options?.ordinaryRenewal === true && receipt.bootstrap_options.protectedHostFailover === true,
    'Proof 7 needs a deployment with --ordinary-renewal and --protected-host-failover.');
  const pins = receipt.renewal_pins;
  requireSplit(revisionRecord(pins?.revision) && Array.isArray(pins.voters) && pins.voters.length === 2 &&
    voters.every(slot => pins.voters.some(row => row.guest === slot.guest && row.node_id === slot.node_id &&
      row.membership_changed === false && JSON.stringify(row.revision) === JSON.stringify(pins.revision))),
  'The receipt must record both voters\' settled renewal roster pins.');
  requireSplit(typeof workload === 'string' && uuid.test(workload), 'Expected the replica reservation UUID from workloadId.');
  cutS ??= proof7SplitLimits.cut_default_s;
  requireSplit(Number.isSafeInteger(cutS) && cutS >= proof7SplitLimits.cut_min_s && cutS <= proof7SplitLimits.cut_max_s,
    `--cut-s is ${proof7SplitLimits.cut_min_s} to ${proof7SplitLimits.cut_max_s} seconds.`);
  requireSplit(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  return {
    guests, voters, hosts, workload, cutS, receiptPath, rosterRevision: pins.revision,
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id },
  };
}

// The daemon signs a reserved promise only when its committed loss timing
// profile qualifies (measured-lab needs the committed lab mode) and has
// bounds for the execution (control_renewal.rs, authorize_promise and
// qualified_timing). status --local reports only the profile summary, which
// cannot show coverage, so the run binds the exact profile file lab
// apply-pair-timing applied. Its canonical digest is what both voters must
// report committed, and its execution keys show coverage. The deployment
// must opt into both lab loss timing and the lab timing profile control, as
// apply-pair-timing requires.
export function proof7SplitTiming(receipt, profileBytes) {
  requireSplit(receipt?.bootstrap_options?.labLossTiming === true && receipt.lab_controls?.lossTimingProfile === true,
    'The no-pin split needs a committed measured-lab loss timing profile that covers the execution: deploy with ' +
      '--lab-loss-timing --lab-loss-profile and apply the pair profile with lab apply-pair-timing.');
  pairDeployment(receipt);
  requireSplit(Buffer.isBuffer(profileBytes) && profileBytes.length > 0, 'Expected the applied loss timing profile file.');
  const profile = parseLossTimingProfile(profileBytes);
  requireSplit(profile.meshDrain, 'The loss timing profile has no meshDrain bounds; lab apply-pair-timing applies ' +
    'only a profile with them.');
  return { sha256: digest(profileBytes), version: profile.version, provenance: profile.provenance,
    evidence: profile.evidence, executions: Object.keys(profile.executions).sort(), applied: timingSummary(profile) };
}

// The plan the no-pin runner needs: the split plan proof7-pin.mjs shares,
// plus the bound profile.
export function proof7SplitRunPlan(receipt, { profileBytes, profilePath, ...options }) {
  const plan = proof7SplitPlan(receipt, options);
  const timing = proof7SplitTiming(receipt, profileBytes);
  requireSplit(typeof profilePath === 'string' && isAbsolute(profilePath), 'Expected the absolute loss timing profile path.');
  return { ...plan, timing, profilePath };
}

// Whether a voter status reports exactly the bound profile committed, by the
// established lossTiming summary reading (loss-timing.mjs).
export function proof7SplitTimingShown(state, timing) {
  return Boolean(timing?.applied) && state?.bootstrapOptions?.labLossTiming === true &&
    classifyTiming(state.lossTiming, timing.applied) === 'current';
}
const timingText = (slot, state) => `${slot.guest} reported loss timing ${JSON.stringify(state?.lossTiming ?? null)} ` +
  `with labLossTiming ${JSON.stringify(state?.bootstrapOptions?.labLossTiming ?? null)}`;

// The guest verbs are read-only helpers: phase1-deploy-guest for identity,
// host status, units and clocks; drain-move-guest for host scopes,
// supervisor deadlines, receipts and loss conditions; pause-expiry-guest for
// pings; proof7-split-guest for voter status with lossPins and the guest
// sample time, reserved promise records and continuation records. Faults go
// only through lab fault-group and fault-heal.
export function defaultIo(receipt) {
  const pin = receipt.build_sha256;
  return {
    split: (slot, operation, ...args) => transfer(slot.guest, 'proof7-split-guest',
      [pin, slot.guest, slot.endpoint, operation, ...args], [], operation === 'status' ? 10_000 : 30_000, 4 << 20),
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [pin, slot.guest, slot.endpoint, operation, ...args], [], operation === 'inspect' ? 30_000 : 10_000, 4 << 20),
    guest: (slot, operation, ...args) => transfer(slot.guest, 'drain-move-guest',
      [pin, slot.guest, slot.management_ipv4, receipt.installation_id, slot.node_id, operation, ...args], [],
      ['supervisor', 'receipts', 'conditions'].includes(operation) ? 30_000 : 20_000, 4 << 20),
    ping: (slot, kind, address, count) => transfer(slot.guest, 'pause-expiry-guest',
      [pin, slot.guest, slot.endpoint, 'ping', kind, address, String(count)], [], 30_000, 4096),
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

// Only these status fields leave the runner's memory for the evidence file.
const statusRecord = state => ({
  boot_id: state?.boot_id ?? null, service_state: state?.service_state ?? null,
  daemonRunning: state?.daemonRunning ?? null, raftRunning: state?.raftRunning ?? null,
  raftLeader: state?.raftLeader ?? null, renewalRosterPin: state?.renewalRosterPin ?? null,
  bootstrapOptions: state?.bootstrapOptions ?? null, observedAt: state?.observedAt ?? null,
  sampled_realtime_ns: state?.sampled_realtime_ns ?? null,
  ...(state && Object.hasOwn(state, 'lossTiming') && { lossTiming: state.lossTiming }),
  ...(state && Object.hasOwn(state, 'lossPins') && { lossPins: state.lossPins }),
});

// A fresh voter status comes from a running daemon on the receipt's boot
// whose last report, made in the second observedAt names, is live on the
// guest's own clock when proof7-split-guest sampled it. The daemon reports
// lossPins only from a live report.
export function proof7SplitStatusFresh(state, slot) {
  if (!state || state.error || state.boot_id !== slot.boot_id || state.service_state !== 'active' ||
      state.daemonRunning !== true || state.raftRunning !== true || !Number.isSafeInteger(state.observedAt) ||
      state.observedAt <= 0 || !ns.test(state.sampled_realtime_ns ?? '')) return false;
  const observed = seconds(state.observedAt);
  const sampled = BigInt(state.sampled_realtime_ns);
  return observed <= sampled && sampled - observed < seconds(proof7SplitLimits.status_live_s);
}

// One lossPins value: 'none' only for exactly {status: 'none'}, 'pinned' for
// any report that names pins, and null for an absent or unknown value. Only
// 'none' is ever read as no pin.
export function proof7SplitLossPins(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return null;
  const keys = Object.keys(value);
  if (value.status === 'none') return keys.length === 1 ? 'none' : null;
  return value.status === 'pinned' ? 'pinned' : null;
}
const pinText = (slot, state) => {
  const pins = state?.lossPins;
  const oldest = Array.isArray(pins?.oldest) ? pins.oldest.slice(0, 3)
    .map(pin => `index ${pin?.index} host ${pin?.nodeId}/${pin?.incarnation}`).join(', ') : 'unlisted';
  return `${slot.guest} reported ${Number.isSafeInteger(pins?.count) ? pins.count : 'an unknown number of'} ` +
    `unresolved loss pins (oldest: ${oldest})`;
};

// One voter's lossPins over a window of status reads in order. The daemon
// reads its pins at the start of a two-second status loop and stamps
// observedAt at the end, so a report observed after the window began can
// still hold an older read. A report counts as read inside the window only
// if a distinct, earlier fresh report was already observed in a later second
// than the window's first guest sample (proof 5's freshness rule). Every
// fresh report in the window must show exactly none; a pinned or unknown
// value, or no qualifying report, never passes.
export function proof7SplitPinWindow(slot, reads, { requireEveryFresh = false, lateFromMac = null } = {}) {
  const result = { status: 'shown', reads: reads.length, fresh: 0, qualified: 0, late_qualified: 0, reasons: [] };
  const first = reads.find(read => read.state?.boot_id === slot.boot_id && ns.test(read.state?.sampled_realtime_ns ?? ''));
  if (!first) return { ...result, status: 'unshown', reasons: [`${slot.guest}: no status read in the window.`] };
  const boundary = BigInt(first.state.sampled_realtime_ns);
  const prior = [];
  for (const read of reads) {
    const { state } = read;
    if (!proof7SplitStatusFresh(state, slot)) {
      if (requireEveryFresh) result.reasons.push(`${slot.guest}: ${read.when} gave no fresh status.`);
      continue;
    }
    result.fresh++;
    const pins = proof7SplitLossPins(state.lossPins);
    if (pins === 'pinned') {
      result.status = 'pinned';
      result.reasons.push(`${pinText(slot, state)} ${read.when}.`);
    } else if (pins === null) {
      result.reasons.push(`${slot.guest}: a fresh status ${read.when} did not report lossPins as none or pinned.`);
    } else if (prior.some(p => seconds(p.observedAt) > boundary && p.observedAt < state.observedAt &&
        BigInt(p.sampled_realtime_ns) < BigInt(state.sampled_realtime_ns))) {
      result.qualified++;
      if (lateFromMac !== null && big(read.mac_sent_ns) !== null && BigInt(read.mac_sent_ns) > lateFromMac) result.late_qualified++;
    }
    prior.push(state);
  }
  if (!result.fresh) result.reasons.push(`${slot.guest}: no fresh status in the window.`);
  else if (!result.qualified) result.reasons.push(`${slot.guest}: no report with lossPins none was read after the window began.`);
  if (lateFromMac !== null && result.qualified && !result.late_qualified) {
    result.reasons.push(`${slot.guest}: no report with lossPins none was read after the lease and loss margin.`);
  }
  if (result.status !== 'pinned' && result.reasons.length) result.status = 'unshown';
  return result;
}
// The populated scopes on each host, as drain-move-guest host reads them.
export function proof7SplitBaseline(hosts, scopes) {
  return hosts.flatMap(slot => (scopes?.[slot.guest]?.scopes ?? [])
    .filter(row => row?.populated === true && typeof row.execution === 'string')
    .map(row => ({ guest: slot.guest, execution: row.execution })));
}
const sameRevision = (a, b) => revisionRecord(a) && revisionRecord(b) && a.term === b.term && a.index === b.index &&
  a.leader === b.leader;
// Why a status shows another renewal authority than the deployed pin, or null.
export function authorityChange(state, revision) {
  const pin = state?.renewalRosterPin;
  if (pin == null) return null;
  if (pin.membershipChanged === true) return 'a latched membership change';
  if (!sameRevision(pin.revision, revision)) return 'a different renewal roster pin';
  return null;
}
const agreedLeader = states => {
  const [a, b] = states.map(state => state?.raftLeader);
  return a?.status === 'known' && b?.status === 'known' && a.nodeId === b.nodeId && a.term === b.term ? a : null;
};

export async function runProof7Split(plan, io, output) {
  const { guests, voters, hosts, workload } = plan;
  const [c1, c2] = voters;
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, claim: proof7SplitClaim, run_id: io.id(),
    revision: plan.receipt.commit, build_sha256: plan.receipt.build_sha256, installation_id: plan.receipt.installation_id,
    receipt_path: plan.receiptPath, workload, cut_s: plan.cutS, roster_revision: plan.rosterRevision,
    timing_profile: plan.timing ?? null, timing_profile_path: plan.profilePath ?? null,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, statuses: { before: {}, before_cut: {}, after: [] }, scopes: { before: {}, after: {} }, pings: [],
    faults: {}, rounds: [], heal_rounds: [], receipts: {}, supervisor: {}, conditions: {}, promises: {}, continuations: {},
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
      requireSplit(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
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
  // Ends the bound's timer with the wait, so it cannot hold the process open.
  const within = async (done, ms) => {
    const settled = new AbortController();
    try { await Promise.race([done, io.sleep(ms, settled.signal)]); }
    finally { settled.abort(); }
  };
  let overlays;
  let targetSlot;
  const ping = async (stage, from, to, kind, address) => {
    const result = await timed(() => io.ping(from, kind, address, proof7SplitLimits.ping_count));
    const row = { stage, from: from.guest, to: to.guest, kind, address, mac_sent_ns: result.mac_sent_ns,
      mac_received_ns: result.mac_received_ns, ...(result.error ? { error_call: result.error } : result.value) };
    evidence.pings.push(row);
    return row;
  };
  // The split pair on both paths, then every host to every voter directly.
  // The overlay from the hosts to the voters is recorded as a note only.
  const pingSet = async stage => {
    await ping(stage, c1, c2, 'underlay', c2.management_ipv4);
    await ping(stage, c2, c1, 'underlay', c1.management_ipv4);
    await ping(stage, c1, c2, 'overlay', overlays[c1.guest][c2.guest]);
    await ping(stage, c2, c1, 'overlay', overlays[c2.guest][c1.guest]);
    for (const host of hosts) {
      for (const voter of voters) await ping(stage, host, voter, 'underlay', voter.management_ipv4);
    }
    for (const voter of voters) await ping(stage, targetSlot, voter, 'overlay', overlays[targetSlot.guest][voter.guest]);
  };
  const readStatuses = async () => Object.fromEntries(await Promise.all(voters.map(async slot => {
    const result = await timed(() => io.split(slot, 'status'));
    return [slot.guest, result.error ? { error: result.error, mac_sent_ns: result.mac_sent_ns }
      : { ...statusRecord(result.value), mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns }];
  })));
  const readScopes = async () => Object.fromEntries(await Promise.all(hosts.map(async slot => {
    const result = await timed(() => io.guest(slot, 'host'));
    const value = result.value;
    return [slot.guest, result.error || !Array.isArray(value?.scopes) ? { error: result.error ?? 'invalid host read' }
      : { scopes: value.scopes, before: value.before, after: value.after, mac_sent_ns: result.mac_sent_ns,
        mac_received_ns: result.mac_received_ns }];
  })));

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  let cut;
  try {
    requireSplit(plan.timing?.applied && Array.isArray(plan.timing.executions),
      'The no-pin split needs the bound loss timing profile (proof7SplitRunPlan).');
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => requireSplit(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    // Voters report through proof7-split-guest, with lossPins and the guest
    // sample time; hosts through phase1-deploy-guest.
    const states = await Promise.all(guests.map(slot => (slot.role === 'control' ? io.split(slot, 'status')
      : io.deploy(slot, 'status'))));
    const units = await Promise.all(guests.map(slot => io.deploy(slot, 'host-loss-units')));
    guests.forEach((slot, i) => {
      requireSplit(states[i].boot_id === slot.boot_id && states[i].service_state === 'active' &&
        units[i].boot_id === slot.boot_id && units[i].core?.active === 'active' && invocation.test(units[i].core.invocation ?? '') &&
        (slot.role !== 'host' || (units[i].supervisor?.active === 'active' && invocation.test(units[i].supervisor.invocation ?? ''))) &&
        ns.test(units[i].realtime_ns ?? ''), `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.identities.before[slot.guest] = { boot_id: units[i].boot_id, realtime_ns: units[i].realtime_ns,
        core: units[i].core, supervisor: units[i].supervisor };
      since[slot.guest] = sinceOf(units[i].realtime_ns);
    });
    for (const slot of voters) {
      const state = states[guests.indexOf(slot)];
      evidence.statuses.before[slot.guest] = statusRecord(state);
      requireSplit(state.bootstrapOptions?.ordinaryRenewal === true && state.bootstrapOptions.protectedHostFailover === true,
        `${slot.guest}: local status does not show ordinary renewal and protected host failover.`);
      requireSplit(state.renewalRosterPin != null && authorityChange(state, plan.rosterRevision) === null,
        `${slot.guest}: the renewal roster pin is not the receipt's settled revision.`);
      requireSplit(proof7SplitLossPins(state.lossPins) !== 'pinned',
        `${pinText(slot, state)}; the no-pin split needs none.`);
      requireSplit(proof7SplitTimingShown(state, plan.timing),
        `${timingText(slot, state)}, not the bound profile ${plan.timing.applied.sha256} version ` +
          `${plan.timing.applied.version} committed; apply it with lab apply-pair-timing.`);
    }
    const leader = agreedLeader(voters.map(slot => states[guests.indexOf(slot)]));
    requireSplit(leader && voters.some(slot => slot.node_id === leader.nodeId), 'c1 and c2 do not agree on one known leader.');
    evidence.leader_before = leader;
    const leaderSlot = voters.find(slot => slot.node_id === leader.nodeId);
    const rows = await io.guest(leaderSlot, 'receipts', workload, since[leaderSlot.guest]);
    requireSplit(Array.isArray(rows), 'The leader\'s heartbeat receipts are unreadable.');
    const grant = rows.findLast(row => row.workloadId === workload && row.stage === 'renewal' && row.outcome === 'granted' &&
      hosts.some(host => row.sender?.nodeId === host.node_id && row.hostBootId === host.boot_id) &&
      uuid.test(row.executionId ?? ''));
    requireSplit(grant, 'The leader has no renewal grant for this workload from either host.');
    requireSplit(!rows.some(row => row.workloadId === workload && row.executionId !== grant.executionId &&
      row.outcome === 'granted'), 'Another execution of this workload holds a recent grant.');
    requireSplit(plan.timing.executions.includes(grant.executionId),
      `The bound loss timing profile has no bounds for execution ${grant.executionId}, so no voter can sign a ` +
        'reserved promise for it.');
    const target = hosts.find(host => host.node_id === grant.sender.nodeId);
    const other = hosts.find(host => host !== target);
    evidence.execution = grant.executionId;
    evidence.target = target.guest;
    evidence.other_host = other.guest;
    targetSlot = target;
    const supervised = await io.guest(target, 'supervisor', since[target.guest]);
    evidence.supervisor.before = supervised;
    requireSplit(Array.isArray(supervised) && supervised.some(row => row.event === 'deadline' &&
      row.execution === grant.executionId && row.boot === target.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !supervised.some(row => row.event === 'stop' && row.execution === grant.executionId),
    'The target supervisor has no live deadline for the protected execution.');
    const scopes = await readScopes();
    evidence.scopes.before = scopes;
    const populated = (read, execution) => read?.scopes?.some(row => row.execution === execution && row.populated === true);
    requireSplit(populated(scopes[target.guest], grant.executionId) && !scopes[other.guest]?.error &&
      !populated(scopes[other.guest], grant.executionId),
    'The protected execution\'s scope is not populated on the target host alone.');
    // Every populated scope must be an execution the bound profile covers,
    // so a second workload is allowed only when it is identified. The
    // assessment watches each of these baseline scopes throughout.
    const baseline = proof7SplitBaseline(hosts, scopes);
    const unknown = baseline.filter(row => !plan.timing.executions.includes(row.execution));
    requireSplit(!unknown.length, `Populated scopes the bound profile does not cover: ` +
      `${unknown.map(row => `${row.guest}/${row.execution}`).join(', ')}; the split runs only with identified executions.`);
    requireSplit(baseline.filter(row => row.execution === grant.executionId).length === 1,
      'The protected execution is populated more than once.');
    evidence.baseline = baseline;
    overlays = {};
    for (const slot of [c1, c2, target]) {
      const state = states[guests.indexOf(slot)];
      overlays[slot.guest] = {};
      for (const peer of voters.filter(voter => voter !== slot)) {
        overlays[slot.guest][peer.guest] = state.mesh?.peers?.find(row => row.nodeId === peer.node_id)?.overlayAddress;
      }
    }
    requireSplit([overlays[c1.guest][c2.guest], overlays[c2.guest][c1.guest], overlays[target.guest][c1.guest],
      overlays[target.guest][c2.guest]].every(address => overlay.test(address ?? '')),
    'The voters and the target host do not report each other\'s overlay addresses.');
    evidence.overlays = overlays;
    await pingSet('before');
    requireSplit(evidence.pings.every(row => row.received > 0),
      'A pre-test ping failed; the split pair, a host\'s path or the mesh is not available.');
    for (const slot of guests) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    await io.sleep(proof7SplitLimits.settle_s * 1000, abort.signal);
    requireSplit(!abort.signal.aborted, 'Interrupted before any fault.');
    // The last reads before the cut: each voter's fresh status must report
    // exactly no loss pin. A pin refuses at once; an absent, unknown or
    // stale report is read again a few times, then refuses.
    for (let attempt = 0; ; attempt++) {
      const status = await readStatuses();
      evidence.statuses.before_cut = status;
      for (const slot of voters) {
        const state = status[slot.guest];
        requireSplit(!(proof7SplitStatusFresh(state, slot) && proof7SplitLossPins(state.lossPins) === 'pinned'),
          `${pinText(slot, state)} before the cut; the no-pin split needs none.`);
        requireSplit(!proof7SplitStatusFresh(state, slot) || proof7SplitTimingShown(state, plan.timing),
          `${timingText(slot, state)} before the cut, not the bound profile.`);
      }
      if (voters.every(slot => proof7SplitStatusFresh(status[slot.guest], slot) &&
          proof7SplitLossPins(status[slot.guest].lossPins) === 'none')) break;
      requireSplit(attempt + 1 < proof7SplitLimits.pin_reads,
        'A voter gave no fresh status reporting lossPins none before the cut.');
      await io.sleep(proof7SplitLimits.pin_gap_s * 1000, abort.signal);
      requireSplit(!abort.signal.aborted, 'Interrupted before any fault.');
    }

    // Cut c1 from c2 on both paths. The guest deadline removes the rules
    // even if the Mac loses contact; the heal ends the cut early.
    phase = 'cut';
    evidence.started_utc = io.utc();
    cut = startFault('cut', ['fault-group', c1.guest, c2.guest, 'paths', plan.receiptPath, dir('cut'), String(plan.cutS)]);
    await waitFor(() => {
      const log = parseRunLog(io.readText(join(dir('cut'), 'run.log')));
      if (cut.settled()) throw new Error('The cut ended before it was confirmed.');
      if (invocation.test(log.id ?? '') &&
          new RegExp(` id=${log.id} ready$`, 'm').test(io.readText(join(dir('cut'), c1.guest + '.log')))) {
        cut.record.id = log.id;
        cut.record.mac_confirmed_ns = String(io.hrtime());
        return true;
      }
    }, proof7SplitLimits.ready_s * 1000, 'The cut was not confirmed active.');

    // Watch both voters, all four units and both hosts' scopes through the
    // lease and beyond, while the cut holds.
    phase = 'observe';
    const confirmed = BigInt(cut.record.mac_confirmed_ns);
    const cutEnd = BigInt(cut.record.mac_spawned_ns) + seconds(plan.cutS - proof7SplitLimits.cut_end_margin_s);
    const pastLease = confirmed + seconds(proof7SplitLimits.lease_s + proof7SplitLimits.loss_margin_s);
    let pinged = false;
    for (let index = 0; !abort.signal.aborted && io.hrtime() < cutEnd; index++) {
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()) };
      const [status, unitRows, scopeRows] = await Promise.all([
        readStatuses(),
        Promise.all(guests.map(slot => settled(() => io.deploy(slot, 'host-loss-units')))),
        readScopes(),
      ]);
      round.status = status;
      round.units = Object.fromEntries(guests.map((slot, i) => [slot.guest, unitRows[i].error ? unitRows[i]
        : { boot_id: unitRows[i].boot_id, core: unitRows[i].core, supervisor: unitRows[i].supervisor }]));
      round.scopes = scopeRows;
      round.mac_received_ns = String(io.hrtime());
      evidence.rounds.push(round);
      if (!pinged && io.hrtime() > pastLease) {
        pinged = true;
        await pingSet('split');
      }
      await io.sleep(proof7SplitLimits.round_s * 1000, abort.signal);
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
      phase = 'heal';
      // Heal first, even after an interruption.
      if (cut && !cut.settled()) {
        cut.record.mac_heal_requested_ns = String(io.hrtime());
        if (cut.record.id) {
          const heal = startFault('heal', ['fault-heal', cut.record.id]);
          await within(heal.done, proof7SplitLimits.heal_wait_s * 1000);
        }
      }
      if (!evidence.interrupted && evidence.execution) {
        // Wait for the voters to agree on a leader and for that leader to
        // grant the same execution an ordinary renewal after the heal.
        phase = 'renew';
        // Grants already journalled at the first read do not count, so the
        // wait ends on a grant decided after the heal. The assessment places
        // every grant on the Mac's timeline.
        const end = io.hrtime() + seconds(proof7SplitLimits.renew_wait_s);
        const seen = {};
        while (!abort.signal.aborted && io.hrtime() < end) {
          const status = await readStatuses();
          const round = { utc: io.utc(), mac_sent_ns: String(io.hrtime()), status };
          evidence.heal_rounds.push(round);
          const leader = agreedLeader(voters.map(slot => status[slot.guest]));
          const leaderSlot = leader && voters.find(slot => slot.node_id === leader.nodeId);
          if (leaderSlot) {
            const rows = await settled(() => io.guest(leaderSlot, 'receipts', workload, since[leaderSlot.guest]));
            round.leader = leaderSlot.guest;
            const count = Array.isArray(rows) ? rows.filter(row => row.stage === 'renewal' && row.outcome === 'granted' &&
              row.executionId === evidence.execution && row.raftRoleSampledAfterDecision === 'leader').length : null;
            round.renewed = count !== null && Object.hasOwn(seen, leaderSlot.guest) && count > seen[leaderSlot.guest];
            if (count !== null) seen[leaderSlot.guest] ??= count;
            if (round.renewed) break;
          }
          await io.sleep(proof7SplitLimits.round_s * 1000, abort.signal);
        }
        if (overlays) await pingSet('healed');
        phase = 'collect';
        // Two more voter reads a few seconds apart, so a report read wholly
        // after the heal exists even when renewal came in the first round.
        for (let read = 0; read < 2; read++) {
          if (read) await io.sleep(proof7SplitLimits.pin_gap_s * 1000, abort.signal);
          evidence.statuses.after.push({ utc: io.utc(), status: await readStatuses() });
        }
        for (const slot of guests) {
          const unit = await settled(() => io.deploy(slot, 'host-loss-units'));
          evidence.identities.after[slot.guest] = unit.error ? unit
            : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
        }
        evidence.scopes.after = await readScopes();
        for (const slot of voters) {
          evidence.receipts[slot.guest] = await settled(() => io.guest(slot, 'receipts', workload, since[slot.guest]));
          evidence.conditions[slot.guest] = await settled(() => io.guest(slot, 'conditions', since[slot.guest]));
          evidence.promises[slot.guest] = await settled(() => io.split(slot, 'promises', workload, since[slot.guest]));
        }
        for (const slot of hosts) evidence.supervisor[slot.guest] = await settled(() => io.guest(slot, 'supervisor', since[slot.guest]));
        evidence.continuations[targetSlot.guest] = await settled(() =>
          io.split(targetSlot, 'continuations', workload, since[targetSlot.guest]));
        // Second anchors after every read, so collected events lie inside them.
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
    if (children.length) await within(Promise.all(children), proof7SplitLimits.child_margin_s * 1000);
    for (const [key, record] of Object.entries(evidence.faults)) {
      if (key !== 'heal') record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log?.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (evidence.status !== 'refused') {
      evidence.result = assessProof7Split(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    evidence.cleanup = proof7SplitCleanup(evidence);
    evidence.finished_utc = io.utc();
    io.write(join(output, 'proof7-split.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

export function proof7SplitCleanup(evidence) {
  const cut = evidence.faults?.cut;
  const result = { cut: 'none' };
  if (cut) result.cut = cut.exit_code === 0 && cut.run_log?.status === '0' ? 'confirmed' : 'unconfirmed';
  result.status = result.cut === 'unconfirmed' ? 'unconfirmed' : 'confirmed';
  return result;
}

// The guest starts its timer somewhere between spawn and confirmation.
// Count observations only after confirmation, and never extend the window
// by the time the ready response took to reach the Mac.
export function confirmedFaultWindow(cut) {
  const spawn = big(cut?.mac_spawned_ns);
  const from = big(cut?.mac_confirmed_ns);
  if (spawn === null || from === null || spawn > from || !/^[1-9][0-9]{0,2}$/.test(cut.run_log?.seconds ?? '')) {
    return null;
  }
  let end = spawn + seconds(cut.run_log.seconds);
  for (const event of [cut.mac_heal_requested_ns, cut.mac_exited_ns]) {
    if (event === undefined) continue;
    const time = big(event);
    if (time === null) return null;
    if (time < end) end = time;
  }
  return end > from ? { from, end } : null;
}

export function proof7SplitCutWindow(plan, evidence) {
  const [c1, c2] = plan.voters;
  const cut = evidence.faults?.cut;
  if (!(cut?.id && cut.run_log?.mode === 'paths' && cut.run_log.from === c1.guest &&
      cut.run_log.to === c2.guest && cut.run_log.seconds === String(plan.cutS))) return null;
  return confirmedFaultWindow(cut);
}

// The no-pin premise, shown directly from each voter's lossPins. Before the
// cut: the last fresh report shows none. Inside the split: every round gives
// a fresh report showing none, including reports read after the cut began
// and after the lease and loss margin. After the heal: a fresh report read
// after the heal shows none. Loss activity in either voter's journal makes
// the premise doubtful even then.
const lossActivity = new Set(['protected_host_suspect', 'loss_raft_admission_refused', 'protected_host_loss_recorded']);
export function proof7SplitPremise(plan, evidence) {
  const window = proof7SplitCutWindow(plan, evidence);
  const inCut = round => window && big(round.mac_sent_ns) > window.from && big(round.mac_received_ns) < window.end;
  const late = window && window.from + seconds(proof7SplitLimits.lease_s + proof7SplitLimits.loss_margin_s);
  const voters = {};
  const reasons = [];
  const activity = [];
  const unread = [];
  for (const slot of plan.voters) {
    const last = evidence.statuses?.before_cut?.[slot.guest];
    const pins = proof7SplitStatusFresh(last, slot) ? proof7SplitLossPins(last.lossPins) : null;
    const before = { status: pins === 'none' ? 'shown' : pins === 'pinned' ? 'pinned' : 'unshown',
      reasons: pins === 'none' ? [] : pins === 'pinned' ? [`${pinText(slot, last)} before the cut.`]
        : [`${slot.guest}: no fresh status reporting lossPins none before the cut.`] };
    const preflight = evidence.statuses?.before?.[slot.guest];
    if (proof7SplitLossPins(preflight?.lossPins) === 'pinned') {
      before.status = 'pinned';
      before.reasons.push(`${pinText(slot, preflight)} in preflight.`);
    }
    const reads = (evidence.rounds ?? []).filter(inCut).map(round => ({ when: `in round ${round.index}`,
      state: round.status?.[slot.guest], mac_sent_ns: round.status?.[slot.guest]?.mac_sent_ns ?? round.mac_sent_ns }));
    const during = window ? proof7SplitPinWindow(slot, reads, { requireEveryFresh: true, lateFromMac: late })
      : { status: 'unshown', reasons: ['The cut was not confirmed, so no report lies inside it.'] };
    const after = proof7SplitPinWindow(slot, [
      ...(evidence.heal_rounds ?? []).map((round, i) => ({ when: `after the heal (round ${i})`, state: round.status?.[slot.guest] })),
      ...(evidence.statuses?.after ?? []).map((read, i) => ({ when: `after the heal (final read ${i})`, state: read.status?.[slot.guest] })),
    ]);
    voters[slot.guest] = { before, during, after };
    for (const part of [before, during, after]) reasons.push(...part.reasons);
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen)) { unread.push(slot.guest); continue; }
    for (const row of seen) if (lossActivity.has(row.condition)) activity.push(`${slot.guest}: ${row.condition} for ${row.node}`);
  }
  const parts = Object.values(voters).flatMap(windows => Object.values(windows));
  if (parts.some(part => part.status === 'pinned')) {
    return { status: 'pinned', reason: `A voter reported an unresolved loss pin, so this was not the no-pin split: ` +
      `${reasons.join(' ')}`, voters, activity };
  }
  if (parts.some(part => part.status !== 'shown') || unread.length) {
    if (unread.length) reasons.push(`No loss conditions were read from ${unread.join(', ')}.`);
    return { status: 'unshown', reason: reasons.join(' '), voters, activity };
  }
  if (activity.length) {
    return { status: 'doubtful', reason: 'Both voters reported no pin, but one journalled loss activity around the split.',
      voters, activity };
  }
  return { status: 'shown', reason: 'Both voters reported lossPins none in fresh status before the cut, in every round ' +
    'of the split including reports read after it began and after the lease, and after the heal.', voters, activity };
}

// Definite failures first; then any missing or unproven evidence makes the
// run inconclusive. A pass needs every check.
export function assessProof7Split(plan, evidence) {
  const { voters, hosts, guests } = plan;
  const [c1, c2] = voters;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const target = hosts.find(slot => slot.guest === evidence.target);
  const execution = evidence.execution;
  const clocks = {};
  for (const slot of guests) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      requireSplit(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  const map = (slot, value, clock = 'boottime_ns') => {
    try { return value == null ? null : clocks[slot.guest]?.map(slot.boot_id, String(value), clock) ?? null; } catch { return null; }
  };
  const rounds = evidence.rounds ?? [];

  const cutWindow = proof7SplitCutWindow(plan, evidence);
  if (!cutWindow) missing.push('The cut between cvl-lab-c1 and cvl-lab-c2 was not confirmed active.');
  const inCut = at => cutWindow && at && BigInt(at.earliest_ns) > cutWindow.from && BigInt(at.latest_ns) < cutWindow.end;
  const roundInCut = round => cutWindow && big(round.mac_sent_ns) > cutWindow.from && big(round.mac_received_ns) < cutWindow.end;

  // Paths: the split pair cut both ways on both paths, and every host still
  // reaches both voters directly, inside the cut. Then the pair heals.
  const pick = (stage, from, to, kind) => (evidence.pings ?? []).find(row => row.stage === stage && row.from === from.guest &&
    row.to === to.guest && row.kind === kind);
  const placedPing = (slot, row) => {
    if (!row || row.error_call || row.boot !== slot.boot_id) return null;
    const from = map(slot, row.started_boottime_ns);
    const to = big(row.finished_boottime_ns) === null ? null : map(slot, String(BigInt(row.finished_boottime_ns) + 10_000_000n));
    return from && to ? { earliest_ns: from.earliest_ns, latest_ns: to.latest_ns } : null;
  };
  let splitHeld = true;
  for (const [from, to] of [[c1, c2], [c2, c1]]) {
    for (const kind of ['underlay', 'overlay']) {
      const row = pick('split', from, to, kind);
      const at = placedPing(from, row);
      if (row && !row.error_call && row.received > 0 && inCut(at)) {
        splitHeld = false;
        missing.push(`A ${kind} ping ${from.guest} to ${to.guest} succeeded during the split; the cut did not hold.`);
      } else if (!(row && !row.error_call && row.received === 0 && inCut(at))) {
        splitHeld = false;
        missing.push(`The ${kind} path ${from.guest} to ${to.guest} is not shown cut inside the split.`);
      }
    }
  }
  for (const host of hosts) {
    for (const voter of voters) {
      const row = pick('split', host, voter, 'underlay');
      if (!(row && !row.error_call && row.received > 0 && inCut(placedPing(host, row)))) {
        missing.push(`The direct path ${host.guest} to ${voter.guest} is not shown available inside the split.`);
      }
    }
  }
  if (target) {
    for (const voter of voters) {
      const row = pick('split', target, voter, 'overlay');
      if (row) notes.push(`During the split the mesh ping ${target.guest} to ${voter.guest} ${row.received > 0 ? 'succeeded' : 'failed'}.`);
    }
  }
  for (const [from, to] of [[c1, c2], [c2, c1]]) {
    const row = pick('healed', from, to, 'underlay');
    if (!(row && !row.error_call && row.received > 0)) missing.push(`The direct path ${from.guest} to ${to.guest} is not shown healed.`);
  }

  // Grants. Every grant to the execution is journalled by the voter that
  // decided it, with the deadline the host arms: its send time plus the lease.
  const grants = [];
  const replacements = [];
  for (const slot of voters) {
    const rows = evidence.receipts?.[slot.guest];
    if (!Array.isArray(rows)) { missing.push(`${slot.guest}: no heartbeat receipts.`); continue; }
    for (const row of rows) {
      if (row.workloadId !== plan.workload) continue;
      const at = row.received?.boot_id === slot.boot_id ? map(slot, row.received.boot_ns) : null;
      if (row.executionId !== execution) {
        if (['granted', 'ready'].includes(row.outcome)) replacements.push(`${slot.guest} answered ${row.stage} ${row.outcome} for execution ${row.executionId}.`);
        continue;
      }
      if (row.outcome === 'granted') grants.push({ slot, row, at, deadline: big(row.grantDeadlineHostBootNs) });
    }
  }
  if (replacements.length) failures.push(`Another execution of the workload was authorized: ${replacements.join(' ')}`);
  const during = grants.filter(grant => inCut(grant.at));
  if (during.length) {
    const text = during.map(grant => `${grant.slot.guest} ${grant.row.stage}`).join(', ');
    if (splitHeld && cutWindow) failures.push(`A voter granted the execution while the voters were split: ${text}.`);
    else missing.push(`A voter granted the execution inside the cut window, which the cut is not shown to have split: ${text}.`);
  }
  const afterCut = grant => cutWindow && grant.at && BigInt(grant.at.earliest_ns) >= cutWindow.end;
  const preDeadlines = grants.filter(grant => !afterCut(grant) && !inCut(grant.at) && grant.deadline !== null &&
    grant.row.hostBootId === target?.boot_id).map(grant => grant.deadline);
  const lastGrant = preDeadlines.length ? maxOf(preDeadlines) : null;
  if (execution && lastGrant === null) missing.push('No ordinary grant deadline for the execution before the split.');
  const granted = new Set(grants.map(grant => grant.row.grantDeadlineHostBootNs));

  // Continuation, shown directly (docs/vm-dispatch.md#continuation-evidence).
  // The target supervisor journals one continuation record when it verified
  // the reserved promises for the execution's outstanding heartbeat and its
  // timer holds the new deadline. Each record names its verified issuers,
  // and each issuer journals its own reserved_promise_signed record for the
  // same heartbeat. A continuation counts only when every field agrees, both
  // ends are placed inside the split on calibrated clocks, the issuer signed
  // before the host installed it, and the supervisor's deadline record names
  // the same deadline. A missing record or clock never counts.
  const supervised = [evidence.supervisor?.before, target && evidence.supervisor?.[target.guest]]
    .filter(Array.isArray).flat().filter(row => row.execution === execution && row.boot === target?.boot_id);
  if (target && !Array.isArray(evidence.supervisor?.[target.guest])) missing.push(`${target.guest}: no supervisor records after the split.`);
  const stops = supervised.filter(row => row.event === 'stop' || ns.test(row.stopped_ns ?? ''));
  if (stops.length) failures.push(`The target supervisor stopped the protected execution (${stops[0].cause ?? 'no cause'}).`);
  const deadlineRecords = new Set(supervised.filter(row => row.event === 'deadline' && big(row.deadline_ns) !== null)
    .map(row => row.deadline_ns));
  const journal = (slot, read, what) => {
    if (!read || read.error || !Array.isArray(read.records) || read.boot !== slot.boot_id ||
        !Number.isSafeInteger(read.rejected) || typeof read.truncated !== 'boolean') {
      missing.push(`${slot.guest}: no ${what} read from this boot.`);
      return [];
    }
    if (read.truncated) missing.push(`${slot.guest}: the ${what} were truncated.`);
    if (read.rejected) notes.push(`${slot.guest}: ${read.rejected} malformed ${what} were not used.`);
    return read.records;
  };
  const promises = execution ? Object.fromEntries(voters.map(slot =>
    [slot.guest, journal(slot, evidence.promises?.[slot.guest], 'reserved promise records')])) : {};
  const continuations = execution && target ? journal(target, evidence.continuations?.[target.guest], 'continuation records') : [];
  const voterIds = new Map(voters.map(slot => [slot.node_id, slot]));
  const heartbeatKeys = ['installation', 'host', 'workload', 'execution', 'epoch', 'incarnation', 'generation', 'supervisor',
    'challenge', 'sent_ns', 'duration_ns', 'deadline_ns'];
  const verified = [];
  const unverified = [];
  const partial = [];
  const foreignIssuers = new Set();
  const foreign = continuations.filter(row => row.execution !== execution);
  if (foreign.length) {
    failures.push(`The target supervisor installed a continuation for another execution of the workload: ` +
      `${[...new Set(foreign.map(row => row.execution))].join(', ')}.`);
  }
  for (const row of continuations.filter(record => record.execution === execution)) {
    const problems = [];
    if (row.boot !== target.boot_id || row.journal_boot !== target.boot_id) problems.push('another host boot');
    if (row.installation !== plan.receipt.installation_id || row.host !== target.node_id || row.workload !== plan.workload) {
      problems.push('another installation, host or workload');
    }
    const [sent, duration, deadline, due] = [row.sent_ns, row.duration_ns, row.deadline_ns, row.due_ns].map(big);
    if ([sent, duration, deadline, due].includes(null) || duration === 0n || sent + duration !== deadline) {
      problems.push('its deadline is not its send time plus its duration');
    } else {
      if (due <= sent || due > deadline) problems.push('its installed due is outside its send time and deadline');
      if (lastGrant === null || deadline <= lastGrant) problems.push('its deadline is not later than the last grant');
    }
    if (granted.has(row.deadline_ns)) problems.push('a journalled grant names the same deadline');
    if (!deadlineRecords.has(row.deadline_ns)) problems.push('no supervisor deadline record names its deadline');
    const issuers = typeof row.issuers === 'string' ? row.issuers.split(',') : [];
    if (!issuers.length || !issuers.every(id => uuid.test(id)) || new Set(issuers).size !== issuers.length) {
      problems.push('its issuer list is empty or malformed');
    }
    const outside = issuers.filter(id => uuid.test(id) && !voterIds.has(id));
    if (outside.length) {
      problems.push('an issuer is not a deployed voter');
      for (const id of outside) foreignIssuers.add(id);
    }
    const installed = big(row.installed_ns) !== null && row.boot === target.boot_id ? map(target, row.installed_ns) : null;
    if (!installed) problems.push('its installation time is absent or not placed on the run\'s timeline');
    const signed = [];
    for (const id of issuers.filter(issuer => voterIds.has(issuer))) {
      const slot = voterIds.get(id);
      const matching = (promises[slot.guest] ?? []).filter(promise => promise.issuer === id && promise.host_boot === row.boot &&
        heartbeatKeys.every(key => promise[key] === row[key]));
      const placed = matching.map(promise => ({ promise, at: promise.boot === slot.boot_id && promise.journal_boot === slot.boot_id
        ? map(slot, promise.boot_ns) : null })).filter(({ at }) => at);
      // The voter signs before the host can install: a record placed only
      // after the installation cannot be the promise the host verified.
      const ordered = placed.filter(({ at }) => !installed || BigInt(at.earliest_ns) <= BigInt(installed.latest_ns));
      if (!matching.length) problems.push(`${slot.guest} journalled no reserved promise for this heartbeat`);
      else if (!placed.length) problems.push(`${slot.guest}'s reserved promise is not placed on the run's timeline`);
      else if (!ordered.length) problems.push(`${slot.guest}'s reserved promise was signed only after the installation`);
      else {
        const chosen = ordered.find(({ at }) => inCut(at)) ?? ordered[0];
        signed.push({ voter: slot.guest, signed_mac: chosen.at, in_split: Boolean(inCut(chosen.at)), list: chosen.promise.list,
          activation: { index: chosen.promise.activation_index, term: chosen.promise.activation_term,
            leader: chosen.promise.activation_leader } });
      }
    }
    const record = { challenge: row.challenge ?? null, supervisor: row.supervisor ?? null, sent_ns: row.sent_ns ?? null,
      deadline_ns: row.deadline_ns ?? null, due_ns: row.due_ns ?? null, installed_ns: row.installed_ns ?? null,
      issuers, installed_mac: installed, in_split: Boolean(inCut(installed)), promises: signed };
    if (problems.length) unverified.push({ ...record, problems });
    else if (record.in_split && signed.every(promise => promise.in_split)) verified.push(record);
    else partial.push(record.challenge);
  }
  if (foreignIssuers.size) {
    failures.push(`The target supervisor credited a promise from ${[...foreignIssuers].join(', ')}, which is not a ` +
      'deployed voter.');
  }
  // Every continuation that is not placed wholly outside the split must
  // match its issuers' records; one installed outside it is only recorded.
  // Problems are grouped, each with the challenges it affects.
  const grouped = (records, inside) => {
    const byProblem = new Map();
    for (const record of records) {
      for (const problem of record.problems) byProblem.set(problem, [...(byProblem.get(problem) ?? []), record.challenge]);
    }
    const listed = challenges => challenges.slice(0, 5).join(', ') + (challenges.length > 5 ? ', …' : '');
    return [...byProblem].map(([problem, challenges]) => `${challenges.length} continuation record` +
      `${challenges.length === 1 ? '' : 's'} ${inside ? 'not placed outside the split' : 'installed outside the split'} ` +
      `failed verification: ${problem} (challenge ${listed(challenges)}).`);
  };
  missing.push(...grouped(unverified.filter(record => !(record.installed_mac && !record.in_split)), true));
  notes.push(...grouped(unverified.filter(record => record.installed_mac && !record.in_split), false));
  if (partial.length) {
    notes.push(`${partial.length} continuation records match their issuers' promises but are not wholly inside the split.`);
  }
  if (execution && !verified.length) {
    missing.push('No verified continuation is shown: no continuation record of the execution, installed inside the ' +
      'split, is matched by a reserved promise each named issuer signed inside the split.');
  }
  const corroborated = verified.filter(record => record.promises.every(({ voter }) =>
    Array.isArray(evidence.receipts?.[voter]) && evidence.receipts[voter].some(receipt => receipt.executionId === execution &&
      receipt.hostBootId === target.boot_id && String(receipt.challenge) === record.challenge && receipt.outcome !== 'granted')));
  if (verified.length) {
    notes.push(`${corroborated.length} of ${verified.length} verified continuations match an ungranted heartbeat receipt ` +
      'with the same challenge at every issuer.');
  }

  // Scopes: the execution ran on the target in every round of the split,
  // including on the target's own clock past the last grant plus the loss
  // margin; every other scope populated before the cut, each an execution
  // the bound profile covers, stayed populated on its host; and no other
  // execution appeared on either host.
  const baselineRows = proof7SplitBaseline(hosts, evidence.scopes?.before);
  const baseline = new Set(baselineRows.map(row => `${row.guest}/${row.execution}`));
  const others = baselineRows.filter(row => !(row.guest === target?.guest && row.execution === execution));
  for (const row of baselineRows) {
    if (!plan.timing?.executions?.includes(row.execution)) {
      missing.push(`${row.guest}/${row.execution} was populated before the cut but the bound profile does not cover it.`);
    }
  }
  const vanished = new Map();
  const watchOthers = (reads, when) => {
    for (const slot of hosts) {
      const read = reads?.[slot.guest];
      if (!read || read.error || !Array.isArray(read.scopes)) {
        if (slot !== target) missing.push(`${when}: no scope read from ${slot.guest}.`);
        continue;
      }
      for (const row of others.filter(other => other.guest === slot.guest)) {
        const key = `${row.guest}/${row.execution}`;
        if (!vanished.has(key) && !read.scopes.some(scope => scope.execution === row.execution && scope.populated === true)) {
          vanished.set(key, when);
        }
      }
    }
  };
  let pastLease = false;
  let covered = false;
  let stopped = null;
  const appeared = new Set();
  for (const round of rounds) {
    watchOthers(round.scopes, `Round ${round.index}`);
    const read = target && round.scopes?.[target.guest];
    if (!read || read.error) { missing.push(`Round ${round.index}: no scope read from the target.`); continue; }
    const running = read.scopes.some(row => row.execution === execution && row.populated === true);
    if (!running) stopped ??= round.index;
    const hostNow = read.before?.boot === target.boot_id ? big(read.before.boottime_ns) : null;
    if (running && roundInCut(round) && lastGrant !== null && hostNow !== null &&
        hostNow > lastGrant + seconds(proof7SplitLimits.loss_margin_s)) {
      pastLease = true;
      // A verified continuation installed by then still held a due beyond it.
      if (verified.some(record => big(record.installed_ns) <= hostNow && big(record.due_ns) >= hostNow)) covered = true;
    }
    for (const slot of hosts) {
      for (const row of round.scopes?.[slot.guest]?.scopes ?? []) {
        if (row.populated && !baseline.has(`${slot.guest}/${row.execution}`)) appeared.add(`${slot.guest}/${row.execution}`);
      }
    }
  }
  for (const slot of hosts) {
    for (const row of evidence.scopes?.after?.[slot.guest]?.scopes ?? []) {
      if (row.populated && !baseline.has(`${slot.guest}/${row.execution}`)) appeared.add(`${slot.guest}/${row.execution}`);
    }
  }
  watchOthers(evidence.scopes?.after, 'After the heal');
  if (execution && target) {
    const read = evidence.scopes?.after?.[target.guest];
    if (!read || read.error || !Array.isArray(read.scopes)) missing.push('After the heal: no scope read from the target.');
    else if (stopped === null && !read.scopes.some(row => row.execution === execution && row.populated === true)) {
      failures.push('The protected execution was not running after the heal.');
    }
  }
  for (const [key, when] of vanished) {
    failures.push(`${key}, populated before the cut, was not running ${when === 'After the heal' ? 'after the heal'
      : `from ${when.toLowerCase()}`}.`);
  }
  if (stopped !== null) failures.push(`From round ${stopped} the protected execution was not running during the split.`);
  if (appeared.size) failures.push(`A new protected execution ran: ${[...appeared].join(', ')}.`);
  if (execution && !pastLease) {
    missing.push('The execution is not shown running inside the split past its last grant deadline plus the loss margin.');
  }
  if (execution && pastLease && verified.length && !covered) {
    missing.push('No verified continuation installed before a round past the last grant plus the loss margin ' +
      'held a due beyond that round.');
  }

  // Both controls kept running with the deployed renewal authority.
  const allStatuses = [['before', evidence.statuses?.before], ...rounds.map(round => [`round ${round.index}`, round.status]),
    ...(evidence.heal_rounds ?? []).map((round, i) => [`after the heal ${i}`, round.status])];
  for (const [when, status] of allStatuses) {
    for (const slot of voters) {
      const state = status?.[slot.guest];
      if (!state || state.error) continue;
      const changed = authorityChange(state, plan.rosterRevision);
      if (changed) failures.push(`${slot.guest} reported ${changed} ${when}.`);
    }
  }
  // The bound profile, committed and identical on both voters throughout:
  // the preflight and last pre-cut statuses, then every status that is fresh
  // or reports lossTiming at all. It must cover the execution.
  if (!plan.timing?.applied) missing.push('No loss timing profile was bound to the run.');
  else if (execution && !plan.timing.executions?.includes(execution)) {
    missing.push(`The bound loss timing profile does not cover execution ${execution}.`);
  }
  const timingReads = [['in preflight', evidence.statuses?.before], ['before the cut', evidence.statuses?.before_cut],
    ...allStatuses.slice(1), ...(evidence.statuses?.after ?? []).map((read, i) => [`in final read ${i}`, read.status])];
  for (const [when, status] of timingReads) {
    for (const slot of voters) {
      const state = status?.[slot.guest];
      const required = when === 'in preflight' || when === 'before the cut';
      if (!required && (!state || state.error || !(proof7SplitStatusFresh(state, slot) || Object.hasOwn(state, 'lossTiming')))) continue;
      if (!proof7SplitTimingShown(state, plan.timing)) missing.push(`${timingText(slot, state)} ${when}, not the bound profile.`);
    }
  }
  for (const round of rounds) {
    for (const slot of voters) {
      const state = round.status?.[slot.guest];
      const unit = round.units?.[slot.guest];
      if (!state || state.error || !unit || unit.error) { missing.push(`Round ${round.index}: no status or unit read from ${slot.guest}.`); continue; }
      if (state.service_state !== 'active' || unit.core?.active !== 'active' || state.boot_id !== slot.boot_id) {
        missing.push(`Round ${round.index}: ${slot.guest} was not shown running.`);
      }
    }
  }
  const unknown = rounds.filter(roundInCut).every(round => voters.every(slot => round.status?.[slot.guest]?.raftLeader?.status === 'unknown'));
  if (rounds.some(roundInCut)) {
    notes.push(unknown ? 'Both voters reported no known leader in every round of the split.'
      : 'A voter reported a known leader during the split.');
  }
  if (!rounds.length) missing.push('No observation round ran during the split.');

  // Loss: neither voter recorded a loss or started a replacement.
  for (const slot of voters) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen)) { missing.push(`${slot.guest}: no loss conditions.`); continue; }
    for (const row of seen) {
      if (row.condition === 'protected_host_loss_recorded') failures.push(`${slot.guest} recorded node ${row.node} lost.`);
      if (row.condition === 'protected_vm_replacement') failures.push(`${slot.guest} advanced a replacement for node ${row.node}.`);
      if (row.condition === 'ordinary_renewal_membership_changed') failures.push(`${slot.guest} latched a membership change.`);
    }
  }

  // After the heal: one agreed leader granted the same execution again.
  const healAt = cutWindow?.end ?? null;
  const renewed = grants.filter(grant => grant.row.stage === 'renewal' && grant.row.raftRoleSampledAfterDecision === 'leader' &&
    grant.row.hostBootId === target?.boot_id && healAt !== null && grant.at && BigInt(grant.at.earliest_ns) > healAt);
  if (execution && !renewed.length) missing.push('No leader is shown granting the execution an ordinary renewal after the heal.');
  const finalLeader = [...(evidence.heal_rounds ?? [])].reverse().map(round => agreedLeader(voters.map(slot => round.status?.[slot.guest])))
    .find(Boolean) ?? null;
  if (execution && !finalLeader) missing.push('The voters are not shown agreeing on a leader after the heal.');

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

  const premise = proof7SplitPremise(plan, evidence);
  if (premise.status !== 'shown') missing.push(`The no-pin premise is ${premise.status}: ${premise.reason}`);
  const cleanup = proof7SplitCleanup(evidence);
  if (cleanup.cut !== 'confirmed') missing.push('The cut\'s recovery was not confirmed.');

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  const raw = value => (value === null ? null : String(value));
  return {
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes, premise,
    continuation: { status: verified.length && covered ? 'shown' : 'unshown', verified, unverified,
      last_grant_deadline_host_boot_ns: raw(lastGrant), past_lease: pastLease, covered },
    renewal_after_heal: renewed.map(grant => ({ voter: grant.slot.guest, term: grant.row.raftTermSampledAfterDecision,
      received_mac: grant.at })),
    leader_after_heal: finalLeader,
    cut_mac_ns: cutWindow && { from: String(cutWindow.from), end: String(cutWindow.end) },
    claim: verdict === 'passed' ? proof7SplitClaim.proves : [],
    does_not_prove: proof7SplitClaim.does_not_prove,
  };
}

async function main(argv) {
  const parsed = parseProof7SplitArgs(argv);
  requireSplit(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  requireSplit(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  // The lab validates the home and reports harness ownership of each slot.
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  requireSplit(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout, slots);
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receipt = JSON.parse(read(parsed.receiptPath, 262144));
  const plan = proof7SplitRunPlan(receipt, { ...parsed, receiptPath: realpathSync(parsed.receiptPath),
    profileBytes: read(parsed.profilePath, 1 << 20), profilePath: realpathSync(parsed.profilePath) });
  const evidence = await runProof7Split(plan, defaultIo(receipt), parsed.output);
  const { verdict, failures, missing, premise, continuation } = evidence.result;
  console.log(JSON.stringify({ label, target: evidence.target, status: evidence.status, cleanup: evidence.cleanup,
    premise: premise.status, continuation: continuation.status, failures, missing,
    evidence: join(parsed.output, 'proof7-split.json') }));
  if (evidence.cleanup.status === 'unconfirmed') {
    console.error('lab proof7-split: the lab did not confirm the cut was healed; check the fault evidence logs.');
    return 1;
  }
  return proof7SplitExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab proof7-split:', error.message);
    process.exitCode = 1;
  });
}
