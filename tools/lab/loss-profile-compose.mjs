// Composes a measured-lab loss timing profile for the executions now running
// on the managed phase1 deployment. See
// docs/lab.md#compose-a-profile-from-the-running-executions.
//
// It only reads guests. It applies nothing. tools/lab/loss-timing.mjs derives
// and checks every bound; this finds the running executions and the receipts
// their bounds use, and writes the file only after the plan qualifies it.
import { lstatSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import {
  actualExecutions, buildLossTimingProfile, canonicalProfile, candidateSummary, defaultIo, labHome,
  lossTimingDeployment, parseLossTimingProfile, parseMeasurement, planLossTiming, proof6Candidate, spareOption,
  timingSummary, usesMeasurement,
} from './loss-timing.mjs';
import { digest, read } from './phase1-transfer.mjs';

const label = 'linux-arm64-vm-lab-loss-profile';
const exitCodes = { composed: 0, refused: 1, missing_evidence: 3 };
// Three of the five-second renewal periods. A granted receipt carries no time,
// so a grant is recent only when the voters' count grows over this window.
export const renewalWindowMs = 15_000;

function need(condition, message) {
  if (!condition) throw new Error(message);
}

async function observe(deployment, io) {
  const seen = await Promise.all(deployment.guests.map(slot => io.observe(slot)));
  return Object.fromEntries(seen.map((state, i) => {
    const slot = deployment.guests[i];
    need(state?.guest === slot.guest && state.boot_id === slot.boot_id &&
      state.identity?.installation_id === deployment.installation_id && state.identity?.node_id === slot.node_id,
    `${slot.guest}: the guest boot or identity differs from the deployment receipt.`);
    need(slot.role === 'host' ? Array.isArray(state.executions) : Array.isArray(state.renewals),
      `${slot.guest}: incomplete observation.`);
    return [slot.guest, state];
  }));
}

function grantCounts(deployment, observations) {
  const counts = new Map();
  for (const slot of deployment.controls) {
    for (const row of observations[slot.guest].renewals) {
      need(Number.isSafeInteger(row.grants) && row.grants > 0, `${slot.guest}: a renewal has no grant count.`);
      const key = JSON.stringify([row.execution, row.node, row.host_boot]);
      counts.set(key, (counts.get(key) ?? 0) + row.grants);
    }
  }
  return counts;
}

// The executions running now, each with a grant that arrived during the
// window. A grant arriving for any other host or boot refuses the profile.
async function liveExecutions(deployment, io) {
  const before = grantCounts(deployment, await observe(deployment, io));
  await io.sleep(renewalWindowMs);
  const observations = await observe(deployment, io);
  const recent = new Set();
  for (const [key, count] of grantCounts(deployment, observations)) {
    if (count <= (before.get(key) ?? 0)) continue;
    const [execution, node, boot] = JSON.parse(key);
    need(deployment.hosts.some(host => host.node_id === node && host.boot_id === boot),
      `Execution ${execution} is being renewed for a host or boot outside this deployment.`);
    recent.add(key);
  }
  const { actual, live, unconfirmed } = actualExecutions(deployment, observations);
  const executions = [];
  const missing = unconfirmed.map(({ execution, host }) =>
    `A granted renewal for running execution ${execution} on ${host.guest}.`);
  for (const execution of live.sort()) {
    const { host } = actual.get(execution);
    if (recent.has(JSON.stringify([execution, host.node_id, host.boot_id]))) executions.push({ execution, host });
    else missing.push(`A recent granted renewal for running execution ${execution} on ${host.guest}.`);
  }
  return { executions, missing };
}

// `files` are {path, bytes} measurement receipts. Those that no bound of the
// running executions uses are reported and kept out of the evidence. With an
// opted-in candidate (proof6Candidate), every voter bound also needs the
// candidate's receipt, and the plan confirms it is still the same learner.
export async function composeLossProfile({ receipt, version, files, candidate }, io) {
  const deployment = lossTimingDeployment(receipt, { candidate });
  const all = files.map(file => ({ ...file, ...parseMeasurement(file.bytes, deployment) }));
  need(new Set(all.map(m => m.sha256)).size === all.length, 'A measurement is given twice.');
  const { executions, missing } = await liveExecutions(deployment, io);
  if (missing.length) return { status: 'missing_evidence', missing };
  need(executions.length, 'No execution is running with a recent granted renewal.');

  const hosts = executions.map(({ host }) => host.guest);
  const used = all.filter(m => usesMeasurement(m, hosts, true));
  const measurementBytes = used.map(m => m.bytes);
  let built;
  try {
    built = buildLossTimingProfile({
      receipt, version, evidence: `lab composition from running executions${candidate ? ` and learner ${candidate.guest}` : ''}`,
      meshDrain: true, measurementBytes, candidate,
      executions: Object.fromEntries(executions.map(({ execution, host }) => [execution, host.guest])),
    });
  } catch (error) {
    if (!error.missing) throw error;
    return { status: 'missing_evidence', missing: error.missing };
  }
  // The daemon reports the SHA-256 of its own compact serialization, so write
  // exactly those bytes: the file's digest is then the applied digest.
  const profile = parseLossTimingProfile(built, version);
  const profileBytes = Buffer.from(JSON.stringify(canonicalProfile(profile)));
  const { sha256 } = timingSummary(profile);
  need(digest(profileBytes) === sha256, 'The profile bytes are not canonical.');

  const plan = await planLossTiming({ receipt, profileBytes, version, measurementBytes }, io, { candidate });
  if (plan.status !== 'qualified') return { status: 'missing_evidence', missing: plan.missing };
  need(plan.profile.executions.every(entry => entry.live),
    'A composed execution stopped before the plan; run the composition again.');
  return {
    status: 'composed', profileBytes, version, sha256, evidence: profile.evidence,
    executions: executions.map(({ execution, host }) => ({ execution, host: host.guest })),
    measured_voters: plan.measured_voters,
    ...(deployment.candidate && { candidate: candidateSummary(deployment.candidate, 'learner') }),
    apply_receipts: used.map(m => m.path),
    unused_measurements: all.filter(m => !used.includes(m))
      .map(({ path, sha256: digested, bound, guest }) => ({ path, sha256: `sha256:${digested}`, bound, guest })),
  };
}

// A directory stands for every .json file in it.
function receiptFiles(paths) {
  return paths.flatMap(path => {
    const full = resolve(path);
    if (!lstatSync(full, { throwIfNoEntry: false })?.isDirectory()) return [full];
    const names = readdirSync(full).filter(name => name.endsWith('.json')).sort();
    need(names.length, `${full} holds no .json measurement receipts.`);
    return names.map(name => join(full, name));
  });
}

const usage = 'usage: loss-profile-compose.mjs [--spare=cvl-lab-c4] DEPLOY_RECEIPT VERSION NEW_PROFILE_JSON MEASUREMENT...';

export async function main(argv, { env = process.env, io, log = console.log } = {}) {
  const { spare, rest: args } = spareOption(argv);
  const [receiptPath, version, outputPath, ...measurements] = args;
  need(receiptPath && /^[1-9][0-9]{0,14}$/.test(version ?? '') && outputPath && measurements.length, usage);
  const output = resolve(outputPath);
  need(lstatSync(dirname(output), { throwIfNoEntry: false })?.isDirectory(), 'The output parent must exist.');
  need(!lstatSync(output, { throwIfNoEntry: false }), 'The profile file must not exist.');
  const receipt = JSON.parse(read(receiptPath, 262144));
  const files = receiptFiles(measurements).map(path => ({ path, bytes: read(path, 65536) }));
  let runIo = io;
  if (!runIo) {
    env.LIMA_HOME = labHome(env);
    for (const key of Object.keys(env)) if (key.startsWith('LIMA_') && key !== 'LIMA_HOME') delete env[key];
    runIo = { ...defaultIo(receipt), sleep };
  }
  const candidate = spare ? proof6Candidate(receipt, await runIo.inspectSpare()) : undefined;
  const { profileBytes, ...result } = await composeLossProfile({ receipt, version: Number(version), files, candidate },
    runIo);
  if (profileBytes) writeFileSync(output, profileBytes, { flag: 'wx', mode: 0o600 });
  log(JSON.stringify({ label, ...result, applied: false, ...(profileBytes && { profile: output }) }));
  return exitCodes[result.status];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.log(JSON.stringify({ label, status: 'refused', applied: false, error: error.message }));
    console.error('lab loss-profile:', error.message);
    process.exitCode = exitCodes.refused;
  });
}
