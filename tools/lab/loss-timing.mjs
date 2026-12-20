// Checks a measured-lab loss timing profile against the managed phase1
// deployment it is meant for. See docs/lab.md#lab-loss-timing-profile.
//
// It is read-only. It changes no guest, unit, daemon setting or local file.
// tools/lab/loss-apply.mjs applies a qualified profile. The plan never
// derives, defaults or rounds a bound: every value comes from the operator's
// profile and is checked against measurement receipts. The `profile` verb
// writes a profile whose every bound is exactly the conservative edge of the
// given receipts, and refuses rather than choose a value of its own.
import { lstatSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { legacyHomeMessage, legacyLabEntries } from './legacy-slots.mjs';
import { digest, read, transfer } from './phase1-transfer.mjs';

const label = 'linux-arm64-vm-lab-loss-timing';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const nil = '00000000-0000-0000-0000-000000000000';
const hex64 = /^[0-9a-f]{64}$/;
const decimal = /^(0|[1-9][0-9]{0,19})$/;
const summaryKeys = ['status', 'version', 'provenance', 'sha256', 'meshDrain'];
const U32 = 4_294_967_295;
const NOMINAL_PPM = 1_000_000;
const exitCodes = { qualified: 0, refused: 1, missing_evidence: 3 };
// The spare control slot of the three-voter deployment. Proof 6 stages it as
// a caught-up learner; with explicit opt-in its clocks are measured there.
export const spareGuest = 'cvl-lab-c4';
const spareEndpoint = '198.18.124.4';
// Lima's user-v2 network shares eth0: its gateway takes .2 when a guest
// holds .1, so .1 is a valid guest address unless .2 is a guest too.
const management = /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/;
const gatewayFree = addresses => !['192.168.104.1', '192.168.104.2'].every(gateway => addresses.includes(gateway));

export const measurementKind = 'canaveral-lab-loss-timing-measurement';

// Who must be measured for each bound, and which way the profile may differ
// from the conservative measured value. A slow-rate bound may be no faster
// than the slowest measurement; every other bound may be no smaller than
// the largest. Host bounds come from the host that runs each execution;
// controller bounds from every voter, because any voter can lead; mesh
// survivor bounds from every guest.
export const boundRules = Object.freeze({
  slowHostPpm: { subjects: 'host', atMost: true, ppm: true },
  stopHostNs: { subjects: 'host' },
  lostHostNs: { subjects: 'host' },
  initiationRealNs: { subjects: 'host' },
  fastControllerPpm: { subjects: 'voters', ppm: true },
  controllerErrorNs: { subjects: 'voters' },
  slowSurvivorPpm: { subjects: 'guests', atMost: true, ppm: true, mesh: true },
  survivorClockLossNs: { subjects: 'guests', mesh: true },
  fastObserverPpm: { subjects: 'voters', ppm: true, mesh: true },
  observerErrorNs: { subjects: 'voters', mesh: true },
});
const executionFields = ['slowHostPpm', 'fastControllerPpm', 'stopHostNs', 'lostHostNs', 'initiationRealNs',
  'controllerErrorNs'];
const meshFields = ['slowSurvivorPpm', 'fastObserverPpm', 'survivorClockLossNs', 'observerErrorNs'];

function need(condition, message) {
  if (!condition) throw new Error(message);
}

const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const exactKeys = (value, required, optional = []) => object(value) &&
  required.every(key => Object.hasOwn(value, key)) &&
  Object.keys(value).every(key => required.includes(key) || optional.includes(key));
const cleanText = (value, limit) => typeof value === 'string' && value.trim() !== '' &&
  Buffer.byteLength(value) <= limit && !/\p{Cc}/u.test(value);

// The deployment must be the managed phase1 topology, c1..cN and both hosts
// in order, bootstrapped with lab loss timing and ordinary renewal. A
// candidate, given only by explicit opt-in, is the spare cvl-lab-c4 staged as
// a learner of a three-voter deployment. It is a separate subject: it joins
// no guest list, rolling order or quorum, but every voter bound must then
// include its measurement as well, because it may become a voter and lead.
export function lossTimingDeployment(receipt, { candidate } = {}) {
  const voters = receipt?.voters;
  need(receipt?.status === 'deployed' && hex64.test(receipt.build_sha256 ?? '') &&
    /^[0-9a-f]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Number.isSafeInteger(voters) && voters >= 1 && voters <= 4 && Array.isArray(receipt.guests) &&
    receipt.guests.length === voters + 2, 'Expected a managed phase1 deployment receipt.');
  const names = [...Array.from({ length: voters }, (_, i) => `cvl-lab-c${i + 1}`), 'cvl-lab-h1', 'cvl-lab-h2'];
  const endpoints = [...Array.from({ length: voters }, (_, i) => i + 1), 5, 6];
  need(receipt.guests.every((slot, i) => slot?.guest === names[i] &&
    slot.expected_role === (i < voters ? 'control' : 'host') && uuid.test(slot.boot_id ?? '') &&
    uuid.test(slot.node_id ?? '') && /^192\.168\.104\.\d{1,3}$/.test(slot.management_ipv4 ?? '') &&
    slot.mesh?.endpoint === `198.18.124.${endpoints[i]}`) &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === names.length &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === names.length,
  'The receipt does not describe the managed phase1 slots in order.');
  const options = receipt.bootstrap_options;
  need(options?.labLossTiming === true,
    'A measured-lab profile qualifies loss only in a deployment bootstrapped with --lab-loss-timing.');
  need(options.ordinaryRenewal === true, 'Loss detection requires a deployment with ordinary renewal.');
  const guests = receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint,
  }));
  const controls = guests.slice(0, voters);
  const spare = candidate === undefined ? null : candidateSlot(candidate, { voters, guests });
  return {
    build_sha256: receipt.build_sha256, commit: receipt.commit, installation_id: receipt.installation_id,
    voters, failover: options.protectedHostFailover === true, guests,
    controls, hosts: guests.slice(voters), candidate: spare, voterSubjects: spare ? [...controls, spare] : controls,
  };
}

// A plain candidate slot, as proof6Candidate returns it, checked against the
// deployment's own slots. The result adds the slot's fixed mesh endpoint,
// which the guest scripts require as the slot's argument.
export function candidateSlot(candidate, { voters, guests }) {
  need(voters === 3, `A candidate learner is the spare ${spareGuest} of a three-voter deployment, not of ${voters} voters.`);
  need(exactKeys(candidate, ['guest', 'role', 'node_id', 'boot_id', 'management_ipv4']) &&
    candidate.guest === spareGuest && candidate.role === 'control' && uuid.test(candidate.node_id ?? '') &&
    uuid.test(candidate.boot_id ?? '') && management.test(candidate.management_ipv4 ?? ''),
  `The candidate must be exactly {guest: '${spareGuest}', role: 'control', node_id, boot_id, management_ipv4}.`);
  need(!guests.some(slot => slot.guest === candidate.guest || slot.node_id === candidate.node_id ||
    slot.management_ipv4 === candidate.management_ipv4) &&
    gatewayFree([...guests.map(slot => slot.management_ipv4), candidate.management_ipv4]),
  `The candidate ${spareGuest} shares a slot, node or address with the deployment.`);
  const { guest, role, node_id, boot_id, management_ipv4 } = candidate;
  return { guest, role, node_id, boot_id, management_ipv4, endpoint: spareEndpoint, candidate: true };
}

const labSettingsOf = controls => {
  if (controls === undefined) return { lab_raft_cuts: false, lab_loss_timing_profile: false };
  need(exactKeys(controls, ['raftCuts', 'lossTimingProfile']) && typeof controls.raftCuts === 'boolean' &&
    typeof controls.lossTimingProfile === 'boolean',
  'The receipt lab_controls must give exactly the booleans raftCuts and lossTimingProfile.');
  return { lab_raft_cuts: controls.raftCuts, lab_loss_timing_profile: controls.lossTimingProfile };
};

// The candidate from cvl-lab-c4's live phase1-deploy-guest inspect reply on
// the three-voter deployment of this receipt: the same staged build, this
// installation's replicated store under a node ID of its own, an active
// service with the receipt's lab control settings, no mesh, nothing pending,
// and a spare address. Its boot is the one every candidate receipt and later
// check must name. Whether it is a caught-up learner and not a voter is
// confirmed from its live status by the plan and the apply.
export function proof6Candidate(receipt, inspection) {
  return checkedCandidate(candidateContext(receipt), inspection);
}

// Check the receipt before any guest access. A legacy deployment can
// name the same numbered spare in a different lab.
export async function inspectCandidate(receipt, io) {
  const context = candidateContext(receipt);
  return checkedCandidate(context, await io.inspectSpare());
}

function candidateContext(receipt) {
  const deployment = lossTimingDeployment(receipt);
  need(deployment.voters === 3, `A candidate learner needs a three-voter receipt, not ${deployment.voters} voters.`);
  const ids = deployment.controls.map(slot => slot.node_id);
  const sets = receipt.roster?.membership?.voterSets;
  need(Array.isArray(sets) && sets.length === 1 && Array.isArray(sets[0]) && sets[0].length === ids.length &&
    ids.every(id => sets[0].includes(id)), 'The receipt roster is not exactly the three control slots.');
  return { deployment, settings: labSettingsOf(receipt.lab_controls) };
}

function checkedCandidate({ deployment, settings }, seen) {
  const name = `${spareGuest} inspection`;
  need(object(seen) && seen.build_sha256 === deployment.build_sha256, `${name}: not the receipt's staged build.`);
  need(uuid.test(seen.boot_id ?? ''), `${name}: no boot ID.`);
  need(seen.active === true && seen.pending === false && seen.replacing_build === false,
    `${name}: the service must be active with no pending enrolment or build change.`);
  need(seen.replicated === true && object(seen.identity) && seen.identity.replicated === true &&
    seen.identity.installation_id === deployment.installation_id && uuid.test(seen.identity.node_id ?? '') &&
    !deployment.guests.some(slot => slot.node_id === seen.identity.node_id),
  `${name}: it must hold this installation's replicated control store under a node ID of its own.`);
  need(seen.mesh_endpoints === null, `${name}: a staged learner joins with no mesh.`);
  need(object(seen.lab_settings) && Object.keys(seen.lab_settings).length === 2 &&
    seen.lab_settings.lab_raft_cuts === settings.lab_raft_cuts &&
    seen.lab_settings.lab_loss_timing_profile === settings.lab_loss_timing_profile &&
    typeof seen.lab_guest === 'boolean' && (seen.lab_guest || !Object.values(settings).some(Boolean)),
  `${name}: the installed lab control settings differ from the receipt's lab_controls.`);
  const candidate = { guest: spareGuest, role: 'control', node_id: seen.identity.node_id, boot_id: seen.boot_id,
    management_ipv4: seen.address };
  candidateSlot(candidate, deployment);
  return candidate;
}

// Only voters can establish a read barrier. A live learner reports recent
// leader contact through controlJoinRole. Read it after the voters and
// require it to have reached the leader's sampled applied position.
export function checkCandidateStatus(deployment, state, leader, voterStates) {
  const slot = deployment.candidate;
  need(state?.boot_id === slot.boot_id && state.service_state === 'active',
    `${slot.guest}: the candidate's boot or daemon changed since its inspection.`);
  need(state.identity?.installation_id === deployment.installation_id && state.identity?.node_id === slot.node_id,
    `${slot.guest}: the candidate's identity differs from its inspection.`);
  need(state.controlJoinRole === 'learner', `${slot.guest}: the candidate reports controlJoinRole ` +
    `${JSON.stringify(state.controlJoinRole ?? null)}, not learner.`);
  need(state.bootstrapOptions?.labLossTiming === true, `${slot.guest}: the candidate does not report lab loss timing.`);
  need(state.daemonRunning === true && state.storePresent === true && state.raftRunning === true,
    `${slot.guest}: the learner must have a running Raft store.`);
  need(state.raftLeader?.status === 'unknown' && state.raftLeader.reason === 'quorum_unavailable',
    `${slot.guest}: unexpected learner read barrier status.`);
  const index = deployment.controls.findIndex(voter => voter.node_id === leader?.nodeId);
  const position = voterStates[index]?.lastApplied;
  need(Number.isSafeInteger(position) && position > 0 && Number.isSafeInteger(state.lastApplied) &&
    state.lastApplied >= position, `${slot.guest}: the learner has not reached the leader's sampled applied position.`);
  return state;
}

// The daemon's LossTimingProfile, restricted to measured-lab provenance and
// to integers JavaScript holds exactly.
export function parseLossTimingProfile(bytes, expectedVersion) {
  let profile;
  try { profile = JSON.parse(bytes.toString('utf8')); }
  catch { throw new Error('The profile is not JSON.'); }
  need(exactKeys(profile, ['version', 'provenance', 'evidence', 'executions'], ['meshDrain']),
    'The profile must have version, provenance, evidence, executions and optionally meshDrain, and nothing else.');
  need(Number.isSafeInteger(profile.version) && profile.version > 0, 'The profile version must be a positive integer.');
  if (expectedVersion !== undefined) {
    need(profile.version === expectedVersion, `The profile has version ${profile.version}, not the expected ${expectedVersion}.`);
  }
  need(profile.provenance !== 'measured-native',
    'A lab profile cannot claim measured-native provenance; native trials determine production values.');
  need(profile.provenance === 'measured-lab',
    `Provenance ${JSON.stringify(profile.provenance)} cannot qualify loss here; only measured-lab can.`);
  need(cleanText(profile.evidence, 2048), 'The profile evidence must be a 1 to 2048 byte reference without control characters.');
  need(object(profile.executions) && Object.keys(profile.executions).length > 0,
    'The profile must give bounds for at least one execution.');
  for (const [execution, bounds] of Object.entries(profile.executions)) {
    need(uuid.test(execution) && execution !== nil, `Execution key ${execution} is not a lowercase, non-nil UUID.`);
    need(exactKeys(bounds, executionFields), `Execution ${execution} must give exactly ${executionFields.join(', ')}.`);
    for (const field of executionFields) {
      const value = bounds[field];
      need(Number.isSafeInteger(value) && value >= 0, `Execution ${execution}: ${field} must be a non-negative integer below 2^53.`);
    }
    need(bounds.slowHostPpm >= 1 && bounds.slowHostPpm <= NOMINAL_PPM,
      `Execution ${execution}: slowHostPpm must be from 1 to ${NOMINAL_PPM}.`);
    need(bounds.fastControllerPpm >= NOMINAL_PPM && bounds.fastControllerPpm <= U32,
      `Execution ${execution}: fastControllerPpm must be at least ${NOMINAL_PPM}.`);
    need(bounds.stopHostNs > 0, `Execution ${execution}: stopHostNs must be positive.`);
  }
  if (profile.meshDrain !== undefined) {
    const mesh = profile.meshDrain;
    need(exactKeys(mesh, meshFields), `meshDrain must give exactly ${meshFields.join(', ')}.`);
    need(meshFields.every(field => Number.isSafeInteger(mesh[field]) && mesh[field] > 0),
      'Every meshDrain bound must be a positive integer below 2^53.');
    need(mesh.slowSurvivorPpm <= NOMINAL_PPM && mesh.fastObserverPpm >= NOMINAL_PPM && mesh.fastObserverPpm <= U32,
      'meshDrain rates must have slowSurvivorPpm at most and fastObserverPpm at least 1000000.');
  }
  return profile;
}

// The daemon hashes serde_json::to_vec on the applied LossTimingProfile.
// Match struct field order and BTreeMap<Uuid, _> order, independent of how
// the original JSON was formatted. The parser bounds values to exact integers.
export function canonicalProfile(profile) {
  const fields = (keys, item) => Object.fromEntries(keys.map(k => [k, item[k]]));
  return {
    version: profile.version,
    provenance: profile.provenance,
    evidence: profile.evidence,
    executions: Object.fromEntries(Object.keys(profile.executions).sort()
      .map(id => [id, fields(executionFields, profile.executions[id])])),
    ...(profile.meshDrain && { meshDrain: fields(meshFields, profile.meshDrain) }),
  };
}

export function timingSummary(profile) {
  return { status: 'applied', version: String(profile.version), provenance: profile.provenance,
    sha256: digest(Buffer.from(JSON.stringify(canonicalProfile(profile)))), meshDrain: Boolean(profile.meshDrain) };
}

export function matchesProfile(actual, expected) {
  return expected?.status === 'applied' && summaryKeys.every(field => actual?.[field] === expected[field]);
}

// status --local reports lossTiming as the committed profile summary,
// {status:'absent'} when none is committed, and nothing when it is unknown.
export function classifyTiming(value, expected) {
  if (value === undefined || value === null) return 'unknown';
  if (!object(value)) return 'invalid';
  if (value.status === 'absent') return Object.keys(value).length === 1 ? 'absent' : 'invalid';
  if (value.status !== 'applied' || Object.keys(value).length !== summaryKeys.length ||
    !summaryKeys.every(key => Object.hasOwn(value, key)) || typeof value.version !== 'string' ||
    !decimal.test(value.version) || typeof value.sha256 !== 'string' || !hex64.test(value.sha256) ||
    typeof value.meshDrain !== 'boolean' || typeof value.provenance !== 'string') {
    return 'invalid';
  }
  const order = BigInt(value.version) - BigInt(expected.version);
  if (order > 0n) return 'newer';
  if (order < 0n) return 'older';
  return summaryKeys.every(key => value[key] === expected[key]) ? 'current' : 'conflict';
}

// The committed profile according to each voter's live status. It is the
// authority on versions: it is read from the current installation's store,
// whatever the boot's journal still holds from an earlier one. A voter may lag
// at an older version, but none may be silent, hold this version or a newer
// one, or name different profiles for the same version.
function committedProfiles(controls, states, expected, allowCommitted) {
  const committed = {};
  const byVersion = new Map();
  controls.forEach((slot, i) => {
    const value = states[i].lossTiming;
    const state = classifyTiming(value, expected);
    need(state !== 'unknown', `${slot.guest}: status --local does not report lossTiming, so the committed ` +
      'profile version is unknown.');
    need(state !== 'invalid', `${slot.guest}: status --local reports an invalid lossTiming.`);
    need(state !== 'newer', `${slot.guest}: a newer profile version is committed (${value.version}); the leader ` +
      'commits only newer versions.');
    need(state !== 'conflict', `${slot.guest}: a different profile with version ${expected.version} is committed.`);
    need(state !== 'current' || allowCommitted, `${slot.guest}: version ${expected.version} is already committed; ` +
      'the leader commits only newer versions.');
    committed[slot.guest] = value;
    if (value.status !== 'applied') return;
    const summary = JSON.stringify(summaryKeys.map(key => value[key]));
    need((byVersion.get(value.version) ?? summary) === summary,
      `The voters report different committed profiles with version ${value.version}.`);
    byVersion.set(value.version, summary);
  });
  return committed;
}

// A measurement receipt states the conservative edge of one bound for one
// guest of this deployment: the worst observed value widened by the
// measurement's own uncertainty. Fixture and native receipts are refused.
export function parseMeasurement(bytes, deployment) {
  const sha256 = digest(bytes);
  let receipt;
  try { receipt = JSON.parse(bytes.toString('utf8')); }
  catch { throw new Error(`Measurement sha256:${sha256} is not JSON.`); }
  const name = `Measurement sha256:${sha256}`;
  need(object(receipt) && receipt.kind === measurementKind && receipt.schema === 1,
    `${name} is not a ${measurementKind} schema 1 receipt.`);
  need(!('fixture' in receipt) && !('test_data' in receipt), `${name} is fixture data.`);
  need(receipt.provenance === 'measured-lab', `${name} has provenance ${JSON.stringify(receipt.provenance)}, not measured-lab.`);
  need(exactKeys(receipt, ['kind', 'schema', 'provenance', 'installation_id', 'build_sha256', 'commit', 'bound',
    'subject', 'conservative_value', 'samples', 'method']), `${name} has missing or unexpected fields.`);
  need(receipt.installation_id === deployment.installation_id && receipt.build_sha256 === deployment.build_sha256 &&
    receipt.commit === deployment.commit, `${name} was measured on another installation or build.`);
  need(Object.hasOwn(boundRules, receipt.bound), `${name} measures an unknown bound.`);
  need(exactKeys(receipt.subject, ['node_id', 'boot_id']), `${name} must name the measured node and boot.`);
  // Only an opted-in candidate extends the subjects; without one a receipt
  // from the spare is outside this deployment.
  const slot = deployment.guests.find(guest => guest.node_id === receipt.subject.node_id) ??
    (deployment.candidate?.node_id === receipt.subject.node_id ? deployment.candidate : undefined);
  need(slot && slot.boot_id === receipt.subject.boot_id, `${name} names a node or boot outside this deployment.`);
  const rule = boundRules[receipt.bound];
  need(!slot.candidate || rule.subjects === 'voters',
    `${name}: the candidate ${slot.guest} supplies only voter bounds, not ${receipt.bound}.`);
  const eligible = rule.subjects === 'host' ? slot.role === 'host' : rule.subjects === 'voters' ? slot.role === 'control' : true;
  need(eligible, `${name}: ${receipt.bound} must be measured on a ${rule.subjects === 'host' ? 'host' : 'voter'}.`);
  need(typeof receipt.conservative_value === 'string' && decimal.test(receipt.conservative_value),
    `${name}: conservative_value must be a decimal string.`);
  need(Number.isSafeInteger(receipt.samples) && receipt.samples > 0, `${name}: samples must be a positive integer.`);
  need(cleanText(receipt.method, 512), `${name}: method must be a 1 to 512 byte description.`);
  return { sha256, bound: receipt.bound, guest: slot.guest, node_id: slot.node_id,
    value: receipt.conservative_value, samples: receipt.samples };
}

// Executions are actual only when a voter granted their renewal to an owned
// host on its deployed boot and that host's supervisor records them on the
// same boot.
export function actualExecutions(deployment, observations) {
  const hosts = new Map(deployment.hosts.map(slot => [slot.node_id, slot]));
  const granted = new Map();
  for (const slot of deployment.controls) {
    for (const row of observations[slot.guest].renewals) {
      const host = hosts.get(row.node);
      if (!host || row.host_boot !== host.boot_id || !uuid.test(row.execution ?? '')) continue;
      const seen = granted.get(row.execution);
      need(!seen || seen.host === host, `Execution ${row.execution} was renewed for two hosts.`);
      granted.set(row.execution, { host, workload: row.workload });
    }
  }
  const actual = new Map();
  const live = [];
  const unconfirmed = [];
  for (const host of deployment.hosts) {
    for (const row of observations[host.guest].executions) {
      const grant = granted.get(row.execution);
      const running = row.deadline === true && row.stopped !== true;
      if (grant?.host === host) actual.set(row.execution, { ...grant, live: running });
      else if (running) unconfirmed.push({ execution: row.execution, host });
    }
  }
  for (const [execution, entry] of actual) if (entry.live) live.push(execution);
  return { actual, live, unconfirmed };
}

const compare = (a, b) => (BigInt(a) > BigInt(b) ? 1 : BigInt(a) < BigInt(b) ? -1 : 0);

// Every bound the profile uses needs a measurement from each subject it
// depends on. A missing one leaves the profile unqualified. A profile value
// tighter than a measurement is refused.
export function assessMeasurements(profile, measurements, deployment, actual) {
  const index = new Map();
  for (const measurement of measurements) {
    const key = `${measurement.bound} ${measurement.node_id}`;
    need(!index.has(key), `Two measurements of ${measurement.bound} for ${measurement.guest}.`);
    index.set(key, measurement);
  }
  const missing = [];
  const used = new Set();
  const check = (bound, value, subjects, owner) => {
    for (const slot of subjects) {
      const measurement = index.get(`${bound} ${slot.node_id}`);
      if (!measurement) { missing.push(`${bound} for ${slot.guest} (${owner}).`); continue; }
      used.add(measurement.sha256);
      const order = compare(value, measurement.value);
      need(boundRules[bound].atMost ? order <= 0 : order >= 0,
        `${owner}: ${bound} ${value} is tighter than the ${measurement.value} measured on ${slot.guest}.`);
    }
  };
  for (const [execution, bounds] of Object.entries(profile.executions)) {
    const host = actual.get(execution).host;
    for (const bound of executionFields) {
      const subjects = boundRules[bound].subjects === 'host' ? [host] : deployment.voterSubjects;
      check(bound, bounds[bound], subjects, `execution ${execution}`);
    }
  }
  if (profile.meshDrain) {
    for (const bound of meshFields) {
      check(bound, profile.meshDrain[bound],
        boundRules[bound].subjects === 'guests' ? deployment.guests : deployment.voterSubjects, 'meshDrain');
    }
  }
  const reference = measurementSetReference(measurements);
  need(!measurements.length || profile.evidence.includes(reference), `The profile evidence must contain ${reference}.`);
  return { missing, reference, unused: measurements.filter(m => !used.has(m.sha256)).map(m => `sha256:${m.sha256}`) };
}

// One reference binds the profile's committed evidence to exactly this set of
// receipts. The daemon caps evidence at 2048 bytes, too few for every digest.
export function measurementSetReference(measurements) {
  const lines = measurements.map(m => `sha256:${m.sha256}\n`).sort().join('');
  return `lab-measurements:sha256:${digest(Buffer.from(lines))}`;
}

// The plan applies nothing. A deployment whose voters were installed with
// lab_loss_timing_profile reads the profile from a guest file at startup;
// tools/lab/loss-apply.mjs places it and restarts the voters.
export const application = Object.freeze({
  status: 'not-performed',
  reason: 'The plan is read-only. A deployment installed with the lab_loss_timing_profile setting on every ' +
    'voter reads a measured-lab profile from /run/canaveral-lab/loss-timing.json when each daemon starts.',
  requires: 'tools/lab/loss-apply.mjs apply with the same receipt, profile, version and measurements, on a ' +
    'deployment with lab_controls.lossTimingProfile, three or more voters and protected host failover.',
});
export const commitment = Object.freeze({
  status: 'unverified',
  reason: 'The plan checks the committed versions but does not confirm that this profile is committed. The apply ' +
    'command confirms it from the lossTiming summary in status --local on every voter.',
});

// The safe rolling order for a future application: followers one at a
// time, then the leader, each back in agreement before the next.
function rollingOrder(deployment, leader) {
  const followers = deployment.controls.filter(slot => slot.node_id !== leader);
  const leaderSlot = deployment.controls.find(slot => slot.node_id === leader);
  return {
    order: [...followers, leaderSlot].map(slot => slot.guest),
    quorum: deployment.voters >= 3 ? 'kept: one voter at a time leaves a majority'
      : `lost: restarting one of ${deployment.voters} voters leaves no majority, so it would pause renewal`,
  };
}

// With allowCommitted, a committed profile or log line for this exact version
// and digest is a retry of the same profile rather than a stale version.
export async function planLossTiming({ receipt, profileBytes, version, measurementBytes }, io,
  { allowCommitted = false, candidate } = {}) {
  const deployment = lossTimingDeployment(receipt, { candidate });
  const profile = parseLossTimingProfile(profileBytes, version);
  const measurements = measurementBytes.map(bytes => parseMeasurement(bytes, deployment));
  need(new Set(measurements.map(m => m.sha256)).size === measurements.length, 'A measurement is given twice.');

  const states = await Promise.all(deployment.guests.map(slot => io.deploy(slot, 'status')));
  states.forEach((state, i) => need(state?.boot_id === deployment.guests[i].boot_id && state.service_state === 'active',
    `${deployment.guests[i].guest}: the guest boot or daemon changed since the deployment receipt.`));
  const voterStates = states.slice(0, deployment.voters);
  const leader = voterStates[0].raftLeader;
  need(leader?.status === 'known' && deployment.controls.some(slot => slot.node_id === leader.nodeId) &&
    voterStates.every(state => state.raftLeader?.nodeId === leader.nodeId && state.raftLeader?.term === leader.term),
  'The voters do not agree on one known leader.');
  need(voterStates.every(state => state.bootstrapOptions?.labLossTiming === true),
    'A voter does not report the committed lab loss timing mode.');
  // The candidate's replicated profile obeys the same version rules.
  const reporting = [...deployment.controls];
  const reports = [...voterStates];
  if (deployment.candidate) {
    reports.push(checkCandidateStatus(deployment, await io.deploy(deployment.candidate, 'status'), leader, voterStates));
    reporting.push(deployment.candidate);
  }
  const committed = committedProfiles(reporting, reports, timingSummary(profile), allowCommitted);

  const observed = await Promise.all(deployment.guests.map(slot => io.observe(slot)));
  const observations = {};
  observed.forEach((seen, i) => {
    const slot = deployment.guests[i];
    need(seen?.guest === slot.guest && seen.boot_id === slot.boot_id &&
      seen.identity?.installation_id === deployment.installation_id && seen.identity?.node_id === slot.node_id,
    `${slot.guest}: the guest identity differs from the deployment receipt.`);
    need(seen.unit?.active === 'active' && seen.unit.managed_fragment === true && seen.unit.drop_ins === false &&
      seen.unit.managed_executable === true, `${slot.guest}: the daemon unit is not the managed unit.`);
    need(slot.role === 'host' ? Array.isArray(seen.executions) : Array.isArray(seen.renewals) && Array.isArray(seen.conditions),
      `${slot.guest}: incomplete observation.`);
    observations[slot.guest] = seen;
  });

  const { actual, live, unconfirmed } = actualExecutions(deployment, observations);
  for (const execution of Object.keys(profile.executions)) {
    need(actual.has(execution), `Execution ${execution} is not an execution of this deployment's hosts.`);
  }
  const own = `sha256:${timingSummary(profile).sha256}`;
  const versions = deployment.controls.flatMap(slot => observations[slot.guest].conditions)
    .filter(row => !(allowCommitted && row.condition === 'loss_timing_profile_committed' &&
      row.version === profile.version && row.digest === own))
    .map(row => row.version).filter(Number.isSafeInteger);
  const seenVersion = versions.length ? Math.max(...versions) : null;
  need(seenVersion === null || profile.version > seenVersion,
    `The leader commits only newer versions; voters have logged version ${seenVersion}.`);

  const { missing, reference, unused } = assessMeasurements(profile, measurements, deployment, actual);
  for (const execution of live) {
    if (!Object.hasOwn(profile.executions, execution)) {
      missing.push(`Bounds for live execution ${execution} on ${actual.get(execution).host.guest}; ` +
        'loss would report loss_timing_profile_incomplete.');
    }
  }
  for (const { execution, host } of unconfirmed) {
    missing.push(`A granted renewal on a voter for live execution ${execution} on ${host.guest}; ` +
      'without one its identity and coverage are unconfirmed.');
  }
  const status = missing.length ? 'missing_evidence' : 'qualified';
  return {
    label, status, applied: false,
    deployment: { installation_id: deployment.installation_id, build_sha256: deployment.build_sha256,
      commit: deployment.commit, voters: deployment.voters, failover: deployment.failover },
    leader: { node_id: leader.nodeId, term: leader.term },
    ...(deployment.candidate && { candidate: candidateSummary(deployment.candidate, 'learner') }),
    measured_voters: missing.length ? null : deployment.voterSubjects.map(slot => slot.guest),
    profile: {
      version: profile.version, sha256: digest(profileBytes), provenance: profile.provenance,
      executions: Object.keys(profile.executions).map(execution => {
        const { host, workload, live: running } = actual.get(execution);
        return { execution, host: host.guest, workload, live: running };
      }),
      mesh_drain: Boolean(profile.meshDrain),
    },
    measurements: measurements.map(({ sha256, bound, guest, value, samples }) =>
      ({ sha256: `sha256:${sha256}`, bound, guest, value, samples })),
    measurement_set: reference,
    unused_measurements: unused,
    committed_profiles: committed,
    logged_profile_version: seenVersion,
    configured_now: Object.fromEntries(deployment.controls.map(slot =>
      [slot.guest, observations[slot.guest].unit.profile_configured])),
    missing,
    application: { ...application, ...rollingOrder(deployment, leader.nodeId) },
    commitment,
  };
}

export const candidateSummary = ({ guest, node_id, boot_id, management_ipv4 }, role) =>
  ({ guest, role, node_id, boot_id, management_ipv4 });

// Offline: which voters every voter bound of a profile covers, given the host
// each execution runs on. It refuses a measurement outside the deployment and
// any bound tighter than a measurement, and lists what is missing. Proof 6
// can name its measured voters from measured_voters once missing is empty.
export function profileCoverage({ receipt, profileBytes, version, measurementBytes, executions, candidate }) {
  const deployment = lossTimingDeployment(receipt, { candidate });
  const profile = parseLossTimingProfile(profileBytes, version);
  const measurements = measurementBytes.map(bytes => parseMeasurement(bytes, deployment));
  need(new Set(measurements.map(m => m.sha256)).size === measurements.length, 'A measurement is given twice.');
  need(object(executions), 'Name the host of every execution.');
  const actual = new Map();
  for (const execution of Object.keys(profile.executions)) {
    const host = deployment.hosts.find(slot => slot.guest === executions[execution]);
    need(host, `Execution ${execution} must name a host of this deployment.`);
    actual.set(execution, { host });
  }
  need(Object.keys(executions).every(execution => actual.has(execution)), 'An execution is not in the profile.');
  const { missing, reference, unused } = assessMeasurements(profile, measurements, deployment, actual);
  return {
    status: missing.length ? 'missing_evidence' : 'covered', version: profile.version,
    sha256: timingSummary(profile).sha256, measured_voters: missing.length ? null : deployment.voterSubjects.map(slot => slot.guest),
    ...(deployment.candidate && { candidate: candidateSummary(deployment.candidate, 'learner') }),
    measurement_set: reference, missing, unused_measurements: unused,
  };
}

// Whether a profile with these execution hosts, with or without meshDrain,
// uses this measurement in any bound.
export function usesMeasurement(measurement, hosts, meshDrain) {
  const { mesh, subjects } = boundRules[measurement.bound];
  return (!mesh || Boolean(meshDrain)) && (subjects !== 'host' || hosts.includes(measurement.guest));
}

// Write a profile from receipts alone: each bound is exactly the
// conservative edge of its subjects' measurements (the smallest for a slow
// rate, otherwise the largest). It refuses a missing measurement and any
// value the daemon would refuse, and never clamps or rounds. The plan and
// apply still check that every execution is actual on its host.
export function buildLossTimingProfile({ receipt, version, evidence, executions, meshDrain, measurementBytes, candidate }) {
  const deployment = lossTimingDeployment(receipt, { candidate });
  need(Number.isSafeInteger(version) && version > 0, 'The profile version must be a positive integer.');
  need(object(executions) && Object.keys(executions).length > 0, 'Name at least one EXECUTION=HOST.');
  const measurements = measurementBytes.map(bytes => parseMeasurement(bytes, deployment));
  need(new Set(measurements.map(m => m.sha256)).size === measurements.length, 'A measurement is given twice.');
  const index = new Map();
  for (const m of measurements) {
    const key = `${m.bound} ${m.node_id}`;
    need(!index.has(key), `Two measurements of ${m.bound} for ${m.guest}.`);
    index.set(key, m);
  }
  const missing = [];
  const edge = (bound, subjects, owner) => {
    const values = subjects.map(slot => {
      const m = index.get(`${bound} ${slot.node_id}`);
      if (!m) missing.push(`${bound} for ${slot.guest} (${owner}).`);
      return m?.value;
    }).filter(value => value !== undefined);
    if (values.length !== subjects.length) return undefined;
    const chosen = values.reduce((a, b) => (boundRules[bound].atMost ? compare(a, b) <= 0 : compare(a, b) >= 0) ? a : b);
    need(BigInt(chosen) <= BigInt(Number.MAX_SAFE_INTEGER), `${owner}: ${bound} ${chosen} is not below 2^53.`);
    return Number(chosen);
  };
  const bounds = {};
  for (const [execution, hostName] of Object.entries(executions)) {
    const host = deployment.hosts.find(slot => slot.guest === hostName);
    need(host, `Execution ${execution} must name a host of this deployment, not ${hostName}.`);
    bounds[execution] = Object.fromEntries(executionFields.map(bound => [bound,
      edge(bound, boundRules[bound].subjects === 'host' ? [host] : deployment.voterSubjects, `execution ${execution}`)]));
  }
  const mesh = meshDrain ? Object.fromEntries(meshFields.map(bound => [bound,
    edge(bound, boundRules[bound].subjects === 'guests' ? deployment.guests : deployment.voterSubjects, 'meshDrain')])) : undefined;
  if (missing.length) throw Object.assign(new Error(`Missing measurements: ${missing.join(' ')}`), { missing });
  const unused = measurements.filter(m => !usesMeasurement(m, Object.values(executions), meshDrain));
  need(!unused.length, `Measurements no bound uses: ${unused.map(m => `sha256:${m.sha256}`).join(', ')}.`);
  need(cleanText(evidence, 1024), 'EVIDENCE must be a 1 to 1024 byte reference without control characters.');
  const profile = { version, provenance: 'measured-lab',
    evidence: `${evidence} ${measurementSetReference(measurements)}`, executions: bounds,
    ...(mesh && { meshDrain: mesh }) };
  // The daemon's own ranges, such as slowHostPpm at most 1000000.
  const bytes = Buffer.from(`${JSON.stringify(profile, null, 2)}\n`);
  parseLossTimingProfile(bytes, version);
  return bytes;
}

// Run only against the lab's own Lima home, the same check tools/lab/lab makes.
export function labHome(env = process.env) {
  const home = env.CANAVERAL_LAB_HOME ?? join(homedir(), '.lima-cvl');
  need(home.startsWith('/'), 'CANAVERAL_LAB_HOME must be absolute.');
  const stat = lstatSync(home, { throwIfNoEntry: false });
  const marker = join(home, '.canaveral-lab-home');
  const markerStat = lstatSync(marker, { throwIfNoEntry: false });
  need(stat?.isDirectory() && stat.uid === process.getuid() && (stat.mode & 0o777) === 0o700 &&
    markerStat?.isFile() && readFileSync(marker, 'utf8').trim() === 'phase1',
  `Not a phase1 lab home: ${home}`);
  const legacy = legacyLabEntries(home);
  need(legacy.length === 0, legacyHomeMessage(home, legacy));
  return home;
}

export function defaultIo(receipt) {
  return {
    deploy: (slot, operation) => transfer(slot.guest, 'phase1-deploy-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation], [], 7000, 4 << 20),
    observe: slot => transfer(slot.guest, 'loss-timing-guest',
      [receipt.build_sha256, slot.guest, 'observe', slot.management_ipv4], [], 60_000, 4 << 20),
    inspectSpare: () => inspectSpare(receipt),
  };
}

// The spare's phase1-deploy-guest inspect reply. Inspect takes no deployment
// options and changes nothing on the guest.
export const inspectSpare = receipt => transfer(spareGuest, 'phase1-deploy-guest',
  [receipt.build_sha256, spareGuest, spareEndpoint, 'inspect'], [], 45_000, 4 << 20);

// The one opt-in flag: --spare=cvl-lab-c4. Returns the remaining arguments.
export function spareOption(args) {
  const flags = args.filter(arg => arg.startsWith('--spare'));
  need(flags.length <= 1, '--spare is given more than once.');
  need(!flags.length || flags[0] === `--spare=${spareGuest}`, `--spare takes only ${spareGuest}.`);
  return { spare: flags.length === 1, rest: args.filter(arg => !arg.startsWith('--spare')) };
}

const profileUsage = 'usage: loss-timing.mjs profile DEPLOY_RECEIPT VERSION EVIDENCE [--mesh-drain] EXECUTION=HOST... ' +
  '-- MEASUREMENT_RECEIPT...';

// Offline: reads local files and prints the profile JSON, nothing else.
export function profileMain(args, { log = console.log } = {}) {
  const [receiptPath, version, evidence, ...rest] = args;
  const split = rest.indexOf('--');
  need(receiptPath && /^[1-9][0-9]{0,14}$/.test(version ?? '') && evidence !== undefined && split > 0 &&
    split < rest.length - 1, profileUsage);
  const flags = rest.slice(0, split);
  const meshDrain = flags.includes('--mesh-drain');
  const pairs = flags.filter(flag => flag !== '--mesh-drain');
  need(pairs.length && pairs.every(pair => /^[0-9a-f-]{36}=cvl-lab-h[12]$/.test(pair)), profileUsage);
  const executions = {};
  for (const pair of pairs) {
    const [execution, host] = pair.split('=');
    need(!Object.hasOwn(executions, execution), `Execution ${execution} is named twice.`);
    executions[execution] = host;
  }
  const bytes = buildLossTimingProfile({
    receipt: JSON.parse(read(receiptPath, 262144)), version: Number(version), evidence, executions, meshDrain,
    measurementBytes: rest.slice(split + 1).map(path => read(path, 65536)),
  });
  log(bytes.toString('utf8').trimEnd());
  return 0;
}

export async function main(argv, { env = process.env, io, log = console.log } = {}) {
  if (argv[0] === 'profile') return profileMain(argv.slice(1), { log });
  const { spare, rest: args } = spareOption(argv);
  const [verb, receiptPath, profilePath, version, ...measurementPaths] = args;
  need(verb === 'plan' && receiptPath && profilePath && /^[1-9][0-9]{0,14}$/.test(version ?? ''),
    'usage: loss-timing.mjs plan [--spare=cvl-lab-c4] DEPLOY_RECEIPT PROFILE_JSON VERSION [MEASUREMENT_RECEIPT...]');
  const receipt = JSON.parse(read(receiptPath, 262144));
  const profileBytes = read(profilePath, 1 << 20);
  const measurementBytes = measurementPaths.map(path => read(path, 65536));
  let runIo = io;
  if (!runIo) {
    env.LIMA_HOME = labHome(env);
    for (const key of Object.keys(env)) if (key.startsWith('LIMA_') && key !== 'LIMA_HOME') delete env[key];
    runIo = defaultIo(receipt);
  }
  const candidate = spare ? await inspectCandidate(receipt, runIo) : undefined;
  const plan = await planLossTiming({ receipt, profileBytes, version: Number(version), measurementBytes }, runIo,
    { candidate });
  log(JSON.stringify(plan, null, 2));
  return exitCodes[plan.status];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.log(JSON.stringify({ label, status: 'refused', applied: false, error: error.message }));
    console.error('lab loss-timing:', error.message);
    process.exitCode = exitCodes.refused;
  });
}
