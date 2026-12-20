// Phase 1 proof 5 on the managed four-voter phase1 lab: control nodes lose
// and regain the leader in turn while Raft requests pass in one direction
// only, and no host keeps a workload that was replaced. Every fault is a
// `lab fault-group ... raft-requests-one-way` cut ended with `lab fault-heal`;
// guests are read through read-only verbs, and the only write is a marker
// organisation created through c1's own operator session. See
// tools/lab/cluster.md#prove-leader-churn-under-a-one-way-split-proof-5.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { closeSync, constants, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import { phase1ClockCapture, phase1ClockMapping, phase1Ordering } from './phase1-evidence.mjs';
import { digest, read, transfer } from './phase1-transfer.mjs';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';
import { matchesProfile, parseLossTimingProfile, timingSummary } from './loss-timing.mjs';

export const proof5Limits = Object.freeze({
  round_s: 2, settle_s: 4, ready_s: 60, elect_s: 60, catchup_s: 45, evidence_s: 45, heal_wait_s: 90,
  child_margin_s: 30, cut_min_s: 240, cut_max_s: 300, cut_default_s: 300, steer_s: 300,
  // A new leader's renewal wait. Inside the split it also ends this long
  // before the split's guest deadline, so the split can still be healed.
  renew_s: 45, renew_margin_s: 30,
  // The daemon counts its status report live for under 10 seconds.
  status_live_s: 10,
});
export const proof5ExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
// The frame lists lab fault-group writes to run.log for raft-requests-one-way.
export const proof5Frames = Object.freeze({
  actor_to_peer_suppressed_requests: 'Append,Vote,Progress,ActiveLeafPin,Barrier,Propose,MeshReadBack,Voters,SnapshotBegin,SnapshotChunk,SnapshotFinish',
  peer_to_actor_passing_requests: 'Append,Vote,Progress,ActiveLeafPin,Barrier,Propose,MeshReadBack,Voters,SnapshotBegin,SnapshotChunk,SnapshotFinish',
  bidirectional_passing_responses: 'Vote,Append,Boundary,Progress,ActiveLeafPin,Outcome,Voters,Snapshot,Unit,Refused,Deferred,MissingHistory,Failed',
  bidirectional_passing_control_frame: 'Keepalive',
});
const label = 'linux-arm64-vm';
const scope = 'D106 VM rehearsal on one Mac: Linux voters and hosts in nested-KVM guests, faults injected inside the guests.';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const cutIdPattern = /^[0-9a-f]{32}$/;
const slots = ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4', 'cvl-lab-h1', 'cvl-lab-h2'];
const endpoints = ['198.18.124.1', '198.18.124.2', '198.18.124.3', '198.18.124.4', '198.18.124.5', '198.18.124.6'];
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const min = values => values.reduce((a, b) => (a < b ? a : b));
export const proof5Messages = Object.freeze({
  dropped: 'lab dropped outbound Raft request',
  permitted: 'lab sent permitted Raft frame',
  suffix: 'lab received a Raft AppendEntries suffix reply',
});

function requireProof5(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['receipt', 'workload', 'timing-profile', 'peer', 'cut-s'];

export function parseProof5Args(argv) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    requireProof5(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  requireProof5(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of ['receipt', 'workload', 'timing-profile']) requireProof5(flags[name], `--${name} is required.`);
  let cutS;
  if (Object.hasOwn(flags, 'cut-s')) {
    requireProof5(/^[1-9][0-9]{0,3}$/.test(flags['cut-s']), '--cut-s takes whole seconds.');
    cutS = Number(flags['cut-s']);
  }
  return { receiptPath: flags.receipt, workload: flags.workload, profilePath: flags['timing-profile'], peer: flags.peer,
    cutS, output: positional[0] };
}

// Failover is eligible only with the measured-lab profile the voters
// applied, mesh drain bounds included, on a deployment bootstrapped with
// lab loss timing.
export function proof5Profile(profile, labLossTiming) {
  requireProof5(labLossTiming === true, 'Proof 5 requires a deployment bootstrapped with --lab-loss-timing.');
  requireProof5(profile !== null && typeof profile === 'object' && !Array.isArray(profile), 'Expected the timing profile JSON object.');
  const measured = parseLossTimingProfile(Buffer.from(JSON.stringify(profile)));
  requireProof5(measured.meshDrain, 'Proof 5 requires measured mesh drain bounds in the timing profile.');
  return { version: measured.version, provenance: measured.provenance, evidence: measured.evidence,
    executions: Object.keys(measured.executions).sort(), applied: timingSummary(measured) };
}

const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh?.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;

// The actor is c1, where the operator session lives. The peer receives no
// requests from it. The two remaining voters are the interim leader and the
// quiet voter used to steer elections.
export function proof5Plan(receipt, { workload, peer = 'cvl-lab-c2', cutS, receiptPath, profile, profileSha256 }) {
  requireProof5(receipt?.status === 'deployed' && receipt.voters === 4 && /^[a-f0-9]{64}$/.test(receipt.build_sha256 ?? '') &&
    /^[a-f0-9]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < 4 ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/.test(slot.management_ipv4 ?? '') &&
      slot.mesh?.endpoint === endpoints[i] && meshRecord(slot.mesh) &&
      (i < 4 ? Number.isSafeInteger(slot.raft_port) && slot.raft_port > 0 && slot.raft_port <= 65535 : slot.raft_port === null)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    // Lima's shared link gives .1 to a guest when the gateway holds .2.
    !['192.168.104.1', '192.168.104.2'].every(gateway => receipt.guests.some(slot => slot.management_ipv4 === gateway)) &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed four-voter receipt with exactly cvl-lab-c1 to c4, h1 and h2.');
  const guests = receipt.guests.map((slot, i) => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: endpoints[i], placement: slot.placement,
  }));
  const voters = guests.slice(0, 4);
  const hosts = guests.slice(4);
  const set = receipt.roster?.membership?.voterSets;
  requireProof5(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === 4 &&
    voters.every(slot => set[0].includes(slot.node_id)), 'The receipt roster is not exactly the four control slots.');
  requireProof5(voters.some(slot => slot.node_id === receipt.raft_leader?.nodeId) &&
    Number.isSafeInteger(receipt.raft_leader?.term), 'The receipt names no leader among the four voters.');
  const flags = receipt.bootstrap_options;
  requireProof5(flags?.ordinaryRenewal === true && flags?.protectedHostFailover === true,
    'Proof 5 needs ordinary renewal and protected host failover.');
  requireProof5(receipt.lab_controls?.raftCuts === true && receipt.lab_controls?.lossTimingProfile === true,
    'The receipt must record lab_controls.raftCuts and lab_controls.lossTimingProfile as true.');
  const timing = proof5Profile(profile, flags.labLossTiming);
  requireProof5(typeof profileSha256 === 'string' && /^[a-f0-9]{64}$/.test(profileSha256), 'Expected the timing profile digest.');
  requireProof5(hosts.every(slot => slot.placement?.roster_loaded === true), 'Both hosts must have loaded VM placement.');
  requireProof5(typeof workload === 'string' && uuid.test(workload),
    'Expected the workload reservation UUID (tools/lab/phase1-workload-id.mjs), not a VM resource UUID.');
  const actor = voters[0];
  const target = voters.find(slot => slot.guest === peer && slot !== actor);
  requireProof5(target, '--peer must be cvl-lab-c2, c3 or c4.');
  const [interim, quiet] = voters.filter(slot => slot !== actor && slot !== target);
  cutS ??= proof5Limits.cut_default_s;
  requireProof5(Number.isSafeInteger(cutS) && cutS >= proof5Limits.cut_min_s && cutS <= proof5Limits.cut_max_s,
    `--cut-s is ${proof5Limits.cut_min_s} to ${proof5Limits.cut_max_s} seconds.`);
  requireProof5(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  const group = (from, to, length) => ({ from: from.guest, to: to.map(slot => slot.guest), seconds: length });
  const steer = proof5Limits.steer_s;
  return {
    guests, voters, hosts, actor, target, interim, quiet, workload, cutS, receiptPath,
    profile: { sha256: profileSha256, ...timing },
    // Only the intended candidate can reach a majority (three, including
    // itself). Keep each follower's Barrier path to it wherever possible.
    groups: {
      split: group(actor, [target], cutS),
      quiet: group(quiet, [actor, target], steer),
      'hold-target': group(target, [actor, quiet], steer),
      'depose-actor': group(actor, [interim, quiet], steer),
      'reverse-actor': group(actor, [quiet], steer),
      'reverse-quiet': group(quiet, [actor, interim], steer),
      'depose-interim': group(interim, [actor, target, quiet], steer),
      'regain-quiet': group(quiet, [target, interim], steer),
      'regain-interim': group(interim, [target, quiet], steer),
      'depose-target': group(target, [actor, interim, quiet], steer),
    },
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id,
      raft_leader: receipt.raft_leader },
  };
}

const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);

// One voter's `status --local --system` as proof5-guest.sh status returns it,
// with the guest realtime sampled before the daemon's report was read.
export function proof5StatusRecord(reply, macReceivedNs) {
  const value = reply !== null && typeof reply === 'object' ? reply : {};
  return { boot_id: value.boot_id ?? null, service_state: value.service_state ?? null,
    daemon_running: value.daemonRunning ?? null, raft_running: value.raftRunning ?? null,
    observed_at: value.observedAt ?? null, sampled_realtime_ns: value.sampled_realtime_ns ?? null,
    leader: value.raftLeader ?? null, last_applied: value.lastApplied ?? null,
    loss_timing: value.lossTiming ?? null, bootstrap_options: value.bootstrapOptions ?? null,
    ...(macReceivedNs !== undefined && { mac_received_ns: macReceivedNs }) };
}

// A fresh status comes from a running daemon whose last report, made in
// the second observedAt names, is live on the guest's own clock. The daemon
// reports lastApplied even from a stale report, and raftRunning only from a
// live one.
export function proof5StatusFresh(state) {
  if (!state || state.error || state.service_state !== 'active' || state.daemon_running !== true ||
      state.raft_running !== true || !Number.isSafeInteger(state.observed_at) || state.observed_at <= 0 ||
      !ns.test(state.sampled_realtime_ns ?? '')) return false;
  const observed = BigInt(state.observed_at) * 1_000_000_000n;
  const sampled = BigInt(state.sampled_realtime_ns);
  return observed <= sampled && sampled - observed < seconds(proof5Limits.status_live_s);
}
// The daemon reads lastApplied at the start of its status loop and stamps
// observedAt at the end. A first post-action report can still contain an
// older read. A distinct, later report must have started after that loop.
export function proof5AppliedAfter(state, reference, intervening = []) {
  if (!proof5StatusFresh(state) || !Number.isSafeInteger(state.last_applied) || state.last_applied < 0) return null;
  if (reference === undefined) return state.last_applied;
  if (!ns.test(reference?.sampled_realtime_ns ?? '') || !uuid.test(state.boot_id ?? '') || state.boot_id !== reference.boot_id) return null;
  const boundary = BigInt(reference.sampled_realtime_ns);
  const witnessed = intervening.some(prior => proof5StatusFresh(prior) && prior.boot_id === state.boot_id &&
    BigInt(prior.observed_at) * 1_000_000_000n > boundary && prior.observed_at < state.observed_at &&
    BigInt(prior.sampled_realtime_ns) < BigInt(state.sampled_realtime_ns));
  return witnessed ? state.last_applied : null;
}
const leaderOf = (states, voters) => {
  const seen = voters.map(slot => (proof5StatusFresh(states[slot.guest]) ? states[slot.guest].leader : null));
  const first = seen[0];
  return first?.status === 'known' && seen.every(leader => leader?.status === 'known' &&
    leader.nodeId === first.nodeId && leader.term === first.term) ? first : null;
};
// The one voter each phase's cuts may leave without a quorum path: the
// target under the split, then the actor once leadership reverses.
const blockedIn = (plan, phase) => (phase === 'split' ? plan.target : phase === 'reverse' ? plan.actor : null);
// An election's whole budget runs from the deposition group's confirmed
// readiness: the successor's read, the heal and the agreeing poll.
const electionDeadline = group => BigInt(group.mac_confirmed_ns) + seconds(proof5Limits.elect_s);
// The leader a round's status reads agree on, and who agreed. Only `blocked`
// may sit out, and only with a fresh quorum_unavailable.
function agreement(status, voters, blocked) {
  const peer = blocked && status[blocked.guest];
  const isolated = proof5StatusFresh(peer) &&
    peer.leader?.status === 'unknown' && peer.leader.reason === 'quorum_unavailable';
  const witnesses = isolated ? voters.filter(slot => slot !== blocked) : voters;
  const leader = leaderOf(status, witnesses);
  return { leader, leader_witnesses: leader ? witnesses.map(slot => slot.guest) : [] };
}
const ledBy = (round, slot, term) => round.leader?.nodeId === slot.node_id && round.leader.term === term;
// A voter's applied index in `round`, read after the `reference` round's.
const appliedSince = (rounds, round, slot, reference) => proof5AppliedAfter(round.status?.[slot.guest],
  reference.status?.[slot.guest] ?? {}, rounds.slice(reference.index + 1, round.index).map(prior => prior.status?.[slot.guest]));
// Checks successive rounds for applied progress under one leader and term.
// Both the leader's baseline and each follower's index must come from a
// loop that started after the reference round sampled its guest.
function progressCheck(rounds, leader, term, followers, reference, extra = () => true) {
  let baseline = null;
  return round => {
    if (!ledBy(round, leader, term)) return false;
    baseline ??= appliedSince(rounds, round, leader, reference);
    const applied = Object.fromEntries(followers.map(slot =>
      [slot.guest, appliedSince(rounds, round, slot, reference)]));
    return baseline !== null && followers.every(slot => applied[slot.guest] !== null && applied[slot.guest] >= baseline) &&
      extra(round, baseline) && { round: round.index, reference_round: reference.index, leader_applied: baseline, applied };
  };
}
const eligible = (state, plan) => state?.bootstrap_options?.ordinaryRenewal === true &&
  state.bootstrap_options.protectedHostFailover === true && state.bootstrap_options.labLossTiming === true &&
  matchesProfile(state.loss_timing, plan.profile.applied);
// A renewal grant decided by `leader` at `term` for a known execution from
// its own host's boot, logged on this boot of the leader.
const renewalBy = (row, workload, leader, term, executions, hosts) => {
  const host = hosts.find(slot => slot.guest === executions[row?.executionId]?.host);
  return row?.workloadId === workload && row.stage === 'renewal' && row.outcome === 'granted' &&
    row.raftRoleSampledAfterDecision === 'leader' && row.raftTermSampledAfterDecision === term &&
    row.received?.boot_id === leader.boot_id && Boolean(host) && row.sender?.nodeId === host.node_id &&
    row.hostBootId === host.boot_id && ns.test(row.grantDeadlineHostBootNs ?? '');
};

export function defaultIo(receipt) {
  const slow = ['proof4-receipts', 'proof4-supervisor', 'inspect'];
  return {
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [],
      slow.includes(operation) ? 30_000 : 10_000, 4 << 20),
    guest: (slot, operation, ...args) => transfer(slot.guest, 'proof5-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [],
      operation === 'raft-events' ? 45_000 : operation === 'write' ? 30_000 : 10_000, 16 << 20),
    lab(args, base) {
      const out = openSync(base + '.stdout', 'wx', 0o600);
      const err = openSync(base + '.stderr', 'wx', 0o600);
      try {
        // Pin the managed deployment's daemon, whatever the operator's shell holds.
        const child = spawn(labPath, args, { stdio: ['ignore', out, err], env: { ...process.env,
          CANAVERAL_LAB_FAULT_DAEMON_UNIT: 'canaveral-core.service',
          CANAVERAL_LAB_FAULT_DAEMON_BINARY: '/usr/lib/canaveral-core/canaverald' } });
        return {
          done: new Promise(resolve => {
            child.once('error', error => resolve({ code: null, error: error.message }));
            child.once('close', (code, signal) => resolve({ code, signal }));
          }),
          // lab's exit trap stops and verifies its own cut.
          terminate: () => { if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM'); },
        };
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
    uuid: () => randomUUID(),
    signals: process,
  };
}

export async function runProof5(plan, io, output) {
  const { guests, voters, hosts, actor, target, interim, quiet, workload } = plan;
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, proof: 5, run_id: io.id(), revision: plan.receipt.commit, build_sha256: plan.receipt.build_sha256,
    installation_id: plan.receipt.installation_id, receipt_path: plan.receiptPath, workload,
    timing_profile: plan.profile, lab_controls: plan.receipt.lab_controls,
    roles: { actor: actor.guest, target: target.guest, interim: interim.guest, quiet: quiet.guest },
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    plan: plan.groups, identities: { before: {}, after: {} }, groups: {}, phases: {}, writes: [], rounds: [],
    leaders: [], executions: {}, renewals: {}, applied_profiles: {}, receipts: {}, supervisor: {}, raft_events: {},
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
      requireProof5(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const live = () => !abort.signal.aborted;
  const interrupted = () => { requireProof5(live(), 'Interrupted.'); };
  const since = {};
  const lastLeader = () => evidence.leaders.at(-1) ?? null;
  // Executions in order: the original first, then by when they were noted.
  const executionOrder = () => Object.keys(evidence.executions).sort((a, b) => {
    if (a === evidence.original?.execution) return -1;
    if (b === evidence.original?.execution) return 1;
    return BigInt(evidence.executions[a].first_noted_mac_ns) < BigInt(evidence.executions[b].first_noted_mac_ns) ? -1 : 1;
  });

  // One observation round: every voter's fresh status, then the receipts of
  // the agreed leader and the workload's executions on both hosts.
  const observe = async why => {
    const round = { index: evidence.rounds.length, why, utc: io.utc(), mac_sent_ns: String(io.hrtime()), status: {}, scopes: [] };
    const states = await Promise.all(voters.map(slot => timed(() => io.guest(slot, 'status'))));
    voters.forEach((slot, i) => {
      const state = states[i];
      round.status[slot.guest] = state.error ? { error: state.error } : proof5StatusRecord(state.value, state.mac_received_ns);
    });
    // The original cut blocks Append to the target, then Barrier from the
    // actor to the target once leadership reverses. Only that one voter
    // may report quorum_unavailable. Reconfirm the term on all four after
    // healing the split, before allowing the next election.
    const { leader: agreed, leader_witnesses } = agreement(round.status, voters, blockedIn(plan, phase));
    round.leader = agreed;
    round.leader_witnesses = leader_witnesses;
    if (agreed && (lastLeader()?.nodeId !== agreed.nodeId || lastLeader()?.term !== agreed.term)) {
      const slot = voters.find(other => other.node_id === agreed.nodeId);
      evidence.leaders.push({ nodeId: agreed.nodeId, term: agreed.term, guest: slot?.guest ?? null,
        first_observed_mac_ns: String(io.hrtime()), round: round.index });
    }
    const leaderSlot = voters.find(slot => slot.node_id === agreed?.nodeId);
    if (leaderSlot) {
      const found = await timed(() => io.deploy(leaderSlot, 'proof4-receipts', workload, since[leaderSlot.guest]));
      round.receipts = { from: leaderSlot.guest, ...(found.error ? { error: found.error } : { rows: found.value.length }) };
      if (!found.error) noteExecutions(found.value, found.mac_received_ns);
    }
    round.executions = executionOrder();
    for (const execution of round.executions) {
      const record = evidence.executions[execution];
      for (const host of hosts) {
        const sample = await timed(() => io.deploy(host, 'proof4-scope', execution));
        round.scopes.push({ execution, host: host.guest, ...(sample.error ? { error: sample.error }
          : { populated: sample.value.populated === true }), mac_sent_ns: sample.mac_sent_ns, mac_received_ns: sample.mac_received_ns });
        if (sample.value?.populated === true) record.seen_running_on[host.guest] ??= sample.mac_received_ns;
      }
    }
    round.mac_received_ns = String(io.hrtime());
    evidence.rounds.push(round);
    return round;
  };
  const noteExecutions = (rows, macNs) => {
    for (const row of rows) {
      if (row.workloadId !== workload || !uuid.test(row.executionId ?? '')) continue;
      const host = hosts.find(slot => slot.node_id === row.sender?.nodeId);
      evidence.executions[row.executionId] ??= { host: host?.guest ?? null, node_id: row.sender?.nodeId ?? null,
        first_noted_mac_ns: macNs, seen_running_on: {} };
    }
  };
  const waitFor = async (check, ms, message, why) => {
    const end = io.hrtime() + BigInt(ms) * 1_000_000n;
    while (live() && io.hrtime() < end) {
      const round = await observe(why);
      const result = await check(round);
      if (result) return result;
      await io.sleep(proof5Limits.round_s * 1000, abort.signal);
    }
    throw new Error(live() ? message : 'Interrupted.');
  };

  // Fault groups: each is one `lab fault-group` child, confirmed active when
  // its actor logs `ready` for the group ID, and ended by `lab fault-heal`.
  const startGroup = async key => {
    const { from, to, seconds: length } = plan.groups[key];
    const dir = join(output, key);
    const args = ['fault-group', from, to.join(','), 'raft-requests-one-way', plan.receiptPath, dir, String(length)];
    const record = { key, command: ['tools/lab/lab', ...args], from, to, seconds: length,
      mac_spawned_ns: String(io.hrtime()), utc_spawned: io.utc() };
    evidence.groups[key] = record;
    const handle = io.lab(args, dir);
    const done = handle.done.then(result => result, error => ({ code: null, error: error.message })).then(result => {
      Object.assign(record, { exit_code: result.code, ...(result.signal && { signal: result.signal }),
        ...(result.error && { error: result.error }), mac_exited_ns: String(io.hrtime()), utc_exited: io.utc() });
      return result;
    });
    children.push({ key, record, done, terminate: handle.terminate });
    const end = io.hrtime() + seconds(proof5Limits.ready_s);
    while (io.hrtime() < end) {
      const log = parseRunLog(io.readText(join(dir, 'run.log')));
      if (cutIdPattern.test(log.id ?? '')) record.id = log.id;
      if (Object.hasOwn(record, 'mac_exited_ns')) throw new Error(`Fault group ${key} ended before it was confirmed.`);
      if (record.id && new RegExp(` id=${record.id} ready$`, 'm').test(io.readText(join(dir, from + '.log')))) {
        record.mac_confirmed_ns = String(io.hrtime());
        return record;
      }
      if (!live()) break;
      await io.sleep(250, abort.signal);
    }
    throw new Error(live() ? `Fault group ${key} was not confirmed active.` : 'Interrupted.');
  };
  // A settled child must not keep the process alive for the timeout.
  const within = async (done, ms) => {
    const settled = new AbortController();
    try {
      return await Promise.race([done,
        io.sleep(ms, settled.signal).then(() => ({ code: null, error: 'timed out' }))]);
    } finally { settled.abort(); }
  };
  // Ends one group and waits for lab to confirm its cleanup.
  const healGroup = async key => {
    const record = evidence.groups[key];
    const child = children.find(entry => entry.key === key);
    if (!record || !child) return true;
    // A group confirmed late still names its ID in run.log.
    record.id ??= parseRunLog(io.readText(join(output, key, 'run.log'))).id;
    if (record.id && !cutIdPattern.test(record.id)) delete record.id;
    if (!Object.hasOwn(record, 'mac_exited_ns') && record.id && !record.mac_heal_requested_ns) {
      record.mac_heal_requested_ns = String(io.hrtime());
      const heal = io.lab(['fault-heal', record.id], join(output, key + '.heal'));
      const result = await within(heal.done.catch(error => ({ code: null, error: error.message })),
        proof5Limits.heal_wait_s * 1000);
      record.heal = { exit_code: result.code, ...(result.error && { error: result.error }), mac_ns: String(io.hrtime()) };
    }
    await within(child.done, proof5Limits.child_margin_s * 1000);
    record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
    return record.exit_code === 0 && record.run_log.status === '0';
  };
  const release = async (...keys) => {
    const healed = await Promise.all(keys.map(healGroup));
    requireProof5(healed.every(Boolean), `Unable to confirm healing for ${keys.join(', ')}.`);
  };
  const statusOf = (round, slot) => round.status[slot.guest];
  // Even an isolated leader sends heartbeats. Cut its requests to the
  // intended successor until that voter reports its own higher-term
  // ReadIndex. This only triggers healing: it never proves the transition.
  // Lift the deposition so the old leader can forward Barrier again.
  const elect = async (key, slot, after, phase) => {
    const group = await startGroup(key);
    const deadline = electionDeadline(group);
    const remaining = () => Math.max(0, Math.floor(Number(deadline - io.hrtime()) / 1e6));
    const message = `The voters did not agree on ${slot.guest} as leader.`;
    const provisional = await waitFor(round => {
      const self = statusOf(round, slot);
      return proof5StatusFresh(self) && self.leader?.nodeId === slot.node_id &&
        self.leader.status === 'known' && self.leader.term > after && round;
    }, remaining(), message, phase + ': successor barrier');
    const term = statusOf(provisional, slot).leader.term;
    group.successor_barrier = { round: provisional.index, guest: slot.guest, term };
    await release(key);
    return waitFor(round => ledBy(round, slot, term) && BigInt(round.mac_received_ns) <= deadline && round,
      remaining(), message, phase + ': election');
  };
  const write = async (phase, leader) => {
    const id = io.uuid();
    const result = await timed(() => io.guest(actor, 'write', id));
    const entry = { phase, id, expected_leader: leader.guest, mac_sent_ns: result.mac_sent_ns,
      mac_received_ns: result.mac_received_ns, ...(result.error ? { error: result.error } : { status: result.value.status,
        ...(result.value.leader && { leader: result.value.leader }),
        ...(result.value.uncertain_response && { uncertain_response: true }) }) };
    evidence.writes.push(entry);
    requireProof5(entry.status === 'created', `The ${phase} write through ${actor.guest} was not confirmed created.`);
    return entry;
  };
  const caughtUp = (leader, term, followers, reference, message, why, extra) =>
    waitFor(progressCheck(evidence.rounds, leader, term, followers, reference, extra),
      proof5Limits.catchup_s * 1000, message, why);
  const awaitEvent = async (slot, predicate, message, why) => {
    const end = io.hrtime() + seconds(proof5Limits.evidence_s);
    while (live() && io.hrtime() < end) {
      const events = await timed(() => io.guest(slot, 'raft-events', since[slot.guest]));
      if (!events.error && Array.isArray(events.value?.events) && events.value.events.some(predicate)) return true;
      await io.sleep(proof5Limits.round_s * 1000, abort.signal);
    }
    evidence.errors.push(`${why}: ${live() ? message : 'Interrupted.'}`);
    return false;
  };
  // Gives a new leader the chance to renew the workload before the next
  // cut: a grant it decided at its own term for the current execution.
  const awaitRenewal = async (phase, leader, term, limitNs = null) => {
    const ends = [io.hrtime() + seconds(proof5Limits.renew_s), ...(limitNs === null ? [] : [limitNs])];
    const end = min(ends);
    const record = { leader: leader.guest, term, mac_started_ns: String(io.hrtime()), mac_limit_ns: String(end) };
    evidence.renewals[phase] = record;
    while (live() && io.hrtime() < end) {
      const found = await timed(() => io.deploy(leader, 'proof4-receipts', workload, since[leader.guest]));
      if (!found.error && Array.isArray(found.value)) {
        noteExecutions(found.value, found.mac_received_ns);
        const current = executionOrder().at(-1);
        const grant = found.value.find(row => row.executionId === current &&
          renewalBy(row, workload, leader, term, evidence.executions, hosts));
        if (grant) {
          Object.assign(record, { execution: grant.executionId, host_node_id: grant.sender.nodeId,
            received: grant.received, mac_received_ns: found.mac_received_ns });
          return true;
        }
      }
      await io.sleep(proof5Limits.round_s * 1000, abort.signal);
    }
    record.error = live() ? 'no renewal grant at this term for the current execution' : 'Interrupted.';
    evidence.errors.push(`${phase}: ${leader.guest} decided no renewal grant at term ${term} for the current execution in time.`);
    return false;
  };

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  try {
    // Owned, active deployment that matches the receipt, with c1 leading.
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => requireProof5(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    const units = await Promise.all(guests.map(slot => io.deploy(slot, 'host-loss-units')));
    guests.forEach((slot, i) => {
      requireProof5(units[i].boot_id === slot.boot_id && units[i].core?.active === 'active' &&
        invocation.test(units[i].core.invocation ?? '') && units[i].core.freezer === 'running' &&
        (slot.role !== 'host' || (units[i].supervisor?.active === 'active' && invocation.test(units[i].supervisor.invocation ?? ''))) &&
        ns.test(units[i].realtime_ns ?? ''), `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.identities.before[slot.guest] = { boot_id: units[i].boot_id, realtime_ns: units[i].realtime_ns,
        core: units[i].core, supervisor: units[i].supervisor };
      since[slot.guest] = sinceOf(units[i].realtime_ns);
    });
    // Every voter reports fresh, with failover eligible: the planned
    // measured-lab profile applied and the lab and failover options on.
    const asked = String(io.hrtime());
    const states = await Promise.all(voters.map(async slot =>
      proof5StatusRecord(await io.guest(slot, 'status'), String(io.hrtime()))));
    const records = Object.fromEntries(voters.map((slot, i) => [slot.guest, states[i]]));
    // Kept raw: the verdict takes the split's starting term from these reads.
    evidence.preflight = { mac_sent_ns: asked, mac_received_ns: String(io.hrtime()), status: records };
    voters.forEach(slot => {
      evidence.applied_profiles[slot.guest] = records[slot.guest].loss_timing;
      requireProof5(records[slot.guest].boot_id === slot.boot_id && proof5StatusFresh(records[slot.guest]) &&
        Number.isSafeInteger(records[slot.guest].last_applied), `${slot.guest} gave no fresh status with an applied index.`);
      requireProof5(eligible(records[slot.guest], plan),
        `${slot.guest}: the applied loss profile or failover settings differ from the plan.`);
    });
    const leader = leaderOf(records, voters);
    requireProof5(leader, 'The four voters do not agree on one known leader.');
    requireProof5(leader.nodeId === actor.node_id,
      `${actor.guest} must lead before the split: the operator session that makes fresh writes is there.`);
    evidence.leaders.push({ nodeId: leader.nodeId, term: leader.term, guest: actor.guest,
      first_observed_mac_ns: String(io.hrtime()), round: null });
    const rows = await io.deploy(actor, 'proof4-receipts', workload, since[actor.guest]);
    const grant = rows.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      hosts.some(host => host.node_id === row.sender?.nodeId && host.boot_id === row.hostBootId) && uuid.test(row.executionId ?? ''));
    requireProof5(grant, 'The leader has no renewal grant for this workload from either host.');
    requireProof5(!rows.some(row => row.executionId !== grant.executionId && row.outcome === 'granted'),
      'Another execution of this workload holds a recent grant.');
    requireProof5(plan.profile.executions.includes(grant.executionId),
      'The loss timing profile has no bounds for the running execution.');
    const host = hosts.find(slot => slot.node_id === grant.sender.nodeId);
    const other = hosts.find(slot => slot !== host);
    evidence.original = { execution: grant.executionId, host: host.guest };
    const supervisor = await io.deploy(host, 'proof4-supervisor', grant.executionId, since[host.guest]);
    requireProof5(supervisor.some(row => row.boot === host.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !supervisor.some(row => row.stopped_ns) &&
      (await io.deploy(host, 'proof4-scope', grant.executionId)).populated === true &&
      (await io.deploy(other, 'proof4-scope', grant.executionId)).populated === false,
    'The protected execution has no live supervisor deadline and populated scope on one host alone.');
    noteExecutions([grant], String(io.hrtime()));
    // Voters date Raft events and receipts; hosts date supervisor stops.
    for (const slot of [actor, target, interim, quiet, ...hosts]) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    interrupted();

    phase = 'split';
    evidence.started_utc = io.utc();
    const t0 = leader.term;
    const split = await startGroup('split');
    // In-split waits leave time to heal the split before its guest deadline.
    const splitLimit = BigInt(split.mac_spawned_ns) + seconds(split.seconds - proof5Limits.renew_margin_s);
    await io.sleep(proof5Limits.settle_s * 1000, abort.signal);
    interrupted();
    const before = await observe('split: before write');
    requireProof5(ledBy(before, actor, t0), `${actor.guest} stopped leading before the fresh write.`);
    const pre = Object.fromEntries(voters.map(slot => [slot.guest, proof5AppliedAfter(statusOf(before, slot))]));
    requireProof5(voters.every(slot => pre[slot.guest] !== null), 'A voter gave no fresh applied index before the fresh write.');
    const first = await write('split', actor);
    // Sampled after the write returned: later reports postdate the write.
    const written = await observe('split: after write');
    const progress = await caughtUp(actor, before.leader.term, [interim, quiet], written,
      `The fresh write did not reach ${interim.guest} and ${quiet.guest} while ${target.guest} lagged.`, 'split: progress',
      (round, lead) => {
        const lagging = appliedSince(evidence.rounds, round, target, written);
        return lead > pre[actor.guest] && lagging !== null && lagging < lead;
      });
    progress.before = pre;
    progress.target_applied = appliedSince(evidence.rounds, evidence.rounds[progress.round], target, written);
    evidence.phases.split = { cut: split.id, write: first.id, progress };
    await awaitEvent(actor, event => event.message === proof5Messages.dropped && event.cut === split.id &&
      event.peer === target.node_id && event.frame_type === 'Append', 'No dropped Append was logged.', 'split');

    // Lose the leader: quiet every voter but the interim one, then depose
    // the actor, so only the interim voter can win the election.
    phase = 'lose';
    await Promise.all([startGroup('quiet'), startGroup('hold-target')]);
    const lost = await elect('depose-actor', interim, t0, 'lose');
    const t1 = lost.leader.term;
    const caught = await caughtUp(interim, t1, [target], lost, `${target.guest} did not catch up from ${interim.guest}.`,
      'lose: catch-up');
    evidence.phases.lose = { leader: lost.leader, round: lost.index, interim_applied: caught.leader_applied,
      caught_up_round: caught.round, applied: caught.applied };
    await awaitRenewal('lose', interim, t1, splitLimit);

    // Reverse exchange: release the target, depose the interim leader. The
    // target leads while the split still suppresses the actor's requests.
    phase = 'reverse';
    await release('hold-target', 'quiet');
    await Promise.all([startGroup('reverse-quiet'), startGroup('reverse-actor')]);
    const reversed = await elect('depose-interim', target, t1, 'reverse');
    const t2 = reversed.leader.term;
    const accepted = await caughtUp(target, t2, [actor], reversed, `${actor.guest} did not apply the entries of ${target.guest}.`,
      'reverse: accepted');
    evidence.phases.reverse = { leader: reversed.leader, round: reversed.index, target_applied: accepted.leader_applied,
      actor_accepted_round: accepted.round, actor_applied: accepted.applied[actor.guest] };
    await awaitEvent(target, event => event.message === proof5Messages.suffix && event.peer === actor.node_id,
      'No AppendEntries suffix reply from the actor was logged.', 'reverse');
    await awaitRenewal('reverse', target, t2, splitLimit);

    // All four must confirm the same reverse term before steering again.
    phase = 'confirm';
    await release('split', 'reverse-actor');
    const healedReference = await observe('confirm: split healed');
    const confirmed = await waitFor(round => ledBy(round, target, t2) &&
      voters.every(slot => appliedSince(evidence.rounds, round, slot, healedReference) !== null) && round,
      proof5Limits.elect_s * 1000, 'The four voters did not confirm the reverse term after healing.', 'confirm: reverse');
    evidence.phases.reverse.healed_round = healedReference.index;
    evidence.phases.reverse.confirmed_round = confirmed.index;

    phase = 'regain';
    await release('reverse-quiet');
    await Promise.all([startGroup('regain-quiet'), startGroup('regain-interim')]);
    const regained = await elect('depose-target', actor, t2, 'regain');
    const t3 = regained.leader.term;
    const second = await write('regain', actor);
    const rewritten = await observe('regain: after write');
    const settled = await caughtUp(actor, t3, [target], rewritten,
      `${target.guest} did not apply the write after the split healed.`, 'regain: replication');
    evidence.phases.regain = { leader: regained.leader, round: regained.index, write: second.id,
      target_caught_up_round: settled.round, actor_applied: settled.leader_applied, target_applied: settled.applied[target.guest] };
    await awaitEvent(actor, event => event.message === proof5Messages.suffix && event.peer === target.node_id,
      'No AppendEntries suffix reply from the target was logged after the split healed.', 'regain');
    await awaitRenewal('regain', actor, t3);
    phase = 'heal';
  } catch (error) {
    if (phase === 'preflight') {
      evidence.status = 'refused';
      evidence.error = error.message;
    } else {
      evidence.errors.push(`${phase}: ${error.message}`);
    }
  }

  try {
    // Heal every group still applied, the split first.
    const order = ['split', ...Object.keys(plan.groups).filter(key => key !== 'split').reverse()];
    for (const key of order) {
      if (evidence.groups[key] && !evidence.groups[key].run_log) await healGroup(key);
    }
    if (evidence.status !== 'refused' && !evidence.interrupted) {
      phase = 'collect';
      const collect = async fn => {
        const result = await timed(fn);
        return result.error ? { error: result.error } : result.value;
      };
      await observe('final');
      for (const slot of guests) {
        const unit = await collect(() => io.deploy(slot, 'host-loss-units'));
        evidence.identities.after[slot.guest] = unit.error ? unit : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
      }
      for (const slot of voters) {
        evidence.receipts[slot.guest] = await collect(() => io.deploy(slot, 'proof4-receipts', workload, since[slot.guest]));
        if (Array.isArray(evidence.receipts[slot.guest])) noteExecutions(evidence.receipts[slot.guest], String(io.hrtime()));
      }
      for (const host of hosts) {
        evidence.supervisor[host.guest] = {};
        for (const execution of Object.keys(evidence.executions)) {
          evidence.supervisor[host.guest][execution] = await collect(() =>
            io.deploy(host, 'proof4-supervisor', execution, since[host.guest]));
        }
      }
      // Sample every execution once more after the receipts named them all.
      await observe('final executions');
      for (const slot of voters) evidence.raft_events[slot.guest] = await collect(() => io.guest(slot, 'raft-events', since[slot.guest]));
      // Second anchors after the journal reads, so each event lies inside.
      for (const slot of guests) {
        if (!evidence.clocks[slot.guest]?.before) continue;
        try { evidence.clocks[slot.guest].after = await calibrate(slot); }
        catch (error) { evidence.clocks[slot.guest].error = error.message; }
      }
    }
  } finally {
    // Any group lab has not finished: ask it to stop, then wait once more.
    const pending = children.filter(child => !Object.hasOwn(child.record, 'mac_exited_ns'));
    if (pending.length) {
      await within(Promise.all(pending.map(child => child.done)), proof5Limits.child_margin_s * 1000);
      for (const child of pending) {
        if (!Object.hasOwn(child.record, 'mac_exited_ns')) { child.record.terminated = true; child.terminate?.(); }
      }
      await within(Promise.all(pending.map(child => child.done)), proof5Limits.child_margin_s * 1000);
    }
    for (const [key, record] of Object.entries(evidence.groups)) {
      record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (evidence.status !== 'refused') {
      evidence.result = assessProof5(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    const unconfirmed = Object.values(evidence.groups).filter(record => !Object.hasOwn(record, 'mac_exited_ns') ||
      (record.run_log.started && record.run_log.cleanup_status !== '0'));
    evidence.cleanup = !Object.keys(evidence.groups).length ? 'none' : unconfirmed.length ? 'unconfirmed' : 'confirmed';
    evidence.finished_utc = io.utc();
    io.write(join(output, 'proof5.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

// Guest clocks mapped onto the Mac's monotonic timeline: voter journal
// times (monotonic) and receipt times (boottime), and host supervisor times
// (boottime).
function mappings(plan, evidence, missing) {
  const clocks = {};
  for (const slot of plan.guests) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      requireProof5(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  const map = (slot, boot, value, clock) => {
    try { return clocks[slot.guest]?.map(boot, value, clock) ?? null; }
    catch { return null; }
  };
  return {
    journal: (slot, boot, monotonicUs) => (ns.test(monotonicUs ?? '') ? map(slot, boot, String(BigInt(monotonicUs) * 1000n), 'monotonic_ns') : null),
    boottime: (slot, boot, bootNs) => (ns.test(bootNs ?? '') ? map(slot, boot, bootNs, 'boottime_ns') : null),
  };
}

// The interval in which a group's markers certainly existed: from its
// confirmed readiness to the earliest of the heal request, lab's exit and
// the guest deadline counted from spawn.
function window(record) {
  if (!record?.mac_confirmed_ns || !record.id) return null;
  const ends = [big(record.mac_heal_requested_ns), big(record.mac_exited_ns),
    BigInt(record.mac_spawned_ns) + seconds(record.seconds)].filter(value => value !== null);
  return { from: BigInt(record.mac_confirmed_ns), to: min(ends) };
}

const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;

const sentAfter = (round, ns) => ns !== null && big(round?.mac_sent_ns) !== null && BigInt(round.mac_sent_ns) >= ns;
const receivedBy = (round, ns) => ns !== null && big(round?.mac_received_ns) !== null && BigInt(round.mac_received_ns) <= ns;
// A poll with its Mac timestamps in order and each of these voters' reads
// received inside them.
function timedPoll(round, slots) {
  const sent = big(round?.mac_sent_ns);
  const received = big(round?.mac_received_ns);
  return sent !== null && received !== null && slots.every(slot => {
    const read = big(round.status?.[slot.guest]?.mac_received_ns);
    return read !== null && sent <= read && read <= received;
  });
}
// The split's starting term: all four voters' own preflight reads, received
// before the split was spawned, each fresh, on this boot and naming the
// actor. No voter may sit out here.
function preflightTerm(plan, preflight, split) {
  const { voters, actor } = plan;
  const spawned = big(split?.mac_spawned_ns);
  const confirmed = big(split?.mac_confirmed_ns);
  if (spawned === null || confirmed === null || spawned > confirmed ||
      !timedPoll(preflight, voters) || !receivedBy(preflight, spawned)) return null;
  const leader = leaderOf(preflight.status, voters);
  return leader?.nodeId === actor.node_id && Number.isSafeInteger(leader.term) &&
    voters.every(slot => preflight.status[slot.guest].boot_id === slot.boot_id) ? leader.term : null;
}
// The first truthy result of `check`, over rounds in order.
function firstOf(rounds, check) {
  for (const round of rounds) {
    const result = check(round);
    if (result) return result;
  }
  return null;
}

// Rederives every phase from the voters' status reads in each round and the
// group and write timestamps. The leaders, witnesses, successor barriers and
// phase summaries the runner recorded are never evidence. A round's `why`
// only names the poll it was; timestamps must place it where that poll ran.
function derivePhases(plan, evidence, cut) {
  const { voters, actor, target, interim, quiet } = plan;
  const groups = evidence.groups ?? {};
  const rounds = (evidence.rounds ?? []).map((round, index) => {
    const held = cut && sentAfter(round, cut.from) && receivedBy(round, cut.to);
    const blocked = held ? blockedIn(plan, String(round.why).split(':')[0]) : null;
    return { ...round, index, ...agreement(round.status ?? {}, voters, blocked) };
  });
  const polls = why => rounds.filter(round => round.why === why);
  const write = phase => (evidence.writes ?? []).find(entry => entry.phase === phase && entry.status === 'created');
  const leaders = [];
  for (const { leader, status, index } of rounds) {
    const last = leaders.at(-1);
    if (!leader || (last?.nodeId === leader.nodeId && last.term === leader.term)) continue;
    // Known once the last voter's read arrived.
    const read = voters.map(slot => big(status?.[slot.guest]?.mac_received_ns)).filter(value => value !== null);
    leaders.push({ nodeId: leader.nodeId, term: leader.term, round: index,
      guest: voters.find(slot => slot.node_id === leader.nodeId)?.guest ?? null,
      first_observed_mac_ns: read.length ? String(read.reduce((a, b) => (a > b ? a : b))) : null });
  }

  // The successor's own quorum read at a higher term comes first, while its
  // deposition group still holds. The agreeing poll starts only after that
  // group was healed and finished, agrees on the successor at exactly that
  // term, and completes inside the election's budget.
  const election = (key, slot, phase, after) => {
    const group = groups[key];
    if (after === null || group?.exit_code !== 0) return null;
    const [spawned, confirmed, requested, healed, exited] = [group.mac_spawned_ns, group.mac_confirmed_ns,
      group.mac_heal_requested_ns, group.heal?.mac_ns, group.mac_exited_ns].map(big);
    if ([spawned, confirmed, requested, healed, exited].includes(null) || spawned > confirmed ||
        requested > healed || requested > exited) return null;
    const barrier = polls(phase + ': successor barrier').find(round => {
      const self = round.status?.[slot.guest];
      return proof5StatusFresh(self) && self.leader?.status === 'known' && self.leader.nodeId === slot.node_id &&
        self.leader.term > after;
    });
    if (!barrier || !timedPoll(barrier, [slot]) || !sentAfter(barrier, confirmed) ||
        !receivedBy(barrier, requested)) return null;
    const term = barrier.status[slot.guest].leader.term;
    const agreed = polls(phase + ': election').find(round => ledBy(round, slot, term));
    return agreed && timedPoll(agreed, voters) && sentAfter(agreed, healed) && sentAfter(agreed, exited) &&
      receivedBy(agreed, electionDeadline(group)) ? { barrier, agreed, term } : null;
  };

  const t0 = preflightTerm(plan, evidence.preflight, groups.split);
  const before = polls('split: before write')[0];
  const written = polls('split: after write')[0];
  let progress = null;
  if (t0 !== null && written && sentAfter(before, big(groups.split.mac_confirmed_ns)) && ledBy(before, actor, t0) &&
      receivedBy(before, big(write('split')?.mac_sent_ns)) &&
      sentAfter(written, big(write('split')?.mac_received_ns))) {
    const pre = Object.fromEntries(voters.map(slot => [slot.guest, proof5AppliedAfter(before.status?.[slot.guest])]));
    if (voters.every(slot => pre[slot.guest] !== null)) {
      progress = firstOf(polls('split: progress'), progressCheck(rounds, actor, t0, [interim, quiet], written, (round, lead) => {
        const lagging = appliedSince(rounds, round, target, written);
        return lead > pre[actor.guest] && lagging !== null && lagging < lead;
      }));
    }
  }

  const lose = election('depose-actor', interim, 'lose', t0);
  const caught = lose && firstOf(polls('lose: catch-up'), progressCheck(rounds, interim, lose.term, [target], lose.agreed));
  const reverse = election('depose-interim', target, 'reverse', lose?.term ?? null);
  const accepted = reverse &&
    firstOf(polls('reverse: accepted'), progressCheck(rounds, target, reverse.term, [actor], reverse.agreed));

  // All four agree on the reverse term, each with progress read after the
  // split healed, before any regain group starts.
  const healed = polls('confirm: split healed')[0];
  const regainStarts = ['regain-quiet', 'regain-interim', 'depose-target'].map(key => big(groups[key]?.mac_spawned_ns));
  let confirmed = null;
  if (reverse && healed && sentAfter(healed, big(groups.split?.mac_exited_ns)) && regainStarts.every(start => start !== null)) {
    const agreed = polls('confirm: reverse').find(round => ledBy(round, target, reverse.term) &&
      voters.every(slot => appliedSince(rounds, round, slot, healed) !== null));
    if (receivedBy(agreed, min(regainStarts))) confirmed = agreed;
  }

  const regain = election('depose-target', actor, 'regain', reverse?.term ?? null);
  const rewritten = regain && polls('regain: after write')
    .find(round => round.index > regain.agreed.index && sentAfter(round, big(write('regain')?.mac_received_ns)));
  const replicated = rewritten &&
    firstOf(polls('regain: replication'), progressCheck(rounds, actor, regain.term, [target], rewritten));

  return { t0, leaders, progress, lose, caught, reverse, accepted, confirmed, regain, replicated };
}

// Definite failures first; any missing or unproven evidence makes the run
// inconclusive. A pass needs every check. Times are Mac monotonic ns.
export function assessProof5(plan, evidence) {
  const { voters, guests, hosts, actor, target, interim } = plan;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const clock = mappings(plan, evidence, missing);
  const map = clock.journal;
  const groups = evidence.groups ?? {};
  const phases = evidence.phases ?? {};
  const before = evidence.identities?.before ?? {};
  const after = evidence.identities?.after ?? {};
  const rounds = evidence.rounds ?? [];
  const split = groups.split;
  const cut = window(split);

  // The split ran as requested, with the exact frame lists.
  if (!cut) missing.push('The split was not confirmed active.');
  else {
    const log = split.run_log ?? {};
    if (log.mode !== 'raft-requests-one-way' || log.from !== actor.guest || log.to !== target.guest) {
      missing.push('The split run log does not name the requested one-way Raft cut.');
    }
    for (const [key, value] of Object.entries(proof5Frames)) {
      if (log[key] !== value) missing.push(`The split run log lacks the exact ${key} list.`);
    }
  }
  for (const [key, record] of Object.entries(groups)) {
    if (record.run_log?.started && record.run_log.cleanup_status !== '0') missing.push(`Fault group ${key} did not confirm its cleanup.`);
  }

  // Raft events from each voter's journal on this boot.
  const events = {};
  for (const slot of voters) {
    const read = evidence.raft_events?.[slot.guest];
    if (!Array.isArray(read?.events) || read.boot !== slot.boot_id) {
      missing.push(`${slot.guest}: no Raft fault events from this boot.`);
      events[slot.guest] = [];
      continue;
    }
    if (read.truncated) missing.push(`${slot.guest}: the Raft fault event history is truncated.`);
    events[slot.guest] = read.events.map(event => ({ ...event, at: map(slot, read.boot, event.monotonic_us) }));
  }
  const inside = (at, from, to) => at && BigInt(at.earliest_ns) >= from && BigInt(at.latest_ns) <= to;
  const count = list => list.reduce((acc, event) => {
    const key = `${event.frame_class ?? 'request'}:${event.frame_type}`;
    acc[key] = (acc[key] ?? 0) + 1;
    return acc;
  }, {});
  const unmapped = list => list.filter(event => !event.at).length;
  const guestOf = id => voters.find(slot => slot.node_id === id)?.guest ?? id;
  const requestTypes = new Set(proof5Frames.actor_to_peer_suppressed_requests.split(','));

  // Phase 1: the actor leads, writes, and drops its Append to the target.
  const writes = evidence.writes ?? [];
  const first = writes.find(entry => entry.phase === 'split');
  const dropped = (events[actor.guest] ?? []).filter(event => event.message === proof5Messages.dropped &&
    event.local === actor.node_id && event.peer === target.node_id && event.cut === split?.id);
  const droppedAppend = cut && first?.status === 'created'
    ? dropped.filter(event => event.frame_type === 'Append' && inside(event.at, BigInt(first.mac_sent_ns), cut.to)) : [];
  // The hook drops requests only and logs every reply and keepalive it lets
  // through under a cut; a request logged as permitted is a broken cut.
  for (const slot of voters) {
    for (const event of events[slot.guest] ?? []) {
      if (event.message === proof5Messages.permitted && event.frame_class === 'request') {
        failures.push(`${slot.guest} sent a ${event.frame_type} request to ${guestOf(event.peer)} under cut ${event.cut}.`);
      }
    }
  }
  const unlisted = [...new Set(dropped.map(event => event.frame_type).filter(type => !requestTypes.has(type)))];
  if (unlisted.length) notes.push(`${actor.guest} also dropped ${unlisted.join(', ')}, which the run.log request list does not name.`);
  const wrongWay = (events[target.guest] ?? []).filter(event => event.message === proof5Messages.dropped &&
    event.peer === actor.node_id && event.cut === split?.id);
  if (wrongWay.length) failures.push(`${target.guest} dropped ${wrongWay.length} requests to ${actor.guest} under the split: the cut ran in the wrong direction.`);
  const derived = derivePhases(plan, evidence, cut);
  if (derived.t0 === null) {
    missing.push(`Phase split: the preflight status reads do not show all four voters fresh under ${actor.guest} at one term before the split.`);
  }
  if (!phases.split) missing.push('Phase split: the fresh write and its progress were not recorded.');
  else if (!derived.progress) missing.push(`Phase split: the status reads do not show the fresh write's progress under ${actor.guest}.`);
  if (!first || first.status !== 'created') missing.push(`No fresh write through ${actor.guest} was confirmed while it led.`);
  if (cut && first?.status === 'created' && !droppedAppend.length) {
    missing.push(`${actor.guest} logged no dropped Append to ${target.guest} after the fresh write while the split was active.`);
  }

  // Phase 2: the actor loses the lead to the interim voter, which brings the
  // target up to date.
  if (!phases.lose || !derived.lose) missing.push(`Phase lose: no agreed transition from ${actor.guest} to ${interim.guest} was observed.`);
  if (derived.lose && !derived.caught) missing.push(`Phase lose: the status reads do not show ${target.guest} catching up from ${interim.guest}.`);

  // Phase 3: the target leads while the split holds and the actor accepts
  // its entries. Only a leader sends AppendEntries.
  const reverse = derived.reverse;
  const suffix = cut ? (events[target.guest] ?? []).filter(event => event.message === proof5Messages.suffix &&
    event.local === target.node_id && event.peer === actor.node_id && inside(event.at, cut.from, cut.to)) : [];
  const permitted = cut ? (events[actor.guest] ?? []).filter(event => event.message === proof5Messages.permitted &&
    event.local === actor.node_id && event.peer === target.node_id && event.cut === split.id && inside(event.at, cut.from, cut.to)) : [];
  if (!phases.reverse || !reverse) {
    missing.push(`Phase reverse: no agreed transition to ${target.guest} with ${actor.guest} running was observed.`);
  }
  if (reverse) {
    const applied = derived.accepted && rounds[derived.accepted.round];
    if (!applied || !cut || !receivedBy(applied, cut.to - 1n)) {
      missing.push(`${actor.guest} is not shown applying the entries of ${target.guest} while the split held.`);
    }
    if (cut && !receivedBy(reverse.agreed, cut.to - 1n)) {
      missing.push(`${target.guest} was observed leading only after the split ended.`);
    }
  }
  if (cut && !suffix.length) {
    missing.push(`${target.guest} logged no accepted AppendEntries suffix reply from ${actor.guest} inside the split; a ping or TCP handshake is not reverse Raft delivery.`);
  }
  if (cut && !permitted.some(event => event.frame_class === 'response' && event.frame_type === 'Append')) {
    missing.push(`${actor.guest} logged no permitted Append response to ${target.guest} inside the split.`);
  }
  notes.push(`No operator write was made under ${target.guest}: the operator session is on ${actor.guest}, whose API refuses writes ` +
    'when it does not lead and whose forwarded Propose would be suppressed by the split. The entries it accepted are the new leader\'s own.');

  // Phase 4: the split heals and the actor regains the lead and replicates
  // to the target again.
  const second = writes.find(entry => entry.phase === 'regain');
  const healedAt = big(split?.mac_exited_ns);
  if (!phases.reverse?.confirmed_round || !derived.confirmed) {
    missing.push('All four voters must confirm the reverse term between healing the split and starting any regain group.');
  }
  const resumed = healedAt !== null ? (events[actor.guest] ?? []).filter(event => event.message === proof5Messages.suffix &&
    event.local === actor.node_id && event.peer === target.node_id && event.at && BigInt(event.at.earliest_ns) > healedAt) : [];
  if (!phases.regain || !derived.regain) {
    missing.push(`Phase regain: no agreed transition back to ${actor.guest} after the split healed was observed.`);
  }
  if (derived.regain && !derived.replicated) {
    missing.push(`Phase regain: the status reads do not show ${target.guest} applying the write after the split healed.`);
  }
  if (split?.run_log?.status !== '0' || !split?.heal || split.heal.exit_code !== 0) missing.push('The split was not healed by its ID.');
  if (!second || second.status !== 'created') missing.push(`No fresh write through ${actor.guest} was confirmed after it regained the lead.`);
  if (healedAt !== null && !resumed.length) missing.push(`${actor.guest} logged no accepted AppendEntries suffix reply from ${target.guest} after the split healed.`);

  // Leaders in turn: actor, interim, target, actor, with rising terms.
  const { leaders } = derived;
  const sequence = [actor, interim, target, actor].map(slot => slot.node_id);
  let at = 0;
  for (const entry of leaders) if (at < sequence.length && entry.nodeId === sequence[at]) at++;
  if (at < sequence.length) missing.push('The leader sequence actor, interim, target, actor was not fully observed.');
  for (let i = 1; i < leaders.length; i++) {
    if (leaders[i].term < leaders[i - 1].term) failures.push(`The agreed leader term went backwards in round ${leaders[i].round}.`);
  }
  const extra = leaders.filter(entry => !sequence.includes(entry.nodeId));
  if (extra.length) notes.push(`Unsteered leaders observed: ${extra.map(entry => `${entry.guest ?? entry.nodeId}@${entry.term}`).join(', ')}.`);

  // Identities: no reboot or restart anywhere, so the actor kept running.
  for (const slot of guests) {
    const was = before[slot.guest];
    const now = after[slot.guest];
    if (!was || !now || now.error) { missing.push(`${slot.guest}: no unit identity after the run.`); continue; }
    if (was.boot_id !== slot.boot_id || now.boot_id !== slot.boot_id) missing.push(`${slot.guest}: guest boot changed.`);
    if (!sameUnit(was.core, now.core)) missing.push(`${slot.guest}: daemon restarted.`);
    if (slot.role === 'host' && !sameUnit(was.supervisor, now.supervisor)) missing.push(`${slot.guest}: supervisor restarted.`);
  }
  for (const round of rounds) {
    for (const [guest, state] of Object.entries(round.status ?? {})) {
      const slot = guests.find(other => other.guest === guest);
      if (!state.error && state.boot_id !== slot?.boot_id) missing.push(`Round ${round.index}: ${guest} boot changed.`);
    }
  }

  // Failover eligibility: every voter reported the planned measured-lab
  // profile, mesh drain included, with lab loss timing, ordinary renewal and
  // protected host failover, before the split and in every round.
  for (const slot of voters) {
    if (!matchesProfile(evidence.applied_profiles?.[slot.guest], plan.profile.applied)) {
      missing.push(`${slot.guest}: applied timing profile unconfirmed before the split.`);
    }
    const unshown = rounds.filter(round => !eligible(round.status?.[slot.guest], plan)).map(round => round.index);
    if (unshown.length) {
      missing.push(`${slot.guest}: applied timing profile or failover settings unconfirmed in round ${unshown.join(', ')}.`);
    }
  }

  // The workload: complete receipts, exact supervisor records, and no host
  // keeping an execution that was replaced.
  const executions = evidence.executions ?? {};
  const originalId = evidence.original?.execution;
  for (const slot of voters) {
    if (!Array.isArray(evidence.receipts?.[slot.guest])) missing.push(`${slot.guest}: no heartbeat receipts.`);
  }
  const ids = Object.keys(executions);
  const order = ids.slice().sort((a, b) => {
    if (a === originalId) return -1;
    if (b === originalId) return 1;
    return BigInt(executions[a].first_noted_mac_ns) < BigInt(executions[b].first_noted_mac_ns) ? -1 : 1;
  });
  for (const id of ids) {
    if (!hosts.some(host => host.guest === executions[id].host)) failures.push(`Execution ${id} ran on an unexpected node ${executions[id].node_id}.`);
  }
  // Each execution that ran needs measured bounds: without them its loss
  // and replacement were not eligible.
  for (const id of order) {
    if (!plan.profile.executions.includes(id)) missing.push(`The loss timing profile has no bounds for execution ${id}.`);
  }
  for (const round of rounds) {
    for (const id of round.executions ?? []) {
      if (!plan.profile.executions.includes(id)) missing.push(`Round ${round.index}: current execution ${id} has no profile bounds.`);
    }
  }
  const replacements = order.slice(1);
  if (replacements.length > 1) failures.push(`More than one replacement execution: ${replacements.join(', ')}.`);
  for (const round of rounds) {
    const running = [...new Set(round.scopes.filter(sample => sample.populated === true).map(sample => sample.execution))];
    if (running.length > 1) failures.push(`Executions ${running.join(' and ')} were observed running together in round ${round.index}.`);
    const hostsRunning = round.scopes.filter(sample => sample.populated === true);
    for (const sample of hostsRunning) {
      if (executions[sample.execution] && sample.host !== executions[sample.execution].host) {
        failures.push(`Execution ${sample.execution} was observed on ${sample.host}, not its host.`);
      }
    }
  }
  // After a newer execution is observed running, an older one never runs again.
  for (let i = 0; i < order.length; i++) {
    for (const newer of order.slice(i + 1)) {
      const started = Object.values(executions[newer].seen_running_on ?? {}).map(BigInt);
      if (!started.length) continue;
      const from = min(started);
      const late = rounds.flatMap(round => round.scopes).find(sample => sample.execution === order[i] &&
        sample.populated === true && BigInt(sample.mac_sent_ns) >= from);
      if (late) failures.push(`Execution ${order[i]} kept running on ${late.host} after ${newer} replaced it.`);
    }
  }
  const finalRound = rounds.findLast(round => round.why === 'final executions');
  if (!finalRound) missing.push('No final sample of the workload executions.');
  else {
    for (const id of order) {
      const samples = finalRound.scopes.filter(sample => sample.execution === id);
      if (samples.length !== hosts.length || samples.some(sample => sample.error)) missing.push(`No final scope sample of execution ${id} on both hosts.`);
    }
    for (const id of order.slice(0, -1)) {
      if (finalRound.scopes.some(sample => sample.execution === id && sample.populated === true)) {
        failures.push(`Execution ${id} is still running after it was replaced.`);
      }
    }
  }
  const supervisorRows = id => {
    const host = executions[id]?.host;
    const rows = evidence.supervisor?.[host]?.[id];
    const slot = hosts.find(other => other.guest === host);
    return Array.isArray(rows) && slot ? rows.filter(row => row.execution === id && row.boot === slot.boot_id) : null;
  };
  for (const id of order) {
    const rows = supervisorRows(id);
    if (rows === null) missing.push(`No supervisor records for execution ${id} from ${executions[id].host}.`);
    else if (!rows.some(row => ns.test(row.deadline_ns ?? ''))) {
      missing.push(`The supervisor on ${executions[id].host} never applied a deadline for execution ${id}.`);
    }
  }
  for (const id of order.slice(0, -1)) {
    const rows = supervisorRows(id);
    if (rows && !rows.some(row => ns.test(row.stopped_ns ?? ''))) {
      missing.push(`The supervisor on ${executions[id].host} recorded no stop of replaced execution ${id}.`);
    }
  }

  // Every voter's receipts for this workload, with the voter's receive time
  // mapped from its boottime clock.
  const receipts = [];
  for (const slot of voters) {
    const rows = evidence.receipts?.[slot.guest];
    if (!Array.isArray(rows)) continue;
    for (const row of rows) {
      if (row.workloadId !== evidence.workload) continue;
      const at = row.received?.boot_id === slot.boot_id ? clock.boottime(slot, slot.boot_id, row.received.boot_ns) : null;
      receipts.push({ voter: slot.guest, row, at });
    }
  }

  // A replacement: the latest moment the supervisor could have marked the
  // original's scope empty must precede the earliest moment any voter could
  // have received the replacement's first authority request, which precedes
  // its launch. A missing bound leaves the order unshown.
  let separation = null;
  const replacementId = replacements.length === 1 ? replacements[0] : null;
  if (replacementId && originalId) {
    const originalHost = hosts.find(slot => slot.guest === executions[originalId]?.host);
    const replacementHost = hosts.find(slot => slot.guest === executions[replacementId]?.host);
    const stops = (supervisorRows(originalId) ?? []).filter(row => ns.test(row.stopped_ns ?? ''));
    const stopIntervals = originalHost ? stops.map(row => clock.boottime(originalHost, originalHost.boot_id, row.stopped_ns)) : [];
    let stop = null;
    if (!stops.length) missing.push(`No empty-scope mark of the original execution ${originalId} bounds the replacement order.`);
    else if (stopIntervals.some(interval => !interval)) missing.push('The original empty-scope mark lies outside its host clock calibration.');
    else {
      const latest = stopIntervals.reduce((a, b) => (BigInt(a.latest_ns) > BigInt(b.latest_ns) ? a : b));
      stop = { ...latest, source: `${originalHost.guest} supervisor confirmed the original scope empty` };
    }
    const requests = receipts.filter(({ row }) => row.executionId === replacementId);
    const initial = requests.filter(({ row }) => row.stage === 'initial_authority' && row.outcome === 'granted' &&
      row.sender?.nodeId === replacementHost?.node_id && row.hostBootId === replacementHost?.boot_id);
    let start = null;
    if (!initial.length) missing.push(`No initial authority grant for replacement execution ${replacementId}.`);
    if (!requests.length) missing.push(`No authority request of replacement execution ${replacementId} bounds the replacement order.`);
    else if (requests.some(({ at }) => !at)) missing.push('A replacement authority request lies outside the voter clock calibration.');
    else {
      start = { ...requests.map(({ at }) => at).reduce((a, b) => (BigInt(a.earliest_ns) < BigInt(b.earliest_ns) ? a : b)),
        source: 'earliest voter receipt of a replacement authority request' };
    }
    if (stop && start) {
      separation = { ...phase1Ordering(stop, start), original_empty_by: stop, replacement_request_not_before: start };
      if (separation.status !== 'pass') missing.push('The original empty-scope mark and the first replacement authority request intervals touch or overlap.');
    }
    // No second live execution: no grant to the original after the
    // replacement's first request, and the original's host sampled empty in
    // every round after the replacement was noted.
    if (start) {
      const grants = receipts.filter(({ row }) => row.executionId === originalId && row.outcome === 'granted');
      const late = grants.find(({ at }) => at && BigInt(at.earliest_ns) > BigInt(start.latest_ns));
      for (const { voter, row, at } of grants) {
        const before = evidence.clocks?.[voter]?.before;
        const received = big(row.received?.boot_ns);
        // Preflight reads include history from before the calibration.
        if (!at && before && row.received?.boot_id === before.boot && received !== null &&
            received < big(before.boottime_ns)) continue;
        if (!at || (BigInt(at.latest_ns) >= BigInt(start.earliest_ns) &&
            BigInt(at.earliest_ns) <= BigInt(start.latest_ns))) {
          missing.push(`${voter}: cannot place an original grant relative to the replacement request.`);
        }
      }
      if (late) failures.push(`${late.voter} granted the original execution ${originalId} after the replacement's first authority request.`);
    }
    const noted = big(executions[replacementId].first_noted_mac_ns);
    const later = rounds.filter(round => noted !== null && BigInt(round.mac_sent_ns) >= noted);
    const unproven = later.filter(round => !round.scopes.some(sample => sample.execution === originalId &&
      sample.host === originalHost?.guest && sample.populated === false));
    if (!later.length || unproven.length) {
      missing.push(`The original execution ${originalId} is not shown empty on ${originalHost?.guest} in every round after the replacement.`);
    }
    if (!Object.keys(executions[replacementId].seen_running_on ?? {}).length) {
      missing.push(`The replacement execution ${replacementId} was never observed running.`);
    }
  } else if (!replacements.length && originalId) {
    const running = finalRound?.scopes.some(sample => sample.execution === originalId && sample.populated === true);
    if (running) notes.push(`Execution ${originalId} kept running on ${executions[originalId].host}; nothing was replaced.`);
    else missing.push(`Execution ${originalId} stopped without a replacement: the workload did not survive the leader changes.`);
  }

  // Each new leader renewed the current execution at its own term before
  // the next cut: a live grant it decided as leader for that execution's
  // host and boot. After a replacement was noted, only it counts.
  const renewed = {};
  for (const [key, slot] of [['lose', interim], ['reverse', target], ['regain', actor]]) {
    const term = derived[key]?.term;
    if (term === undefined) continue;
    const observed = big(leaders.find(entry => entry.nodeId === slot.node_id && entry.term === term)?.first_observed_mac_ns);
    const allowed = order.filter(id => id !== originalId || !replacementId ||
      !(observed !== null && BigInt(executions[replacementId].first_noted_mac_ns) < observed));
    const rows = Array.isArray(evidence.receipts?.[slot.guest]) ? evidence.receipts[slot.guest] : [];
    const grant = rows.find(row => allowed.includes(row.executionId) &&
      renewalBy(row, evidence.workload, slot, term, executions, hosts));
    renewed[key] = grant ? { leader: slot.guest, term, execution: grant.executionId } : null;
    if (!grant) missing.push(`${slot.guest} decided no live renewal grant for the current execution at term ${term}.`);
  }

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  return {
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes,
    split: cut ? { id: split.id, from_mac_ns: String(cut.from), to_mac_ns: String(cut.to) } : null,
    leaders: leaders.map(({ guest, nodeId, term }) => ({ guest, nodeId, term })),
    suppressed: { dropped_append_after_write: droppedAppend.length, dropped_by_type: count(dropped), unmapped: unmapped(dropped) },
    reverse: { suffix_replies_in_split: suffix.length, permitted_by_type: count(permitted) },
    resumed: { suffix_replies_after_heal: resumed.length },
    workload: { original: originalId ?? null, executions: order.map(id => ({ execution: id, host: executions[id].host })),
      separation, renewed },
  };
}

async function main(argv) {
  const options = parseProof5Args(argv);
  requireProof5(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  requireProof5(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  // The lab validates the home and reports harness ownership of each slot.
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  requireProof5(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout, slots);
  // As tools/lab/lab does, Lima sees no LIMA_* or LIMACTL_* setting but the home.
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receipt = JSON.parse(read(options.receiptPath, 262144));
  const profileBytes = read(options.profilePath, 1 << 20);
  const plan = proof5Plan(receipt, { ...options, profile: JSON.parse(profileBytes), profileSha256: digest(profileBytes),
    receiptPath: realpathSync(options.receiptPath) });
  const evidence = await runProof5(plan, defaultIo(receipt), options.output);
  const { verdict, failures, missing, notes, leaders, suppressed, reverse, resumed } = evidence.result;
  console.log(JSON.stringify({ label, proof: 5, status: evidence.status, cleanup: evidence.cleanup, failures, missing, notes,
    leaders, suppressed, reverse, resumed, evidence: join(options.output, 'proof5.json') }));
  if (evidence.cleanup === 'unconfirmed') {
    console.error('lab proof5: the lab did not confirm cleanup of every fault group; check the group logs and guest timers.');
    return 1;
  }
  return proof5ExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab proof5:', error.message);
    process.exitCode = 1;
  });
}
