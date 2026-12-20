// Bounded netem jitter and loss soak on the managed phase1 cluster with a
// live protected VM under the default timings. See docs/lab.md#netem-soak.
// This is a VM rehearsal on one Mac. It does not prove phase 1 item 11.
import { randomBytes } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { parseLossTimingProfile, timingSummary } from './loss-timing.mjs';
import { read, transfer } from './phase1-transfer.mjs';

// The guest timer removes the impairment cleanup_margin_s after the duration.
export const soakLimits = Object.freeze({ min_s: 300, max_s: 3600, default_s: 1800, round_s: 15, cleanup_margin_s: 90 });
export const soakProfile = Object.freeze({
  name: 'home-jitter-v1', netem: 'delay 30ms 20ms distribution normal loss 2% limit 10000',
});
const label = 'linux-arm64-vm-rehearsal';
const scope = 'Single-Mac VM rehearsal of a jittery, lossy network. Not phase 1 proof 11, which needs real machines on a home network.';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const exitCodes = { passed: 0, failed: 1, inconclusive: 3 };
// A user-v2 guest address without leading zeros. Lima's gateway takes .1
// when SSH has its own link and .2 when SSH shares the user-v2 link, so a
// deployment never holds both.
const managementIpv4 = /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/;
// The only layouts a guest may report, with the address it never impairs.
export const soakLinks = Object.freeze({
  dedicated: Object.freeze({ gateway: '192.168.104.1' }),
  shared: Object.freeze({ gateway: '192.168.104.2', iface: 'eth0' }),
});

function requireSoak(condition, message) {
  if (!condition) throw new Error(message);
}

// Validate the deployment receipt and derive each guest's impaired peers:
// the other five management addresses and WireGuard endpoints.
export function soakPlan(receipt, hostName, workload, seconds, measured = false) {
  requireSoak(receipt?.status === 'deployed' && /^[a-f0-9]{64}$/.test(receipt.build_sha256) &&
    /^[a-f0-9]{40}$/.test(receipt.commit) && uuid.test(receipt.installation_id) &&
    receipt.guests?.length === names.length &&
    receipt.guests.every((slot, i) => slot.guest === names[i] &&
      slot.expected_role === (i < 4 ? 'control' : 'host') && uuid.test(slot.boot_id) &&
      uuid.test(slot.node_id) && managementIpv4.test(slot.management_ipv4) &&
      slot.mesh?.endpoint === '198.18.124.' + (i + 1)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === names.length &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === names.length &&
    !['192.168.104.1', '192.168.104.2'].every(gateway => receipt.guests.some(slot => slot.management_ipv4 === gateway)),
  'Expected a six-guest deployment receipt.');
  const options = receipt.bootstrap_options;
  requireSoak(options?.ordinaryRenewal === true && options?.protectedHostFailover === true,
    'The soak requires ordinary renewal and protected host failover.');
  requireSoak(options.labLossTiming === measured, measured
    ? 'A measured loss profile needs a deployment with lab loss timing enabled.'
    : 'The soak requires the default timings unless a measured lab profile is supplied.');
  requireSoak(typeof workload === 'string' && uuid.test(workload), 'Expected the protected VM workload UUID.');
  requireSoak(Number.isSafeInteger(seconds) && seconds >= soakLimits.min_s && seconds <= soakLimits.max_s,
    `The soak lasts ${soakLimits.min_s} to ${soakLimits.max_s} seconds.`);
  const guests = receipt.guests.map((slot, i) => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint, placement: slot.placement,
  }));
  for (const slot of guests) {
    slot.targets = guests.filter(other => other !== slot).flatMap(other => [other.management_ipv4, other.endpoint]);
  }
  const host = guests.find(slot => slot.guest === hostName && slot.role === 'host');
  requireSoak(host?.placement?.roster_loaded === true, 'Expected a VM host with loaded placement from the receipt.');
  return { guests, host, controls: guests.slice(0, 4) };
}

const sameQdiscs = (a, b) => Array.isArray(a) && JSON.stringify(a) === JSON.stringify(b);

// Accept a guest's observed link only in a known layout whose gateway is no
// guest's address and no guest's soak target. On the shared link the SSH
// client must be that gateway on eth0.
export function soakLinkFor(check, guests) {
  const link = check?.link;
  const known = soakLinks[link?.mode];
  return Boolean(known && Object.keys(link).length === 3 && link.gateway === known.gateway &&
    typeof link.ssh_client === 'string' &&
    (link.mode !== 'shared' || (check.iface === known.iface && link.ssh_client === known.gateway)) &&
    !guests.some(slot => slot.management_ipv4 === link.gateway || slot.targets.includes(link.gateway) ||
      slot.targets.includes(link.ssh_client)));
}
const atLeast = (value, floor) => ns.test(value ?? '') && ns.test(floor ?? '') && BigInt(value) >= BigInt(floor);
const profileGaps = new Set(['no_qualified_timing_profile', 'loss_timing_profile_lab_only',
  'loss_timing_profile_incomplete']);
const matchesProfile = (actual, expected) => expected?.status === 'applied' &&
  ['status', 'version', 'provenance', 'sha256', 'meshDrain'].every(field => actual?.[field] === expected[field]);

// Definite failures come first. Any gap in the evidence otherwise makes the
// run inconclusive; a pass needs every observation.
export function assessSoak({ host, workload, execution, controls, guests, seconds, rounds, starts, heals, expectedTiming,
  checks, receipts, conditions, supervisor, finalScope, clocks, interrupted, errors = [] }) {
  const falseLoss = [], replacement = [], stop = [], disruption = [], missing = [...errors], suspects = [];
  const otherHost = [];
  const blockedLoss = [];
  if (!expectedTiming) missing.push('No verified loss profile covered this execution. Failover eligibility was unproven.');
  if (interrupted) missing.push('The soak was interrupted before its full duration.');
  const window = guest => starts[guest] && heals[guest] &&
    { from: starts[guest].before, to: heals[guest].at };

  for (const slot of guests) {
    const start = starts[slot.guest];
    const heal = heals[slot.guest];
    if (!start) { missing.push(`${slot.guest}: no confirmed impairment start.`); continue; }
    if (start.profile?.netem !== soakProfile.netem) missing.push(`${slot.guest}: unexpected netem profile.`);
    if (!heal) { missing.push(`${slot.guest}: impairment removal was not confirmed.`); continue; }
    if (heal.present !== true) {
      const by = heal.recovery?.by ? ` (removed by ${heal.recovery.by})` : '';
      missing.push(`${slot.guest}: the impairment was gone before the soak ended${by}.`);
    } else if (heal.recovery?.by !== 'heal' || heal.recovery?.restored !== true) {
      missing.push(`${slot.guest}: removal did not restore the original qdiscs.`);
    }
    if (!(Number(heal.netem?.packets) > 0)) missing.push(`${slot.guest}: netem recorded no impaired packets.`);
    if (!sameQdiscs(heal.qdiscs_after, checks[slot.guest]?.qdiscs)) {
      missing.push(`${slot.guest}: qdiscs after removal differ from the preflight.`);
    }
    if (start.before?.boot !== slot.boot_id || heal.at?.boot !== slot.boot_id) {
      disruption.push(`${slot.guest}: guest boot changed during the soak.`);
    }
  }

  const expectedRounds = Math.floor(seconds / soakLimits.round_s);
  if (!interrupted && rounds.length < expectedRounds - 1) {
    missing.push(`Only ${rounds.length} of ${expectedRounds} observation rounds completed.`);
  }
  for (const round of rounds) {
    const gaps = round.guests.filter(sample => sample.error).length + (round.scope?.error ? 1 : 0);
    if (gaps) missing.push(`Round ${round.index}: ${gaps} observation(s) failed.`);
    round.guests.forEach((sample, i) => {
      if (!sample.error && (sample.boot_id !== guests[i].boot_id || sample.service_state !== 'active')) {
        disruption.push(`Round ${round.index}: ${guests[i].guest} boot or daemon changed.`);
      }
      if (expectedTiming && guests[i].role === 'control' && !matchesProfile(sample.lossTiming, expectedTiming)) {
        missing.push(`Round ${round.index}: ${guests[i].guest} no longer confirms the loss profile.`);
      }
    });
    if (round.scope && !round.scope.error && round.scope.populated !== true) {
      stop.push(`Round ${round.index}: the protected VM scope was empty on ${host.guest}.`);
    }
  }
  if (!finalScope || finalScope.error) missing.push('No final VM scope observation.');
  else if (finalScope.populated !== true) stop.push(`The protected VM scope was empty on ${host.guest} after the soak.`);

  if (!Array.isArray(supervisor)) {
    missing.push('No supervisor evidence from the protected host.');
  } else {
    if (supervisor.some(row => row.execution === execution && row.boot === host.boot_id && row.stopped_ns)) {
      stop.push('The supervisor recorded a stop of the protected execution.');
    }
    const deadlines = supervisor.filter(row => row.boot === host.boot_id && ns.test(row.deadline_ns ?? ''));
    const last = deadlines.at(-1);
    if (!last || !heals[host.guest] || !atLeast(last.deadline_ns, heals[host.guest].at?.boottime_ns)) {
      missing.push('No applied supervisor deadline extends past the end of the impairment.');
    }
  }

  const renewals = { granted: 0, refused: 0, max_grant_gap_ns: {} };
  for (const slot of controls) {
    const rows = receipts[slot.guest];
    const span = window(slot.guest);
    if (!Array.isArray(rows)) { missing.push(`${slot.guest}: no heartbeat receipts.`); continue; }
    if (!span) continue;
    const during = rows.filter(row => row.workloadId === workload && row.received?.boot_id === slot.boot_id &&
      atLeast(row.received.boot_ns, span.from.boottime_ns));
    for (const row of during) {
      if (row.sender?.nodeId !== host.node_id ||
          (typeof row.executionId === 'string' && uuid.test(row.executionId) && row.executionId !== execution)) {
        replacement.push(`${slot.guest}: heartbeat for the workload from ${row.sender?.nodeId} execution ${row.executionId}.`);
      }
    }
    const ours = during.filter(row => row.executionId === execution && row.sender?.nodeId === host.node_id &&
      row.stage === 'renewal' && !atLeast(row.received.boot_ns, String(BigInt(span.to.boottime_ns) + 1n)));
    const grants = ours.filter(row => row.outcome === 'granted').map(row => BigInt(row.received.boot_ns))
      .sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    renewals.granted += grants.length;
    renewals.refused += ours.filter(row => row.outcome === 'refused').length;
    let gap = 0n;
    for (let i = 1; i < grants.length; i++) if (grants[i] - grants[i - 1] > gap) gap = grants[i] - grants[i - 1];
    if (grants.length > 1) renewals.max_grant_gap_ns[slot.guest] = String(gap);
  }
  if (renewals.granted === 0) missing.push('No renewal grant for the protected execution during the soak.');

  for (const slot of guests) {
    const seen = conditions[slot.guest];
    if (!seen || !Array.isArray(seen.core)) { missing.push(`${slot.guest}: no daemon loss conditions.`); continue; }
    const from = starts[slot.guest]?.before?.realtime_ns;
    // The guest query includes two minutes of history for finding the last
    // live deadline. Without a start, that history cannot prove a fault.
    for (const row of seen.core) {
      if (!from) break;
      // Count an entry without a usable timestamp rather than drop it.
      const at = /^[1-9][0-9]*$/.test(String(row.realtime_us ?? '')) ? String(row.realtime_us) + '000' : null;
      if (from && at && !atLeast(at, from)) continue;
      const entry = `${slot.guest}: ${row.condition} for node ${row.node}`;
      if (row.condition === 'protected_host_loss_recorded') falseLoss.push(entry);
      // The detector asks for admission from the first suspect interval.
      // Raft is expected to refuse until the full loss bound has elapsed.
      else if (row.condition === 'loss_raft_admission_refused') blockedLoss.push(entry);
      else if (profileGaps.has(row.condition)) {
        blockedLoss.push(entry);
        missing.push(`${entry}: loss timing was not qualified.`);
      }
      else if (row.condition === 'protected_vm_replacement') replacement.push(entry);
      else if (row.condition === 'protected_host_suspect') suspects.push(entry);
    }
    if (slot.role === 'host' && !Array.isArray(seen.supervisor)) missing.push(`${slot.guest}: no supervisor records.`);
    if (slot === host && Array.isArray(seen.supervisor) &&
        seen.supervisor.some(row => row.execution === execution && row.boot === host.boot_id && row.stopped_ns)) {
      stop.push(`${slot.guest}: the supervisor journal records a stop of the protected execution.`);
    }
    if (slot !== host && Array.isArray(seen.supervisor)) {
      // Supervisor rows do not name the workload; heartbeat receipts decide
      // whether one of these executions replaced it.
      const from = starts[slot.guest]?.before?.boottime_ns;
      for (const row of seen.supervisor) {
        if (row.boot === slot.boot_id && from && atLeast(row.deadline_ns, from)) otherHost.push(row.execution);
      }
    }
  }
  for (const [guest, clock] of Object.entries(clocks)) {
    if (clock?.error) missing.push(`${guest}: clock calibration ${clock.error}`);
  }

  const failures = { false_loss: falseLoss, replacement, stop, disruption };
  const failed = Object.values(failures).some(list => list.length);
  const verdict = failed ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  return { verdict, ...failures, blocked_loss: blockedLoss, missing, suspects, renewals, other_host_executions: [...new Set(otherHost)] };
}

export function defaultIo(receipt) {
  return {
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [receipt.build_sha256, slot.guest, slot.endpoint, operation, ...args], [],
      operation === 'proof4-receipts' || operation === 'proof4-supervisor' ? 30_000 : 7000, 4 << 20),
    soak: (slot, operation, ...args) => transfer(slot.guest, 'soak-guest',
      [receipt.build_sha256, slot.guest, operation, ...args], [], operation === 'conditions' ? 30_000 : 20_000, 4 << 20),
    hrtime: () => process.hrtime.bigint(),
    now: () => performance.now(),
    utc: () => new Date().toISOString(),
    sleep: (ms, signal) => sleep(ms, undefined, { signal }).catch(() => {}),
    mkdir: path => mkdirSync(path, { mode: 0o700 }),
    write: (path, text) => writeFileSync(path, text, { mode: 0o600, flag: 'wx' }),
    id: () => randomBytes(16).toString('hex'),
    signals: process,
  };
}

export async function runSoak({ receipt, hostName, workload, output, seconds, timingProfile }, io) {
  const { guests, host, controls } = soakPlan(receipt, hostName, workload, seconds, timingProfile !== undefined);
  const profile = timingProfile === undefined ? undefined : parseLossTimingProfile(timingProfile);
  const expectedTiming = profile && timingSummary(profile);
  const id = io.id();
  const abort = new AbortController();
  const onSignal = signal => {
    evidence.interrupted ??= { signal, utc: io.utc(), mac_ns: String(io.hrtime()) };
    abort.abort();
  };
  const onInt = () => onSignal('SIGINT');
  const onTerm = () => onSignal('SIGTERM');
  const evidence = {
    label, scope, revision: receipt.commit, build_sha256: receipt.build_sha256,
    installation_id: receipt.installation_id, id, workload, host: host.guest, seconds,
    round_s: soakLimits.round_s, profile: soakProfile, bootstrap_options: receipt.bootstrap_options,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint, targets }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint, targets })),
    checks: {}, starts: {}, heals: {}, rounds: [], receipts: {}, conditions: {}, clocks: {}, errors: [],
  };
  // Stamp the Mac's clock on both sides of every guest call.
  const timed = async (fn) => {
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
      requireSoak(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const calibrated = [host, ...controls];
  const calibrateAll = async () => Object.fromEntries(await Promise.all(calibrated.map(async slot => {
    try { return [slot.guest, await calibrate(slot)]; }
    catch (error) { return [slot.guest, { error: error.message }]; }
  })));
  // Each guest's journal lower bound is its own wall clock at preflight.
  const since = slot => String(BigInt(evidence.checks[slot.guest].at.realtime_ns) / 1_000_000_000n - 120n);

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  const attempted = [];
  let phase = 'preflight';
  let before = {};
  try {
    const states = await Promise.all(guests.map(slot => io.deploy(slot, 'status')));
    requireSoak(states.every((state, i) => state.boot_id === guests[i].boot_id && state.service_state === 'active'),
      'A guest boot or daemon changed since the deployment receipt.');
    const leader = states[0].raftLeader;
    requireSoak(leader?.status === 'known' && controls.some(slot => slot.node_id === leader.nodeId) &&
      states.slice(0, 4).every(state => state.raftLeader?.nodeId === leader.nodeId &&
        state.raftLeader?.term === leader.term), 'The four voters do not agree on one known leader.');
    evidence.leader_before = leader;
    evidence.loss_timing = Object.fromEntries(controls.map((slot, i) =>
      [slot.guest, states[i].lossTiming ?? { status: 'unknown' }]));
    if (expectedTiming) {
      requireSoak(expectedTiming.meshDrain && Object.values(evidence.loss_timing)
        .every(value => matchesProfile(value, expectedTiming)),
      'All four voters must have applied the exact measured loss profile with mesh drain bounds.');
    }
    const checks = await Promise.all(guests.map(slot => io.soak(slot, 'check', slot.management_ipv4)));
    checks.forEach((check, i) => {
      requireSoak(check.guest === guests[i].guest && check.address === guests[i].management_ipv4 &&
        check.at?.boot === guests[i].boot_id && ns.test(check.at?.realtime_ns ?? '') && Array.isArray(check.qdiscs),
      `${guests[i].guest}: the preflight returned an unexpected identity.`);
      requireSoak(soakLinkFor(check, guests),
        `${guests[i].guest}: the preflight reported an unexpected user-v2 link or gateway.`);
      evidence.checks[guests[i].guest] = check;
    });
    const leaderSlot = controls.find(slot => slot.node_id === leader.nodeId);
    const initial = await io.deploy(leaderSlot, 'proof4-receipts', workload, since(leaderSlot));
    const grant = initial.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      row.sender?.nodeId === host.node_id && row.hostBootId === host.boot_id && uuid.test(row.executionId ?? ''));
    requireSoak(grant, 'The leader has no renewal grant for this workload on the selected host.');
    requireSoak(!profile || Object.hasOwn(profile.executions, grant.executionId),
      'The applied loss profile does not cover the protected execution.');
    evidence.execution = grant.executionId;
    const running = await io.deploy(host, 'proof4-supervisor', grant.executionId, since(host));
    requireSoak(running.some(row => row.boot === host.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !running.some(row => row.stopped_ns) && (await io.deploy(host, 'proof4-scope', grant.executionId)).populated === true,
    'The protected execution has no live supervisor deadline or populated scope.');
    before = await calibrateAll();
    requireSoak(!abort.signal.aborted, 'Interrupted before the impairment started.');

    phase = 'soak';
    evidence.started_utc = io.utc();
    attempted.push(...guests);
    const starts = await Promise.all(guests.map(slot => timed(() =>
      io.soak(slot, 'start', slot.management_ipv4, id, String(seconds), ...slot.targets))));
    starts.forEach((start, i) => {
      const check = evidence.checks[guests[i].guest];
      if (start.error || start.value?.id !== id || start.value?.iface !== check.iface ||
          JSON.stringify(start.value?.link) !== JSON.stringify(check.link) ||
          JSON.stringify(start.value?.targets) !== JSON.stringify(guests[i].targets) ||
          !sameQdiscs(start.value?.original_qdiscs, check.qdiscs)) {
        evidence.errors.push(`${guests[i].guest}: impairment start failed: ${start.error ?? 'unexpected receipt'}`);
      } else {
        evidence.starts[guests[i].guest] = { ...start.value, mac_sent_ns: start.mac_sent_ns, mac_received_ns: start.mac_received_ns };
      }
    });
    // Observe only a fully applied impairment; a partial one is healed below.
    const began = io.now();
    const end = evidence.errors.length ? began : began + seconds * 1000;
    for (let index = 0; !abort.signal.aborted && io.now() < end; index++) {
      const due = began + index * soakLimits.round_s * 1000;
      if (io.now() < due) await io.sleep(Math.min(due, end) - io.now(), abort.signal);
      if (abort.signal.aborted || io.now() >= end) break;
      const samples = await Promise.all([...guests.map(slot => timed(() => io.deploy(slot, 'status'))),
        timed(() => io.deploy(host, 'proof4-scope', evidence.execution))]);
      const scopeSample = samples.pop();
      evidence.rounds.push({
        index, utc: samples[0].utc, mac_sent_ns: samples[0].mac_sent_ns, mac_received_ns: scopeSample.mac_received_ns,
        guests: samples.map(sample => sample.error ? { error: sample.error } : {
          boot_id: sample.value.boot_id, service_state: sample.value.service_state,
          lossTiming: sample.value.lossTiming ?? null,
          leader: sample.value.raftLeader ? { nodeId: sample.value.raftLeader.nodeId, term: sample.value.raftLeader.term } : null,
        }),
        scope: scopeSample.error ? { error: scopeSample.error } : { populated: scopeSample.value.populated },
      });
    }
  } catch (error) {
    if (phase === 'preflight') {
      evidence.status = 'refused';
      evidence.error = error.message;
    } else {
      evidence.errors.push(error.message);
    }
  } finally {
    // Heal every guest a start was sent to, even one whose reply was lost.
    const heals = await Promise.all(attempted.map(slot => timed(() => io.soak(slot, 'heal', slot.management_ipv4, id))));
    evidence.cleanup = {};
    heals.forEach((heal, i) => {
      const guest = attempted[i].guest;
      if (heal.error || heal.value?.id !== id) {
        evidence.cleanup[guest] = heal.error ?? 'unexpected receipt';
      } else {
        evidence.cleanup[guest] = 'removed';
        evidence.heals[guest] = { ...heal.value, mac_sent_ns: heal.mac_sent_ns, mac_received_ns: heal.mac_received_ns };
      }
    });
    evidence.finished_utc = io.utc();
  }

  try {
    if (evidence.status !== 'refused') {
      if (!abort.signal.aborted && evidence.execution) {
        const execution = evidence.execution;
        const scopeAfter = await timed(() => io.deploy(host, 'proof4-scope', execution));
        evidence.final_scope = scopeAfter.error ? { error: scopeAfter.error } : scopeAfter.value;
        const anchors = await calibrateAll();
        const supervisor = await timed(() => io.deploy(host, 'proof4-supervisor', execution, since(host)));
        evidence.supervisor = supervisor.error ? { error: supervisor.error } : supervisor.value;
        for (const slot of controls) {
          const rows = await timed(() => io.deploy(slot, 'proof4-receipts', workload, since(slot)));
          evidence.receipts[slot.guest] = rows.error ? { error: rows.error } : rows.value;
        }
        const seen = await Promise.all(guests.map(slot => timed(() => io.soak(slot, 'conditions', since(slot)))));
        seen.forEach((row, i) => { evidence.conditions[guests[i].guest] = row.error ? { error: row.error } : row.value; });
        for (const slot of calibrated) {
          const pair = { before: before[slot.guest], after: anchors[slot.guest] };
          try {
            requireSoak(pair.before && !pair.before.error && pair.after && !pair.after.error,
              pair.before?.error ?? pair.after?.error ?? 'missing');
            const clock = phase1ClockMapping(pair);
            const start = evidence.starts[slot.guest];
            const heal = evidence.heals[slot.guest];
            evidence.clocks[slot.guest] = { ...pair, impaired_from: start && clock.map(slot.boot_id, start.after.boottime_ns),
              impaired_until: heal && clock.map(slot.boot_id, heal.at.boottime_ns) };
          } catch (error) {
            evidence.clocks[slot.guest] = { ...pair, error: error.message };
          }
        }
      }
      evidence.result = assessSoak({
        expectedTiming,
        host, workload, execution: evidence.execution, controls, guests, seconds, rounds: evidence.rounds,
        starts: evidence.starts, heals: evidence.heals, checks: evidence.checks,
        receipts: Object.fromEntries(Object.entries(evidence.receipts).map(([guest, rows]) => [guest, Array.isArray(rows) ? rows : undefined])),
        conditions: Object.fromEntries(Object.entries(evidence.conditions).map(([guest, row]) => [guest, row?.error ? undefined : row])),
        supervisor: Array.isArray(evidence.supervisor) ? evidence.supervisor : undefined,
        finalScope: evidence.final_scope, clocks: evidence.clocks,
        interrupted: Boolean(evidence.interrupted), errors: evidence.errors,
      });
      evidence.status = evidence.result.verdict;
    }
  } finally {
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    const cleanup = Object.values(evidence.cleanup ?? {});
    evidence.cleanup_status = !cleanup.length ? 'not-started'
      : cleanup.every(state => state === 'removed') ? 'removed' : 'failed';
    io.write(join(output, 'soak.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

async function main([receiptPath, hostName, workload, output, seconds = String(soakLimits.default_s), timingPath]) {
  const receipt = JSON.parse(read(receiptPath, 262144));
  requireSoak(/^[1-9][0-9]*$/.test(seconds), 'Expected the soak duration in whole seconds.');
  const timingProfile = timingPath === undefined ? undefined : read(timingPath, 1 << 20);
  const evidence = await runSoak({ receipt, hostName, workload, output, seconds: Number(seconds), timingProfile }, defaultIo(receipt));
  const { verdict, false_loss, replacement, stop, disruption, missing, renewals } = evidence.result;
  console.log(JSON.stringify({ label, status: evidence.status, cleanup: evidence.cleanup_status,
    false_loss: false_loss.length, blocked_loss: evidence.result.blocked_loss.length,
    replacement: replacement.length, stop: stop.length,
    disruption: disruption.length, missing: missing.length, renewals, evidence: join(output, 'soak.json') }));
  if (evidence.cleanup_status === 'failed') {
    console.error('lab soak: could not confirm removal on every guest; each guest timer removes it',
      `${soakLimits.cleanup_margin_s} s after the requested duration.`);
    return 1;
  }
  return exitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab soak:', error.message);
    process.exitCode = 1;
  });
}
