import { randomBytes } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { read, transfer } from './phase1-transfer.mjs';

const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const clock = () => String(process.hrtime.bigint());
const label = 'linux-arm64-vm';

function requireProof(condition, message) {
  if (!condition) throw new Error(message);
}

export function assessProof4({ oldBoot, hostBoot, workload, execution, hostId, election,
  raftCut, receipts, supervisor, oldClock }) {
  const matched = receipts.filter(row => row.workloadId === workload &&
    row.executionId === execution && row.sender?.nodeId === hostId);
  requireProof(matched.every(row => row.received?.boot_id === oldBoot &&
    typeof row.received.boot_ns === 'string' && ns.test(row.received.boot_ns)),
  'A matching heartbeat receipt has an invalid receive timestamp.');
  const duringCut = matched.filter(row => BigInt(row.received.boot_ns) >= BigInt(raftCut));
  const refusals = duringCut.filter(row => row.stage === 'renewal')
    .map(row => ({ ...row, received_interval: oldClock.map(oldBoot, row.received.boot_ns) }))
    .filter(row => BigInt(row.received_interval.earliest_ns) > BigInt(election.latest_ns));
  requireProof(refusals.length > 0, 'No heartbeat receipt is strictly after the successor election observation.');
  requireProof(duringCut.every(row => row.outcome === 'refused' && row.cause),
    'A heartbeat during the Raft cut lacked a definite refusal.');

  const grants = matched.filter(row => row.outcome === 'granted' &&
    row.hostBootId === hostBoot && ns.test(row.grantDeadlineHostBootNs));
  const applied = supervisor.filter(row => row.boot === hostBoot && ns.test(row.deadline_ns)).at(-1);
  const stopped = supervisor.find(row => row.boot === hostBoot && ns.test(row.stopped_ns));
  requireProof(applied && stopped && grants.some(row => row.grantDeadlineHostBootNs === applied.deadline_ns),
    'The last applied supervisor deadline could not be tied to a valid grant from the old leader.');
  requireProof(BigInt(stopped.stopped_ns) <= BigInt(applied.deadline_ns),
    'The supervisor confirmed the VM scope empty after the last valid grant expired.');
  return { refusals, grant_deadline_host_boot_ns: applied.deadline_ns, stopped_host_boot_ns: stopped.stopped_ns };
}

async function until(check, ms, message) {
  const deadline = performance.now() + ms;
  while (performance.now() < deadline) {
    const result = await check();
    if (result) return result;
    await delay(350);
  }
  throw new Error(message);
}

async function run(receiptPath, hostName, workload, output) {
  const receipt = JSON.parse(read(receiptPath, 262144));
  const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cvl-lab-' + slot);
  requireProof(receipt.status === 'deployed' && /^[a-f0-9]{64}$/.test(receipt.build_sha256) &&
    /^[a-f0-9]{40}$/.test(receipt.commit) && receipt.bootstrap_options?.ordinaryRenewal === true &&
    receipt.bootstrap_options?.protectedHostFailover === true && uuid.test(workload) &&
    receipt.guests?.length === names.length &&
    receipt.guests.every((slot, i) => slot.guest === names[i] &&
      slot.expected_role === (i < 4 ? 'control' : 'host') && uuid.test(slot.boot_id) &&
      uuid.test(slot.node_id) && /^192\.168\.104\.\d{1,3}$/.test(slot.management_ipv4)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === names.length,
  'Expected a six-guest deployment receipt with renewal and failover enabled.');
  const { guests, raft_leader: leader } = receipt;
  const control = guests.slice(0, 4);
  const old = control.find(slot => slot.node_id === leader?.nodeId);
  const host = guests.slice(4).find(slot => slot.guest === hostName);
  requireProof(old && host?.placement?.roster_loaded && Number.isSafeInteger(leader.term),
    'Expected a known leader and a provisioned VM host.');
  const others = control.filter(slot => slot !== old);
  const call = (slot, operation, ...args) =>
    transfer(slot.guest, 'phase1-deploy-guest', [receipt.build_sha256, slot.guest,
      '198.18.124.' + (guests.indexOf(slot) + 1), operation, ...args], [], 7000, 524288);
  const calibrate = async slot => {
    const { discipline } = await call(slot, 'proof4-clock');
    const capture = phase1ClockCapture(slot.boot_id, discipline);
    for (;;) {
      let pending;
      capture.request(() => { pending = call(slot, 'proof4-clock'); });
      const sample = await pending;
      requireProof(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const id = randomBytes(16).toString('hex');
  const evidence = { label, revision: receipt.commit, guests, workload, id, leader,
    recipe: 'Constrain host control traffic to the old leader, then isolate that leader from the other voters on Raft TCP.' };
  mkdirSync(output, { mode: 0o700 });
  const applied = [];
  try {
    const states = await Promise.all(guests.map(slot => call(slot, 'status')));
    requireProof(states.every((state, i) => state.boot_id === guests[i].boot_id &&
      state.service_state === 'active' && (i >= 4 ||
        (state.raftLeader?.nodeId === leader.nodeId && state.raftLeader?.term === leader.term))),
    'The deployment leader or guest boot changed before the fault.');
    [evidence.old_before, evidence.host_before] = await Promise.all([calibrate(old), calibrate(host)]);
    // Use each guest's wall clock for its journal lower bound. Keep it
    // fixed throughout the proof so the last pre-cut grant stays visible.
    const since = anchor => String(BigInt(anchor.realtime_ns) / 1000000000n - 120n);
    const oldSince = since(evidence.old_before);
    const hostSince = since(evidence.host_before);
    const initial = await call(old, 'proof4-receipts', workload, oldSince);
    const grant = initial.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      row.sender?.nodeId === host.node_id && row.hostBootId === host.boot_id && uuid.test(row.executionId));
    requireProof(grant, 'The old leader has no renewal grant for this workload on the selected host.');
    evidence.execution = grant.executionId;
    const observe = () => call(host, 'proof4-supervisor', grant.executionId, hostSince);
    const running = await observe();
    requireProof(running.some(row => row.boot === host.boot_id && ns.test(row.deadline_ns)) &&
      !running.some(row => row.stopped_ns) && (await call(host, 'proof4-scope', grant.executionId)).populated,
    'The protected execution has no live supervisor deadline or populated scope.');
    applied.push(host);
    evidence.host_cut = await call(host, 'proof4-cut', id, 'host', old.management_ipv4);
    applied.push(old);
    evidence.raft_cut = await call(old, 'proof4-cut', id, 'raft', ...others.map(slot => slot.management_ipv4));
    evidence.election = await until(async () => {
      const earliest_ns = clock();
      const started_utc = new Date().toISOString();
      const survivors = await Promise.all(others.map(slot => call(slot, 'status')));
      const latest_ns = clock();
      const successor = survivors[0].raftLeader;
      if (successor?.term > leader.term && others.some(slot => slot.node_id === successor.nodeId) &&
          survivors.every((state, i) => state.boot_id === others[i].boot_id &&
            state.raftLeader?.term === successor.term && state.raftLeader?.nodeId === successor.nodeId)) {
        return { earliest_ns, latest_ns, started_utc, finished_utc: new Date().toISOString(), successor };
      }
    }, 20000, 'The other three voters did not agree on a successor.');
    evidence.supervisor = await until(async () => {
      const events = await observe();
      evidence.supervisor = events;
      return events.some(row => row.stopped_ns) && events;
    }, 105000, 'The supervisor did not report physical stop during the fault.');
    evidence.rules = await Promise.all([call(host, 'proof4-rules', id), call(old, 'proof4-rules', id)]);
    requireProof(evidence.rules.every(table => table.nftables.some(entry =>
      entry.rule?.expr.some(expr => expr.counter?.packets > 0) &&
      entry.rule.expr.some(expr => Object.hasOwn(expr, 'drop')))),
    'A fault table recorded no dropped packets.');
    evidence.receipts = await call(old, 'proof4-receipts', workload, oldSince, grant.executionId);
    [evidence.old_after, evidence.host_after] = await Promise.all([calibrate(old), calibrate(host)]);
    requireProof([evidence.raft_cut.before, evidence.raft_cut.after].every(sample => sample.boot === old.boot_id) &&
      [evidence.host_cut.before, evidence.host_cut.after].every(sample => sample.boot === host.boot_id),
      'A fault was injected on an unexpected guest boot.');
    const oldClock = phase1ClockMapping({ before: evidence.old_before, after: evidence.old_after });
    const hostClock = phase1ClockMapping({ before: evidence.host_before, after: evidence.host_after });
    evidence.result = assessProof4({ oldBoot: old.boot_id, hostBoot: host.boot_id, workload,
      execution: grant.executionId, hostId: host.node_id, election: evidence.election,
      raftCut: evidence.raft_cut.after.boottime_ns, receipts: evidence.receipts, supervisor: evidence.supervisor, oldClock });
    evidence.result.stop_interval = hostClock.map(host.boot_id, evidence.result.stopped_host_boot_ns);
    requireProof(BigInt(evidence.result.stop_interval.earliest_ns) > BigInt(evidence.election.latest_ns),
      'The observed stop interval is not strictly after the successor election observation.');
    evidence.status = 'passed';
  } catch (error) {
    evidence.status = 'failed';
    evidence.error = error.message;
    throw error;
  } finally {
    const cleanup = await Promise.allSettled(applied.reverse().map(slot => call(slot, 'proof4-heal', id)));
    evidence.cleanup = cleanup.map(result => result.status);
    if (cleanup.some(result => result.status === 'rejected')) {
      evidence.status = 'failed';
      evidence.error ??= 'Could not verify removal of both proof 4 fault tables.';
      process.exitCode = 1;
    }
    writeFileSync(join(output, 'proof4.json'),
      JSON.stringify(evidence, null, 2) + '\n', { mode: 0o600, flag: 'wx' });
  }
  console.log(JSON.stringify({ label, status: evidence.status, result: evidence.result }));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  run(...process.argv.slice(2)).catch(error => {
    console.error('lab proof4:', error.message);
    process.exitCode = 1;
  });
}
