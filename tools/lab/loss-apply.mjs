// Applies a qualified measured-lab loss timing profile to the managed phase1
// deployment. See docs/lab.md#apply-a-lab-loss-timing-profile.
//
// Usage: node loss-apply.mjs apply [--spare=cvl-lab-c4] DEPLOY_RECEIPT PROFILE_JSON VERSION MEASUREMENT_RECEIPT...
//
// It first runs the read-only loss timing plan and requires status
// qualified, mesh drain bounds and a live execution. It changes nothing until
// every check has passed on every voter. Then, one voter at a time, followers
// first and the leader last, it places the canonical envelope at
// /run/canaveral-lab/loss-timing.json and restarts that voter's daemon, which
// reads the file at startup. Between restarts it waits for every guest to be
// ready and for one leader to hold steady. It aborts at the first unexpected
// change and reports what it did. A rerun with the same inputs continues:
// placement and restarts that are already done are skipped. It finally
// requires every voter's status --local to report exactly the profile's
// lossTiming summary.
//
// With --spare=cvl-lab-c4 (or the candidate option) the profile's voter
// bounds must also cover the staged learner cvl-lab-c4. Before anything
// changes, apply reads c4 again and requires the same build, boot, node and
// replicated store as the candidate, and a learner caught up through the
// leader's sampled applied position. It never counts c4 towards the
// order or quorum, places a file on it or restarts it. It requires the same summary, still
// as the same learner on the same boot.
import { performance } from 'node:perf_hooks';
import { setTimeout as sleep } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import {
  canonicalProfile, candidateSummary, checkCandidateStatus, classifyTiming, defaultIo as planIo, labHome,
  lossTimingDeployment, parseLossTimingProfile, planLossTiming, proof6Candidate, spareOption, timingSummary,
} from './loss-timing.mjs';
import { digest, read, transfer } from './phase1-transfer.mjs';

const label = 'linux-arm64-vm-lab-loss-timing-apply';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
export const exitCodes = { applied: 0, refused: 1, aborted: 2, unconfirmed: 2, missing_evidence: 3 };
export const applyLimits = Object.freeze({ poll_ms: 1000, stable_polls: 3, ready_ms: 180_000, confirm_ms: 120_000 });
export { classifyTiming };

function need(condition, message) {
  if (!condition) throw new Error(message);
}

const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// A deployment whose voters opted into the guest profile file, with enough
// voters to restart one at a time and keep a majority.
export function applyDeployment(receipt, { candidate } = {}) {
  const deployment = lossTimingDeployment(receipt, { candidate });
  const controls = receipt.lab_controls;
  need(object(controls) && Object.keys(controls).sort().join(' ') === 'lossTimingProfile raftCuts' &&
    typeof controls.raftCuts === 'boolean' && controls.lossTimingProfile === true,
  'The deployment receipt must record lab_controls with lossTimingProfile true; redeploy with the lab ' +
    'loss timing profile control.');
  need(deployment.voters >= 3, `Applying a profile restarts each voter; ${deployment.voters} voters lose quorum ` +
    'during a restart, so it needs at least three.' +
    (deployment.voters === 2 ? ' The disposable lab pair has its own apply-pair-timing.' : ''));
  need(deployment.failover, 'Applying a profile requires a deployment with protected host failover.');
  return deployment;
}

// The canonical envelope the daemon reads: compact JSON, the profile in the
// daemon's field order, so its digest equals the one status reports.
export function lossTimingEnvelope(installationId, profile) {
  return Buffer.from(JSON.stringify({ installationId, profile: canonicalProfile(profile) }));
}

const leaderOf = state => state?.raftLeader?.status === 'known' && uuid.test(state.raftLeader.nodeId ?? '') &&
  Number.isSafeInteger(state.raftLeader.term) ? { nodeId: state.raftLeader.nodeId, term: state.raftLeader.term } : null;

// One poll of every guest's status. Problems are transient states to wait
// out; a change is fatal: a reboot, lab mode or a renewal pin that differs.
export function readiness(deployment, states, pins) {
  const problems = [];
  const changes = [];
  let agreed;
  const voterIds = deployment.controls.map(slot => slot.node_id);
  states.forEach((state, i) => {
    const slot = deployment.guests[i];
    const missing = [];
    if (state?.boot_id !== undefined && state.boot_id !== slot.boot_id) changes.push(`${slot.guest} booted again`);
    if (state?.service_state !== 'active' || state.boot_id !== slot.boot_id) missing.push('active service');
    else if (state.daemonRunning !== true) missing.push('running daemon');
    if (slot.role === 'control') {
      if (state?.storePresent !== true || state.raftRunning !== true) missing.push('running Raft store');
      if (state?.bootstrapOptions && state.bootstrapOptions.labLossTiming !== true) {
        changes.push(`${slot.guest} no longer reports lab loss timing`);
      }
      const leader = leaderOf(state);
      if (!leader || !voterIds.includes(leader.nodeId)) missing.push('known voter leader');
      else if (agreed === undefined) agreed = leader;
      else if (!same(agreed, leader)) missing.push('the same leader and term as the other voters');
      const pin = state?.renewalRosterPin;
      if (pin == null) missing.push('renewal pin');
      else if (pins && !same(pin, pins[slot.guest])) changes.push(`${slot.guest} renewal pin changed`);
      else if (!pins && pin.membershipChanged !== false) changes.push(`${slot.guest} latched a membership change`);
    } else if (state?.memberRunning !== true) {
      missing.push('host membership');
    }
    const peers = Array.isArray(state?.mesh?.peers) ? state.mesh.peers : [];
    if (state?.mesh?.gate !== 'open') missing.push('open mesh gate');
    else if (peers.length !== deployment.guests.length - 1 || !peers.every(peer => peer?.directPathVerified === true)) {
      missing.push('verified direct mesh paths');
    }
    if (missing.length) problems.push(`${slot.guest}: ${missing.join(', ')}`);
  });
  return { problems, changes, leader: problems.length ? null : agreed ?? null };
}

// A guest whose daemon is restarting may not answer; that is a state to wait out.
export const poll = (io, deployment) => Promise.all(deployment.guests.map(slot => io.deploy(slot, 'status').catch(() => null)));

// Poll until every guest is ready and one acceptable leader holds for
// stable_polls consecutive polls. A fatal change throws at once.
async function steady(io, deployment, pins, accept, limits, what) {
  const deadline = io.now() + limits.ready_ms;
  let stable = 0;
  let last = null;
  let problems = [];
  for (;;) {
    const states = await poll(io, deployment);
    const seen = readiness(deployment, states, pins);
    need(!seen.changes.length, `${what}: ${seen.changes.join('; ')}.`);
    problems = seen.problems;
    if (seen.leader) {
      const verdict = accept(seen.leader);
      need(verdict !== 'fatal', `${what}: the leader changed to ${seen.leader.nodeId} in term ${seen.leader.term}.`);
      if (verdict === true) {
        stable = last && same(last, seen.leader) ? stable + 1 : 1;
        last = seen.leader;
        if (stable >= limits.stable_polls) return { leader: seen.leader, states };
      } else {
        stable = 0;
        problems = [`waiting for a new leader (now ${seen.leader.nodeId} in term ${seen.leader.term})`];
      }
    } else {
      stable = 0;
    }
    need(io.now() < deadline, `${what}: not ready in ${limits.ready_ms / 1000} s. Last poll: ${problems.join('; ')}.`);
    await io.sleep(limits.poll_ms);
  }
}

// The guest refuses a foreign directory or file itself; this checks its receipt.
export function inspected(slot, seen) {
  need(seen?.guest === slot.guest && /^[0-9a-f]{32}$/.test(seen.invocation ?? '') &&
    ['absent', 'trusted'].includes(seen.directory) && ['absent', 'current', 'stale', 'older'].includes(seen.file) &&
    ['loaded', 'absent', 'stale', 'unknown'].includes(seen.loaded?.state), `${slot.guest}: invalid inspection receipt.`);
  return seen;
}

// The live candidate must still be the one the profile was composed for.
async function confirmCandidate(io, receipt, deployment) {
  const fresh = proof6Candidate(receipt, await io.inspectSpare());
  const { guest, role, node_id, boot_id, management_ipv4 } = deployment.candidate;
  need(same(fresh, { guest, role, node_id, boot_id, management_ipv4 }),
    `${guest}: the live spare is not the candidate (build, boot, node or address changed).`);
}

export async function applyLossTiming({ receipt, profileBytes, version, measurementBytes, candidate }, io,
  limits = applyLimits) {
  const deployment = applyDeployment(receipt, { candidate });
  const profile = parseLossTimingProfile(profileBytes, version);
  need(profile.meshDrain, 'Applying a profile requires meshDrain bounds.');
  need(measurementBytes.length > 0, 'Applying a profile requires its measurement receipts.');
  if (deployment.candidate) await confirmCandidate(io, receipt, deployment);

  // The read-only plan, with its observations kept for the host check.
  const observed = new Map();
  const plan = await planLossTiming({ receipt, profileBytes, version, measurementBytes }, {
    deploy: io.deploy,
    observe: async slot => { const seen = await io.observe(slot); observed.set(slot.guest, seen); return seen; },
  }, { allowCommitted: true, candidate });
  const expected = timingSummary(profile);
  const envelope = lossTimingEnvelope(deployment.installation_id, profile);
  const envelopeSha = digest(envelope);
  const base = {
    label, applied: false, changed: false,
    deployment: plan.deployment,
    profile: { version: profile.version, sha256: expected.sha256, envelope_sha256: envelopeSha, mesh_drain: true,
      executions: plan.profile.executions, measurement_set: plan.measurement_set },
    expected, measured_voters: plan.measured_voters,
    ...(deployment.candidate && { candidate: candidateSummary(deployment.candidate, 'learner') }),
  };
  if (plan.status !== 'qualified') return { ...base, status: 'missing_evidence', missing: plan.missing };
  need(plan.profile.executions.some(execution => execution.live),
    'No execution the profile covers is live: apply it while a protected execution runs.');
  for (const [guest, configured] of Object.entries(plan.configured_now)) {
    need(Object.values(configured).every(value => value === false),
      `${guest}: a loss timing profile is already configured outside the lab file.`);
  }
  const hostIds = new Set(deployment.hosts.map(slot => slot.node_id));
  for (const slot of deployment.controls) {
    for (const row of observed.get(slot.guest).renewals) {
      need(hostIds.has(row.node), `${slot.guest} granted renewal to node ${row.node}, which is not a host of ` +
        'this deployment.');
    }
  }

  // Every guest ready under the plan's leader, and every voter able to take
  // the file, before anything changes.
  const leaderId = plan.leader.node_id;
  const before = await steady(io, deployment, null,
    leader => (leader.nodeId === leaderId && leader.term === plan.leader.term) || 'fatal', limits, 'Before applying');
  const voterStates = before.states.slice(0, deployment.voters);
  const pins = Object.fromEntries(deployment.controls.map((slot, i) => [slot.guest, voterStates[i].renewalRosterPin]));
  const timing = Object.fromEntries(deployment.controls.map((slot, i) =>
    [slot.guest, classifyTiming(voterStates[i].lossTiming, expected)]));
  for (const [guest, state] of Object.entries(timing)) {
    need(state !== 'unknown', `${guest}: status --local does not report lossTiming, so an application could not ` +
      'be confirmed. Deploy a build that reports it.');
    need(state !== 'invalid', `${guest}: status --local reports an invalid lossTiming.`);
    need(state !== 'newer', `${guest}: a newer profile version is committed; the leader commits only newer versions.`);
    need(state !== 'conflict', `${guest}: a different profile with version ${version} is committed.`);
  }
  const order = [...deployment.controls.filter(slot => slot.node_id !== leaderId),
    deployment.controls.find(slot => slot.node_id === leaderId)];
  const result = { ...base, leader: { before: before.leader }, order: order.map(slot => slot.guest), steps: [] };
  const current = Object.values(timing).every(state => state === 'current');
  if (current && !deployment.candidate) {
    return { ...result, status: 'applied', applied: true, confirmed: Object.fromEntries(deployment.controls.map((slot, i) =>
      [slot.guest, voterStates[i].lossTiming])) };
  }
  const identity = slot => ({ slot, version, envelopeSha, profileSha: expected.sha256 });
  if (!current) for (const slot of order) inspected(slot, await io.inspect(identity(slot)));

  try {
    for (const slot of current ? [] : order) {
      const step = { guest: slot.guest, leader: slot.node_id === leaderId, placed: false, restarted: false };
      result.steps.push(step);
      const seen = inspected(slot, await io.inspect(identity(slot)));
      if (seen.file !== 'current') {
        const placed = await io.place(identity(slot), envelope);
        need(typeof placed?.placed === 'boolean', `${slot.guest}: invalid placement receipt.`);
        step.placed = placed.placed;
        result.changed ||= placed.placed;
      }
      const loaded = seen.loaded?.state === 'loaded' && seen.loaded.version === String(version) &&
        seen.loaded.digest === `sha256:${expected.sha256}`;
      if (!loaded) {
        result.changed = true;
        const restarted = await io.restart(identity(slot), seen.invocation);
        need(restarted?.restarted === true && restarted.loaded?.version === String(version) &&
          restarted.loaded.digest === `sha256:${expected.sha256}`, `${slot.guest}: the restart did not load the profile.`);
        step.restarted = true;
      }
      const electing = slot.node_id === leaderId && step.restarted;
      // Followers keep the leader and term. The leader's own restart needs a
      // new, stable term: it is restarted last, so any winner holds the file.
      const after = await steady(io, deployment, pins, leader => electing
        ? leader.term > before.leader.term
        : (leader.nodeId === leaderId && leader.term === before.leader.term) || 'fatal',
      limits, `After ${slot.guest}`);
      step.ready = true;
      if (slot.node_id === leaderId) result.leader.after = after.leader;
    }
    // Every voter reads the committed profile from its own store; the
    // candidate learner replicates it. A candidate that reboots, changes
    // identity or is promoted is a change, not a state to wait out.
    const deadline = io.now() + limits.confirm_ms;
    let reported;
    for (;;) {
      const states = await poll(io, deployment);
      const seen = readiness(deployment, states, pins);
      need(!seen.changes.length, `While confirming: ${seen.changes.join('; ')}.`);
      reported = Object.fromEntries(deployment.controls.map((slot, i) => [slot.guest, states[i]?.lossTiming ?? null]));
      if (deployment.candidate) {
        const slot = deployment.candidate;
        const spare = await io.deploy(slot, 'status').catch(() => null);
        need(spare?.boot_id === undefined || spare.boot_id === slot.boot_id, `While confirming: ${slot.guest} booted again.`);
        need(!spare?.identity || (spare.identity.installation_id === deployment.installation_id &&
          spare.identity.node_id === slot.node_id), `While confirming: ${slot.guest} reports another identity.`);
        need(spare?.controlJoinRole !== 'voter', `While confirming: ${slot.guest} became a voter.`);
        try { checkCandidateStatus(deployment, spare, seen.leader, states); }
        catch (error) { seen.problems.push(error.message); }
        reported[slot.guest] = spare?.lossTiming ?? null;
      }
      if (!seen.problems.length && Object.values(reported).every(value => classifyTiming(value, expected) === 'current')) {
        return { ...result, status: 'applied', applied: true, confirmed: reported };
      }
      if (io.now() >= deadline) {
        return { ...result, status: 'unconfirmed', observed: reported, problems: seen.problems,
          error: 'Not every voter reported the profile as committed. Rerun the same apply to check again.' };
      }
      await io.sleep(limits.poll_ms);
    }
  } catch (error) {
    if (!result.changed) throw error;
    return { ...result, status: 'aborted', error: error.message,
      recovery: 'Placed files and restarted voters stay as they are. Rerun the same apply once the deployment ' +
        'is steady: it skips what is done.' };
  }
}

export function defaultIo(receipt) {
  const base = planIo(receipt);
  const call = ({ slot, version, envelopeSha, profileSha }, operation, args = [], files = [], timeout = 30_000) =>
    transfer(slot.guest, 'loss-apply-guest', [receipt.build_sha256, slot.guest, slot.management_ipv4, operation,
      receipt.installation_id, slot.node_id, slot.boot_id, String(version), envelopeSha, profileSha, ...args],
    files, timeout, 1 << 16);
  return {
    ...base,
    inspect: identity => call(identity, 'inspect'),
    place: (identity, envelope) => call(identity, 'place', [], [envelope]),
    restart: (identity, invocation) => call(identity, 'restart', [invocation], [], 90_000),
    sleep: ms => sleep(ms),
    now: () => performance.now(),
  };
}

const usage = 'usage: loss-apply.mjs apply [--spare=cvl-lab-c4] DEPLOY_RECEIPT PROFILE_JSON VERSION MEASUREMENT_RECEIPT...';

export async function main(argv, { env = process.env, io, log = console.log, limits } = {}) {
  const { spare, rest: args } = spareOption(argv);
  const [verb, receiptPath, profilePath, version, ...measurementPaths] = args;
  need(verb === 'apply' && receiptPath && profilePath && /^[1-9][0-9]{0,14}$/.test(version ?? '') &&
    measurementPaths.length > 0, usage);
  const receipt = JSON.parse(read(receiptPath, 262144));
  const profileBytes = read(profilePath, 1 << 20);
  const measurementBytes = measurementPaths.map(path => read(path, 65536));
  let runIo = io;
  if (!runIo) {
    env.LIMA_HOME = labHome(env);
    for (const key of Object.keys(env)) if (key.startsWith('LIMA_') && key !== 'LIMA_HOME') delete env[key];
    runIo = defaultIo(receipt);
  }
  const candidate = spare ? proof6Candidate(receipt, await runIo.inspectSpare()) : undefined;
  const result = await applyLossTiming({ receipt, profileBytes, version: Number(version), measurementBytes, candidate },
    runIo, limits);
  log(JSON.stringify(result, null, 2));
  return exitCodes[result.status];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.log(JSON.stringify({ label, status: 'refused', applied: false, changed: false, error: error.message }));
    console.error('lab apply-timing:', error.message);
    process.exitCode = exitCodes.refused;
  });
}
