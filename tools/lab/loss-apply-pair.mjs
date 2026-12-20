// Applies a qualified measured-lab loss timing profile to the disposable
// two-voter phase1 pair, for the proof 7 pin experiment. See
// docs/lab.md#apply-a-profile-to-the-two-voter-pair.
//
// Usage: node loss-apply-pair.mjs apply-pair DEPLOY_RECEIPT PROFILE_JSON VERSION MEASUREMENT_RECEIPT...
//
// tools/lab/loss-apply.mjs refuses two voters, because restarting either one
// leaves the other without a majority. That stays so. This separate, explicit
// path accepts the transient quorum loss only on the managed lab pair with
// ordinary renewal, protected host failover and the lab timing switches, and
// only while nothing can be lost in it: the receipt's exact build on every
// guest, a qualified profile from real measurement receipts covering a live
// protected execution on each host, no loss pin on either voter, both voters
// healthy under one steady leader, and a live lease on every execution that
// outlasts the bounded recovery plus a margin. Ordinary grants pause while one
// voter restarts, so the lease must carry the hosts until both voters are back,
// a leader holds and ordinary grants resume. A short lease before a restart
// gets a bounded wait for ordinary grants, never a restart.
//
// It changes only what loss-apply.mjs changes: the lab file on each voter,
// through the same authenticated guest script and atomic writer, and a restart
// of that voter's managed daemon. Every other read uses existing read-only
// guest verbs. It injects no fault, edits no database and never asks a voter
// to lead. It aborts at the first ambiguous or unexpected observation.
import { performance } from 'node:perf_hooks';
import { setTimeout as sleep } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { defaultIo as applyIo, inspected, lossTimingEnvelope, poll, readiness } from './loss-apply.mjs';
import {
  classifyTiming, labHome, lossTimingDeployment, parseLossTimingProfile, planLossTiming, timingSummary,
} from './loss-timing.mjs';
import { digest, read, transfer } from './phase1-transfer.mjs';

const label = 'linux-arm64-vm-lab-loss-timing-pair-apply';
const decimal = /^(0|[1-9][0-9]{0,19})$/;
export const pairExitCodes = { applied: 0, refused: 1, aborted: 2, unconfirmed: 2, missing_evidence: 3 };

// Harness limits, not measurements. recovery_ms bounds one restart from the
// moment before it is requested until both voters are healthy under a steady
// leader and every live execution has an ordinary grant again. A restart is
// requested only when every live lease outlasts recovery_ms plus
// lease_margin_ms, the 15-second loss margin proof 7 uses. A shorter lease gets
// lease_wait_ms, from the first short read, for ordinary grants to refresh it.
export const pairLimits = Object.freeze({
  poll_ms: 1000, stable_polls: 3, ready_ms: 60_000, recovery_ms: 60_000, lease_margin_ms: 15_000, lease_wait_ms: 60_000,
  confirm_ms: 60_000,
  journal_window_s: 300,
});

// Why a pair restart may move the term. Each step that moves it records one.
export const termJustification = Object.freeze({
  follower: 'Restarting one of two voters leaves the other without a majority. The restarted voter may time out ' +
    'and start an election before the leader reaches it, so the pair may elect a leader in a higher term.',
  leader: 'The restarted leader returns as a follower, and two voters elect a leader only in a higher term.',
});

function need(condition, message) {
  if (!condition) throw new Error(message);
}

const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const revisionShape = value => object(value) && Number.isSafeInteger(value.term) && Number.isSafeInteger(value.index) &&
  typeof value.leader === 'string';
const sameRevision = (a, b) => revisionShape(a) && revisionShape(b) && a.term === b.term && a.index === b.index &&
  a.leader === b.leader;
const noPins = value => object(value) && value.status === 'none' && Object.keys(value).length === 1;
const labSettings = (raftCuts, lossTimingProfile) => ({ lab_raft_cuts: raftCuts, lab_loss_timing_profile: lossTimingProfile });
const sameLab = (actual, expected) => object(actual) && Object.keys(actual).length === 2 &&
  actual.lab_raft_cuts === expected.lab_raft_cuts && actual.lab_loss_timing_profile === expected.lab_loss_timing_profile;

// The managed two-voter phase1 pair: exactly c1 and c2 as the receipt's only
// voter set, both settled renewal roster pins, ordinary renewal, protected host
// failover, lab loss timing and the lab timing profile control.
export function pairDeployment(receipt) {
  const deployment = lossTimingDeployment(receipt);
  need(deployment.voters === 2, `apply-pair-timing applies only to the disposable two-voter pair; the receipt ` +
    `records ${deployment.voters} voters. Use apply-timing, which keeps a majority during each restart.`);
  const controls = receipt.lab_controls;
  need(object(controls) && Object.keys(controls).sort().join(' ') === 'lossTimingProfile raftCuts' &&
    typeof controls.raftCuts === 'boolean' && controls.lossTimingProfile === true,
  'The deployment receipt must record lab_controls with lossTimingProfile true; redeploy the pair with ' +
    '--lab-loss-profile.');
  need(deployment.failover, 'Applying a profile to the pair requires protected host failover.');
  const set = receipt.roster?.membership?.voterSets;
  need(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === 2 &&
    deployment.controls.every(slot => set[0].includes(slot.node_id)),
  'The receipt roster is not exactly cnv-lab-c1 and cnv-lab-c2 in one voter set.');
  const pins = receipt.renewal_pins;
  need(revisionShape(pins?.revision) && Array.isArray(pins.voters) && pins.voters.length === 2 &&
    deployment.controls.every(slot => pins.voters.some(row => row?.guest === slot.guest && row.node_id === slot.node_id &&
      row.membership_changed === false && sameRevision(row.revision, pins.revision))),
  'The receipt must record both voters\' settled renewal roster pins; deploy with --prepare-renewal-pins.');
  return { ...deployment, labControls: { raftCuts: controls.raftCuts, lossTimingProfile: true }, revision: pins.revision };
}

// Every guest runs the receipt's build as its active, owned deployment, read
// through phase1-deploy-guest inspect, which also checks the installed
// daemon's digest against the build's manifest.
async function checkBuilds(io, deployment, what) {
  const rows = await Promise.all(deployment.guests.map(slot => io.build(slot)));
  rows.forEach((row, i) => {
    const slot = deployment.guests[i];
    need(row?.build_sha256 === deployment.build_sha256 && row.replacing_build === false &&
      row.address === slot.management_ipv4 && row.boot_id === slot.boot_id && row.active === true &&
      row.pending === false && row.identity?.installation_id === deployment.installation_id &&
      row.identity?.node_id === slot.node_id,
    `${what}: ${slot.guest} does not run the receipt's build as its active, owned deployment.`);
    const expected = slot.role === 'control' ? labSettings(deployment.labControls.raftCuts, true) : labSettings(false, false);
    need(sameLab(row.lab_settings, expected) && (slot.role !== 'control' || row.lab_guest === true),
      `${what}: ${slot.guest}: the installed lab control settings differ from the receipt's lab_controls.`);
  });
}

// One poll as readiness sees it, plus the voters' loss pins: a pin is fatal,
// a missing report is a state to wait out.
function pairReadiness(deployment, states, pins) {
  const seen = readiness(deployment, states, pins);
  const changes = [...seen.changes];
  const problems = [...seen.problems];
  deployment.controls.forEach((slot, i) => {
    const value = states[i]?.lossPins;
    if (value?.status === 'pinned') {
      changes.push(`${slot.guest} holds ${Number.isSafeInteger(value.count) ? value.count : 'an unknown number of'} ` +
        'unresolved loss pin(s)');
    } else if (value != null && !noPins(value)) {
      changes.push(`${slot.guest} reports an invalid lossPins`);
    } else if (value == null && states[i]) {
      problems.push(`${slot.guest}: lossPins report (a build that reports it, and a fresh read)`);
    }
  });
  return { changes, problems, leader: problems.length ? null : seen.leader };
}

// Poll until every guest is ready, both voters report no pin and one
// acceptable leader holds for stable_polls polls, by an absolute deadline.
async function pairSteady(io, deployment, pins, accept, deadline, limits, what) {
  let stable = 0;
  let last = null;
  let problems = [];
  for (;;) {
    const states = await poll(io, deployment);
    const seen = pairReadiness(deployment, states, pins);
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
    need(io.now() < deadline, `${what}: not ready within the bound. Last poll: ${problems.join('; ')}.`);
    await io.sleep(limits.poll_ms);
  }
}

// The hosts' own view of each live execution, through drain-move-guest host
// and supervisor: exactly the live executions populated, the same running
// supervisor, no stop, and the latest lease deadline on the host's boot
// clock. lapse_at is a lower bound on the Mac clock: the host stamp is taken
// after started, so started plus the remaining lease cannot be late.
async function hostLeases(io, deployment, live, supervisors, limits, what) {
  let lapseAt = Infinity;
  const hosts = {};
  for (const slot of deployment.hosts) {
    const started = io.now();
    const state = await io.guest(slot, 'host');
    need(state?.before?.boot === slot.boot_id && state.after?.boot === slot.boot_id &&
      decimal.test(state.before.boottime_ns ?? '') && decimal.test(state.before.realtime_ns ?? '') &&
      Array.isArray(state.scopes) && state.supervisor?.state === 'active' && /^[1-9][0-9]*$/.test(state.supervisor.pid ?? ''),
    `${what}: ${slot.guest}: the host state is unreadable or its supervisor is not active on the receipt's boot.`);
    need(!supervisors || supervisors[slot.guest] === state.supervisor.pid,
      `${what}: ${slot.guest}: the VM supervisor restarted.`);
    const populated = state.scopes.filter(row => row?.populated === true).map(row => row.execution).sort();
    const expected = [...live[slot.guest]].sort();
    need(same(populated, expected), `${what}: ${slot.guest} runs ${populated.join(', ') || 'no protected execution'}, ` +
      `not exactly its live execution${expected.length === 1 ? '' : 's'} ${expected.join(', ')}.`);
    const since = String(BigInt(state.before.realtime_ns) / 1_000_000_000n - BigInt(limits.journal_window_s));
    const rows = await io.guest(slot, 'supervisor', since);
    need(Array.isArray(rows), `${what}: ${slot.guest}: unreadable supervisor records.`);
    const executions = {};
    for (const execution of expected) {
      need(!rows.some(row => row?.execution === execution && (row.event === 'stop' || row.stopped_ns != null)),
        `${what}: ${slot.guest} recorded a stop of execution ${execution}.`);
      const deadlines = rows.filter(row => row?.event === 'deadline' && row.execution === execution &&
        row.boot === slot.boot_id && decimal.test(row.deadline_ns ?? '')).map(row => BigInt(row.deadline_ns));
      need(deadlines.length, `${what}: ${slot.guest} recorded no lease deadline for execution ${execution} in the ` +
        `last ${limits.journal_window_s} s.`);
      const latest = deadlines.reduce((a, b) => (a > b ? a : b));
      const remaining = latest - BigInt(state.before.boottime_ns);
      need(remaining > 0n, `${what}: the lease of execution ${execution} on ${slot.guest} has run out.`);
      const remainingMs = Number(remaining / 1_000_000n);
      executions[execution] = { deadline_ns: String(latest), remaining_ms: remainingMs };
      lapseAt = Math.min(lapseAt, started + remainingMs);
    }
    hosts[slot.guest] = { supervisor_pid: state.supervisor.pid, executions };
  }
  return { lapseAt, hosts };
}

// Granted renewals per live execution, summed over both voters from the
// current installation's heartbeat receipts. Only a leader grants, and an
// ordinary grant needs a committed entry, so growth after the pair is back is
// an ordinary grant after the restart.
async function grantCounts(io, deployment, live, what) {
  const hostOf = new Map();
  for (const slot of deployment.hosts) for (const execution of live[slot.guest]) hostOf.set(execution, slot);
  const counts = Object.fromEntries([...hostOf.keys()].map(execution => [execution, 0]));
  const keys = new Set();
  for (const slot of deployment.controls) {
    const seen = await io.observe(slot);
    need(seen?.guest === slot.guest && seen.boot_id === slot.boot_id &&
      seen.identity?.installation_id === deployment.installation_id && seen.identity?.node_id === slot.node_id &&
      Array.isArray(seen.renewals), `${what}: ${slot.guest}: invalid observation.`);
    for (const row of seen.renewals) {
      need(Number.isSafeInteger(row?.grants) && row.grants > 0, `${what}: ${slot.guest}: invalid renewal record.`);
      keys.add(JSON.stringify([row.execution, row.node, row.host_boot, row.workload]));
      const host = hostOf.get(row.execution);
      if (host && row.node === host.node_id && row.host_boot === host.boot_id) counts[row.execution] += row.grants;
    }
  }
  return { counts, keys };
}

function noNewGrants(before, after, what) {
  const added = [...after.keys].filter(key => !before.keys.has(key)).map(key => JSON.parse(key)[0]);
  need(!added.length, `${what}: a voter granted renewal to an execution that did not hold one before: ${added.join(', ')}.`);
}

// Wait until every live execution has a new ordinary grant, by the deadline.
async function resumedGrants(io, deployment, live, baseline, deadline, limits, what) {
  const start = await grantCounts(io, deployment, live, what);
  noNewGrants(baseline, start, what);
  for (;;) {
    await io.sleep(limits.poll_ms);
    const now = await grantCounts(io, deployment, live, what);
    noNewGrants(baseline, now, what);
    const pending = Object.keys(start.counts).filter(execution => now.counts[execution] <= start.counts[execution]);
    if (!pending.length) return Object.fromEntries(Object.keys(start.counts).map(execution => [execution, now.counts[execution] - start.counts[execution]]));
    need(io.now() < deadline, `${what}: ordinary grants did not resume for ${pending.join(', ')} within the bound.`);
  }
}

export async function applyPairTiming({ receipt, profileBytes, version, measurementBytes }, io, limits = pairLimits) {
  const deployment = pairDeployment(receipt);
  const profile = parseLossTimingProfile(profileBytes, version);
  need(profile.meshDrain, 'Applying a profile requires meshDrain bounds.');
  need(measurementBytes.length > 0, 'Applying a profile requires its measurement receipts.');
  await checkBuilds(io, deployment, 'Before applying');

  // The read-only plan: real measured-lab receipts for this build, every
  // live execution covered and granted to an owned host.
  const observed = new Map();
  const plan = await planLossTiming({ receipt, profileBytes, version, measurementBytes }, {
    deploy: io.deploy,
    observe: async slot => { const seen = await io.observe(slot); observed.set(slot.guest, seen); return seen; },
  }, { allowCommitted: true });
  const expected = timingSummary(profile);
  const envelope = lossTimingEnvelope(deployment.installation_id, profile);
  const envelopeSha = digest(envelope);
  const base = {
    label, applied: false, changed: false, topology: 'two-voter-pair',
    quorum: 'lost during each voter restart; renewal waits on the live lease until both voters are back',
    deployment: plan.deployment,
    profile: { version: profile.version, sha256: expected.sha256, envelope_sha256: envelopeSha, mesh_drain: true,
      executions: plan.profile.executions, measurement_set: plan.measurement_set },
    expected,
  };
  if (plan.status !== 'qualified') return { ...base, status: 'missing_evidence', missing: plan.missing };
  const live = Object.fromEntries(deployment.hosts.map(slot => [slot.guest,
    plan.profile.executions.filter(row => row.live && row.host === slot.guest).map(row => row.execution)]));
  for (const slot of deployment.hosts) {
    need(live[slot.guest].length, `${slot.guest} runs no live protected execution that the profile covers. The ` +
      'pair is applied only while both protected hosts run one.');
  }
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

  // Both voters healthy under the plan's leader, with the receipt's renewal
  // roster pins and no loss pin, before anything changes.
  const before = await pairSteady(io, deployment, null,
    leader => (leader.nodeId === plan.leader.node_id && leader.term === plan.leader.term) || 'fatal',
    io.now() + limits.ready_ms, limits, 'Before applying');
  const voterStates = before.states.slice(0, 2);
  deployment.controls.forEach((slot, i) => need(sameRevision(voterStates[i].renewalRosterPin?.revision, deployment.revision),
    `${slot.guest}: the renewal roster pin is not the receipt's settled revision.`));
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
  const first = await hostLeases(io, deployment, live, null, limits, 'Before applying');
  const supervisors = Object.fromEntries(Object.entries(first.hosts).map(([guest, row]) => [guest, row.supervisor_pid]));
  const grants = await grantCounts(io, deployment, live, 'Before applying');
  const leaderId = before.leader.nodeId;
  const order = [deployment.controls.find(slot => slot.node_id !== leaderId), deployment.controls.find(slot => slot.node_id === leaderId)];
  const result = { ...base, live, leader: { before: before.leader }, order: order.map(slot => slot.guest), steps: [] };
  if (Object.values(timing).every(state => state === 'current')) {
    return { ...result, status: 'applied', applied: true, confirmed: Object.fromEntries(deployment.controls.map((slot, i) =>
      [slot.guest, voterStates[i].lossTiming])), loss_pins: Object.fromEntries(deployment.controls.map((slot, i) =>
      [slot.guest, voterStates[i].lossPins])) };
  }
  const identity = slot => ({ slot, version, envelopeSha, profileSha: expected.sha256 });
  for (const slot of order) inspected(slot, await io.inspect(identity(slot)));

  let current = before.leader;
  try {
    for (const slot of order) {
      const step = { guest: slot.guest, placed: false, restarted: false };
      result.steps.push(step);
      const seen = inspected(slot, await io.inspect(identity(slot)));
      const place = async () => {
        if (seen.file === 'current') return;
        const placed = await io.place(identity(slot), envelope);
        need(typeof placed?.placed === 'boolean', `${slot.guest}: invalid placement receipt.`);
        step.placed = placed.placed;
        result.changed ||= placed.placed;
      };
      if (seen.loaded?.state === 'loaded' && seen.loaded.version === String(version) &&
        seen.loaded.digest === `sha256:${expected.sha256}`) {
        await place();
        step.ready = true;
        continue;
      }

      // Before placing and restarting: both healthy under the same leader
      // and term, no pin, the exact builds, no new grant, and a lease that
      // outlasts the bounded recovery plus its margin, counted from before the
      // placement. A short lease waits for ordinary grants, and each new sample
      // passes every gate again. Changed state stops the wait.
      const what = `Before restarting ${slot.guest}`;
      const needed = limits.recovery_ms + limits.lease_margin_ms;
      let shortAt = null;
      let lease;
      let now;
      for (;;) {
        const gate = await pairSteady(io, deployment, pins, leader => same(leader, current) || 'fatal',
          io.now() + limits.ready_ms, limits, what);
        await checkBuilds(io, deployment, what);
        noNewGrants(grants, await grantCounts(io, deployment, live, what), what);
        if (shortAt !== null) {
          deployment.controls.forEach((voter, i) => need(
            ['absent', 'older', 'current'].includes(classifyTiming(gate.states[i].lossTiming, expected)),
            `${what}: ${voter.guest}: the committed loss timing changed while waiting.`));
          need(same(inspected(slot, await io.inspect(identity(slot))), seen),
            `${what}: the daemon or its lab file changed while waiting.`);
        }
        // Read last, so the sample is fresh when it allows the restart.
        lease = await hostLeases(io, deployment, live, supervisors, limits, what);
        now = io.now();
        if (lease.lapseAt - now >= needed) break;
        shortAt ??= now;
        need(now - shortAt < limits.lease_wait_ms, `${what}: the earliest live lease runs out in ` +
          `${Math.max(0, Math.floor((lease.lapseAt - now) / 1000))} s, less than the ${needed / 1000} s that the ` +
          `bounded recovery and its margin need, and ordinary grants did not refresh it within ` +
          `${limits.lease_wait_ms / 1000} s. Wait until ordinary grants renew every execution, then rerun.`);
        await io.sleep(limits.poll_ms);
      }
      const wasLeader = slot.node_id === current.nodeId;
      Object.assign(step, { leader: wasLeader, leader_before: current, lease_ms: Math.floor(lease.lapseAt - now),
        lease_waited_ms: shortAt === null ? 0 : Math.ceil(now - shortAt) });
      const deadline = now + limits.recovery_ms;
      await place();
      // The file can also be in place from an earlier run; the restart is a change either way.
      result.changed = true;
      const restarted = await io.restart(identity(slot), seen.invocation);
      need(restarted?.restarted === true && restarted.loaded?.version === String(version) &&
        restarted.loaded.digest === `sha256:${expected.sha256}`, `${slot.guest}: the restart did not load the profile.`);
      step.restarted = true;

      // Back within the bound: a stable leader of the pair, a higher term
      // only where a pair restart justifies it, then ordinary grants.
      const after = `After restarting ${slot.guest}`;
      const from = current;
      const recovered = await pairSteady(io, deployment, pins, leader => {
        if (leader.term < from.term || (leader.term === from.term && leader.nodeId !== from.nodeId)) return 'fatal';
        return wasLeader ? leader.term > from.term : true;
      }, deadline, limits, after);
      current = recovered.leader;
      step.leader_after = current;
      step.term_change = current.term === from.term ? null
        : { from: from.term, to: current.term, justification: termJustification[wasLeader ? 'leader' : 'follower'] };
      step.grants_resumed = await resumedGrants(io, deployment, live, grants, deadline, limits, after);
      step.recovered_ms = Math.ceil(io.now() - now);
      // After the grants: still the same leader and term, no pin, the same
      // executions on the same supervisors and no stop.
      await pairSteady(io, deployment, pins, leader => same(leader, current) || 'fatal', io.now() + limits.ready_ms,
        limits, after);
      await hostLeases(io, deployment, live, supervisors, limits, after);
      step.ready = true;
    }
    result.leader.after = current;

    // Both voters read the committed profile from their own stores, with no
    // pin and under the same leader.
    const deadline = io.now() + limits.confirm_ms;
    let reported;
    let problems;
    for (;;) {
      const states = await poll(io, deployment);
      const seen = pairReadiness(deployment, states, pins);
      need(!seen.changes.length, `While confirming: ${seen.changes.join('; ')}.`);
      need(!seen.leader || same(seen.leader, current),
        `While confirming: the leader changed to ${seen.leader?.nodeId} in term ${seen.leader?.term}.`);
      problems = seen.problems;
      reported = Object.fromEntries(deployment.controls.map((slot, i) => [slot.guest, states[i]?.lossTiming ?? null]));
      if (seen.leader && Object.values(reported).every(value => classifyTiming(value, expected) === 'current')) {
        await checkBuilds(io, deployment, 'While confirming');
        await hostLeases(io, deployment, live, supervisors, limits, 'While confirming');
        noNewGrants(grants, await grantCounts(io, deployment, live, 'While confirming'), 'While confirming');
        return { ...result, status: 'applied', applied: true, confirmed: reported,
          loss_pins: Object.fromEntries(deployment.controls.map((slot, i) => [slot.guest, states[i].lossPins])) };
      }
      if (io.now() >= deadline) {
        return { ...result, status: 'unconfirmed', observed: reported, problems,
          error: 'Not both voters reported the profile as committed. Rerun the same apply-pair to check again.' };
      }
      await io.sleep(limits.poll_ms);
    }
  } catch (error) {
    if (!result.changed) throw error;
    return { ...result, status: 'aborted', error: error.message,
      recovery: 'Placed files and restarted voters stay as they are. Check that both protected executions still run ' +
        'and that no voter holds a loss pin. Rerun the same apply-pair once both voters are healthy under one ' +
        'leader and ordinary grants renew every execution: it skips what is done.' };
  }
}

export function defaultIo(receipt) {
  const pin = receipt.build_sha256;
  return {
    ...applyIo(receipt),
    build: slot => transfer(slot.guest, 'phase1-deploy-guest', [pin, slot.guest, slot.endpoint, 'inspect'], [],
      45_000, 4 << 20),
    guest: (slot, operation, ...args) => transfer(slot.guest, 'drain-move-guest',
      [pin, slot.guest, slot.management_ipv4, receipt.installation_id, slot.node_id, operation, ...args], [],
      operation === 'supervisor' ? 30_000 : 20_000, 4 << 20),
    sleep: ms => sleep(ms),
    now: () => performance.now(),
  };
}

const usage = 'usage: loss-apply-pair.mjs apply-pair DEPLOY_RECEIPT PROFILE_JSON VERSION MEASUREMENT_RECEIPT...';

export async function main(args, { env = process.env, io, log = console.log, limits } = {}) {
  const [verb, receiptPath, profilePath, version, ...measurementPaths] = args;
  need(verb === 'apply-pair' && receiptPath && profilePath && /^[1-9][0-9]{0,14}$/.test(version ?? '') &&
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
  const result = await applyPairTiming({ receipt, profileBytes, version: Number(version), measurementBytes }, runIo, limits);
  log(JSON.stringify(result, null, 2));
  return pairExitCodes[result.status];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.log(JSON.stringify({ label, status: 'refused', applied: false, changed: false, error: error.message }));
    console.error('lab apply-pair-timing:', error.message);
    process.exitCode = pairExitCodes.refused;
  });
}
