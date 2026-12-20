// Planned drain move of the protected stateless VM from one managed phase1
// host to the other. See tools/lab/cluster.md#planned-drain-move.
// Usage: node drain-move.mjs DEPLOY_RECEIPT HOST DESCRIPTOR VM_UUID EVIDENCE_DIR
// A single-Mac VM rehearsal. It changes only the source host's drain hold,
// through the lab operator session on c1, and undoes only its own drain.
import { randomUUID } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import { phase1ClockCapture, phase1ClockMapping, phase1Ordering } from './phase1-evidence.mjs';
import { read, transfer } from './phase1-transfer.mjs';
import { vmWorkloadId } from './phase1-workload-id.mjs';

export const moveLimits = Object.freeze({ poll_ms: 1000, move_timeout_s: 300, settle_s: 20, journal_slack_s: 120 });
const label = 'linux-arm64-vm-rehearsal';
const scope = 'Single-Mac VM rehearsal of a planned drain move. Not native hardware evidence.';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const exitCodes = { passed: 0, failed: 1, inconclusive: 3, unsupported: 4 };
const resourceKeys = ['cpuMillicores', 'memoryBytes', 'diskBytes', 'gpuMemoryBytes'];
const adminKeys = ['name', 'state', 'incarnation', 'roles', 'budgets', 'tenancy'];

function requireMove(condition, message) {
  if (!condition) throw new Error(message);
}

const zero = amounts => resourceKeys.every(key => amounts?.[key] === 0);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const big = value => BigInt(value);
const atLeast = (value, floor) => ns.test(value ?? '') && ns.test(floor ?? '') && big(value) >= big(floor);
// The typed code of a CLI problem: an API refusal carries it in code, an
// unknown outcome in apiCode (see the CLI's Failure::json).
const problemCode = error => error?.apiCode ?? error?.code ?? null;
// Before the committed VM dispatch gate is active, a replicated installation
// answers a drain with unavailable. That is missing support, not a refusal.
export const dispatchUnavailable = attempt => attempt?.ok === false && problemCode(attempt.error) === 'unavailable';
const versionConflict = attempt => attempt?.ok === false && problemCode(attempt.error) === 'version_conflict';
const failedCauses = new Set(['deadline', 'revoked', 'released', 'unrequested']);

// Validate the receipt, the chosen source and the descriptor, and derive the
// reservation the heartbeat and supervisor evidence call the workload.
export function drainPlan(receipt, hostName, descriptor, vmId) {
  requireMove(receipt?.status === 'deployed' && /^[a-f0-9]{64}$/.test(receipt.build_sha256) &&
    /^[a-f0-9]{40}$/.test(receipt.commit) && uuid.test(receipt.installation_id) &&
    receipt.guests?.length === names.length &&
    receipt.guests.every((slot, i) => slot.guest === names[i] &&
      slot.expected_role === (i < 4 ? 'control' : 'host') && uuid.test(slot.boot_id) &&
      uuid.test(slot.node_id) && /^192\.168\.104\.\d{1,3}$/.test(slot.management_ipv4) &&
      slot.mesh?.endpoint === '198.18.124.' + (i + 1)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === names.length &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === names.length,
  'Expected a six-guest deployment receipt.');
  const options = receipt.bootstrap_options;
  requireMove(options?.ordinaryRenewal === true && options?.protectedHostFailover === true,
    'The drain move requires ordinary renewal and protected host failover.');
  requireMove(options.labLossTiming === false,
    'The drain move requires the default timings; this deployment uses lab loss timing.');
  const { project: { organisationId, projectId } = {}, image: imageId } = descriptor ?? {};
  requireMove([organisationId, projectId, imageId].every(id => typeof id === 'string' && uuid.test(id)),
    'Descriptor must contain project.organisationId, project.projectId and image UUIDs.');
  requireMove(typeof vmId === 'string' && uuid.test(vmId), 'Expected the protected VM resource UUID.');
  const guests = receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint,
    incarnation: slot.placement?.host?.incarnation, placement: slot.placement,
  }));
  const placed = slot => slot?.placement?.roster_loaded === true && slot.placement.host?.nodeId === slot.node_id &&
    Number.isSafeInteger(slot.incarnation) && slot.incarnation > 0;
  const source = guests.find(slot => slot.guest === hostName && slot.role === 'host');
  requireMove(placed(source), 'Expected a VM host with loaded placement from the receipt as the source.');
  const destination = guests.find(slot => slot.role === 'host' && slot !== source);
  requireMove(placed(destination), 'The other VM host has no loaded placement in the receipt.');
  return {
    guests, source, destination, controls: guests.slice(0, 4), c1: guests[0],
    organisationId, projectId, imageId, vmId, workload: vmWorkloadId(organisationId, projectId, vmId),
  };
}

// The undrain gate: only this run's drain, on the same host incarnation,
// still in place and with no other administrative change since.
export function undrainDecision(drain, current) {
  if (drain?.applied !== true) return { undrain: false, reason: 'This run did not apply a drain.' };
  if (!current) return { undrain: false, reason: 'The source node could not be read.' };
  if (current.id !== drain.node || current.incarnation !== drain.incarnation) {
    return { undrain: false, reason: 'The source node incarnation changed since the drain.' };
  }
  if (current.placement?.draining !== true) return { undrain: false, reason: 'The source is no longer draining.' };
  if (current.placement?.fenced !== false) return { undrain: false, reason: 'The source is fenced.' };
  const changed = adminKeys.filter(key => !same(current[key], drain.snapshot?.[key]));
  if (changed.length) {
    return { undrain: false, reason: `Another administrative change since the drain: ${changed.join(', ')}.` };
  }
  return { undrain: true, version: current.version };
}

// Map one guest event onto the Mac clock, or record why it cannot be.
function mapper(clocks, missing) {
  const built = {};
  return (guest, boot, value, clock = 'boottime_ns', widen = 0n) => {
    if (built[guest] === undefined) {
      try {
        const pair = clocks?.[guest];
        requireMove(pair?.before && !pair.before.error && pair?.after && !pair.after.error,
          pair?.before?.error ?? pair?.after?.error ?? 'no calibration');
        built[guest] = phase1ClockMapping(pair);
      } catch (error) {
        built[guest] = null;
        missing.push(`${guest}: clock calibration ${error.message}`);
      }
    }
    if (!built[guest]) return null;
    try {
      const interval = built[guest].map(boot, value, clock);
      return widen ? { ...interval, latest_ns: String(big(interval.latest_ns) + widen) } : interval;
    } catch (error) {
      missing.push(`${guest}: ${error.message}`);
      return null;
    }
  };
}

const journalNs = us => /^[1-9][0-9]*$/.test(String(us ?? '')) ? String(us) + '000' : null;

// Compare the source and destination scope reads of one poll round on the
// Mac clock. Each read happened between its guest's own before and after
// stamps. The old execution was populated from before the drain until it
// stopped, so a destination execution seen populated before the source was
// still seen populated means both ran at once. Brackets that cannot be
// ordered that way leave a double-populated round unexplained.
export function roundOverlap(round, oldExecution, { source, destination }, map) {
  const src = round.source?.scopes?.some(row => row.execution === oldExecution && row.populated);
  const dst = round.destination?.scopes?.some(row => row.execution !== oldExecution && row.populated);
  if (!src || !dst) return null;
  const bracket = (slot, sample) => {
    if (sample.before?.boot !== slot.boot_id || sample.after?.boot !== slot.boot_id) return null;
    const from = map(slot.guest, slot.boot_id, sample.before.boottime_ns);
    const to = map(slot.guest, slot.boot_id, sample.after.boottime_ns);
    return from && to ? { earliest_ns: from.earliest_ns, latest_ns: to.latest_ns } : null;
  };
  const seen = { index: round.index, source: bracket(source, round.source), destination: bracket(destination, round.destination) };
  if (!seen.source || !seen.destination) return { ...seen, status: 'inconclusive' };
  const definite = big(seen.destination.latest_ns) < big(seen.source.earliest_ns);
  return { ...seen, status: definite ? 'overlap' : 'inconclusive' };
}

// Definite failures first. Any gap otherwise makes the run inconclusive.
export function assessDrainMove(plan, evidence) {
  const { source, destination, controls, guests } = plan;
  const failures = { drain: [], no_move: [], overlap: [], not_cooperative: [], spec_changed: [],
    not_new_execution: [], loss: [], disruption: [] };
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  const map = mapper(evidence.clocks, missing);
  const pre = evidence.preflight ?? {};
  const oldExecution = pre.execution;
  const drain = evidence.drain ?? {};
  if (evidence.interrupted) missing.push('The drain move was interrupted.');
  if (drain.applied !== true) {
    const refused = drain.attempts?.length && drain.attempts.every(attempt => !attempt.ok) &&
      drain.observed?.placement?.draining === false;
    if (refused && dispatchUnavailable(drain.attempts.at(-1))) {
      missing.push('Control answered the drain with unavailable: VM dispatch is not active on this installation.');
    } else if (refused) {
      failures.drain.push(`The drain was refused: ${problemCode(drain.attempts.at(-1).error)}.`);
    } else {
      missing.push('This run could not confirm that it applied the drain.');
    }
  }

  // Receipts across all controls, selected by the reservation.
  const receipts = controls.flatMap(slot => (Array.isArray(evidence.receipts?.[slot.guest]) ? evidence.receipts[slot.guest] : [])
    .map(row => ({ ...row, control: slot.guest })));
  for (const slot of controls) {
    if (!Array.isArray(evidence.receipts?.[slot.guest])) missing.push(`${slot.guest}: no heartbeat receipts.`);
  }
  // A receipt from before the calibration, such as an earlier move's, is not this run's.
  const stale = row => {
    const from = evidence.calibration_realtime_ns?.[row.control];
    return ns.test(row.received?.unix_ns ?? '') && ns.test(from ?? '') && big(row.received.unix_ns) < big(from);
  };
  const newRows = receipts.filter(row => uuid.test(row.executionId ?? '') && row.executionId !== oldExecution && !stale(row));
  const newExecutions = [...new Set(newRows.map(row => row.executionId))];
  const newExecution = newExecutions.length === 1 ? newExecutions[0] : null;
  if (newExecutions.length > 1) failures.not_new_execution.push(`More than one new execution: ${newExecutions.join(', ')}.`);
  for (const row of newRows) {
    if (row.sender?.nodeId !== destination.node_id || row.hostBootId !== destination.boot_id) {
      failures.not_new_execution.push(`${row.control}: execution ${row.executionId} from node ${row.sender?.nodeId} boot ${row.hostBootId}.`);
    }
  }
  if (!newExecution && drain.applied === true && !evidence.interrupted) {
    failures.no_move.push(`No new execution of the workload within ${moveLimits.move_timeout_s} s of the drain.`);
  }
  const oldRows = receipts.filter(row => row.executionId === oldExecution);
  const generations = new Set([...oldRows, ...newRows].map(row => row.placementGeneration).filter(value => value != null));
  if (generations.size > 1) failures.spec_changed.push(`Receipts carry placement generations ${[...generations].join(', ')}.`);
  if (newExecution && !newRows.some(row => row.placementGeneration != null)) {
    missing.push('No receipt of the new execution carries its placement generation.');
  }
  const vmAfter = evidence.after?.vm;
  if (!vmAfter) missing.push('No final VM resource read.');
  else if (vmAfter.generation !== pre.vm?.generation || vmAfter.spec_sha256 !== pre.vm?.spec_sha256) {
    failures.spec_changed.push(`VM specification generation ${pre.vm?.generation} became ${vmAfter.generation}.`);
  }

  // Grants on both sides.
  const grants = rows => rows.filter(row => row.stage === 'renewal' && row.outcome === 'granted');
  const oldGrants = grants(oldRows);
  const newGrants = grants(newRows);
  const lastOldDeadline = oldGrants.map(row => row.grantDeadlineHostBootNs).filter(value => ns.test(value ?? ''))
    .reduce((a, b) => (a && big(a) > big(b) ? a : b), null);
  if (newExecution && !newGrants.length) missing.push('No renewal grant for the destination execution.');
  if (newExecution && !newRows.some(row => row.stage === 'initial_authority' && row.outcome === 'granted')) {
    missing.push('No initial authority grant for the destination execution.');
  }
  const firstNew = newRows.map(row => ({ row, at: map(row.control, row.received?.boot_id, row.received?.boot_ns) }))
    .filter(entry => entry.at).sort((a, b) => (big(a.at.earliest_ns) < big(b.at.earliest_ns) ? -1 : 1))[0];

  // Source shutdown from the supervisor's own scope proof.
  const sourceRows = Array.isArray(evidence.supervisor?.[source.guest]) ? evidence.supervisor[source.guest] : null;
  const destinationRows = Array.isArray(evidence.supervisor?.[destination.guest]) ? evidence.supervisor[destination.guest] : null;
  if (!sourceRows) missing.push(`${source.guest}: no supervisor records.`);
  if (!destinationRows) missing.push(`${destination.guest}: no supervisor records.`);
  const stops = sourceRows?.filter(row => row.event === 'stop' && row.execution === oldExecution &&
    row.boot === source.boot_id && row.permit === String(pre.permit) && ns.test(row.stopped_ns ?? '')) ?? [];
  const stop = stops.length === 1 ? stops[0] : null;
  // A grant can be lost in flight. Only the supervisor can say which
  // deadline the watchdog had at the point it confirmed an empty scope.
  const authorityUntil = stop?.deadline_ns;
  const sourceStop = stop && map(source.guest, source.boot_id, stop.stopped_ns);
  const apiStop = (evidence.rounds ?? []).find(round => round.vm?.observed?.some(report => report.replica === 0 &&
    report.permitId === pre.permit && report.generation === pre.vm?.generation && report.state === 'stopped' &&
    report.stopEvidence === 'exit_confirmed'));
  let cooperative = 'inconclusive';
  const withdrawals = evidence.withdrawals?.[source.guest];
  const withdrawal = Array.isArray(withdrawals) && withdrawals.find(row => row.event === 'withdrawal' &&
    row.execution === oldExecution && row.boot === source.boot_id && row.permit === String(pre.permit) &&
    row.node === source.node_id && row.incarnation === String(source.incarnation) &&
    row.refusal === 'permanent_report_authority' && row.state === 'running' &&
    ns.test(row.asked_ns ?? '') && atLeast(row.boot_ns, row.asked_ns) && atLeast(stop?.requested_ns, row.boot_ns));
  const asked = withdrawal && map(source.guest, withdrawal.boot, withdrawal.asked_ns);
  if (!stop) {
    missing.push('Expected one confirmed-empty scope for the exact old execution and permit on the source boot.');
  } else {
    if (!ns.test(authorityUntil ?? '')) missing.push('The source supervisor stop has no applied deadline.');
    else if (big(stop.stopped_ns) >= big(authorityUntil)) {
      failures.not_cooperative.push('The source stopped at or after its authority deadline.');
      cooperative = 'failed';
    }
    if (failedCauses.has(stop.cause)) {
      failures.not_cooperative.push(`The supervisor recorded stop cause ${stop.cause} for the old execution.`);
      cooperative = 'failed';
    } else if (stop.cause !== 'requested') {
      missing.push(`The source stop record for the old execution carries no cooperative cause (${stop.cause ?? 'none'}).`);
    }
    if (!ns.test(stop.requested_ns ?? '') || big(stop.requested_ns) >= big(stop.stopped_ns)) {
      missing.push('No exact Stop request precedes the source empty-scope proof.');
    } else if (!withdrawal) {
      missing.push('No matching host withdrawal before the source Stop request.');
    } else if (!asked || !ns.test(drain.mac_sent_ns ?? '') || big(asked.earliest_ns) <= big(drain.mac_sent_ns)) {
      missing.push('The source spec read is not provably later than the drain request.');
    } else if (!apiStop) {
      missing.push('No API report confirmed the source exit for the old permit.');
    } else if (stop.cause === 'requested' && ns.test(authorityUntil ?? '') &&
      big(stop.stopped_ns) < big(authorityUntil) && drain.applied === true) cooperative = 'pass';
  }

  // Destination events, each with its Mac interval.
  const destFirst = destinationRows?.filter(row => row.event === 'deadline' && row.execution === newExecution && row.boot === destination.boot_id &&
    ns.test(row.deadline_ns ?? ''))[0];
  const destDeadline = destFirst && journalNs(destFirst.monotonic_us)
    ? map(destination.guest, destination.boot_id, journalNs(destFirst.monotonic_us), 'monotonic_ns', 1000n) : null;
  if (newExecution && destinationRows && !destFirst) missing.push('The destination supervisor recorded no deadline for the new execution.');
  const ordering = sourceStop && firstNew ? phase1Ordering(sourceStop, firstNew.at) : null;
  if (!ordering) {
    if (newExecution) missing.push('The source stop and the destination authority request could not both be placed on the Mac clock.');
  } else if (ordering.status !== 'pass') {
    missing.push('The source stop and the destination authority request overlap within clock uncertainty.');
  }
  if (sourceStop && destDeadline && big(destDeadline.latest_ns) < big(sourceStop.earliest_ns)) {
    failures.overlap.push('The destination applied an execution deadline before the source scope was empty.');
  }
  const doubled = (evidence.rounds ?? []).map(round => roundOverlap(round, oldExecution, plan, map)).filter(Boolean);
  for (const round of doubled) {
    if (round.status === 'overlap') {
      failures.overlap.push(`Round ${round.index}: the destination scope was populated before the source scope was last seen populated.`);
    } else {
      missing.push(`Round ${round.index}: both scopes were seen populated and their observation brackets cannot exclude an overlap.`);
    }
  }

  // Bind the permit to the final Ready report and the exact new execution.
  // An unrelated, higher permit number cannot establish the move's order.
  const ready = vmAfter?.observed?.filter(row => row.replica === 0 && row.state === 'ready' &&
    row.generation === pre.vm?.generation && Number.isSafeInteger(row.permitId) && row.permitId > pre.permit) ?? [];
  const permit = ready.length === 1 ? String(ready[0].permitId) : null;
  if (!permit) missing.push('No unique ready report for a new permit at the original generation.');
  const launches = destinationRows?.filter(row => row.event === 'launch' && row.execution === newExecution &&
    row.boot === destination.boot_id && row.permit === permit && ns.test(row.dispatched_ns ?? '') &&
    atLeast(row.returned_ns, row.dispatched_ns)) ?? [];
  const launch = launches.length === 1 ? launches[0] : null;
  const dispatch = launch && map(destination.guest, launch.boot, launch.dispatched_ns);
  if (!sourceStop || !dispatch || phase1Ordering(sourceStop, dispatch).status !== 'pass') {
    missing.push('No unique destination launch ordered strictly after the source stop.');
  }

  // The actual commit can fall anywhere from the start of the proposal
  // through its return. Use opposite ends to prove pass and failure.
  const permits = controls.flatMap(slot => (Array.isArray(evidence.permits?.[slot.guest]) ? evidence.permits[slot.guest] : [])
    .filter(row => row.event === 'permit_committed' && row.workload === plan.workload && row.permit === permit &&
      row.node === destination.node_id && row.incarnation === String(destination.incarnation) &&
      row.generation === String(pre.vm?.generation) && row.boot === slot.boot_id &&
      ns.test(row.boot_ns ?? '') && atLeast(row.committed_by_ns, row.boot_ns) &&
      Number.isSafeInteger(row.index) && row.index > 0)
    .map(row => ({ ...row, control: slot.guest })));
  const commit = permits.length === 1 ? permits[0] : null;
  const proposed = commit && map(commit.control, commit.boot, commit.boot_ns);
  const returned = commit && map(commit.control, commit.boot, commit.committed_by_ns);
  let permitOrder = 'inconclusive';
  if (!commit) {
    missing.push('No unique proposal bracket for the exact destination permit.');
  } else if (sourceStop && proposed && returned && phase1Ordering(sourceStop, proposed).status === 'pass') {
    permitOrder = 'pass';
  } else if (sourceStop && returned && big(returned.latest_ns) < big(sourceStop.earliest_ns)) {
    failures.not_cooperative.push('The destination permit was committed before the source stop.');
    permitOrder = 'failed';
  } else missing.push('The source stop and the destination permit overlap within clock uncertainty.');

  // Loss, replacement, revocation and disruption.
  for (const slot of guests) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen)) { missing.push(`${slot.guest}: no daemon conditions.`); continue; }
    const from = evidence.calibration_realtime_ns?.[slot.guest];
    for (const row of seen) {
      const at = journalNs(row.realtime_us);
      if (from && at && !atLeast(at, from)) continue;
      const entry = `${slot.guest}: ${row.condition} for node ${row.node}`;
      if (/^protected_host_loss|^protected_vm_replacement|revo|^loss_recorded/.test(row.condition)) failures.loss.push(entry);
      else if (row.condition === 'protected_host_suspect') notes.push(entry);
    }
  }
  const statuses = evidence.after?.status;
  if (!Array.isArray(statuses)) missing.push('No final guest status.');
  else statuses.forEach((state, i) => {
    if (state?.error) missing.push(`${guests[i].guest}: final status ${state.error}`);
    else if (state.boot_id !== guests[i].boot_id || state.service_state !== 'active') {
      failures.disruption.push(`${guests[i].guest}: guest boot or daemon changed.`);
    }
  });
  const nodesAfter = evidence.after?.nodes?.nodes;
  if (!Array.isArray(nodesAfter)) missing.push('No final node read.');
  else for (const slot of [source, destination]) {
    const row = nodesAfter.find(n => n.id === slot.node_id);
    if (row?.incarnation !== slot.incarnation) failures.disruption.push(`${slot.guest}: node incarnation changed.`);
  }

  const verdict = Object.values(failures).some(list => list.length) ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  return {
    verdict, ...failures, missing: [...new Set(missing)], notes,
    execution: { old: oldExecution, new: newExecution, generations: [...generations] },
    grants: { old: oldGrants.length, new: newGrants.length, old_last_deadline_host_boot_ns: lastOldDeadline },
    cooperative_stop: cooperative, stop_before_permit: permitOrder,
    timeline: {
      source_stop: stop ? { boottime_ns: stop.stopped_ns, authority_until_ns: authorityUntil, mac: sourceStop } : null,
      source_withdrawal: withdrawal ? { ...withdrawal, asked_mac: asked } : null,
      destination_launch: launch && { ...launch, dispatched_mac: dispatch },
      destination_permit: commit && { ...commit, proposal_mac: proposed, committed_by_mac: returned },
      api_stop_report_round: apiStop?.index ?? null,
      destination_first_authority: firstNew ? { control: firstNew.row.control, stage: firstNew.row.stage,
        boottime_ns: firstNew.row.received.boot_ns, mac: firstNew.at } : null,
      destination_first_deadline: destFirst ? { deadline_ns: destFirst.deadline_ns, applied_mac: destDeadline } : null,
      ordering,
      double_populated_rounds: doubled,
    },
  };
}

export function defaultIo(receipt) {
  const pin = receipt.build_sha256;
  return {
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [pin, slot.guest, slot.endpoint, operation, ...args], [], 7000, 4 << 20),
    guest: (slot, operation, ...args) => transfer(slot.guest, 'drain-move-guest',
      [pin, slot.guest, slot.management_ipv4, receipt.installation_id, slot.node_id, operation, ...args], [],
      ['supervisor', 'withdrawals', 'receipts', 'permits', 'conditions'].includes(operation) ? 30_000 : 20_000, 4 << 20),
    hrtime: () => process.hrtime.bigint(),
    now: () => performance.now(),
    utc: () => new Date().toISOString(),
    sleep: (ms, signal) => sleep(ms, undefined, { signal }).catch(() => {}),
    mkdir: path => mkdirSync(path, { mode: 0o700 }),
    write: (path, text) => writeFileSync(path, text, { mode: 0o600, flag: 'wx' }),
    uuid: () => randomUUID(),
    signals: process,
  };
}

const node = (nodes, id) => nodes?.nodes?.find(row => row.id === id);
const pick = row => row && Object.fromEntries(['id', 'version', ...adminKeys, 'placement', 'ledgerRevision'].map(key => [key, row[key]]));

export async function runDrainMove({ receipt, hostName, descriptor, vmId, output }, io) {
  const plan = drainPlan(receipt, hostName, descriptor, vmId);
  const { guests, source, destination, controls, c1 } = plan;
  const abort = new AbortController();
  const evidence = {
    label, scope, revision: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id,
    vm: { organisationId: plan.organisationId, projectId: plan.projectId, imageId: plan.imageId, vmId, workloadId: plan.workload },
    source: { guest: source.guest, node_id: source.node_id, boot_id: source.boot_id, incarnation: source.incarnation },
    destination: { guest: destination.guest, node_id: destination.node_id, boot_id: destination.boot_id, incarnation: destination.incarnation },
    bootstrap_options: receipt.bootstrap_options, limits: moveLimits,
    preflight: {}, rounds: [], after: {}, supervisor: {}, withdrawals: {}, receipts: {}, permits: {}, conditions: {}, clocks: {},
    calibration_realtime_ns: {}, errors: [],
  };
  const onSignal = signal => {
    evidence.interrupted ??= { signal, utc: io.utc(), mac_ns: String(io.hrtime()) };
    abort.abort();
  };
  const onInt = () => onSignal('SIGINT');
  const onTerm = () => onSignal('SIGTERM');
  // Stamp the Mac's clock on both sides of every guest call.
  const timed = async fn => {
    const mac_sent_ns = String(io.hrtime());
    const utc = io.utc();
    try {
      const value = await fn();
      return { mac_sent_ns, mac_received_ns: String(io.hrtime()), utc, value };
    } catch (error) {
      return { mac_sent_ns, mac_received_ns: String(io.hrtime()), utc, error: error.message };
    }
  };
  const calibrate = async slot => {
    const { discipline } = await io.deploy(slot, 'proof4-clock');
    const capture = phase1ClockCapture(slot.boot_id, discipline, io.hrtime);
    for (;;) {
      let pending;
      capture.request(() => { pending = io.deploy(slot, 'proof4-clock'); });
      const sample = await pending;
      requireMove(same(sample.discipline, discipline), 'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const calibrated = [source, destination, ...controls];
  const calibrateAll = async () => Object.fromEntries(await Promise.all(calibrated.map(async slot => {
    try { return [slot.guest, await calibrate(slot)]; }
    catch (error) { return [slot.guest, { error: error.message }]; }
  })));
  // Each guest's journal lower bound is its own wall clock at calibration.
  const since = slot => String(big(evidence.calibration_realtime_ns[slot.guest]) / 1_000_000_000n -
    BigInt(moveLimits.journal_slack_s));
  const readNodes = () => io.guest(c1, 'nodes');
  const hold = async (verb, id, version) => {
    const operation = io.uuid();
    const attempts = [];
    for (let attempt = 0; attempt < 2; attempt++) {
      const sent = await timed(() => io.guest(c1, verb, id, String(version), operation));
      const outcome = sent.error ? { ok: false, error: { code: 'transfer_failed', title: sent.error } } : sent.value;
      attempts.push({ ...outcome, mac_sent_ns: sent.mac_sent_ns, mac_received_ns: sent.mac_received_ns, utc: sent.utc });
      // Retry an unknown outcome once with the same operation ID.
      const code = outcome.error?.code;
      if (outcome.ok || !['outcome_unknown', 'network_error', 'transfer_failed'].includes(code)) break;
    }
    const last = attempts.at(-1);
    return { operation_id: operation, version, attempts, ok: last.ok === true,
      mac_sent_ns: attempts[0].mac_sent_ns, mac_received_ns: last.mac_received_ns };
  };

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  let before = {};
  try {
    evidence.started_utc = io.utc();
    const states = await Promise.all(guests.map(slot => io.deploy(slot, 'status')));
    requireMove(states.every((state, i) => state.boot_id === guests[i].boot_id && state.service_state === 'active'),
      'A guest boot or daemon changed since the deployment receipt.');
    const leader = states[0].raftLeader;
    requireMove(leader?.status === 'known' && controls.some(slot => slot.node_id === leader.nodeId) &&
      states.slice(0, 4).every(state => state.raftLeader?.nodeId === leader.nodeId && state.raftLeader?.term === leader.term &&
        same(state.bootstrapOptions, receipt.bootstrap_options)),
    'The four voters do not agree on one known leader and the receipt\'s bootstrap options.');
    evidence.preflight.leader = leader;

    const cli = await io.guest(c1, 'cli-check');
    evidence.cli = cli;
    if (cli.drain !== true || cli.undrain !== true) {
      phase = 'unsupported';
      throw new Error('The managed CLI on c1 has no node drain and node undrain commands.');
    }

    const nodes = await readNodes();
    const ids = guests.map(slot => slot.node_id);
    requireMove(Array.isArray(nodes?.nodes) && same(nodes.nodes.map(row => row.id).sort(), [...ids].sort()) &&
      nodes.nodes.every(row => row.state === 'active'), 'The cluster nodes differ from the receipt\'s six active members.');
    const vmHosts = nodes.nodes.filter(row => row.roles?.host?.includes('vm')).map(row => row.id).sort();
    requireMove(same(vmHosts, [source.node_id, destination.node_id].sort()), 'Expected exactly the two receipt hosts with the VM role.');
    for (const slot of [source, destination]) {
      const row = node(nodes, slot.node_id);
      requireMove(row.incarnation === slot.incarnation, `${slot.guest}: node incarnation differs from the receipt.`);
      requireMove(row.placement?.draining === false && row.placement?.fenced === false,
        `${slot.guest}: an existing drain or fence hold is in place; this run does not change it.`);
    }
    evidence.preflight.nodes = nodes;

    const [sourceHost, destinationHost, vm] = await Promise.all([
      io.guest(source, 'host'), io.guest(destination, 'host'),
      io.guest(c1, 'vm', plan.organisationId, plan.projectId, vmId)]);
    for (const [slot, seen] of [[source, sourceHost], [destination, destinationHost]]) {
      requireMove(seen.placement?.roster_loaded === true && seen.placement.host?.nodeId === slot.node_id &&
        seen.placement.host?.incarnation === slot.incarnation && seen.supervisor?.state === 'active' &&
        seen.before?.boot === slot.boot_id, `${slot.guest}: the supervisor placement differs from the receipt.`);
    }
    const live = sourceHost.scopes.filter(row => row.populated);
    requireMove(live.length === 1, `${source.guest}: expected exactly one live VM execution, found ${live.length}.`);
    requireMove(!destinationHost.scopes.some(row => row.populated), `${destination.guest}: the destination already runs a VM.`);
    const config = vm.spec?.workload?.config;
    requireMove(vm.id === vmId && vm.spec?.workload?.kind === 'vm' && config?.boot?.platform === 'linux' &&
      Array.isArray(config.volumes) && !config.volumes.length && Array.isArray(config.secrets) && !config.secrets.length &&
      config.resources?.gpuMemoryBytes === 0, 'Expected a stateless Linux VM without volumes, secrets or GPU memory.');
    const running = vm.observed?.filter(report => report.replica === 0 && report.state === 'ready');
    requireMove(running?.length === 1 && Number.isSafeInteger(running[0].permitId), 'Expected one ready replica-zero report.');
    evidence.preflight.vm = vm;
    evidence.preflight.permit = running[0].permitId;
    evidence.preflight.hosts = { [source.guest]: sourceHost, [destination.guest]: destinationHost };

    const usage = id => nodes.usage?.[id];
    const sourceUse = usage(source.node_id);
    const destinationUse = usage(destination.node_id);
    requireMove(sourceUse && same(Object.fromEntries(resourceKeys.map(key => [key, sourceUse.permanent?.reserved?.[key]])),
      Object.fromEntries(resourceKeys.map(key => [key, config.resources[key]]))) && zero(sourceUse.ephemeral?.reserved),
    `${source.guest}: the source holds reservations other than the VM.`);
    requireMove(destinationUse && zero(destinationUse.permanent?.reserved) && zero(destinationUse.ephemeral?.reserved) &&
      resourceKeys.every(key => destinationUse.permanent?.free?.[key] >= config.resources[key]),
    `${destination.guest}: the destination is not an empty host with room for the VM.`);

    before = await calibrateAll();
    for (const slot of calibrated) {
      requireMove(!before[slot.guest]?.error, `${slot.guest}: clock calibration failed: ${before[slot.guest]?.error}`);
      evidence.calibration_realtime_ns[slot.guest] = before[slot.guest].realtime_ns;
    }
    const leaderSlot = controls.find(slot => slot.node_id === leader.nodeId);
    const initial = await io.guest(leaderSlot, 'receipts', plan.workload, since(leaderSlot));
    const grant = initial.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      row.sender?.nodeId === source.node_id && row.hostBootId === source.boot_id && uuid.test(row.executionId ?? ''));
    requireMove(grant, 'The leader has no renewal grant for this workload on the source host.');
    requireMove(live[0].execution === grant.executionId, 'The live source scope is not the renewed execution.');
    const supervised = await io.guest(source, 'supervisor', since(source));
    requireMove(supervised.some(row => row.execution === grant.executionId && row.boot === source.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !supervised.some(row => row.execution === grant.executionId && row.stopped_ns),
    'The source execution has no live supervisor deadline.');
    Object.assign(evidence.preflight, { execution: grant.executionId, placement_generation: grant.placementGeneration ?? null });
    requireMove(!abort.signal.aborted, 'Interrupted before the drain.');

    phase = 'drain';
    const sourceNode = node(nodes, source.node_id);
    evidence.drain = await hold('drain', source.node_id, sourceNode.version);
    const observed = await timed(readNodes);
    const after = observed.value && node(observed.value, source.node_id);
    evidence.drain.observed = after ? pick(after) : { error: observed.error };
    // Only a confirmed drain on the same host incarnation belongs to this run.
    evidence.drain.applied = evidence.drain.ok && after?.placement?.draining === true &&
      after.incarnation === source.incarnation;
    evidence.drain.node = source.node_id;
    evidence.drain.incarnation = source.incarnation;
    evidence.drain.snapshot = after ? pick(after) : null;
    if (!evidence.drain.ok && after?.placement?.draining === false) {
      if (dispatchUnavailable(evidence.drain.attempts.at(-1))) {
        phase = 'unsupported';
        throw new Error('Control answered the drain with unavailable: VM dispatch is not active on this installation, ' +
          'so it cannot drain a host yet. Nothing changed.');
      }
      throw new Error('The drain command was refused.');
    }

    phase = 'move';
    const began = io.now();
    let settledAt = null;
    for (let index = 0; !abort.signal.aborted; index++) {
      const elapsed = io.now() - began;
      if (elapsed > moveLimits.move_timeout_s * 1000 || (settledAt !== null && io.now() - settledAt >= moveLimits.settle_s * 1000)) break;
      const [vmRead, src, dst] = await Promise.all([
        timed(() => io.guest(c1, 'vm', plan.organisationId, plan.projectId, vmId)),
        timed(() => io.guest(source, 'host')), timed(() => io.guest(destination, 'host'))]);
      const shape = sample => sample.error ? { error: sample.error, mac_sent_ns: sample.mac_sent_ns, mac_received_ns: sample.mac_received_ns }
        : { ...sample.value, mac_sent_ns: sample.mac_sent_ns, mac_received_ns: sample.mac_received_ns };
      const round = { index, utc: vmRead.utc, vm: shape(vmRead), source: shape(src), destination: shape(dst) };
      evidence.rounds.push(round);
      const moved = !src.error && !dst.error && !vmRead.error &&
        !src.value.scopes.some(row => row.populated) &&
        dst.value.scopes.filter(row => row.populated && row.execution !== evidence.preflight.execution).length === 1 &&
        vmRead.value.observed.some(report => report.replica === 0 && report.state === 'ready' && report.permitId > evidence.preflight.permit);
      if (moved && settledAt === null) settledAt = io.now();
      await io.sleep(moveLimits.poll_ms, abort.signal);
    }
  } catch (error) {
    if (phase === 'preflight' || phase === 'unsupported') {
      evidence.status = phase === 'unsupported' ? 'unsupported' : 'refused';
      evidence.error = error.message;
    } else {
      evidence.errors.push(error.message);
    }
  } finally {
    // Undo only this run's drain, after the move has been observed.
    if (evidence.drain) {
      const decide = async () => {
        const current = await timed(readNodes);
        const now = current.value && node(current.value, source.node_id);
        return { decision: undrainDecision(evidence.drain, now && pick(now)), current: now ? pick(now) : { error: current.error } };
      };
      evidence.undrain = await decide();
      if (evidence.undrain.decision.undrain) {
        Object.assign(evidence.undrain, await hold('undrain', source.node_id, evidence.undrain.decision.version));
        // The node version moved under the undrain. Read it again, decide
        // again on the same terms, and retry once with a new operation ID,
        // since the old one belongs to the refused version.
        if (versionConflict(evidence.undrain.attempts.at(-1))) {
          const retry = await decide();
          if (retry.decision.undrain) Object.assign(retry, await hold('undrain', source.node_id, retry.decision.version));
          evidence.undrain.retry = retry;
        }
        const final = evidence.undrain.retry ?? evidence.undrain;
        if (final.decision.undrain) {
          const check = await timed(readNodes);
          const back = check.value && node(check.value, source.node_id);
          evidence.undrain.observed = back ? pick(back) : { error: check.error };
          evidence.undrain.status = final.ok && back?.placement?.draining === false ? 'undrained' : 'failed';
        } else {
          evidence.undrain.status = 'kept';
        }
      } else {
        evidence.undrain.status = evidence.drain.applied || evidence.undrain.current?.placement?.draining ? 'kept' : 'not-owned';
      }
    }
    evidence.finished_utc = io.utc();
  }

  try {
    if (evidence.status !== 'refused' && evidence.status !== 'unsupported') {
      if (!abort.signal.aborted) {
        const collect = async (key, slots, operation, ...args) => {
          const rows = await Promise.all(slots.map(slot => timed(() => io.guest(slot, operation, ...args, since(slot)))));
          rows.forEach((row, i) => { evidence[key][slots[i].guest] = row.error ? { error: row.error } : row.value; });
        };
        await collect('supervisor', [source, destination], 'supervisor');
        await collect('withdrawals', [source], 'withdrawals');
        await collect('receipts', controls, 'receipts', plan.workload);
        await collect('permits', controls, 'permits', plan.workload);
        await collect('conditions', guests, 'conditions');
        const [status, nodes, vm] = await Promise.all([
          Promise.all(guests.map(slot => timed(() => io.deploy(slot, 'status')))),
          timed(readNodes), timed(() => io.guest(c1, 'vm', plan.organisationId, plan.projectId, vmId))]);
        evidence.after.status = status.map(row => row.error ? { error: row.error } : row.value);
        evidence.after.nodes = nodes.error ? { error: nodes.error } : nodes.value;
        evidence.after.vm = vm.error ? undefined : vm.value;
        // Renewals continue while the journals are read. Close each clock
        // bracket only once its last event has been collected.
        const anchors = await calibrateAll();
        for (const slot of calibrated) evidence.clocks[slot.guest] = { before: before[slot.guest], after: anchors[slot.guest] };
      }
      evidence.result = assessDrainMove(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
  } finally {
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    io.write(join(output, 'drain-move.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

async function main([receiptPath, hostName, descriptorPath, vmId, output]) {
  requireMove(output, 'Usage: drain-move.mjs DEPLOY_RECEIPT HOST DESCRIPTOR VM_UUID EVIDENCE_DIR');
  const receipt = JSON.parse(read(receiptPath, 262144));
  const descriptor = JSON.parse(readFileSync(descriptorPath, 'utf8'));
  const evidence = await runDrainMove({ receipt, hostName, descriptor, vmId, output }, defaultIo(receipt));
  const path = join(output, 'drain-move.json');
  if (evidence.status === 'unsupported') {
    console.log(JSON.stringify({ label, status: 'unsupported', evidence: path }));
    console.error('lab drain-move:', evidence.error);
    return exitCodes.unsupported;
  }
  const { verdict, missing, cooperative_stop, stop_before_permit, execution, grants } = evidence.result;
  const failures = Object.fromEntries(['drain', 'no_move', 'overlap', 'not_cooperative', 'spec_changed',
    'not_new_execution', 'loss', 'disruption'].map(key => [key, evidence.result[key].length]));
  console.log(JSON.stringify({ label, status: evidence.status, undrain: evidence.undrain?.status ?? 'not-drained',
    ...failures, missing: missing.length, cooperative_stop, stop_before_permit, execution, grants, evidence: path }));
  if (evidence.undrain?.status === 'failed' || evidence.undrain?.status === 'kept') {
    const reason = (evidence.undrain.retry ?? evidence.undrain).decision?.reason;
    console.error(`lab drain-move: ${evidence.source.guest} remains drained: ${reason ?? 'the undrain was not confirmed'}`);
    return 1;
  }
  return exitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab drain-move:', error.message);
    process.exitCode = 1;
  });
}
