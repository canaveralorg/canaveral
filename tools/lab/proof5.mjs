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
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { read, transfer } from './phase1-transfer.mjs';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';

export const proof5Limits = Object.freeze({
  round_s: 2, settle_s: 4, ready_s: 60, elect_s: 60, catchup_s: 45, evidence_s: 45, heal_wait_s: 90,
  child_margin_s: 30, cut_min_s: 240, cut_max_s: 300, cut_default_s: 300, steer_s: 300,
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
const slots = ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-c3', 'cnv-lab-c4', 'cnv-lab-h1', 'cnv-lab-h2'];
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

const options = ['receipt', 'workload', 'peer', 'cut-s'];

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
  for (const name of ['receipt', 'workload']) requireProof5(flags[name], `--${name} is required.`);
  let cutS;
  if (Object.hasOwn(flags, 'cut-s')) {
    requireProof5(/^[1-9][0-9]{0,3}$/.test(flags['cut-s']), '--cut-s takes whole seconds.');
    cutS = Number(flags['cut-s']);
  }
  return { receiptPath: flags.receipt, workload: flags.workload, peer: flags.peer, cutS, output: positional[0] };
}

const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh?.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;

// The actor is c1, where the operator session lives. The peer receives no
// requests from it. The two remaining voters are the interim leader and the
// quiet voter used to steer elections.
export function proof5Plan(receipt, { workload, peer = 'cnv-lab-c2', cutS, receiptPath }) {
  requireProof5(receipt?.status === 'deployed' && receipt.voters === 4 && /^[a-f0-9]{64}$/.test(receipt.build_sha256 ?? '') &&
    /^[a-f0-9]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < 4 ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      /^192\.168\.104\.([2-9]|[1-9][0-9]|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/.test(slot.management_ipv4 ?? '') &&
      slot.mesh?.endpoint === endpoints[i] && meshRecord(slot.mesh) &&
      (i < 4 ? Number.isSafeInteger(slot.raft_port) && slot.raft_port > 0 && slot.raft_port <= 65535 : slot.raft_port === null)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed four-voter receipt with exactly cnv-lab-c1 to c4, h1 and h2.');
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
  requireProof5(hosts.every(slot => slot.placement?.roster_loaded === true), 'Both hosts must have loaded VM placement.');
  requireProof5(typeof workload === 'string' && uuid.test(workload),
    'Expected the workload reservation UUID (tools/lab/phase1-workload-id.mjs), not a VM resource UUID.');
  const actor = voters[0];
  const target = voters.find(slot => slot.guest === peer && slot !== actor);
  requireProof5(target, '--peer must be cnv-lab-c2, c3 or c4.');
  const [interim, quiet] = voters.filter(slot => slot !== actor && slot !== target);
  cutS ??= proof5Limits.cut_default_s;
  requireProof5(Number.isSafeInteger(cutS) && cutS >= proof5Limits.cut_min_s && cutS <= proof5Limits.cut_max_s,
    `--cut-s is ${proof5Limits.cut_min_s} to ${proof5Limits.cut_max_s} seconds.`);
  requireProof5(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  const group = (from, to, length) => ({ from: from.guest, to: to.map(slot => slot.guest), seconds: length });
  const steer = proof5Limits.steer_s;
  return {
    guests, voters, hosts, actor, target, interim, quiet, workload, cutS, receiptPath,
    // Applied in this order. Only one voter may send requests while a
    // transition is steered, so the expected leader is the only candidate.
    groups: {
      split: group(actor, [target], cutS),
      quiet: group(quiet, [actor, target, interim], steer),
      'hold-target': group(target, [actor, interim, quiet], steer),
      'depose-actor': group(actor, [interim, quiet], steer),
      'depose-interim': group(interim, [actor, target, quiet], steer),
      'depose-target': group(target, [actor, interim, quiet], steer),
    },
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id,
      raft_leader: receipt.raft_leader },
  };
}

const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const leaderOf = (states, voters) => {
  const seen = voters.map(slot => states[slot.guest]?.leader);
  const first = seen[0];
  return first?.status === 'known' && seen.every(leader => leader?.status === 'known' &&
    leader.nodeId === first.nodeId && leader.term === first.term) ? first : null;
};
const appliedOf = state => (Number.isSafeInteger(state?.last_applied) ? state.last_applied : null);

export function defaultIo(receipt) {
  const slow = ['proof4-receipts', 'proof4-supervisor', 'inspect'];
  return {
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [],
      slow.includes(operation) ? 30_000 : 10_000, 4 << 20),
    guest: (slot, operation, ...args) => transfer(slot.guest, 'proof5-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [],
      operation === 'write' ? 30_000 : 45_000, 16 << 20),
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
    roles: { actor: actor.guest, target: target.guest, interim: interim.guest, quiet: quiet.guest },
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    plan: plan.groups, identities: { before: {}, after: {} }, groups: {}, phases: {}, writes: [], rounds: [],
    leaders: [], executions: {}, receipts: {}, supervisor: {}, raft_events: {}, clocks: {}, errors: [],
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

  // One observation round: every voter's leader and applied index, then the
  // workload's executions on both hosts and the receipts of the agreed leader.
  const observe = async why => {
    const round = { index: evidence.rounds.length, why, utc: io.utc(), mac_sent_ns: String(io.hrtime()), status: {}, scopes: [] };
    const states = await Promise.all(voters.map(slot => timed(() => io.deploy(slot, 'status'))));
    voters.forEach((slot, i) => {
      const state = states[i];
      round.status[slot.guest] = state.error ? { error: state.error } : { boot_id: state.value.boot_id,
        service_state: state.value.service_state, leader: state.value.raftLeader ?? null,
        last_applied: state.value.lastApplied ?? null, mac_received_ns: state.mac_received_ns };
    });
    const agreed = leaderOf(round.status, voters);
    round.leader = agreed;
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
    for (const [execution, record] of Object.entries(evidence.executions)) {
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
      const result = await Promise.race([heal.done.catch(error => ({ code: null, error: error.message })),
        io.sleep(proof5Limits.heal_wait_s * 1000).then(() => ({ code: null, error: 'timed out' }))]);
      record.heal = { exit_code: result.code, ...(result.error && { error: result.error }), mac_ns: String(io.hrtime()) };
    }
    await Promise.race([child.done, io.sleep(proof5Limits.child_margin_s * 1000)]);
    record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
    return record.exit_code === 0 && record.run_log.status === '0';
  };
  const statusOf = (round, slot) => round.status[slot.guest];
  const agreedOn = (round, slot, after) => round.leader?.nodeId === slot.node_id && round.leader.term > after;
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
    // The workload: one execution renewed by the leader from one host, with
    // a live supervisor deadline and a populated scope there alone.
    const states = await Promise.all(voters.map(slot => io.deploy(slot, 'status')));
    const leader = leaderOf(Object.fromEntries(voters.map((slot, i) => [slot.guest, { leader: states[i].raftLeader }])), voters);
    requireProof5(leader, 'The four voters do not agree on one known leader.');
    requireProof5(leader.nodeId === actor.node_id,
      `${actor.guest} must lead before the split: the operator session that makes fresh writes is there.`);
    requireProof5(states.every((state, i) => state.boot_id === voters[i].boot_id && state.service_state === 'active' &&
      Number.isSafeInteger(state.lastApplied)), 'A voter reports no applied index.');
    evidence.leaders.push({ nodeId: leader.nodeId, term: leader.term, guest: actor.guest,
      first_observed_mac_ns: String(io.hrtime()), round: null });
    const rows = await io.deploy(actor, 'proof4-receipts', workload, since[actor.guest]);
    const grant = rows.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      hosts.some(host => host.node_id === row.sender?.nodeId && host.boot_id === row.hostBootId) && uuid.test(row.executionId ?? ''));
    requireProof5(grant, 'The leader has no renewal grant for this workload from either host.');
    requireProof5(!rows.some(row => row.executionId !== grant.executionId && row.outcome === 'granted'),
      'Another execution of this workload holds a recent grant.');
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
    for (const slot of [actor, target, interim, quiet]) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    interrupted();

    phase = 'split';
    evidence.started_utc = io.utc();
    const t0 = leader.term;
    const split = await startGroup('split');
    await io.sleep(proof5Limits.settle_s * 1000, abort.signal);
    interrupted();
    const before = await observe('split: before write');
    requireProof5(agreedOn(before, actor, t0 - 1), `${actor.guest} stopped leading before the fresh write.`);
    const first = await write('split', actor);
    const progress = await waitFor(round => {
      const applied = slot => appliedOf(statusOf(round, slot));
      const base = slot => appliedOf(statusOf(before, slot));
      const lead = applied(actor);
      return [actor, interim, quiet, target].every(slot => applied(slot) !== null && base(slot) !== null) &&
        agreedOn(round, actor, t0 - 1) && applied(interim) > base(interim) && applied(quiet) > base(quiet) &&
        applied(interim) >= lead - 1 && applied(quiet) >= lead - 1 && applied(target) < Math.min(applied(interim), applied(quiet)) &&
        { round: round.index, before: Object.fromEntries(voters.map(slot => [slot.guest, base(slot)])),
          after: Object.fromEntries(voters.map(slot => [slot.guest, applied(slot)])) };
    }, proof5Limits.catchup_s * 1000, `The fresh write did not reach ${interim.guest} and ${quiet.guest} while ${target.guest} lagged.`,
    'split: progress');
    evidence.phases.split = { cut: split.id, write: first.id, progress };
    await awaitEvent(actor, event => event.message === proof5Messages.dropped && event.cut === split.id &&
      event.peer === target.node_id && event.frame_type === 'Append', 'No dropped Append was logged.', 'split');

    // Lose the leader: quiet every voter but the interim one, then depose
    // the actor, so only the interim voter can win the election.
    phase = 'lose';
    await Promise.all([startGroup('quiet'), startGroup('hold-target')]);
    await startGroup('depose-actor');
    const lost = await waitFor(round => agreedOn(round, interim, t0) && round,
      proof5Limits.elect_s * 1000, `The voters did not agree on ${interim.guest} as leader.`, 'lose: election');
    const t1 = lost.leader.term;
    const interimApplied = appliedOf(statusOf(lost, interim));
    const caught = await waitFor(round => agreedOn(round, interim, t0) &&
      appliedOf(statusOf(round, target)) >= interimApplied && round,
    proof5Limits.catchup_s * 1000, `${target.guest} did not catch up from ${interim.guest}.`, 'lose: catch-up');
    evidence.phases.lose = { leader: lost.leader, round: lost.index, interim_applied: interimApplied, caught_up_round: caught.index };

    // Reverse exchange: release the target, depose the interim leader. The
    // target leads while the split still suppresses the actor's requests.
    phase = 'reverse';
    requireProof5(await healGroup('hold-target'), 'The hold on the target was not healed and confirmed.');
    await startGroup('depose-interim');
    const reversed = await waitFor(round => agreedOn(round, target, t1) && round,
      proof5Limits.elect_s * 1000, `The voters did not agree on ${target.guest} as leader with ${actor.guest} running.`,
      'reverse: election');
    const t2 = reversed.leader.term;
    const targetApplied = appliedOf(statusOf(reversed, target));
    const accepted = await waitFor(round => agreedOn(round, target, t1) &&
      appliedOf(statusOf(round, actor)) >= targetApplied && round,
    proof5Limits.catchup_s * 1000, `${actor.guest} did not apply the entries of ${target.guest}.`, 'reverse: accepted');
    evidence.phases.reverse = { leader: reversed.leader, round: reversed.index, target_applied: targetApplied,
      actor_accepted_round: accepted.index, actor_applied: appliedOf(statusOf(accepted, actor)) };
    await awaitEvent(target, event => event.message === proof5Messages.suffix && event.peer === actor.node_id,
      'No AppendEntries suffix reply from the actor was logged.', 'reverse');

    // Regain: heal the split, depose the target with the other voters still
    // quiet, so the actor regains the lead and replicates to the target.
    phase = 'regain';
    const healed = await Promise.all([healGroup('split'), healGroup('depose-actor')]);
    requireProof5(healed.every(Boolean), 'The split or the actor deposition was not healed and confirmed.');
    await startGroup('depose-target');
    const regained = await waitFor(round => agreedOn(round, actor, t2) && round,
      proof5Limits.elect_s * 1000, `The voters did not agree on ${actor.guest} regaining the lead.`, 'regain: election');
    const second = await write('regain', actor);
    const settled = await waitFor(round => {
      const lead = appliedOf(statusOf(round, actor));
      return agreedOn(round, actor, t2) && lead !== null && appliedOf(statusOf(round, target)) >= lead && round;
    }, proof5Limits.catchup_s * 1000, `${target.guest} did not apply the write after the split healed.`, 'regain: replication');
    evidence.phases.regain = { leader: regained.leader, round: regained.index, write: second.id, target_caught_up_round: settled.index };
    await awaitEvent(actor, event => event.message === proof5Messages.suffix && event.peer === target.node_id,
      'No AppendEntries suffix reply from the target was logged after the split healed.', 'regain');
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
    const order = ['split', 'depose-actor', 'depose-target', 'depose-interim', 'hold-target', 'quiet'];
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
      for (const slot of voters) {
        if (!evidence.clocks[slot.guest]?.before) continue;
        try { evidence.clocks[slot.guest].after = await calibrate(slot); }
        catch (error) { evidence.clocks[slot.guest].error = error.message; }
      }
    }
  } finally {
    // Any group lab has not finished: ask it to stop, then wait once more.
    const pending = children.filter(child => !Object.hasOwn(child.record, 'mac_exited_ns'));
    if (pending.length) {
      await Promise.race([Promise.all(pending.map(child => child.done)), io.sleep(proof5Limits.child_margin_s * 1000)]);
      for (const child of pending) {
        if (!Object.hasOwn(child.record, 'mac_exited_ns')) { child.record.terminated = true; child.terminate?.(); }
      }
      await Promise.race([Promise.all(pending.map(child => child.done)), io.sleep(proof5Limits.child_margin_s * 1000)]);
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

// Guest monotonic journal times mapped onto the Mac's monotonic timeline.
function mappings(plan, evidence, missing) {
  const clocks = {};
  for (const slot of plan.voters) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      requireProof5(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  return (slot, boot, monotonicUs) => {
    try { return clocks[slot.guest]?.map(boot, String(BigInt(monotonicUs) * 1000n), 'monotonic_ns') ?? null; }
    catch { return null; }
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

// Definite failures first; any missing or unproven evidence makes the run
// inconclusive. A pass needs every check. Times are Mac monotonic ns.
export function assessProof5(plan, evidence) {
  const { voters, guests, hosts, actor, target, interim } = plan;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const map = mappings(plan, evidence, missing);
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
  if (!phases.split) missing.push('Phase split: the fresh write and its progress were not recorded.');
  if (!first || first.status !== 'created') missing.push(`No fresh write through ${actor.guest} was confirmed while it led.`);
  if (cut && first?.status === 'created' && !droppedAppend.length) {
    missing.push(`${actor.guest} logged no dropped Append to ${target.guest} after the fresh write while the split was active.`);
  }

  // Phase 2: the actor loses the lead to the interim voter, which brings the
  // target up to date.
  if (!phases.lose) missing.push(`Phase lose: no agreed transition from ${actor.guest} to ${interim.guest} was observed.`);

  // Phase 3: the target leads while the split holds and the actor accepts
  // its entries. Only a leader sends AppendEntries.
  const reverse = phases.reverse;
  const reverseInCut = reverse && cut && rounds[reverse.actor_accepted_round] &&
    BigInt(rounds[reverse.actor_accepted_round].mac_received_ns) < cut.to;
  const suffix = cut ? (events[target.guest] ?? []).filter(event => event.message === proof5Messages.suffix &&
    event.local === target.node_id && event.peer === actor.node_id && inside(event.at, cut.from, cut.to)) : [];
  const permitted = cut ? (events[actor.guest] ?? []).filter(event => event.message === proof5Messages.permitted &&
    event.local === actor.node_id && event.peer === target.node_id && event.cut === split.id && inside(event.at, cut.from, cut.to)) : [];
  if (!reverse) missing.push(`Phase reverse: no agreed transition to ${target.guest} with ${actor.guest} running was observed.`);
  else {
    if (!reverseInCut) missing.push(`${actor.guest} is not shown applying the entries of ${target.guest} while the split held.`);
    if (cut && rounds[reverse.round] && BigInt(rounds[reverse.round].mac_received_ns) >= cut.to) {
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
  const regain = phases.regain;
  const second = writes.find(entry => entry.phase === 'regain');
  const healedAt = big(split?.mac_exited_ns);
  const resumed = healedAt !== null ? (events[actor.guest] ?? []).filter(event => event.message === proof5Messages.suffix &&
    event.local === actor.node_id && event.peer === target.node_id && event.at && BigInt(event.at.earliest_ns) > healedAt) : [];
  if (!regain) missing.push(`Phase regain: no agreed transition back to ${actor.guest} after the split healed was observed.`);
  if (split?.run_log?.status !== '0' || !split?.heal || split.heal.exit_code !== 0) missing.push('The split was not healed by its ID.');
  if (!second || second.status !== 'created') missing.push(`No fresh write through ${actor.guest} was confirmed after it regained the lead.`);
  if (healedAt !== null && !resumed.length) missing.push(`${actor.guest} logged no accepted AppendEntries suffix reply from ${target.guest} after the split healed.`);

  // Leaders in turn: actor, interim, target, actor, with rising terms.
  const leaders = evidence.leaders ?? [];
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
  const supervised = (id, predicate) => {
    const host = executions[id]?.host;
    const rows = evidence.supervisor?.[host]?.[id];
    if (!Array.isArray(rows)) return null;
    const slot = hosts.find(other => other.guest === host);
    return rows.some(row => row.execution === id && row.boot === slot.boot_id && predicate(row));
  };
  for (const id of order) {
    const armed = supervised(id, row => ns.test(row.deadline_ns ?? ''));
    if (armed === null) missing.push(`No supervisor records for execution ${id} from ${executions[id].host}.`);
    else if (!armed) missing.push(`The supervisor on ${executions[id].host} never applied a deadline for execution ${id}.`);
  }
  for (const id of order.slice(0, -1)) {
    if (supervised(id, row => ns.test(row.stopped_ns ?? '')) === false) {
      missing.push(`The supervisor on ${executions[id].host} recorded no stop of replaced execution ${id}.`);
    }
  }
  if (!replacements.length && originalId) {
    const running = finalRound?.scopes.some(sample => sample.execution === originalId && sample.populated === true);
    notes.push(running ? `Execution ${originalId} kept running on ${executions[originalId].host}; nothing was replaced.`
      : `Execution ${originalId} stopped without a replacement; check renewal across the leader changes.`);
  }

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  return {
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes,
    split: cut ? { id: split.id, from_mac_ns: String(cut.from), to_mac_ns: String(cut.to) } : null,
    leaders: leaders.map(({ guest, nodeId, term }) => ({ guest, nodeId, term })),
    suppressed: { dropped_append_after_write: droppedAppend.length, dropped_by_type: count(dropped), unmapped: unmapped(dropped) },
    reverse: { suffix_replies_in_split: suffix.length, permitted_by_type: count(permitted) },
    resumed: { suffix_replies_after_heal: resumed.length },
    workload: { original: originalId ?? null, executions: order.map(id => ({ execution: id, host: executions[id].host })) },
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
  const plan = proof5Plan(receipt, { ...options, receiptPath: realpathSync(options.receiptPath) });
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
