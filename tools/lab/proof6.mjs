// Phase 1 proof 6 on the managed three-voter phase1 lab: a change of control
// membership and a leader change inside one 90 s lease, with no node recorded
// as lost early. The membership change is an addition: the spare control slot
// cvl-lab-c4 is staged as a caught-up learner before the window and promoted
// to a fourth voter inside it. The leader is then paused through lab fault so
// the other voters elect a successor. Nothing is removed, and renewal pinning
// and loss policy stay as the daemon has them. See
// tools/lab/cluster.md#prove-a-leader-and-membership-change-proof-6.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { closeSync, constants, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync } from 'node:fs';
import { dirname, isAbsolute, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import { isDeepStrictEqual } from 'node:util';
import { hostLossProfile, labSlotsReady, parseRunLog } from './host-loss.mjs';
import { matchesProfile, profileCoverage, proof6Candidate } from './loss-timing.mjs';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { digest, read, transfer } from './phase1-transfer.mjs';

export const proof6Limits = Object.freeze({
  lease_s: 90, lost_margin_s: 15, observe_after_s: 120, round_s: 3, settle_s: 6, pause_default_s: 20,
  pause_min_s: 10, pause_max_s: 45, catch_up_s: 300, membership_s: 90, election_s: 45, ready_s: 60, child_margin_s: 30,
  confirm_s: 15,
});
export const proof6ExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-vm';
const scope = 'D106 VM rehearsal on one Mac: Linux voters and hosts in nested-KVM guests, faults injected inside the guests.';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const slots = ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-h1', 'cvl-lab-h2'];
const endpoints = ['198.18.124.1', '198.18.124.2', '198.18.124.3', '198.18.124.5', '198.18.124.6'];
const staged = Object.freeze({ guest: 'cvl-lab-c4', role: 'control', endpoint: '198.18.124.4' });
// Lima's user-v2 network shares eth0: its gateway takes .2 when a guest
// holds .1, so .1 is a valid guest address unless .2 is a guest too.
const management = /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/;
const gatewayFree = addresses => !['192.168.104.1', '192.168.104.2'].every(gateway => addresses.includes(gateway));
// A leader that logs one of these was asked to record a loss and could not,
// because no qualified profile covers the host: losses are disabled.
const disabledLoss = new Set(['no_qualified_timing_profile', 'loss_timing_profile_lab_only',
  'loss_timing_profile_incomplete', 'loss_timing_profile_conflict']);
// The detector asks Raft for admission from the first suspect interval, and
// Raft refuses until the full loss bound has elapsed. That refusal is the
// normal answer during suspicion, not a disabled loss path.
const admissionRefused = 'loss_raft_admission_refused';
const bootstrapNeeded = { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true };
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
// The restore advice once staging may have changed c4 or the roster.
const restoreHint = 'cvl-lab-c4 staging began, so c4 may be enrolled outside the three-voter topology. Run ' +
  'tools/lab/lab reset --confirm (four voters), then deploy with --voters=3 before host-loss or another proof 6.';

// The checkout this runner ran from, read locally from git. A revision that
// cannot be read is recorded as an error, never guessed.
export function harnessRevision(run = spawnSync, dir = dirname(fileURLToPath(import.meta.url))) {
  const git = args => run('git', ['-C', dir, ...args], { encoding: 'utf8', timeout: 10_000 });
  try {
    const head = git(['rev-parse', 'HEAD']);
    const revision = String(head.stdout ?? '').trim();
    if (head.status !== 0 || !/^[0-9a-f]{40}([0-9a-f]{24})?$/.test(revision)) return { revision: null, error: 'git rev-parse HEAD failed' };
    const status = git(['status', '--porcelain', '--untracked-files=no']);
    return { revision, dirty: status.status === 0 ? String(status.stdout ?? '').trim() !== '' : null };
  } catch (error) {
    return { revision: null, error: error.message };
  }
}
const seconds = n => BigInt(n) * 1_000_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const sameIds = (left, right) => Array.isArray(left) && left.length === right.length &&
  [...left].sort().every((id, i) => id === [...right].sort()[i]);

function requireProof6(condition, message) {
  if (!condition) throw new Error(message);
}

// The lab control settings lab deploy records in the receipt as
// lab_controls, and the form the guest reports from an installed
// configuration (inspect lab_settings, lab-controls). A receipt from before
// lab_controls existed installed neither.
export function proof6LabControls(value) {
  if (value === undefined) return { raftCuts: false, lossTimingProfile: false };
  requireProof6(value !== null && typeof value === 'object' && !Array.isArray(value) &&
    Object.keys(value).length === 2 && typeof value.raftCuts === 'boolean' && typeof value.lossTimingProfile === 'boolean',
  'The receipt lab_controls must give exactly the booleans raftCuts and lossTimingProfile.');
  return { raftCuts: value.raftCuts, lossTimingProfile: value.lossTimingProfile };
}
const labSettings = ({ raftCuts, lossTimingProfile }) => ({ lab_raft_cuts: raftCuts, lab_loss_timing_profile: lossTimingProfile });
const sameLabSettings = (actual, expected) => actual !== null && typeof actual === 'object' &&
  Object.keys(actual).length === 2 && actual.lab_raft_cuts === expected.lab_raft_cuts &&
  actual.lab_loss_timing_profile === expected.lab_loss_timing_profile;
const anyLab = controls => controls.raftCuts || controls.lossTimingProfile;

// The deployment options c4 carries on every guest call, as lab deploy
// passes them to each control slot that is not the seed.
export function stagedOptions(controls) {
  return ['--ordinary-renewal', ...(controls.raftCuts ? ['--lab-raft-cuts'] : []),
    ...(controls.lossTimingProfile ? ['--lab-loss-profile'] : [])];
}

// Why a voter's local status does not show the loss path eligible for the
// plan's profile, or null. lossTiming is absent from status after a failed or
// late read, and {status: 'absent'} after a read without a profile.
export function eligibilityGap(state, expected) {
  if (!state || typeof state !== 'object') return 'no local status';
  const flags = state.bootstrapOptions;
  if (!flags) return 'no bootstrapOptions in local status';
  if (Object.entries(bootstrapNeeded).some(([key, value]) => flags[key] !== value)) {
    return 'bootstrap options without ordinary renewal, protected host failover and lab loss timing';
  }
  if (state.lossTiming == null) return 'no lossTiming in local status';
  if (state.lossTiming.status === 'absent') return 'no applied loss timing profile';
  if (!matchesProfile(state.lossTiming, expected)) return 'a different applied loss timing profile';
  return null;
}

const options = ['receipt', 'workload', 'timing-profile', 'witness', 'loss-evidence', 'pause-s'];

export function parseProof6Args(argv) {
  const flags = {};
  const positional = [];
  const measurementPaths = [];
  let stageOnly = false;
  for (const arg of argv) {
    if (arg === '--stage-only') {
      requireProof6(!stageOnly, 'Repeated option --stage-only.');
      stageOnly = true;
      continue;
    }
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    if (match[1] === 'measurement') {
      requireProof6(match[2] && measurementPaths.length < 64, 'Expected one to 64 non-empty --measurement paths.');
      measurementPaths.push(match[2]);
      continue;
    }
    requireProof6(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  requireProof6(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of options.slice(0, 4)) requireProof6(flags[name], `--${name} is required.`);
  requireProof6(!stageOnly || !measurementPaths.length, '--measurement is unavailable with --stage-only.');
  let pauseS;
  if (Object.hasOwn(flags, 'pause-s')) {
    requireProof6(!stageOnly, '--pause-s is unavailable with --stage-only.');
    requireProof6(/^[1-9][0-9]{0,2}$/.test(flags['pause-s']), '--pause-s takes whole seconds.');
    pauseS = Number(flags['pause-s']);
  }
  return { receiptPath: flags.receipt, workload: flags.workload, profilePath: flags['timing-profile'],
    ...(measurementPaths.length && { measurementPaths }),
    ...(stageOnly ? { stageOnly } : {}), witness: flags.witness, lossEvidencePath: flags['loss-evidence'], pauseS, output: positional[0] };
}

// A passed proof 1 or 2 on this installation and build whose leader recorded
// the loss: evidence that this deployment's loss path records losses at all.
export function proof6LossReference(evidence, receipt, profile, sha256) {
  if (evidence === undefined) return null;
  requireProof6(evidence?.label === label && [1, 2].includes(evidence.proof) && evidence.status === 'passed' &&
    evidence.result?.verdict === 'passed' && evidence.installation_id === receipt.installation_id &&
    evidence.build_sha256 === receipt.build_sha256 && Array.isArray(evidence.result.loss?.recorded) &&
    evidence.result.loss.recorded.length > 0 && evidence.timing_profile?.provenance === profile.provenance &&
    Number.isSafeInteger(evidence.timing_profile.version) && evidence.timing_profile.version <= profile.version,
  'The loss evidence must be a passed host-loss proof 1 or 2 on this installation and build, with a recorded ' +
    'loss under a profile of the same provenance and no later version than --timing-profile.');
  return { sha256, proof: evidence.proof, variant: evidence.variant, run_id: evidence.run_id,
    finished_utc: evidence.finished_utc, recorded_by: evidence.result.loss.recorded,
    profile_version: evidence.timing_profile.version, profile_sha256: evidence.timing_profile.sha256 };
}

export function proof6Plan(receipt, { workload, witness, pauseS, profile, profileSha256, receiptPath,
  lossEvidence, lossEvidenceSha256, measurementBytes, stageOnly = false }) {
  requireProof6(typeof stageOnly === 'boolean', 'Invalid staging mode.');
  requireProof6(receipt?.status === 'deployed' && receipt.voters === 3 && /^[a-f0-9]{64}$/.test(receipt.build_sha256) &&
    /^[a-f0-9]{40}$/.test(receipt.commit) && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < 3 ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      management.test(slot.management_ipv4 ?? '') && slot.mesh?.endpoint === endpoints[i]) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    gatewayFree(receipt.guests.map(slot => slot.management_ipv4)) &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed three-voter receipt with exactly cvl-lab-c1 to c3, h1 and h2; c4 must be a spare.');
  const guests = receipt.guests.map((slot, i) => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: endpoints[i], placement: slot.placement,
  }));
  const voters = guests.slice(0, 3);
  const set = receipt.roster?.membership?.voterSets;
  requireProof6(Array.isArray(set) && set.length === 1 && sameIds(set[0], voters.map(slot => slot.node_id)),
    'The receipt roster is not exactly the three control slots.');
  const flags = receipt.bootstrap_options;
  requireProof6(flags?.ordinaryRenewal === true && flags?.protectedHostFailover === true &&
    typeof flags.labLossTiming === 'boolean', 'Proof 6 needs ordinary renewal and protected host failover.');
  const labControls = proof6LabControls(receipt.lab_controls);
  requireProof6(guests.slice(3).every(slot => slot.placement?.roster_loaded === true),
    'Both hosts must have loaded VM placement.');
  const observer = guests.find(slot => slot.guest === witness && slot !== voters[0]);
  requireProof6(observer, 'The witness must be another guest of this deployment than cvl-lab-c1.');
  requireProof6(typeof workload === 'string' && uuid.test(workload), 'Expected the replica reservation UUID from workloadId.');
  pauseS ??= proof6Limits.pause_default_s;
  requireProof6(Number.isSafeInteger(pauseS) && pauseS >= proof6Limits.pause_min_s && pauseS <= proof6Limits.pause_max_s,
    `--pause-s is ${proof6Limits.pause_min_s} to ${proof6Limits.pause_max_s} seconds.`);
  requireProof6(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  const checked = hostLossProfile(profile, flags.labLossTiming);
  if (measurementBytes !== undefined) {
    requireProof6(!stageOnly && Array.isArray(measurementBytes) && measurementBytes.length > 0 &&
      measurementBytes.length <= 64 && measurementBytes.every(bytes => Buffer.isBuffer(bytes) && bytes.length <= 65536),
    'Expected one to 64 measurement receipts for a staged learner.');
  }
  return {
    guests, voters, seed: voters[0], witness: observer, workload, pauseS, receiptPath, stageOnly,
    // The full receipt and raw measurements stay out of the evidence file.
    ...(measurementBytes && { measurements: { receipt, profileBytes: Buffer.from(JSON.stringify(profile)), measurementBytes } }),
    labLossTiming: flags.labLossTiming, failover: true, labControls,
    profile: { sha256: profileSha256, ...checked },
    lossReference: proof6LossReference(lossEvidence, receipt, checked, lossEvidenceSha256),
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id,
      raft_leader: receipt.raft_leader, bootstrap_options: flags, lab_controls: receipt.lab_controls ?? null },
  };
}

// The same deterministic operation ID lab deploy uses for a control slot's
// endpoints, so an interrupted run or a later deploy finds its receipt.
export function endpointOperation(nodeId) {
  const hash = digest(`canaveral/phase1/endpoints/v1:${nodeId}`);
  return `${hash.slice(0, 8)}-${hash.slice(8, 12)}-8${hash.slice(13, 16)}-a${hash.slice(17, 20)}-${hash.slice(20, 32)}`;
}

export function defaultIo(receipt, labControls) {
  const slow = ['stage', 'install', 'join'];
  const medium = ['proof4-receipts', 'proof4-supervisor', 'inspect', 'membership', 'membership-receipt', 'roster',
    'lab-controls'];
  return {
    // Calls on c4 carry ordinary renewal and the receipt's lab control
    // settings, as lab deploy passes them, so its installer gets the same unit.
    deploy: (slot, operation, args = [], input) => transfer(slot.guest, 'phase1-deploy-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation,
        ...(slot.guest === staged.guest ? stagedOptions(labControls) : []), ...args],
      input === undefined ? [] : [Buffer.from(JSON.stringify(input))],
      slow.includes(operation) ? 120_000 : medium.includes(operation) ? 45_000 : 15_000, 4 << 20),
    conditions: (slot, since) => transfer(slot.guest, 'soak-guest',
      [receipt.build_sha256, slot.guest, 'conditions', since], [], 30_000, 4 << 20),
    lab(args, base) {
      const out = openSync(base + '.stdout', 'wx', 0o600);
      const err = openSync(base + '.stderr', 'wx', 0o600);
      try {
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
        return bytes.subarray(0, readSync(fd, bytes, 0, size, 0)).toString('utf8');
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
    harness: () => harnessRevision(),
    uuid: () => randomUUID(),
    signals: process,
  };
}

const known = state => state?.status === 'known' && uuid.test(state.nodeId ?? '') && Number.isSafeInteger(state.term);
const agreedLeader = states => {
  const first = states[0];
  return states.every(state => known(state) && state.nodeId === first.nodeId && state.term === first.term) ? first : null;
};
// A voter that names another node or term than the initial leader's. An
// unknown leader names neither.
const otherLeader = (state, nodeId, term) => known(state) && (state.nodeId !== nodeId || state.term !== term);
// The parts of a control's local status the assessment reads, under the
// daemon's own field names. A field the daemon left out stays null.
const statusRecord = state => ({ leader: state?.raftLeader ?? null, controlJoinRole: state?.controlJoinRole ?? null,
  bootstrapOptions: state?.bootstrapOptions ?? null, lossTiming: state?.lossTiming ?? null });

// Every four-voter confirmation poll and the pause of c1 come before this
// instant: the confirmation budget from the read that observed the settled
// roster, never past the lease that began with the transition request.
const confirmBy = (requested, settled) => [settled + seconds(proof6Limits.confirm_s),
  requested + seconds(proof6Limits.lease_s)].reduce((a, b) => (a < b ? a : b));

// Retain the fields needed to check the spare's identity, including on an
// independent read after the trial. No enrolment material belongs here.
function spareInspection(row) {
  const { build_sha256, boot_id, address, active, pending, replacing_build, replicated,
    mesh_endpoints, lab_settings, lab_guest, identity } = row;
  return { build_sha256, boot_id, address, active, pending, replacing_build, replicated,
    mesh_endpoints, lab_settings, lab_guest, identity: identity && {
      node_id: identity.node_id, installation_id: identity.installation_id, replicated: identity.replicated,
    } };
}

// Rebuild coverage from the exact input receipts. A committed digest alone
// cannot establish that the learner contributed its own four voter bounds.
function measuredSpare(plan, evidence, before) {
  const { receipt, profileBytes, measurementBytes } = plan.measurements;
  requireProof6(plan.profile.executions.length === 1,
    'Measuring a spare for proof 6 requires a profile for exactly one execution.');
  const candidate = proof6Candidate(receipt, before);
  const covered = profileCoverage({ receipt, profileBytes, version: plan.profile.version, measurementBytes,
    executions: { [evidence.execution]: evidence.target }, candidate });
  requireProof6(covered.status === 'covered', 'Missing learner or deployment measurements: ' + covered.missing.join(', '));
  requireProof6(covered.sha256 === plan.profile.applied.sha256 &&
    sameIds(covered.measured_voters, [...plan.voters.map(slot => slot.guest), staged.guest]),
  'The measurement receipts do not cover the planned profile and all four controllers.');
  return { candidate, covered };
}

function measuredControllers(plan, evidence) {
  const coverage = evidence.loss_coverage;
  const { candidate, covered } = measuredSpare(plan, evidence, coverage?.before);
  const after = proof6Candidate(plan.measurements.receipt, coverage.after);
  const actual = evidence.staged;
  requireProof6(isDeepStrictEqual(candidate, after) && actual?.guest === candidate.guest &&
    actual.node_id === candidate.node_id && actual.boot_id === candidate.boot_id &&
    actual.management_ipv4 === candidate.management_ipv4 &&
    actual.status?.controlJoinRole === 'learner' && !eligibilityGap(actual.status, plan.profile.applied) &&
    coverage.measurement_set === covered.measurement_set,
  'The measured learner, boot, profile or measurement set changed.');
  return covered.measured_voters;
}

export async function runProof6(plan, io, output) {
  const { guests, voters, seed, witness, workload } = plan;
  const hosts = guests.filter(slot => slot.role === 'host');
  const c4 = { ...staged, node_id: null, boot_id: null };
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, proof: 6, run_id: io.id(), revision: plan.receipt.commit, build_sha256: plan.receipt.build_sha256,
    installation_id: plan.receipt.installation_id, receipt_path: plan.receiptPath, workload, witness: witness.guest,
    harness: io.harness ? io.harness() : { revision: null, error: 'not read' },
    loss_coverage: { measured_voters: voters.map(slot => slot.guest), unmeasured_voters: [staged.guest],
      basis: 'The measured-lab profile bounds controller error only on the voters of the deployment it was composed on.' },
    stage_only: plan.stageOnly, pause_s: plan.stageOnly ? null : plan.pauseS,
    voters_before: voters.map(slot => slot.guest), staged_voter: staged.guest,
    timing_profile: plan.profile, lab_loss_timing: plan.labLossTiming, loss_reference: plan.lossReference,
    lab_controls: { planned: plan.labControls, recorded: plan.receipt.lab_controls !== null, installed: {} },
    applied_profiles: { before: {} },
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, staging: { steps: [], attempts: [] }, activation: {}, election: { polls: [] }, faults: {},
    rounds: [], receipts: {}, supervisor: {}, conditions: {}, clocks: {}, errors: [],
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
  const calibrate = async slot => {
    const { discipline } = await io.deploy(slot, 'proof4-clock');
    const capture = phase1ClockCapture(slot.boot_id, discipline, io.hrtime);
    for (;;) {
      let pending;
      capture.request(() => { pending = io.deploy(slot, 'proof4-clock'); });
      const sample = await pending;
      requireProof6(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const startFault = (key, args, spawned = io.hrtime()) => {
    const record = { command: ['tools/lab/lab', ...args], mac_spawned_ns: String(spawned), utc_spawned: io.utc() };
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
  const step = (name, extra = {}) => evidence.staging.steps.push({ step: name, mac_ns: String(io.hrtime()), ...extra });
  // Before every call that may change c4 or the roster, attempted or not
  // completed: the first one sets the restore advice and leaves it on disk,
  // so a failed or killed run still says how to restore the topology.
  const mutating = name => {
    evidence.staging.attempts.push({ step: name, mac_ns: String(io.hrtime()) });
    if (evidence.restore) return;
    evidence.restore = restoreHint;
    evidence.staging.first_change = name;
    try {
      io.write(join(output, 'restore.json'), JSON.stringify({ restore: restoreHint, first_change: name, utc: io.utc() }) + '\n');
    } catch (error) {
      evidence.errors.push(`restore hint: ${error.message}`);
    }
  };

  // Membership through c1's lab operator session, as lab deploy submits it.
  const controlSet = () => waitFor(async () => (await io.deploy(seed, 'roster')).controlSet, proof6Limits.membership_s * 1000,
    'Could not read the control set through cvl-lab-c1.');
  const revision = ({ term, index, leader }) => ({ term, index, leader });
  const submit = (id, request) => { mutating(`membership ${request.action}`); return io.deploy(seed, 'membership', [id], request); };
  const finishMembership = async ({ kind, operationId, expectedRevision }) => {
    await waitFor(async () => {
      const { pending: intent } = await controlSet();
      requireProof6(!intent || intent.operationId === operationId, 'The membership intent changed during the run.');
      if (intent?.checkpointRequired) {
        const archived = await submit(operationId, { action: 'archive', position: intent.checkpointRequired });
        requireProof6(archived.position || archived.retry, `Could not archive ${kind}.`);
        return false;
      }
      const applied = await submit(operationId, { action: 'apply', expectedRevision: intent?.jointRevision ?? expectedRevision });
      requireProof6(applied.position || applied.retry, `Could not apply ${kind}.`);
      return applied.position;
    }, proof6Limits.membership_s * 1000, `Could not commit ${kind} with a quorum.`);
  };
  const membership = async (kind, change, operationId = io.uuid()) => {
    const { current, pending } = await controlSet();
    requireProof6(!pending, 'A different membership change is pending.');
    const expectedRevision = revision(current);
    await waitFor(async () => {
      const prepared = await submit(operationId, { action: 'prepare', expectedRevision, change });
      requireProof6(prepared.position || prepared.retry, `Could not prepare ${kind}.`);
      return prepared.position;
    }, proof6Limits.membership_s * 1000, `Could not prepare ${kind}.`);
    await finishMembership({ kind, operationId, expectedRevision });
    return operationId;
  };
  const units = slot => io.deploy(slot, 'host-loss-units');
  const since = {};

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  let pause;
  const plannedLab = labSettings(plan.labControls);
  const noLab = labSettings({ raftCuts: false, lossTimingProfile: false });
  // What the running service actually has: configuration, unit and process.
  const runningLab = async slot => {
    const settings = await io.deploy(slot, 'lab-controls');
    evidence.lab_controls.installed[slot.guest] = settings;
    requireProof6(sameLabSettings(settings, plannedLab),
      `${slot.guest}: the running service's lab control settings differ from the receipt's lab_controls.`);
  };
  trial: try {
    // Owned, active deployment matching the receipt, as for proofs 1 and 2.
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => requireProof6(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    inspected.forEach((row, i) => requireProof6(typeof row.lab_guest === 'boolean' &&
      sameLabSettings(row.lab_settings, guests[i].role === 'control' ? plannedLab : noLab) &&
      (guests[i].role !== 'control' || !anyLab(plan.labControls) || row.lab_guest === true),
    `${guests[i].guest}: the installed lab control settings differ from the receipt's lab_controls or are not reported.`));
    // The spare holds the same staged build and no mesh; it may already be
    // this installation's learner from an interrupted run, never a voter.
    // Its descriptor must allow the receipt's lab settings before any change.
    let spare = await io.deploy(c4, 'inspect');
    requireProof6(spare?.build_sha256 === plan.receipt.build_sha256 && uuid.test(spare.boot_id ?? '') &&
      management.test(spare.address ?? '') && !guests.some(slot => slot.management_ipv4 === spare.address) &&
      gatewayFree([...guests.map(slot => slot.management_ipv4), spare.address]) &&
      spare.mesh_endpoints == null && spare.pending === false && spare.replacing_build === false &&
      (spare.identity == null || spare.identity.installation_id === plan.receipt.installation_id),
    'cvl-lab-c4 must hold the staged build, no mesh, no pending enrolment and no other installation.');
    requireProof6(typeof spare.lab_guest === 'boolean' && Object.hasOwn(spare, 'lab_settings') &&
      (spare.lab_settings === null ? spare.identity == null && !spare.active : sameLabSettings(spare.lab_settings, plannedLab)) &&
      (!anyLab(plan.labControls) || spare.lab_guest === true),
    'cvl-lab-c4 must report an installed configuration with the receipt\'s lab_controls, or none before enrolment, ' +
      'and the lab guest marker those settings need.');
    evidence.staged_descriptor = { lab_settings: spare.lab_settings, lab_guest: spare.lab_guest, identity: spare.identity ?? null,
      active: spare.active, replicated: spare.replicated ?? null };
    c4.boot_id = spare.boot_id;
    for (const slot of voters) await runningLab(slot);
    if (spare.active) await runningLab(c4);
    const states = await Promise.all(guests.map(slot => io.deploy(slot, 'status')));
    const identities = await Promise.all(guests.map(units));
    guests.forEach((slot, i) => {
      requireProof6(states[i].boot_id === slot.boot_id && states[i].service_state === 'active' &&
        identities[i].boot_id === slot.boot_id && identities[i].core?.active === 'active' &&
        identities[i].core.freezer === 'running' && invocation.test(identities[i].core.invocation ?? '') &&
        (slot.role !== 'host' || (identities[i].supervisor?.active === 'active' &&
          invocation.test(identities[i].supervisor.invocation ?? ''))) && ns.test(identities[i].realtime_ns ?? ''),
      `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.identities.before[slot.guest] = { boot_id: identities[i].boot_id, realtime_ns: identities[i].realtime_ns,
        core: identities[i].core, supervisor: identities[i].supervisor };
      since[slot.guest] = sinceOf(identities[i].realtime_ns);
    });
    // Only c1 holds the lab operator session, and a membership request must
    // reach the leader, so the addition is submitted while c1 leads.
    const leader = agreedLeader(states.slice(0, 3).map(state => state.raftLeader));
    requireProof6(leader?.nodeId === seed.node_id,
      'The three voters do not agree that cvl-lab-c1 leads; only its operator session can submit membership.');
    evidence.leader_before = leader;
    // The loss path is eligible only if every voter has committed failover and
    // lab timing and applied exactly the planned measured-lab profile.
    voters.forEach((slot, i) => {
      evidence.applied_profiles.before[slot.guest] = { bootstrapOptions: states[i].bootstrapOptions ?? null,
        lossTiming: states[i].lossTiming ?? null };
      const gap = eligibilityGap(states[i], plan.profile.applied);
      requireProof6(!gap, `${slot.guest}: the loss path is not eligible for --timing-profile: ${gap}.`);
    });
    const { controlSet: set, nodes } = await io.deploy(seed, 'roster');
    const ids = guests.map(slot => slot.node_id);
    // Only c4's own staging may be pending, from an interrupted run.
    const resumable = pending => !pending || (spare.identity != null &&
      ['add_learner', 'update_endpoints'].includes(pending.kind) && sameIds(pending.nodes, [spare.identity.node_id]));
    requireProof6(set && resumable(set.pending) && set.current?.voterSets?.length === 1 &&
      sameIds(set.current.voterSets[0], voters.map(slot => slot.node_id)) && Array.isArray(nodes) &&
      nodes.every(row => ids.includes(row.id) || row.id === spare.identity?.node_id) &&
      ids.every(id => nodes.some(row => row.id === id && row.state === 'active')),
    'The live roster is not the receipt\'s three voters and five active nodes, with only c4 besides them and ' +
      'nothing pending but c4\'s own staging.');
    evidence.membership_before = set.current;
    const rows = await io.deploy(seed, 'proof4-receipts', [workload, since[seed.guest]]);
    const grant = rows.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      hosts.some(slot => slot.node_id === row.sender?.nodeId && slot.boot_id === row.hostBootId) &&
      uuid.test(row.executionId ?? ''));
    requireProof6(grant, 'The leader has no renewal grant for this workload from either host.');
    requireProof6(!rows.some(row => row.executionId !== grant.executionId && row.outcome === 'granted'),
      'Another execution of this workload holds a recent grant.');
    const target = hosts.find(slot => slot.node_id === grant.sender.nodeId);
    const other = hosts.find(slot => slot !== target);
    evidence.execution = grant.executionId;
    evidence.target = target.guest;
    requireProof6(plan.profile.executions.includes(grant.executionId),
      'The loss timing profile has no bounds for the running execution.');
    const supervisor = await io.deploy(target, 'proof4-supervisor', [grant.executionId, since[target.guest]]);
    requireProof6(supervisor.some(row => row.boot === target.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !supervisor.some(row => row.stopped_ns) &&
      (await io.deploy(target, 'proof4-scope', [grant.executionId])).populated === true &&
      (await io.deploy(other, 'proof4-scope', [grant.executionId])).populated === false,
    'The protected execution has no live supervisor deadline and populated scope on one host alone.');

    if (plan.measurements) {
      const before = spareInspection(spare);
      const { candidate, covered } = measuredSpare(plan, evidence, before);
      requireProof6(!set.pending && set.progress?.some(peer => peer.nodeId === candidate.node_id &&
        peer.promotionBlocker === null), 'Measured cvl-lab-c4 must already be a caught-up learner.');
      evidence.loss_coverage = { before, measurement_set: covered.measurement_set,
        measured_voters: covered.measured_voters, unmeasured_voters: [],
        basis: 'The committed measurement set covers the voters and the staged learner on this boot.' };
    }

    // Stage c4 as a caught-up learner, as lab deploy enrols c2 to c4.
    phase = 'stage';
    evidence.staging.resumed = spare.identity != null;
    // An enrolled c4 from an interrupted run already needs the reset.
    if (spare.identity) mutating('resume');
    if (!spare.identity) {
      mutating('stage');
      await io.deploy(c4, 'stage');
      step('stage');
      mutating('offer');
      const offer = await io.deploy(seed, 'offer', [c4.guest]);
      requireProof6(typeof offer?.joinString === 'string' && offer.joinString.startsWith('cnv1.'), 'Invalid enrolment offer for cvl-lab-c4.');
      mutating('join');
      await io.deploy(c4, 'join', [], offer);
      step('join');
      spare = await io.deploy(c4, 'inspect');
      requireProof6(spare.identity?.installation_id === plan.receipt.installation_id && uuid.test(spare.identity.node_id ?? ''),
        'cvl-lab-c4 enrolment did not confirm the installation.');
    }
    c4.node_id = spare.identity.node_id;
    evidence.staged = { guest: c4.guest, node_id: c4.node_id, boot_id: c4.boot_id, management_ipv4: spare.address };
    let current = await controlSet();
    requireProof6(!current.current.voterSets.some(voters => voters.includes(c4.node_id)),
      'cvl-lab-c4 is already a voter; reset with --voters=4 before another run.');
    if (current.pending) {
      requireProof6(['add_learner', 'update_endpoints'].includes(current.pending.kind) &&
        sameIds(current.pending.nodes, [c4.node_id]), 'A different membership change is pending.');
      await finishMembership(current.pending);
      step('resume ' + current.pending.kind);
      current = await controlSet();
    }
    if (!spare.replicated && !current.progress?.some(peer => peer.nodeId === c4.node_id)) {
      mutating('grant-control');
      await io.deploy(seed, 'grant-control', [c4.node_id]);
      mutating('request-control');
      await membership('add_learner', await io.deploy(c4, 'request-control'));
      step('add_learner');
    }
    if (!spare.active || spare.replacing_build) {
      mutating('install');
      await io.deploy(c4, 'install');
      spare = await io.deploy(c4, 'inspect');
      requireProof6(spare.active === true && spare.replacing_build === false && spare.identity?.node_id === c4.node_id,
        'cvl-lab-c4 service or build verification failed after install.');
      step('install');
    }
    const endpointsId = endpointOperation(c4.node_id);
    const expected = revision((await controlSet()).current);
    const committed = await waitFor(async () => {
      const result = await io.deploy(seed, 'membership-receipt', [endpointsId], { action: 'apply', expectedRevision: expected });
      return (result.position || result.missing) && result;
    }, proof6Limits.membership_s * 1000, 'Could not check the committed cvl-lab-c4 endpoints.');
    if (committed.missing) {
      await membership('update_endpoints', await io.deploy(c4, 'endpoints'), endpointsId);
      step('update_endpoints');
    }
    await waitFor(async () => (await controlSet()).progress?.some(peer => peer.nodeId === c4.node_id &&
      peer.promotionBlocker === null), proof6Limits.catch_up_s * 1000, 'cvl-lab-c4 did not catch up as a learner.');
    step('caught_up');
    await runningLab(c4);
    // The learner reports its own role and the profile it has replicated.
    const learner = await waitFor(async () => {
      const state = await io.deploy(c4, 'status');
      return state?.controlJoinRole === 'learner' && !eligibilityGap(state, plan.profile.applied) && state;
    }, proof6Limits.ready_s * 1000, 'cvl-lab-c4 did not report controlJoinRole learner with the applied profile.');
    evidence.staged.status = { controlJoinRole: learner.controlJoinRole, bootstrapOptions: learner.bootstrapOptions,
      lossTiming: learner.lossTiming };
    const unit = await units(c4);
    requireProof6(unit.boot_id === c4.boot_id && unit.core?.active === 'active' && invocation.test(unit.core.invocation ?? '') &&
      ns.test(unit.realtime_ns ?? ''), 'cvl-lab-c4 daemon is not active after staging.');
    evidence.identities.before[c4.guest] = { boot_id: unit.boot_id, realtime_ns: unit.realtime_ns, core: unit.core, supervisor: null };
    since[c4.guest] = sinceOf(unit.realtime_ns);

    // Staging is complete only while the original voting set is still
    // intact and c4 is ready to promote. It is never a proof verdict.
    if (plan.stageOnly) {
      const confirmed = await controlSet();
      requireProof6(!abort.signal.aborted && !confirmed.pending &&
        confirmed.current?.voterSets?.length === 1 &&
        sameIds(confirmed.current.voterSets[0], voters.map(slot => slot.node_id)) &&
        confirmed.progress?.some(peer => peer.nodeId === c4.node_id && peer.promotionBlocker === null),
      'Staging did not leave the original three voters and a caught-up learner.');
      evidence.membership_after = confirmed;
      evidence.status = 'staged';
      break trial;
    }

    phase = 'calibrate';
    evidence.calibrated = [...voters, c4, target].map(slot => slot.guest);
    for (const slot of [...voters, c4, target]) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    await io.sleep(proof6Limits.settle_s * 1000, abort.signal);
    requireProof6(!abort.signal.aborted, 'Interrupted before the membership change.');

    // The window. First the addition: c4 becomes the fourth voter.
    phase = 'activate';
    evidence.started_utc = io.utc();
    const target4 = [...voters.map(slot => slot.node_id), c4.node_id];
    // An addition only: the transition keeps every current voter.
    const before4 = (await controlSet()).current;
    requireProof6(before4?.voterSets?.length === 1 && sameIds(before4.voterSets[0], voters.map(slot => slot.node_id)),
      'The voter set changed before the promotion; proof 6 never removes a voter.');
    evidence.activation.requested_mac_ns = String(io.hrtime());
    evidence.activation.operation_id = await membership('transition_voters', { Transition: { voters: target4, departing: {} } });
    const settled = await waitFor(async () => {
      const read = await timed(() => io.deploy(seed, 'roster'));
      const now = read.value?.controlSet;
      return now && !now.pending && now.current?.voterSets?.length === 1 && sameIds(now.current.voterSets[0], target4) &&
        { read, current: now.current };
    }, proof6Limits.membership_s * 1000, 'The four-voter roster did not settle.');
    Object.assign(evidence.activation, { confirmed_mac_ns: settled.read.mac_received_ns, membership: settled.current,
      voters_after: settled.current.voterSets[0] });
    // Keep the election distinct: c1 must still lead in the same term. A voter
    // can report no leader for a moment after the promotion, so all four are
    // polled for a bounded time inside the lease. Every poll is kept. Another
    // leader, another term or an unreadable status ends the run at once. A
    // poll that starts or completes too late never leads to the pause.
    const confirmers = [...voters, c4];
    const deadline = confirmBy(BigInt(evidence.activation.requested_mac_ns), BigInt(evidence.activation.confirmed_mac_ns));
    const unconfirmed = `The four voters did not all confirm cvl-lab-c1 leading in term ${leader.term} after the promotion ` +
      'in time to pause it.';
    evidence.activation.polls = [];
    for (;;) {
      const sent = io.hrtime();
      requireProof6(sent < deadline, unconfirmed);
      const reads = await Promise.all(confirmers.map(slot => timed(() => io.deploy(slot, 'status'))));
      const statuses = Object.fromEntries(confirmers.map((slot, i) => [slot.guest,
        reads[i].error ? { error: reads[i].error } : statusRecord(reads[i].value)]));
      const leaders = reads.map(read => read.value?.raftLeader);
      const still = agreedLeader(leaders);
      const received = io.hrtime();
      evidence.activation.polls.push({ mac_sent_ns: String(sent), mac_received_ns: String(received), statuses });
      Object.assign(evidence.activation, { leader_after: still, statuses });
      requireProof6(!leaders.some(state => otherLeader(state, seed.node_id, leader.term)),
        'The leader changed during the membership change, so the election would not be distinct.');
      const unreadable = reads.find(read => read.error);
      requireProof6(!unreadable, unreadable?.error);
      requireProof6(!abort.signal.aborted, 'Interrupted before the leader pause.');
      requireProof6(received < deadline, unconfirmed);
      if (still) break;
      requireProof6(io.hrtime() + 500_000_000n < deadline, unconfirmed);
      await io.sleep(500, abort.signal);
    }

    // Then the leader change: freeze c1's daemon until the others elect.
    phase = 'elect';
    const spawned = io.hrtime();
    requireProof6(spawned < deadline, unconfirmed);
    pause = startFault('pause', ['fault', seed.guest, witness.guest, 'daemon-pause', join(output, 'pause'), String(plan.pauseS)],
      spawned);
    pause.record.seconds = plan.pauseS;
    await waitFor(async () => {
      if (pause.settled()) throw new Error('The leader pause ended before it was observed.');
      return (await units(seed)).core?.freezer === 'frozen';
    }, proof6Limits.ready_s * 1000, 'The leader daemon was not observed frozen.');
    pause.record.mac_confirmed_ns = String(io.hrtime());
    let notBefore = pause.record.mac_confirmed_ns;
    const electorate = [...voters.slice(1), c4];
    const elected = await waitFor(async () => {
      const read = await timed(() => Promise.all(electorate.map(slot => io.deploy(slot, 'status'))));
      // Every poll is kept, so a leader seen only between polls that agree
      // is still on record.
      evidence.election.polls.push({ mac_sent_ns: read.mac_sent_ns, mac_received_ns: read.mac_received_ns,
        ...(read.error ? { error: read.error } : { leaders: Object.fromEntries(electorate.map((slot, i) =>
          [slot.guest, read.value[i]?.raftLeader ?? null])) }) });
      const seen = read.value && agreedLeader(read.value.map(state => state.raftLeader));
      if (seen && seen.term > leader.term && electorate.some(slot => slot.node_id === seen.nodeId)) return { read, seen };
      notBefore = read.mac_sent_ns;
    }, proof6Limits.election_s * 1000, 'cvl-lab-c2, c3 and c4 did not agree on a successor.');
    Object.assign(evidence.election, { previous: leader, successor: elected.seen, not_before_mac_ns: notBefore,
      observed_mac_ns: elected.read.mac_received_ns,
      statuses: Object.fromEntries(electorate.map((slot, i) => [slot.guest, statusRecord(elected.read.value[i])])),
      successor_guest: electorate.find(slot => slot.node_id === elected.seen.nodeId).guest });

    // Observe for one lease and the loss margin after the later event.
    phase = 'observe';
    const all = [...guests, c4];
    const end = BigInt(elected.read.mac_received_ns) + seconds(proof6Limits.observe_after_s);
    let leaderNow = electorate.find(slot => slot.node_id === elected.seen.nodeId);
    for (let index = 0; !abort.signal.aborted && io.hrtime() < end; index++) {
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()), status: {}, units: {} };
      // A frozen daemon answers no local status; its unit still reports.
      const asked = all.filter(slot => slot !== seed || pause.settled());
      const samples = await Promise.all([...asked.map(slot => timed(() => io.deploy(slot, 'status'))),
        ...all.map(slot => timed(() => units(slot)))]);
      asked.forEach((slot, i) => {
        const state = samples[i];
        round.status[slot.guest] = state.error ? { error: state.error } : { boot_id: state.value.boot_id,
          service_state: state.value.service_state, mesh_gate: state.value.mesh?.gate ?? null,
          ...(slot.role === 'control' ? statusRecord(state.value) : { leader: state.value.raftLeader ?? null }) };
      });
      all.forEach((slot, i) => {
        const sample = samples[asked.length + i];
        round.units[slot.guest] = sample.error ? { error: sample.error } : { ...sample.value,
          mac_sent_ns: sample.mac_sent_ns, mac_received_ns: sample.mac_received_ns };
      });
      const agreed = agreedLeader([...voters, c4].filter(slot => round.status[slot.guest] && !round.status[slot.guest].error)
        .map(slot => round.status[slot.guest].leader));
      leaderNow = [...voters, c4].find(slot => slot.node_id === agreed?.nodeId) ?? leaderNow;
      const found = await timed(() => io.deploy(leaderNow, 'proof4-receipts', [workload, since[leaderNow.guest]]));
      round.receipts = { from: leaderNow.guest, ...(found.error ? { error: found.error } : { rows: found.value.length }) };
      const scoped = await timed(() => io.deploy(target, 'proof4-scope', [evidence.execution]));
      round.target_scope = scoped.error ? { error: scoped.error } : { populated: scoped.value.populated,
        mac_sent_ns: scoped.mac_sent_ns, mac_received_ns: scoped.mac_received_ns };
      round.mac_received_ns = String(io.hrtime());
      evidence.rounds.push(round);
      await io.sleep(proof6Limits.round_s * 1000, abort.signal);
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
    if (evidence.status !== 'refused' && !plan.stageOnly && !evidence.interrupted) {
      phase = 'collect';
      const collect = async fn => {
        const result = await timed(fn);
        return result.error ? { error: result.error } : result.value;
      };
      // The pause thaws on its own; collect after it, so c1 answers again.
      if (pause && !pause.settled()) {
        await within(pause.done, (plan.pauseS + proof6Limits.child_margin_s) * 1000);
      }
      const all = c4.node_id ? [...guests, c4] : guests;
      for (const slot of all) {
        const unit = await collect(() => units(slot));
        evidence.identities.after[slot.guest] = unit.error ? unit : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
      }
      if (plan.measurements) {
        evidence.loss_coverage.after = await collect(async () => spareInspection(await io.deploy(c4, 'inspect')));
      }
      const roster = await collect(() => io.deploy(seed, 'roster'));
      evidence.membership_after = roster.error ? roster : roster.controlSet ?? null;
      for (const slot of all.filter(slot => slot.role === 'control' && since[slot.guest])) {
        evidence.receipts[slot.guest] = await collect(() => io.deploy(slot, 'proof4-receipts', [workload, since[slot.guest]]));
      }
      const target = guests.find(slot => slot.guest === evidence.target);
      if (target && evidence.execution) {
        evidence.supervisor[target.guest] = await collect(() =>
          io.deploy(target, 'proof4-supervisor', [evidence.execution, since[target.guest]]));
      }
      for (const slot of all.filter(slot => since[slot.guest])) {
        evidence.conditions[slot.guest] = await collect(() => io.conditions(slot, since[slot.guest]));
      }
      // Second anchors after the journal reads cover every collected event.
      for (const name of evidence.calibrated ?? []) {
        const slot = all.find(other => other.guest === name);
        if (!evidence.clocks[name]?.before) continue;
        try { evidence.clocks[name].after = await calibrate(slot); } catch (error) { evidence.clocks[name].error = error.message; }
      }
    }
  } finally {
    const bound = proof6Limits.child_margin_s * 1000 + (pause ? plan.pauseS * 1000 : 0);
    if (children.length) await within(Promise.all(children), bound);
    for (const [key, record] of Object.entries(evidence.faults)) {
      record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log?.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (plan.stageOnly && evidence.status !== 'refused') {
      if (evidence.status !== 'staged' || evidence.interrupted) evidence.status = 'staging_failed';
    } else if (evidence.status !== 'refused') {
      evidence.result = assessProof6(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    const daemon = evidence.faults.pause;
    evidence.cleanup = !daemon ? 'none' : daemon.exit_code === 0 && daemon.run_log?.status === '0' ? 'confirmed' : 'unconfirmed';
    // c4 joins with no mesh; lab deploy cannot reshape the formed mesh. The
    // advice was set before the first change that may have reached c4.
    evidence.finished_utc = io.utc();
    io.write(join(output, 'proof6.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;

// Why the raw evidence does not show c4 settled as a fourth voter and then all
// four voters confirming c1 in its original term before the pause, or null.
// The agreement comes from the last raw poll; the summary fields must match it.
function confirmationGap(plan, evidence, four) {
  const act = evidence.activation ?? {};
  const { seed } = plan;
  const guests = [...plan.voters.map(slot => slot.guest), staged.guest];
  const original = evidence.leader_before;
  if (!known(original) || original.nodeId !== seed.node_id) return 'cvl-lab-c1 was not the recorded leader before it';
  const requested = big(act.requested_mac_ns);
  const settled = big(act.confirmed_mac_ns);
  if (requested === null || settled === null || settled < requested) return 'no timed request and settled roster';
  const sets = act.membership?.voterSets;
  if (sets?.length !== 1 || !sameIds(sets[0], four) || !sameIds(act.voters_after, four)) {
    return 'the settled roster is not the four voters';
  }
  const polls = act.polls;
  if (!Array.isArray(polls) || !polls.length) return 'no confirmation poll';
  const deadline = confirmBy(requested, settled);
  let floor = settled;
  for (const [i, poll] of polls.entries()) {
    const sent = big(poll?.mac_sent_ns);
    const received = big(poll?.mac_received_ns);
    if (sent === null || received === null || sent < floor || received < sent) return `confirmation poll ${i} is out of order`;
    if (received >= deadline) return `confirmation poll ${i} ended after the time allowed`;
    floor = received;
  }
  const paused = big(evidence.faults?.pause?.mac_spawned_ns);
  if (paused === null || paused < floor) return 'no leader pause after the last poll';
  if (paused >= deadline) return 'the leader pause began after the time allowed';
  const { statuses } = polls.at(-1);
  if (!sameIds(Object.keys(statuses ?? {}), guests) || guests.some(guest => {
    const leader = statuses[guest]?.leader;
    return Boolean(statuses[guest]?.error) || !known(leader) || leader.nodeId !== seed.node_id || leader.term !== original.term;
  })) return 'the last poll does not show all four voters confirming the original leader and term';
  if (!isDeepStrictEqual(act.statuses, statuses) || !isDeepStrictEqual(act.leader_after, statuses[seed.guest].leader)) {
    return 'the summary does not match the last poll';
  }
  return null;
}

// Definite failures first, then any missing or unproven evidence makes the run
// inconclusive. Activation, election and the loss path are judged separately.
// Times are Mac monotonic nanoseconds.
export function assessProof6(plan, evidence) {
  const { voters, seed, guests } = plan;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const staged4 = evidence.staged;
  const target = guests.find(slot => slot.guest === evidence.target);
  const controls = staged4 ? [...voters, { ...staged, ...staged4 }] : voters;
  const clocks = {};
  // Every voter, c4 and the execution host, each on the boot it kept, with
  // one clock discipline from the first anchor to the last.
  const bootOf = name => (name === staged.guest ? staged4?.boot_id : guests.find(slot => slot.guest === name)?.boot_id);
  if (evidence.calibrated && (!staged4 || !target ||
      !sameIds(evidence.calibrated, [...controls, target].map(slot => slot.guest)))) {
    missing.push('The calibrated guests are not the voters, cvl-lab-c4 and the execution host.');
  }
  for (const name of evidence.calibrated ?? []) {
    const pair = evidence.clocks?.[name];
    try {
      requireProof6(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      requireProof6(pair.before.boot === bootOf(name) && pair.after.boot === bootOf(name), 'on another boot');
      requireProof6(JSON.stringify(pair.before.discipline) === JSON.stringify(pair.after.discipline),
        'discipline changed during the run');
      clocks[name] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${name}: clock calibration ${error.message}`);
    }
  }
  if (!evidence.calibrated) missing.push('No clock calibration was taken.');
  const map = (name, boot, value) => { try { return clocks[name]?.map(boot, value) ?? null; } catch { return null; } };
  const before = evidence.identities?.before ?? {};
  const after = evidence.identities?.after ?? {};
  const rounds = evidence.rounds ?? [];

  // Activation: c4 promoted to a settled fourth voter while c1 kept the lead.
  const act = evidence.activation ?? {};
  let activation = null;
  const four = staged4 ? [...voters.map(slot => slot.node_id), staged4.node_id] : null;
  const polls = act.polls ?? [];
  const confirmed = polls.at(-1)?.statuses;
  const changed = polls.some(poll => Object.values(poll?.statuses ?? {})
    .some(state => otherLeader(state?.leader, seed.node_id, evidence.leader_before?.term)));
  const unsettled = !four ? 'cvl-lab-c4 was never staged' : changed ? 'a poll names another leader or term'
    : confirmationGap(plan, evidence, four);
  if (!unsettled) {
    activation = { earliest_ns: act.requested_mac_ns, latest_ns: act.confirmed_mac_ns, voter: staged.guest,
      node_id: staged4.node_id, membership: act.membership };
  } else {
    missing.push('The promotion of cvl-lab-c4 to a fourth voter was not observed settled with cvl-lab-c1 still leading: ' +
      `${unsettled}.`);
  }

  // Election: a successor among c2 to c4 in a higher term, after the pause.
  const el = evidence.election ?? {};
  let election = null;
  if (el.successor && known(el.successor) && el.successor.term > (el.previous?.term ?? Infinity) &&
      el.successor.nodeId !== seed.node_id && controls.slice(1).some(slot => slot.node_id === el.successor.nodeId) &&
      big(el.not_before_mac_ns) !== null && big(el.observed_mac_ns) !== null) {
    election = { earliest_ns: el.not_before_mac_ns, latest_ns: el.observed_mac_ns, previous: el.previous,
      successor: el.successor, successor_guest: el.successor_guest };
  } else {
    missing.push('No successor leader among cvl-lab-c2 to c4 was observed in a higher term.');
  }
  const pause = evidence.faults?.pause;
  const frozen = rounds.some(round => round.units?.[seed.guest]?.core?.freezer === 'frozen') || big(pause?.mac_confirmed_ns) !== null;
  if (election && !(pause?.exit_code === 0 && pause.run_log?.status === '0' && pause.run_log.mode === 'daemon-pause' &&
      pause.run_log.actor === seed.guest && frozen)) {
    missing.push('The leader pause was not observed and completed.');
  }
  if (activation && election && BigInt(election.earliest_ns) < BigInt(activation.latest_ns)) {
    missing.push('The election is not shown after the membership change settled.');
  }

  // Both inside one lease, and observation through a lease and loss margin.
  let window = null;
  if (activation && election) {
    const first = BigInt(activation.earliest_ns);
    const end = BigInt(election.latest_ns) > BigInt(activation.latest_ns) ? BigInt(election.latest_ns) : BigInt(activation.latest_ns);
    const last = rounds.length ? big(rounds.at(-1).mac_received_ns) : null;
    const span = end - first;
    window = { from_ns: String(first), to_ns: String(end), span_ns: String(span), lease_ns: String(seconds(proof6Limits.lease_s)),
      within_one_lease: span <= seconds(proof6Limits.lease_s), observed_until_ns: last === null ? null : String(last),
      required_until_ns: String(end + seconds(proof6Limits.lease_s + proof6Limits.lost_margin_s)) };
    if (!window.within_one_lease) missing.push('The membership change and the election do not fit in one 90 s lease.');
    if (last === null || last < BigInt(window.required_until_ns)) {
      missing.push('Observation ended before one lease and the loss margin after the later event.');
    }
  }

  // Identities: no reboot or restart, the paused daemon included.
  for (const slot of [...guests, ...(staged4 ? [{ ...staged, ...staged4, role: 'control' }] : [])]) {
    const was = before[slot.guest];
    const now = after[slot.guest];
    if (!was || !now || now.error) { missing.push(`${slot.guest}: no unit identity after the run.`); continue; }
    if (was.boot_id !== slot.boot_id || now.boot_id !== slot.boot_id) missing.push(`${slot.guest}: guest boot changed.`);
    if (!sameUnit(was.core, now.core)) missing.push(`${slot.guest}: daemon restarted.`);
    if (slot.role === 'host' && !sameUnit(was.supervisor, now.supervisor)) missing.push(`${slot.guest}: supervisor restarted.`);
  }
  for (const round of rounds) {
    for (const [guest, state] of Object.entries(round.status ?? {})) {
      const slot = guest === staged.guest ? staged4 : guests.find(other => other.guest === guest);
      if (!state.error && state.boot_id !== slot?.boot_id) missing.push(`Round ${round.index}: ${guest} boot changed.`);
    }
  }

  // Renewals: the execution kept its lease through both events.
  const execution = evidence.execution;
  const grants = [];
  for (const slot of controls) {
    const rows = evidence.receipts?.[slot.guest];
    if (!Array.isArray(rows)) { missing.push(`${slot.guest}: no heartbeat receipts.`); continue; }
    for (const row of rows) {
      if (row.workloadId !== evidence.workload) continue;
      if (uuid.test(row.executionId ?? '') && row.executionId !== execution && row.outcome === 'granted') {
        failures.push(`${slot.guest}: another execution ${row.executionId} of the workload was granted authority.`);
      }
      if (row.executionId === execution && row.outcome === 'granted' && row.stage === 'renewal' && target &&
          row.sender?.nodeId === target.node_id && row.hostBootId === target.boot_id) {
        const at = row.received?.boot_id === slot.boot_id ? map(slot.guest, slot.boot_id, row.received.boot_ns) : null;
        grants.push({ voter: slot.guest, at });
      }
    }
  }
  const later = window ? BigInt(window.to_ns) : null;
  const renewedAfter = later === null ? [] : grants.filter(({ voter, at }) => at && BigInt(at.earliest_ns) > later &&
    voter === election?.successor_guest);
  if (window && !renewedAfter.length) {
    missing.push('No renewal grant from the successor is shown after both the membership change and the election.');
  }
  const mapped = grants.filter(({ at }) => at).map(({ at }) => BigInt(at.latest_ns)).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  let gap = null;
  for (let i = 1; i < mapped.length; i++) if (gap === null || mapped[i] - mapped[i - 1] > gap) gap = mapped[i] - mapped[i - 1];

  // The protected execution never stopped on its host.
  if (target && execution) {
    const rows = evidence.supervisor?.[target.guest];
    if (!Array.isArray(rows)) missing.push('No supervisor records from the execution host.');
    else if (rows.some(row => row.execution === execution && row.stopped_ns)) {
      failures.push(`${target.guest}: the supervisor stopped the protected execution although a majority stayed reachable.`);
    } else if (!rows.some(row => row.execution === execution && row.boot === target.boot_id && ns.test(row.deadline_ns ?? ''))) {
      missing.push('The execution host supervisor reported no deadline.');
    }
    const stopped = rounds.find(round => round.target_scope?.populated === false);
    if (stopped) failures.push(`${target.guest}: the protected execution was observed stopped in round ${stopped.index}.`);
    if (!rounds.some(round => round.target_scope?.populated === true)) missing.push('The execution was never observed running.');
  }

  // Nothing was removed: every original voter stays in the control set.
  const finalSets = evidence.membership_after?.current?.voterSets;
  if (!Array.isArray(finalSets) || !finalSets.length) missing.push('The control set after the run was not read.');
  else if (voters.some(slot => !finalSets.every(set => Array.isArray(set) && set.includes(slot.node_id)))) {
    failures.push('An original voter is missing from the control set after the run.');
  }
  // The promoted c4 reports its role itself, under the daemon's field name.
  if (activation && ![confirmed?.[staged.guest], ...rounds.map(round => round.status?.[staged.guest])]
    .some(state => state?.controlJoinRole === 'voter')) {
    missing.push('cvl-lab-c4 never reported controlJoinRole voter after the promotion.');
  }

  // Loss path eligibility over the window, from the voters' own status: each
  // committed failover and lab timing and applied exactly the planned profile
  // before the window, as c4 did as a learner, in every poll after the
  // promotion, at the election and in every observation round it answered. A
  // frozen c1 is not asked; an unreadable status is a gap.
  const expected = plan.profile.applied;
  const eligibility = {};
  const confirm = (guest, where, state) => {
    const gap = state?.error ? 'an unreadable local status' : eligibilityGap(state, expected);
    eligibility[guest] ??= { confirmed: 0, gaps: [] };
    if (gap) eligibility[guest].gaps.push(`${where}: ${gap}`);
    else eligibility[guest].confirmed++;
  };
  for (const slot of voters) confirm(slot.guest, 'before the window', evidence.applied_profiles?.before?.[slot.guest]);
  if (staged4) confirm(staged.guest, 'as a learner', staged4.status);
  for (const slot of controls) {
    // The last poll is judged as 'after the promotion'.
    polls.slice(0, -1).forEach((poll, i) => confirm(slot.guest, `confirmation poll ${i}`, poll?.statuses?.[slot.guest]));
    confirm(slot.guest, 'after the promotion', confirmed?.[slot.guest]);
    if (slot.guest !== seed.guest) confirm(slot.guest, 'at the election', el.statuses?.[slot.guest]);
    for (const round of rounds) {
      const state = round.status?.[slot.guest];
      if (state || slot.guest !== seed.guest) confirm(slot.guest, `round ${round.index}`, state);
    }
  }
  if (!rounds.some(round => round.status?.[seed.guest] && !round.status[seed.guest].error)) {
    (eligibility[seed.guest] ??= { confirmed: 0, gaps: [] }).gaps.push('after the pause: never answered');
  }
  const ineligible = Object.entries(eligibility).filter(([, record]) => record.gaps.length)
    .map(([guest, record]) => `${guest} (${record.gaps.slice(0, 3).join('; ')}${record.gaps.length > 3 ? '; …' : ''})`);
  if (controls.length < 4) ineligible.push('cvl-lab-c4 (never staged)');

  // Leadership by a voter whose controller error the profile never measured.
  // Every direct observation counts, not only agreed ones: a voter or host
  // reporting it as leader after the promotion, in any confirmation or
  // election poll, as the elected successor or in any observation round. The
  // profile's bounds then do not cover the controller that would record a
  // loss, whatever digest it applied.
  let measuredVoters = voters.map(slot => slot.guest);
  if (plan.measurements || evidence.loss_coverage?.measurement_set) {
    try {
      requireProof6(plan.measurements, 'Supply the original --measurement receipts to reassess learner coverage.');
      measuredVoters = measuredControllers(plan, evidence);
    } catch (error) {
      missing.push('Learner timing coverage: ' + error.message);
      ineligible.push(staged.guest + ' (unverified timing measurements)');
    }
  }
  const unmeasured = controls.filter(slot => !measuredVoters.includes(slot.guest));
  const unmeasuredIds = new Map(unmeasured.map(slot => [slot.node_id, slot.guest]));
  const unmeasuredLeadership = [];
  const observedTerms = new Set();
  const sight = (where, reportedBy, leader) => {
    if (known(leader) && controls.some(slot => slot.node_id === leader.nodeId)) observedTerms.add(leader.term);
    if (!unmeasuredIds.has(leader?.nodeId)) return;
    unmeasuredLeadership.push({ guest: unmeasuredIds.get(leader.nodeId), where, reported_by: reportedBy,
      term: leader.term ?? null });
  };
  polls.forEach((poll, i) => {
    for (const [guest, state] of Object.entries(poll?.statuses ?? {})) sight(`confirmation poll ${i}`, guest, state?.leader);
  });
  for (const [guest, state] of Object.entries(act.statuses ?? {})) sight('after the promotion', guest, state?.leader);
  (el.polls ?? []).forEach((poll, i) => {
    for (const [guest, leader] of Object.entries(poll?.leaders ?? {})) sight(`election poll ${i}`, guest, leader);
  });
  for (const [guest, state] of Object.entries(el.statuses ?? {})) sight('at the election', guest, state?.leader);
  sight('elected', 'the electorate in agreement', el.successor);
  for (const round of rounds) {
    for (const [guest, state] of Object.entries(round.status ?? {})) sight(`round ${round.index}`, guest, state?.leader);
  }
  // A grant can expose a leader whose entire term fell between status
  // polls. Its sampled term is post-decision and cannot identify the
  // leader of that term. Use it only to bound how far to check for gaps.
  const baseline = evidence.leader_before?.term;
  let highestTerm = baseline;
  for (const slot of controls) {
    const rows = evidence.receipts?.[slot.guest];
    if (!Array.isArray(rows)) continue;
    for (const row of rows) {
      const term = row.raftTermSampledAfterDecision;
      if (Number.isSafeInteger(term) && term > highestTerm) highestTerm = term;
      if (!unmeasuredIds.has(slot.node_id)) continue;
      if (row.outcome === 'granted') {
        unmeasuredLeadership.push({ guest: slot.guest, where: 'grant receipt', reported_by: slot.guest, term: null });
      } else if (row.raftRoleSampledAfterDecision === 'leader') {
        unmeasuredLeadership.push({ guest: slot.guest, where: 'sampled leader', reported_by: slot.guest, term: term ?? null });
      }
    }
  }
  let coveredThrough = baseline;
  for (const term of [...observedTerms].sort((a, b) => a - b)) {
    if (term > highestTerm) highestTerm = term;
    if (term === coveredThrough + 1) coveredThrough = term;
  }
  const firstGap = coveredThrough < highestTerm ? coveredThrough + 1 : null;
  if (firstGap !== null) {
    missing.push(`No leader was identified for term ${firstGap}. Controller timing coverage is unshown.`);
  }
  const unmeasuredElected = unmeasuredIds.has(el.successor?.nodeId);
  if (unmeasuredLeadership.length) {
    const leaders = [...new Set(unmeasuredLeadership.map(seen => seen.guest))].join(', ');
    const where = [...new Set(unmeasuredLeadership.map(seen => seen.where))];
    missing.push(`${leaders} ${unmeasuredElected ? 'was elected' : 'was seen leading'} (${where.slice(0, 3).join('; ')}` +
      `${where.length > 3 ? '; …' : ''}), but the measured-lab profile bounds controller error only on ` +
      `${measuredVoters.join(', ')}; the loss path is unshown while an unmeasured voter leads.`);
  }

  // Loss conditions from every voter.
  const refusals = [];
  const suspects = [];
  const blocked = [];
  for (const slot of controls) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen?.core)) { missing.push(`${slot.guest}: no daemon loss conditions.`); continue; }
    // The guest query includes two minutes of history; without a start time
    // that history cannot be told apart from this run.
    const from = big(before[slot.guest]?.realtime_ns ?? '');
    if (from === null) { missing.push(`${slot.guest}: no start time bounds its loss conditions.`); continue; }
    for (const row of seen.core) {
      // Count an entry without a usable timestamp rather than drop it.
      const at = /^[1-9][0-9]*$/.test(String(row.realtime_us ?? '')) ? BigInt(row.realtime_us) * 1000n : null;
      if (at !== null && at < from) continue;
      const entry = `${slot.guest}: ${row.condition} for ${row.node}`;
      if (row.condition === 'protected_host_loss_recorded') {
        failures.push(`${slot.guest}: node ${row.node} was recorded lost while renewals continued.`);
      } else if (disabledLoss.has(row.condition)) {
        refusals.push(`${slot.guest}: ${row.condition}`);
      } else if (row.condition === admissionRefused) {
        blocked.push(entry);
      } else if (row.condition === 'protected_host_suspect') {
        suspects.push(entry);
      }
    }
  }
  if (suspects.length) notes.push(`Suspicion without a record: ${suspects.join(', ')}.`);
  if (blocked.length) {
    notes.push(`Raft refused loss admission while the wait was still running, as it does during suspicion: ${blocked.join(', ')}.`);
  }
  const reference = plan.lossReference;
  if (reference) notes.push(`Loss reference: proof ${reference.proof} run ${reference.run_id} recorded a loss on this installation.`);
  const lossPath = {
    status: refusals.length ? 'disabled' : ineligible.length || unmeasuredLeadership.length || firstGap !== null ? 'unshown' : 'enabled',
    failover_committed: plan.receipt.bootstrap_options?.protectedHostFailover === true,
    profile: { version: plan.profile.version, provenance: plan.profile.provenance, sha256: plan.profile.sha256,
      covers_execution: plan.profile.executions.includes(execution), applied: expected },
    commitment: ineligible.length ? 'unconfirmed' : 'applied',
    measured_voters: measuredVoters, unmeasured_voters: measuredVoters.includes(staged.guest) ? [] : [staged.guest],
    coverage: unmeasuredLeadership.length ? 'unmeasured_leader' : firstGap !== null ? 'unobserved_term' : 'measured_leaders',
    first_unobserved_term: firstGap,
    unmeasured_leadership: unmeasuredLeadership,
    eligibility, reference, refusals, blocked,
  };
  if (lossPath.status === 'disabled') missing.push(`Losses are disabled, so no loss could be recorded: ${refusals.join(', ')}.`);
  if (ineligible.length) {
    missing.push('The loss path is not shown eligible throughout: the applied measured-lab profile and loss settings ' +
      `are unconfirmed on ${ineligible.join(', ')}.`);
  }

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  return {
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes, activation, election, window,
    loss_path: lossPath,
    renewals: { execution, host: target?.guest ?? null, granted: grants.length, after_both_from_successor: renewedAfter.length,
      max_gap_ns: gap === null ? null : String(gap) },
  };
}

async function main(argv) {
  const parsed = parseProof6Args(argv);
  requireProof6(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  requireProof6(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  requireProof6(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout, [...slots, staged.guest]);
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receiptBytes = read(parsed.receiptPath, 262144);
  const profileBytes = read(parsed.profilePath, 1 << 20);
  const lossBytes = parsed.lossEvidencePath ? read(parsed.lossEvidencePath, 16 << 20) : null;
  const receipt = JSON.parse(receiptBytes);
  const plan = proof6Plan(receipt, { ...parsed, profile: JSON.parse(profileBytes), profileSha256: digest(profileBytes),
    measurementBytes: parsed.measurementPaths?.map(path => read(path, 65536)),
    receiptPath: realpathSync(parsed.receiptPath), lossEvidence: lossBytes ? JSON.parse(lossBytes) : undefined,
    lossEvidenceSha256: lossBytes ? digest(lossBytes) : undefined });
  const evidence = await runProof6(plan, defaultIo(receipt, plan.labControls), parsed.output);
  if (plan.stageOnly) {
    console.log(JSON.stringify({ label, proof: 6, status: evidence.status, cleanup: evidence.cleanup,
      learner: evidence.staged?.guest, role: evidence.staged?.status?.controlJoinRole,
      errors: evidence.errors, interrupted: evidence.interrupted,
      promotion_requested: false, harness: evidence.harness, restore: evidence.restore ?? null,
      evidence: join(parsed.output, 'proof6.json') }));
    return evidence.status === 'staged' ? 0 : 1;
  }
  const { verdict, failures, missing, activation, election, window, loss_path: lossPath } = evidence.result;
  console.log(JSON.stringify({ label, proof: 6, status: evidence.status, cleanup: evidence.cleanup, failures, missing,
    activation: activation && { earliest_ns: activation.earliest_ns, latest_ns: activation.latest_ns },
    election: election && { earliest_ns: election.earliest_ns, latest_ns: election.latest_ns, successor: election.successor_guest },
    window: window && { span_ns: window.span_ns, within_one_lease: window.within_one_lease }, loss_path: lossPath.status,
    loss_coverage: lossPath.coverage, harness: evidence.harness,
    restore: evidence.restore ?? null, evidence: join(parsed.output, 'proof6.json') }));
  if (evidence.cleanup === 'unconfirmed') {
    console.error('lab proof6: the lab did not confirm the leader pause ended; check the fault evidence and c1.');
    return 1;
  }
  return proof6ExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab proof6:', error.message);
    process.exitCode = 1;
  });
}
