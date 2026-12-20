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
// in order, bootstrapped with lab loss timing and ordinary renewal.
export function lossTimingDeployment(receipt) {
  const voters = receipt?.voters;
  need(receipt?.status === 'deployed' && hex64.test(receipt.build_sha256 ?? '') &&
    /^[0-9a-f]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Number.isSafeInteger(voters) && voters >= 1 && voters <= 4 && Array.isArray(receipt.guests) &&
    receipt.guests.length === voters + 2, 'Expected a managed phase1 deployment receipt.');
  const names = [...Array.from({ length: voters }, (_, i) => `cnv-lab-c${i + 1}`), 'cnv-lab-h1', 'cnv-lab-h2'];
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
  return {
    build_sha256: receipt.build_sha256, commit: receipt.commit, installation_id: receipt.installation_id,
    voters, failover: options.protectedHostFailover === true, guests,
    controls: guests.slice(0, voters), hosts: guests.slice(voters),
  };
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
  const slot = deployment.guests.find(guest => guest.node_id === receipt.subject.node_id);
  need(slot && slot.boot_id === receipt.subject.boot_id, `${name} names a node or boot outside this deployment.`);
  const rule = boundRules[receipt.bound];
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
      const subjects = boundRules[bound].subjects === 'host' ? [host] : deployment.controls;
      check(bound, bounds[bound], subjects, `execution ${execution}`);
    }
  }
  if (profile.meshDrain) {
    for (const bound of meshFields) {
      check(bound, profile.meshDrain[bound],
        boundRules[bound].subjects === 'guests' ? deployment.guests : deployment.controls, 'meshDrain');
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
export async function planLossTiming({ receipt, profileBytes, version, measurementBytes }, io, { allowCommitted = false } = {}) {
  const deployment = lossTimingDeployment(receipt);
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
  const committed = committedProfiles(deployment.controls, voterStates, timingSummary(profile), allowCommitted);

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
export function buildLossTimingProfile({ receipt, version, evidence, executions, meshDrain, measurementBytes }) {
  const deployment = lossTimingDeployment(receipt);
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
      edge(bound, boundRules[bound].subjects === 'host' ? [host] : deployment.controls, `execution ${execution}`)]));
  }
  const mesh = meshDrain ? Object.fromEntries(meshFields.map(bound => [bound,
    edge(bound, boundRules[bound].subjects === 'guests' ? deployment.guests : deployment.controls, 'meshDrain')])) : undefined;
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
  const home = env.CANAVERAL_LAB_HOME ?? join(homedir(), '.lima-canaveral');
  need(home.startsWith('/'), 'CANAVERAL_LAB_HOME must be absolute.');
  const stat = lstatSync(home, { throwIfNoEntry: false });
  const marker = join(home, '.canaveral-lab-home');
  const markerStat = lstatSync(marker, { throwIfNoEntry: false });
  need(stat?.isDirectory() && stat.uid === process.getuid() && (stat.mode & 0o777) === 0o700 &&
    markerStat?.isFile() && readFileSync(marker, 'utf8').trim() === 'phase1',
  `Not a phase1 lab home: ${home}`);
  return home;
}

export function defaultIo(receipt) {
  return {
    deploy: (slot, operation) => transfer(slot.guest, 'phase1-deploy-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation], [], 7000, 4 << 20),
    observe: slot => transfer(slot.guest, 'loss-timing-guest',
      [receipt.build_sha256, slot.guest, 'observe', slot.management_ipv4], [], 60_000, 4 << 20),
  };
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
  need(pairs.length && pairs.every(pair => /^[0-9a-f-]{36}=cnv-lab-h[12]$/.test(pair)), profileUsage);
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

export async function main(args, { env = process.env, io, log = console.log } = {}) {
  if (args[0] === 'profile') return profileMain(args.slice(1), { log });
  const [verb, receiptPath, profilePath, version, ...measurementPaths] = args;
  need(verb === 'plan' && receiptPath && profilePath && /^[1-9][0-9]{0,14}$/.test(version ?? ''),
    'usage: loss-timing.mjs plan DEPLOY_RECEIPT PROFILE_JSON VERSION [MEASUREMENT_RECEIPT...]');
  const receipt = JSON.parse(read(receiptPath, 262144));
  const profileBytes = read(profilePath, 1 << 20);
  const measurementBytes = measurementPaths.map(path => read(path, 65536));
  let runIo = io;
  if (!runIo) {
    env.LIMA_HOME = labHome(env);
    for (const key of Object.keys(env)) if (key.startsWith('LIMA_') && key !== 'LIMA_HOME') delete env[key];
    runIo = defaultIo(receipt);
  }
  const plan = await planLossTiming({ receipt, profileBytes, version: Number(version), measurementBytes }, runIo);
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
