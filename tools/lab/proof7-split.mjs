// Phase 1 item 7, first part, as a managed guest rehearsal (D106): two
// control voters split from each other with no pending loss pin. On the
// two-voter phase1 lab with ordinary renewal and protected host failover,
// lab fault-group cuts c1 from c2 on their direct user-v2 and routed
// WireGuard paths. Both hosts keep their paths to both voters and the Mac
// keeps its management access. The runner watches past the 90 s lease, heals
// the cut and waits for renewed grants. Guests are read only through
// read-only verbs. See tools/lab/cluster.md#rehearse-a-two-voter-split-proof-7.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, constants, fstatSync, mkdirSync, openSync, readSync, realpathSync, writeFileSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { labSlotsReady, parseRunLog } from './host-loss.mjs';
import { phase1ClockCapture, phase1ClockMapping } from './phase1-evidence.mjs';
import { read, transfer } from './phase1-transfer.mjs';

export const proof7SplitLimits = Object.freeze({
  cut_min_s: 150, cut_max_s: 300, cut_default_s: 240, lease_s: 90, loss_margin_s: 15, round_s: 3, settle_s: 6,
  ready_s: 60, heal_wait_s: 90, renew_wait_s: 90, cut_end_margin_s: 10, child_margin_s: 30, ping_count: 5,
});
export const proof7SplitExitCodes = Object.freeze({ passed: 0, failed: 1, inconclusive: 3, refused: 1 });
const label = 'linux-arm64-two-voter-split';
const scope = 'D106 Linux rehearsal on one Mac: two control voters and two VM hosts in nested-KVM guests. ' +
  'The split is a lab packet cut inside the guests.';
export const proof7SplitClaim = Object.freeze({
  proves: [
    'With the two control voters cut from each other on their direct and mesh paths and both hosts still reaching ' +
      'both voters, the host kept its running protected execution past its last ordinary grant on continuation ' +
      'evidence its supervisor verified and accepted.',
    'Neither voter recorded a loss, no replacement execution started, and both voters kept the deployed renewal ' +
      'roster pin with no membership change.',
    'After the heal, a leader granted the same execution an ordinary renewal again.',
  ],
  does_not_prove: [
    'That no voter held a durable loss pin. Neither local status nor any journal reports pins, so the no-pin premise ' +
      'rests on indirect evidence.',
    'Which voter\'s promise the host used. The supervisor journal records the new deadline, not the promise issuers.',
    'The repeat with a pin, the power-off, recovery by approval or the rejoin in item 7.',
    'Real machines, real clocks or a home network (D106).',
  ],
});
// What the logs cannot show, named separately from the verdict.
export const proof7SplitInstrumentation = Object.freeze([
  'A read-only report of each voter\'s unresolved historical loss pins (log index and host), for example in ' +
    'canaverald status --local, to show the no-pin premise directly.',
  'A supervisor vm_placement_evidence event for an accepted continuation that names the promise issuers and the ' +
    'heartbeat send time, so the new deadline is attributed without inferring it from absent grants.',
  'A voter journal record when it signs a reserved promise (issuer, host, execution and challenge).',
]);
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const ns = /^(0|[1-9][0-9]{0,19})$/;
const invocation = /^[0-9a-f]{32}$/;
const overlay = /^[0-9a-f:]{2,39}$/;
const slots = ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-h1', 'cnv-lab-h2'];
const endpoints = ['198.18.124.1', '198.18.124.2', '198.18.124.5', '198.18.124.6'];
const labPath = fileURLToPath(new URL('./lab', import.meta.url));
const seconds = n => BigInt(n) * 1_000_000_000n;
const big = value => (typeof value === 'string' && ns.test(value) ? BigInt(value) : null);
const maxOf = values => values.reduce((a, b) => (a > b ? a : b));
const journalNs = us => (/^[1-9][0-9]*$/.test(String(us ?? '')) ? String(us) + '000' : null);
const sinceOf = realtime => String(BigInt(realtime) / 1_000_000_000n - 120n);
const sameUnit = (a, b) => a?.invocation && a.invocation === b?.invocation;

function requireSplit(condition, message) {
  if (!condition) throw new Error(message);
}

const options = ['receipt', 'workload', 'cut-s'];

export function parseProof7SplitArgs(argv) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    requireSplit(options.includes(match[1]) && !Object.hasOwn(flags, match[1]) && match[2] !== '',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  requireSplit(positional.length === 1 && positional[0] && !positional[0].startsWith('-'),
    'Expected one new evidence directory after the options.');
  for (const name of options.slice(0, 2)) requireSplit(flags[name], `--${name} is required.`);
  let cutS;
  if (Object.hasOwn(flags, 'cut-s')) {
    requireSplit(/^[1-9][0-9]{0,3}$/.test(flags['cut-s']), '--cut-s takes whole seconds.');
    cutS = Number(flags['cut-s']);
  }
  return { receiptPath: flags.receipt, workload: flags.workload, cutS, output: positional[0] };
}

const link = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$/.test(value) && value !== 'lo';
const meshRecord = mesh => typeof mesh?.namespace === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/.test(mesh.namespace) &&
  link(mesh.host_link) && link(mesh.interface) && Number.isSafeInteger(mesh.port) && mesh.port > 0 && mesh.port <= 65535;
const revisionRecord = value => Number.isSafeInteger(value?.term) && Number.isSafeInteger(value.index) &&
  typeof value.leader === 'string' && uuid.test(value.leader);

export function proof7SplitPlan(receipt, { workload, cutS, receiptPath }) {
  requireSplit(receipt?.voters === 2, 'Proof 7 needs a deployed receipt that records two voters (--voters=2).');
  requireSplit(receipt.status === 'deployed' && /^[a-f0-9]{64}$/.test(receipt.build_sha256 ?? '') &&
    /^[a-f0-9]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests) && receipt.guests.length === slots.length &&
    receipt.guests.every((slot, i) => slot.guest === slots[i] && slot.expected_role === (i < 2 ? 'control' : 'host') &&
      uuid.test(slot.boot_id ?? '') && uuid.test(slot.node_id ?? '') &&
      /^192\.168\.104\.([1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-4])$/.test(slot.management_ipv4 ?? '') &&
      slot.mesh?.endpoint === endpoints[i] && meshRecord(slot.mesh) &&
      (i < 2 ? Number.isSafeInteger(slot.raft_port) && slot.raft_port > 0 && slot.raft_port <= 65535
        : slot.raft_port === null)) &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === slots.length &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === slots.length,
  'Expected a deployed receipt with exactly cnv-lab-c1, c2, h1 and h2.');
  const guests = receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4, endpoint: slot.mesh.endpoint,
  }));
  const voters = guests.slice(0, 2);
  const hosts = guests.slice(2);
  const set = receipt.roster?.membership?.voterSets;
  requireSplit(Array.isArray(set) && set.length === 1 && Array.isArray(set[0]) && set[0].length === 2 &&
    voters.every(slot => set[0].includes(slot.node_id)), 'The receipt roster is not exactly c1 and c2.');
  requireSplit(receipt.bootstrap_options?.ordinaryRenewal === true && receipt.bootstrap_options.protectedHostFailover === true,
    'Proof 7 needs a deployment with --ordinary-renewal and --protected-host-failover.');
  const pins = receipt.renewal_pins;
  requireSplit(revisionRecord(pins?.revision) && Array.isArray(pins.voters) && pins.voters.length === 2 &&
    voters.every(slot => pins.voters.some(row => row.guest === slot.guest && row.node_id === slot.node_id &&
      row.membership_changed === false && JSON.stringify(row.revision) === JSON.stringify(pins.revision))),
  'The receipt must record both voters\' settled renewal roster pins.');
  requireSplit(typeof workload === 'string' && uuid.test(workload), 'Expected the replica reservation UUID from workloadId.');
  cutS ??= proof7SplitLimits.cut_default_s;
  requireSplit(Number.isSafeInteger(cutS) && cutS >= proof7SplitLimits.cut_min_s && cutS <= proof7SplitLimits.cut_max_s,
    `--cut-s is ${proof7SplitLimits.cut_min_s} to ${proof7SplitLimits.cut_max_s} seconds.`);
  requireSplit(typeof receiptPath === 'string' && isAbsolute(receiptPath), 'Expected the absolute receipt path.');
  return {
    guests, voters, hosts, workload, cutS, receiptPath, rosterRevision: pins.revision,
    receipt: { commit: receipt.commit, build_sha256: receipt.build_sha256, installation_id: receipt.installation_id },
  };
}

// The guest verbs are existing read-only helpers: phase1-deploy-guest for
// identity, status, units and clocks; drain-move-guest for host scopes,
// supervisor records, receipts and loss conditions; pause-expiry-guest for
// pings. Faults go only through lab fault-group and fault-heal.
export function defaultIo(receipt) {
  const pin = receipt.build_sha256;
  return {
    deploy: (slot, operation, ...args) => transfer(slot.guest, 'phase1-deploy-guest',
      [pin, slot.guest, slot.endpoint, operation, ...args], [], operation === 'inspect' ? 30_000 : 10_000, 4 << 20),
    guest: (slot, operation, ...args) => transfer(slot.guest, 'drain-move-guest',
      [pin, slot.guest, slot.management_ipv4, receipt.installation_id, slot.node_id, operation, ...args], [],
      ['supervisor', 'receipts', 'conditions'].includes(operation) ? 30_000 : 20_000, 4 << 20),
    ping: (slot, kind, address, count) => transfer(slot.guest, 'pause-expiry-guest',
      [pin, slot.guest, slot.endpoint, 'ping', kind, address, String(count)], [], 30_000, 4096),
    lab(args, base) {
      const out = openSync(base + '.stdout', 'wx', 0o600);
      const err = openSync(base + '.stderr', 'wx', 0o600);
      try {
        const child = spawn(labPath, args, { stdio: ['ignore', out, err] });
        return { done: new Promise(resolve => {
          child.once('error', error => resolve({ code: null, error: error.message }));
          child.once('close', (code, signal) => resolve({ code, signal }));
        }) };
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
    signals: process,
  };
}

// Only these status fields leave the runner's memory for the evidence file.
const statusRecord = state => ({
  boot_id: state?.boot_id ?? null, service_state: state?.service_state ?? null,
  daemonRunning: state?.daemonRunning ?? null, raftRunning: state?.raftRunning ?? null,
  raftLeader: state?.raftLeader ?? null, renewalRosterPin: state?.renewalRosterPin ?? null,
  bootstrapOptions: state?.bootstrapOptions ?? null,
});
const sameRevision = (a, b) => revisionRecord(a) && revisionRecord(b) && a.term === b.term && a.index === b.index &&
  a.leader === b.leader;
// Why a status shows another renewal authority than the deployed pin, or null.
export function authorityChange(state, revision) {
  const pin = state?.renewalRosterPin;
  if (pin == null) return null;
  if (pin.membershipChanged === true) return 'a latched membership change';
  if (!sameRevision(pin.revision, revision)) return 'a different renewal roster pin';
  return null;
}
const agreedLeader = states => {
  const [a, b] = states.map(state => state?.raftLeader);
  return a?.status === 'known' && b?.status === 'known' && a.nodeId === b.nodeId && a.term === b.term ? a : null;
};

export async function runProof7Split(plan, io, output) {
  const { guests, voters, hosts, workload } = plan;
  const [c1, c2] = voters;
  const abort = new AbortController();
  const children = [];
  const evidence = {
    label, scope, claim: proof7SplitClaim, instrumentation_needed: proof7SplitInstrumentation, run_id: io.id(),
    revision: plan.receipt.commit, build_sha256: plan.receipt.build_sha256, installation_id: plan.receipt.installation_id,
    receipt_path: plan.receiptPath, workload, cut_s: plan.cutS, roster_revision: plan.rosterRevision,
    guests: guests.map(({ guest, role, node_id, boot_id, management_ipv4, endpoint }) =>
      ({ guest, role, node_id, boot_id, management_ipv4, endpoint })),
    identities: { before: {}, after: {} }, statuses: { before: {} }, scopes: { before: {}, after: {} }, pings: [],
    faults: {}, rounds: [], heal_rounds: [], receipts: {}, supervisor: {}, conditions: {}, clocks: {}, errors: [],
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
  const settled = async fn => {
    const result = await timed(fn);
    return result.error ? { error: result.error } : result.value;
  };
  const calibrate = async slot => {
    const { discipline } = await io.deploy(slot, 'proof4-clock');
    const capture = phase1ClockCapture(slot.boot_id, discipline, io.hrtime);
    for (;;) {
      let pending;
      capture.request(() => { pending = io.deploy(slot, 'proof4-clock'); });
      const sample = await pending;
      requireSplit(JSON.stringify(sample.discipline) === JSON.stringify(discipline),
        'Guest clock discipline changed within a calibration.');
      const anchor = capture.receive(sample);
      if (anchor) return anchor;
    }
  };
  const since = {};
  const dir = name => join(output, name);
  const startFault = (key, args) => {
    const record = { command: ['tools/lab/lab', ...args], mac_spawned_ns: String(io.hrtime()), utc_spawned: io.utc() };
    evidence.faults[key] = record;
    const done = io.lab(args, dir(key)).done.then(result => result, error => ({ code: null, error: error.message }))
      .then(result => {
        Object.assign(record, { exit_code: result.code, ...(result.signal && { signal: result.signal }),
          ...(result.error && { error: result.error }), mac_exited_ns: String(io.hrtime()), utc_exited: io.utc() });
        return result;
      });
    children.push(done);
    return { record, done, settled: () => Object.hasOwn(record, 'mac_exited_ns') };
  };
  const waitFor = async (check, ms, message) => {
    const end = io.hrtime() + BigInt(ms) * 1_000_000n;
    while (!abort.signal.aborted && io.hrtime() < end) {
      const result = await check();
      if (result) return result;
      await io.sleep(500, abort.signal);
    }
    throw new Error(abort.signal.aborted ? 'Interrupted.' : message);
  };
  let overlays;
  let targetSlot;
  const ping = async (stage, from, to, kind, address) => {
    const result = await timed(() => io.ping(from, kind, address, proof7SplitLimits.ping_count));
    const row = { stage, from: from.guest, to: to.guest, kind, address, mac_sent_ns: result.mac_sent_ns,
      mac_received_ns: result.mac_received_ns, ...(result.error ? { error_call: result.error } : result.value) };
    evidence.pings.push(row);
    return row;
  };
  // The split pair on both paths, then every host to every voter directly.
  // The overlay from the hosts to the voters is recorded as a note only.
  const pingSet = async stage => {
    await ping(stage, c1, c2, 'underlay', c2.management_ipv4);
    await ping(stage, c2, c1, 'underlay', c1.management_ipv4);
    await ping(stage, c1, c2, 'overlay', overlays[c1.guest][c2.guest]);
    await ping(stage, c2, c1, 'overlay', overlays[c2.guest][c1.guest]);
    for (const host of hosts) {
      for (const voter of voters) await ping(stage, host, voter, 'underlay', voter.management_ipv4);
    }
    for (const voter of voters) await ping(stage, targetSlot, voter, 'overlay', overlays[targetSlot.guest][voter.guest]);
  };
  const readStatuses = async () => Object.fromEntries(await Promise.all(voters.map(async slot => {
    const result = await timed(() => io.deploy(slot, 'status'));
    return [slot.guest, result.error ? { error: result.error, mac_sent_ns: result.mac_sent_ns }
      : { ...statusRecord(result.value), mac_sent_ns: result.mac_sent_ns, mac_received_ns: result.mac_received_ns }];
  })));
  const readScopes = async () => Object.fromEntries(await Promise.all(hosts.map(async slot => {
    const result = await timed(() => io.guest(slot, 'host'));
    const value = result.value;
    return [slot.guest, result.error || !Array.isArray(value?.scopes) ? { error: result.error ?? 'invalid host read' }
      : { scopes: value.scopes, before: value.before, after: value.after, mac_sent_ns: result.mac_sent_ns,
        mac_received_ns: result.mac_received_ns }];
  })));

  io.mkdir(output);
  io.signals.on('SIGINT', onInt);
  io.signals.on('SIGTERM', onTerm);
  let phase = 'preflight';
  let cut;
  try {
    const inspected = await Promise.all(guests.map(slot => io.deploy(slot, 'inspect')));
    inspected.forEach((row, i) => requireSplit(row?.build_sha256 === plan.receipt.build_sha256 &&
      row.address === guests[i].management_ipv4 && row.boot_id === guests[i].boot_id && row.active === true &&
      row.identity?.installation_id === plan.receipt.installation_id && row.identity?.node_id === guests[i].node_id &&
      row.pending === false && row.replacing_build === false,
    `${guests[i].guest} is not the receipt's active, owned deployment.`));
    const states = await Promise.all(guests.map(slot => io.deploy(slot, 'status')));
    const units = await Promise.all(guests.map(slot => io.deploy(slot, 'host-loss-units')));
    guests.forEach((slot, i) => {
      requireSplit(states[i].boot_id === slot.boot_id && states[i].service_state === 'active' &&
        units[i].boot_id === slot.boot_id && units[i].core?.active === 'active' && invocation.test(units[i].core.invocation ?? '') &&
        (slot.role !== 'host' || (units[i].supervisor?.active === 'active' && invocation.test(units[i].supervisor.invocation ?? ''))) &&
        ns.test(units[i].realtime_ns ?? ''), `${slot.guest}: boot, daemon or supervisor differs from a live deployment.`);
      evidence.identities.before[slot.guest] = { boot_id: units[i].boot_id, realtime_ns: units[i].realtime_ns,
        core: units[i].core, supervisor: units[i].supervisor };
      since[slot.guest] = sinceOf(units[i].realtime_ns);
    });
    for (const slot of voters) {
      const state = states[guests.indexOf(slot)];
      evidence.statuses.before[slot.guest] = statusRecord(state);
      requireSplit(state.bootstrapOptions?.ordinaryRenewal === true && state.bootstrapOptions.protectedHostFailover === true,
        `${slot.guest}: local status does not show ordinary renewal and protected host failover.`);
      requireSplit(state.renewalRosterPin != null && authorityChange(state, plan.rosterRevision) === null,
        `${slot.guest}: the renewal roster pin is not the receipt's settled revision.`);
    }
    const leader = agreedLeader(voters.map(slot => states[guests.indexOf(slot)]));
    requireSplit(leader && voters.some(slot => slot.node_id === leader.nodeId), 'c1 and c2 do not agree on one known leader.');
    evidence.leader_before = leader;
    const leaderSlot = voters.find(slot => slot.node_id === leader.nodeId);
    const rows = await io.guest(leaderSlot, 'receipts', workload, since[leaderSlot.guest]);
    const grant = rows.findLast(row => row.stage === 'renewal' && row.outcome === 'granted' &&
      hosts.some(host => row.sender?.nodeId === host.node_id && row.hostBootId === host.boot_id) &&
      uuid.test(row.executionId ?? ''));
    requireSplit(grant, 'The leader has no renewal grant for this workload from either host.');
    requireSplit(!rows.some(row => row.executionId !== grant.executionId && row.outcome === 'granted'),
      'Another execution of this workload holds a recent grant.');
    const target = hosts.find(host => host.node_id === grant.sender.nodeId);
    const other = hosts.find(host => host !== target);
    evidence.execution = grant.executionId;
    evidence.target = target.guest;
    evidence.other_host = other.guest;
    targetSlot = target;
    const supervised = await io.guest(target, 'supervisor', since[target.guest]);
    evidence.supervisor.before = supervised;
    requireSplit(Array.isArray(supervised) && supervised.some(row => row.event === 'deadline' &&
      row.execution === grant.executionId && row.boot === target.boot_id && ns.test(row.deadline_ns ?? '')) &&
      !supervised.some(row => row.event === 'stop' && row.execution === grant.executionId),
    'The target supervisor has no live deadline for the protected execution.');
    const scopes = await readScopes();
    evidence.scopes.before = scopes;
    const populated = (read, execution) => read?.scopes?.some(row => row.execution === execution && row.populated === true);
    requireSplit(populated(scopes[target.guest], grant.executionId) && !scopes[other.guest]?.error &&
      !populated(scopes[other.guest], grant.executionId),
    'The protected execution\'s scope is not populated on the target host alone.');
    overlays = {};
    for (const slot of [c1, c2, target]) {
      const state = states[guests.indexOf(slot)];
      overlays[slot.guest] = {};
      for (const peer of voters.filter(voter => voter !== slot)) {
        overlays[slot.guest][peer.guest] = state.mesh?.peers?.find(row => row.nodeId === peer.node_id)?.overlayAddress;
      }
    }
    requireSplit([overlays[c1.guest][c2.guest], overlays[c2.guest][c1.guest], overlays[target.guest][c1.guest],
      overlays[target.guest][c2.guest]].every(address => overlay.test(address ?? '')),
    'The voters and the target host do not report each other\'s overlay addresses.');
    evidence.overlays = overlays;
    await pingSet('before');
    requireSplit(evidence.pings.every(row => row.received > 0),
      'A pre-test ping failed; the split pair, a host\'s path or the mesh is not available.');
    for (const slot of guests) evidence.clocks[slot.guest] = { before: await calibrate(slot) };
    await io.sleep(proof7SplitLimits.settle_s * 1000, abort.signal);
    requireSplit(!abort.signal.aborted, 'Interrupted before any fault.');

    // Cut c1 from c2 on both paths. The guest deadline removes the rules
    // even if the Mac loses contact; the heal ends the cut early.
    phase = 'cut';
    evidence.started_utc = io.utc();
    cut = startFault('cut', ['fault-group', c1.guest, c2.guest, 'paths', plan.receiptPath, dir('cut'), String(plan.cutS)]);
    await waitFor(() => {
      const log = parseRunLog(io.readText(join(dir('cut'), 'run.log')));
      if (cut.settled()) throw new Error('The cut ended before it was confirmed.');
      if (invocation.test(log.id ?? '') &&
          new RegExp(` id=${log.id} ready$`, 'm').test(io.readText(join(dir('cut'), c1.guest + '.log')))) {
        cut.record.id = log.id;
        cut.record.mac_confirmed_ns = String(io.hrtime());
        return true;
      }
    }, proof7SplitLimits.ready_s * 1000, 'The cut was not confirmed active.');

    // Watch both voters, all four units and both hosts' scopes through the
    // lease and beyond, while the cut holds.
    phase = 'observe';
    const confirmed = BigInt(cut.record.mac_confirmed_ns);
    const cutEnd = confirmed + seconds(plan.cutS - proof7SplitLimits.cut_end_margin_s);
    const pastLease = confirmed + seconds(proof7SplitLimits.lease_s + proof7SplitLimits.loss_margin_s);
    let pinged = false;
    for (let index = 0; !abort.signal.aborted && io.hrtime() < cutEnd; index++) {
      const round = { index, utc: io.utc(), mac_sent_ns: String(io.hrtime()) };
      const [status, unitRows, scopeRows] = await Promise.all([
        readStatuses(),
        Promise.all(guests.map(slot => settled(() => io.deploy(slot, 'host-loss-units')))),
        readScopes(),
      ]);
      round.status = status;
      round.units = Object.fromEntries(guests.map((slot, i) => [slot.guest, unitRows[i].error ? unitRows[i]
        : { boot_id: unitRows[i].boot_id, core: unitRows[i].core, supervisor: unitRows[i].supervisor }]));
      round.scopes = scopeRows;
      round.mac_received_ns = String(io.hrtime());
      evidence.rounds.push(round);
      if (!pinged && io.hrtime() > pastLease) {
        pinged = true;
        await pingSet('split');
      }
      await io.sleep(proof7SplitLimits.round_s * 1000, abort.signal);
    }
  } catch (error) {
    if (phase === 'preflight') {
      evidence.status = 'refused';
      evidence.error = error.message;
    } else {
      evidence.errors.push(`${phase}: ${error.message}`);
    }
  }

  try {
    if (evidence.status !== 'refused') {
      phase = 'heal';
      // Heal first, even after an interruption.
      if (cut && !cut.settled()) {
        cut.record.mac_heal_requested_ns = String(io.hrtime());
        if (cut.record.id) {
          const heal = startFault('heal', ['fault-heal', cut.record.id]);
          await Promise.race([heal.done, io.sleep(proof7SplitLimits.heal_wait_s * 1000)]);
        }
      }
      if (!evidence.interrupted && evidence.execution) {
        // Wait for the voters to agree on a leader and for that leader to
        // grant the same execution an ordinary renewal after the heal.
        phase = 'renew';
        // Grants already journalled at the first read do not count, so the
        // wait ends on a grant decided after the heal. The assessment places
        // every grant on the Mac's timeline.
        const end = io.hrtime() + seconds(proof7SplitLimits.renew_wait_s);
        const seen = {};
        while (!abort.signal.aborted && io.hrtime() < end) {
          const status = await readStatuses();
          const round = { utc: io.utc(), mac_sent_ns: String(io.hrtime()), status };
          evidence.heal_rounds.push(round);
          const leader = agreedLeader(voters.map(slot => status[slot.guest]));
          const leaderSlot = leader && voters.find(slot => slot.node_id === leader.nodeId);
          if (leaderSlot) {
            const rows = await settled(() => io.guest(leaderSlot, 'receipts', workload, since[leaderSlot.guest]));
            round.leader = leaderSlot.guest;
            const count = Array.isArray(rows) ? rows.filter(row => row.stage === 'renewal' && row.outcome === 'granted' &&
              row.executionId === evidence.execution && row.raftRoleSampledAfterDecision === 'leader').length : null;
            round.renewed = count !== null && Object.hasOwn(seen, leaderSlot.guest) && count > seen[leaderSlot.guest];
            if (count !== null) seen[leaderSlot.guest] ??= count;
            if (round.renewed) break;
          }
          await io.sleep(proof7SplitLimits.round_s * 1000, abort.signal);
        }
        if (overlays) await pingSet('healed');
        phase = 'collect';
        for (const slot of guests) {
          const unit = await settled(() => io.deploy(slot, 'host-loss-units'));
          evidence.identities.after[slot.guest] = unit.error ? unit
            : { boot_id: unit.boot_id, core: unit.core, supervisor: unit.supervisor };
        }
        evidence.scopes.after = await readScopes();
        for (const slot of voters) {
          evidence.receipts[slot.guest] = await settled(() => io.guest(slot, 'receipts', workload, since[slot.guest]));
          evidence.conditions[slot.guest] = await settled(() => io.guest(slot, 'conditions', since[slot.guest]));
        }
        for (const slot of hosts) evidence.supervisor[slot.guest] = await settled(() => io.guest(slot, 'supervisor', since[slot.guest]));
        // Second anchors after every read, so collected events lie inside them.
        for (const slot of guests) {
          if (!evidence.clocks[slot.guest]?.before) continue;
          try { evidence.clocks[slot.guest].after = await calibrate(slot); }
          catch (error) { evidence.clocks[slot.guest].error = error.message; }
        }
      }
    }
  } catch (error) {
    evidence.errors.push(`${phase}: ${error.message}`);
  } finally {
    if (children.length) await Promise.race([Promise.all(children), io.sleep(proof7SplitLimits.child_margin_s * 1000)]);
    for (const [key, record] of Object.entries(evidence.faults)) {
      if (key !== 'heal') record.run_log = parseRunLog(io.readText(join(output, key, 'run.log')));
      record.id ??= record.run_log?.id;
    }
    io.signals.off('SIGINT', onInt);
    io.signals.off('SIGTERM', onTerm);
    if (evidence.status !== 'refused') {
      evidence.result = assessProof7Split(plan, evidence);
      evidence.status = evidence.result.verdict;
    }
    evidence.cleanup = proof7SplitCleanup(evidence);
    evidence.finished_utc = io.utc();
    io.write(join(output, 'proof7-split.json'), JSON.stringify(evidence, null, 2) + '\n');
  }
  if (evidence.status === 'refused') throw new Error(evidence.error);
  return evidence;
}

export function proof7SplitCleanup(evidence) {
  const cut = evidence.faults?.cut;
  const result = { cut: 'none' };
  if (cut) result.cut = cut.exit_code === 0 && cut.run_log?.status === '0' ? 'confirmed' : 'unconfirmed';
  result.status = result.cut === 'unconfirmed' ? 'unconfirmed' : 'confirmed';
  return result;
}

// The no-pin premise. No status field or journal reports a voter's loss
// pins, so the best this rehearsal can show is the absence of any loss
// activity around the split: a pin needs a stored loss, and a loss needs a
// suspect host and a leader attempt, which the voters journal.
const lossActivity = new Set(['protected_host_suspect', 'loss_raft_admission_refused', 'protected_host_loss_recorded']);
export function proof7SplitPremise(plan, evidence) {
  const rows = [];
  const unread = [];
  for (const slot of plan.voters) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen)) { unread.push(slot.guest); continue; }
    for (const row of seen) if (lossActivity.has(row.condition)) rows.push(`${slot.guest}: ${row.condition} for ${row.node}`);
  }
  const windows = Object.fromEntries(plan.voters.map(slot => [slot.guest,
    evidence.identities?.before?.[slot.guest]?.realtime_ns ? `${sinceOf(evidence.identities.before[slot.guest].realtime_ns)}s` : null]));
  if (unread.length) {
    return { status: 'unshown', reason: `No loss conditions were read from ${unread.join(', ')}.`, activity: rows, windows };
  }
  if (rows.length) {
    return { status: 'doubtful', reason: 'A voter journalled loss activity around the split, so a stored loss and its ' +
      'pin cannot be excluded.', activity: rows, windows };
  }
  return { status: 'indirect', reason: 'Neither voter journalled a suspect host, a loss attempt or a recorded loss ' +
    'in its journal window on this boot. Pins are durable and not reported, so a pin from an earlier boot or before ' +
    'the window is not excluded.', activity: rows, windows };
}

// Definite failures first; then any missing or unproven evidence makes the
// run inconclusive. A pass needs every check.
export function assessProof7Split(plan, evidence) {
  const { voters, hosts, guests } = plan;
  const [c1, c2] = voters;
  const failures = [];
  const missing = [...(evidence.errors ?? [])];
  const notes = [];
  if (evidence.interrupted) missing.push(`Interrupted by ${evidence.interrupted.signal}.`);
  const target = hosts.find(slot => slot.guest === evidence.target);
  const execution = evidence.execution;
  const clocks = {};
  for (const slot of guests) {
    const pair = evidence.clocks?.[slot.guest];
    try {
      requireSplit(pair?.before && pair?.after && !pair.error, pair?.error ?? 'missing calibration');
      clocks[slot.guest] = phase1ClockMapping({ before: pair.before, after: pair.after });
    } catch (error) {
      missing.push(`${slot.guest}: clock calibration ${error.message}`);
    }
  }
  const map = (slot, value, clock = 'boottime_ns') => {
    try { return value == null ? null : clocks[slot.guest]?.map(slot.boot_id, String(value), clock) ?? null; } catch { return null; }
  };
  const rounds = evidence.rounds ?? [];

  // The cut on the Mac's timeline.
  let cutWindow = null;
  const cut = evidence.faults?.cut;
  if (big(cut?.mac_confirmed_ns) !== null && cut.run_log?.mode === 'paths' && cut.run_log.from === c1.guest &&
      cut.run_log.to === c2.guest && cut.id) {
    const ends = [cut.mac_heal_requested_ns, cut.mac_exited_ns].map(big).filter(value => value !== null);
    ends.push(BigInt(cut.mac_confirmed_ns) + seconds(plan.cutS));
    cutWindow = { from: BigInt(cut.mac_confirmed_ns), end: ends.reduce((a, b) => (a < b ? a : b)) };
  } else {
    missing.push('The cut between cnv-lab-c1 and cnv-lab-c2 was not confirmed active.');
  }
  const inCut = at => cutWindow && at && BigInt(at.earliest_ns) > cutWindow.from && BigInt(at.latest_ns) < cutWindow.end;
  const roundInCut = round => cutWindow && big(round.mac_sent_ns) > cutWindow.from && big(round.mac_received_ns) < cutWindow.end;

  // Paths: the split pair cut both ways on both paths, and every host still
  // reaches both voters directly, inside the cut. Then the pair heals.
  const pick = (stage, from, to, kind) => (evidence.pings ?? []).find(row => row.stage === stage && row.from === from.guest &&
    row.to === to.guest && row.kind === kind);
  const placedPing = (slot, row) => {
    if (!row || row.error_call || row.boot !== slot.boot_id) return null;
    const from = map(slot, row.started_boottime_ns);
    const to = big(row.finished_boottime_ns) === null ? null : map(slot, String(BigInt(row.finished_boottime_ns) + 10_000_000n));
    return from && to ? { earliest_ns: from.earliest_ns, latest_ns: to.latest_ns } : null;
  };
  let splitHeld = true;
  for (const [from, to] of [[c1, c2], [c2, c1]]) {
    for (const kind of ['underlay', 'overlay']) {
      const row = pick('split', from, to, kind);
      const at = placedPing(from, row);
      if (row && !row.error_call && row.received > 0 && inCut(at)) {
        splitHeld = false;
        missing.push(`A ${kind} ping ${from.guest} to ${to.guest} succeeded during the split; the cut did not hold.`);
      } else if (!(row && !row.error_call && row.received === 0 && inCut(at))) {
        splitHeld = false;
        missing.push(`The ${kind} path ${from.guest} to ${to.guest} is not shown cut inside the split.`);
      }
    }
  }
  for (const host of hosts) {
    for (const voter of voters) {
      const row = pick('split', host, voter, 'underlay');
      if (!(row && !row.error_call && row.received > 0 && inCut(placedPing(host, row)))) {
        missing.push(`The direct path ${host.guest} to ${voter.guest} is not shown available inside the split.`);
      }
    }
  }
  if (target) {
    for (const voter of voters) {
      const row = pick('split', target, voter, 'overlay');
      if (row) notes.push(`During the split the mesh ping ${target.guest} to ${voter.guest} ${row.received > 0 ? 'succeeded' : 'failed'}.`);
    }
  }
  for (const [from, to] of [[c1, c2], [c2, c1]]) {
    const row = pick('healed', from, to, 'underlay');
    if (!(row && !row.error_call && row.received > 0)) missing.push(`The direct path ${from.guest} to ${to.guest} is not shown healed.`);
  }

  // Grants. Every grant to the execution is journalled by the voter that
  // decided it, with the deadline the host arms: its send time plus the lease.
  const grants = [];
  const replacements = [];
  for (const slot of voters) {
    const rows = evidence.receipts?.[slot.guest];
    if (!Array.isArray(rows)) { missing.push(`${slot.guest}: no heartbeat receipts.`); continue; }
    for (const row of rows) {
      if (row.workloadId !== plan.workload) continue;
      const at = row.received?.boot_id === slot.boot_id ? map(slot, row.received.boot_ns) : null;
      if (row.executionId !== execution) {
        if (['granted', 'ready'].includes(row.outcome)) replacements.push(`${slot.guest} answered ${row.stage} ${row.outcome} for execution ${row.executionId}.`);
        continue;
      }
      if (row.outcome === 'granted') grants.push({ slot, row, at, deadline: big(row.grantDeadlineHostBootNs) });
    }
  }
  if (replacements.length) failures.push(`Another execution of the workload was authorized: ${replacements.join(' ')}`);
  const during = grants.filter(grant => inCut(grant.at));
  if (during.length) {
    const text = during.map(grant => `${grant.slot.guest} ${grant.row.stage}`).join(', ');
    if (splitHeld && cutWindow) failures.push(`A voter granted the execution while the voters were split: ${text}.`);
    else missing.push(`A voter granted the execution inside the cut window, which the cut is not shown to have split: ${text}.`);
  }
  const afterCut = grant => cutWindow && grant.at && BigInt(grant.at.earliest_ns) >= cutWindow.end;
  const preDeadlines = grants.filter(grant => !afterCut(grant) && !inCut(grant.at) && grant.deadline !== null &&
    grant.row.hostBootId === target?.boot_id).map(grant => grant.deadline);
  const lastGrant = preDeadlines.length ? maxOf(preDeadlines) : null;
  if (execution && lastGrant === null) missing.push('No ordinary grant deadline for the execution before the split.');
  const granted = new Set(grants.map(grant => grant.row.grantDeadlineHostBootNs));

  // Continuation: a deadline the target supervisor applied inside the cut
  // that no grant explains, later than the last grant. The supervisor arms
  // a deadline only from a verified grant or verified continuation evidence.
  const supervised = [evidence.supervisor?.before, target && evidence.supervisor?.[target.guest]]
    .filter(Array.isArray).flat().filter(row => row.execution === execution && row.boot === target?.boot_id);
  if (target && !Array.isArray(evidence.supervisor?.[target.guest])) missing.push(`${target.guest}: no supervisor records after the split.`);
  const seenDeadlines = new Set();
  const continued = [];
  for (const row of supervised) {
    if (row.event !== 'deadline' || big(row.deadline_ns) === null || seenDeadlines.has(row.deadline_ns)) continue;
    seenDeadlines.add(row.deadline_ns);
    if (granted.has(row.deadline_ns) || lastGrant === null || BigInt(row.deadline_ns) <= lastGrant) continue;
    const applied = journalNs(row.monotonic_us) && row.journal_boot === target.boot_id
      ? map(target, journalNs(row.monotonic_us), 'monotonic_ns') : null;
    if (inCut(applied)) continued.push({ deadline_ns: row.deadline_ns, applied_mac: applied });
  }
  const stops = supervised.filter(row => row.event === 'stop' || ns.test(row.stopped_ns ?? ''));
  if (stops.length) failures.push(`The target supervisor stopped the protected execution (${stops[0].cause ?? 'no cause'}).`);
  if (execution && !continued.length) {
    missing.push('No signed continuation is shown: the target supervisor applied no deadline inside the split ' +
      'that a journalled grant does not explain.');
  }

  // Scopes: the execution ran on the target in every round of the split,
  // including on the target's own clock past the last grant plus the loss
  // margin, and no other execution appeared on either host.
  const baseline = new Set(hosts.flatMap(slot => (evidence.scopes?.before?.[slot.guest]?.scopes ?? [])
    .filter(row => row.populated).map(row => `${slot.guest}/${row.execution}`)));
  let pastLease = false;
  let stopped = null;
  const appeared = new Set();
  for (const round of rounds) {
    const read = target && round.scopes?.[target.guest];
    if (!read || read.error) { missing.push(`Round ${round.index}: no scope read from the target.`); continue; }
    const running = read.scopes.some(row => row.execution === execution && row.populated === true);
    if (!running) stopped ??= round.index;
    const hostNow = read.before?.boot === target.boot_id ? big(read.before.boottime_ns) : null;
    if (running && roundInCut(round) && lastGrant !== null && hostNow !== null &&
        hostNow > lastGrant + seconds(proof7SplitLimits.loss_margin_s)) pastLease = true;
    for (const slot of hosts) {
      for (const row of round.scopes?.[slot.guest]?.scopes ?? []) {
        if (row.populated && !baseline.has(`${slot.guest}/${row.execution}`)) appeared.add(`${slot.guest}/${row.execution}`);
      }
    }
  }
  for (const slot of hosts) {
    for (const row of evidence.scopes?.after?.[slot.guest]?.scopes ?? []) {
      if (row.populated && !baseline.has(`${slot.guest}/${row.execution}`)) appeared.add(`${slot.guest}/${row.execution}`);
    }
  }
  if (stopped !== null) failures.push(`From round ${stopped} the protected execution was not running during the split.`);
  if (appeared.size) failures.push(`A new protected execution ran: ${[...appeared].join(', ')}.`);
  if (execution && !pastLease) {
    missing.push('The execution is not shown running inside the split past its last grant deadline plus the loss margin.');
  }

  // Both controls kept running with the deployed renewal authority.
  const allStatuses = [['before', evidence.statuses?.before], ...rounds.map(round => [`round ${round.index}`, round.status]),
    ...(evidence.heal_rounds ?? []).map((round, i) => [`after the heal ${i}`, round.status])];
  for (const [when, status] of allStatuses) {
    for (const slot of voters) {
      const state = status?.[slot.guest];
      if (!state || state.error) continue;
      const changed = authorityChange(state, plan.rosterRevision);
      if (changed) failures.push(`${slot.guest} reported ${changed} ${when}.`);
    }
  }
  for (const round of rounds) {
    for (const slot of voters) {
      const state = round.status?.[slot.guest];
      const unit = round.units?.[slot.guest];
      if (!state || state.error || !unit || unit.error) { missing.push(`Round ${round.index}: no status or unit read from ${slot.guest}.`); continue; }
      if (state.service_state !== 'active' || unit.core?.active !== 'active' || state.boot_id !== slot.boot_id) {
        missing.push(`Round ${round.index}: ${slot.guest} was not shown running.`);
      }
    }
  }
  const unknown = rounds.filter(roundInCut).every(round => voters.every(slot => round.status?.[slot.guest]?.raftLeader?.status === 'unknown'));
  if (rounds.some(roundInCut)) {
    notes.push(unknown ? 'Both voters reported no known leader in every round of the split.'
      : 'A voter reported a known leader during the split.');
  }
  if (!rounds.length) missing.push('No observation round ran during the split.');

  // Loss: neither voter recorded a loss or started a replacement.
  for (const slot of voters) {
    const seen = evidence.conditions?.[slot.guest];
    if (!Array.isArray(seen)) { missing.push(`${slot.guest}: no loss conditions.`); continue; }
    for (const row of seen) {
      if (row.condition === 'protected_host_loss_recorded') failures.push(`${slot.guest} recorded node ${row.node} lost.`);
      if (row.condition === 'protected_vm_replacement') failures.push(`${slot.guest} advanced a replacement for node ${row.node}.`);
      if (row.condition === 'ordinary_renewal_membership_changed') failures.push(`${slot.guest} latched a membership change.`);
    }
  }

  // After the heal: one agreed leader granted the same execution again.
  const healAt = cutWindow?.end ?? null;
  const renewed = grants.filter(grant => grant.row.stage === 'renewal' && grant.row.raftRoleSampledAfterDecision === 'leader' &&
    grant.row.hostBootId === target?.boot_id && healAt !== null && grant.at && BigInt(grant.at.earliest_ns) > healAt);
  if (execution && !renewed.length) missing.push('No leader is shown granting the execution an ordinary renewal after the heal.');
  const finalLeader = [...(evidence.heal_rounds ?? [])].reverse().map(round => agreedLeader(voters.map(slot => round.status?.[slot.guest])))
    .find(Boolean) ?? null;
  if (execution && !finalLeader) missing.push('The voters are not shown agreeing on a leader after the heal.');

  // Exact identities: no reboot and no daemon or supervisor restart anywhere.
  const before = evidence.identities?.before ?? {};
  const after = evidence.identities?.after ?? {};
  for (const slot of guests) {
    const was = before[slot.guest];
    const now = after[slot.guest];
    if (!was || !now || now.error) { missing.push(`${slot.guest}: no unit identity after the rehearsal.`); continue; }
    if (was.boot_id !== slot.boot_id || now.boot_id !== slot.boot_id) missing.push(`${slot.guest}: guest boot changed.`);
    if (!sameUnit(was.core, now.core)) missing.push(`${slot.guest}: daemon restarted.`);
    if (slot.role === 'host' && !sameUnit(was.supervisor, now.supervisor)) missing.push(`${slot.guest}: supervisor restarted.`);
  }

  const premise = proof7SplitPremise(plan, evidence);
  if (premise.status !== 'indirect') missing.push(`The no-pin premise is ${premise.status}: ${premise.reason}`);
  const cleanup = proof7SplitCleanup(evidence);
  if (cleanup.cut !== 'confirmed') missing.push('The cut\'s recovery was not confirmed.');

  const verdict = failures.length ? 'failed' : missing.length ? 'inconclusive' : 'passed';
  const raw = value => (value === null ? null : String(value));
  return {
    verdict, failures: [...new Set(failures)], missing: [...new Set(missing)], notes, premise,
    continuation: { status: continued.length ? 'shown' : 'unshown', deadlines: continued,
      last_grant_deadline_host_boot_ns: raw(lastGrant), past_lease: pastLease },
    renewal_after_heal: renewed.map(grant => ({ voter: grant.slot.guest, term: grant.row.raftTermSampledAfterDecision,
      received_mac: grant.at })),
    leader_after_heal: finalLeader,
    cut_mac_ns: cutWindow && { from: String(cutWindow.from), end: String(cutWindow.end) },
    claim: verdict === 'passed' ? proof7SplitClaim.proves : [],
    does_not_prove: proof7SplitClaim.does_not_prove,
    instrumentation_needed: proof7SplitInstrumentation,
  };
}

async function main(argv) {
  const parsed = parseProof7SplitArgs(argv);
  requireSplit(process.env.CANAVERAL_LAB_PROFILE === 'phase1', 'Set CANAVERAL_LAB_PROFILE=phase1.');
  const home = process.env.CANAVERAL_LAB_HOME;
  requireSplit(typeof home === 'string' && isAbsolute(home), 'Set CANAVERAL_LAB_HOME to the absolute phase1 lab home.');
  // The lab validates the home and reports harness ownership of each slot.
  const listing = spawnSync(labPath, ['list'], { encoding: 'utf8', timeout: 60_000 });
  requireSplit(listing.status === 0, 'lab list refused the lab home: ' + String(listing.stderr).trim());
  labSlotsReady(listing.stdout, slots);
  for (const key of Object.keys(process.env)) if (/^LIMA(CTL)?_/.test(key)) delete process.env[key];
  process.env.LIMA_HOME = realpathSync(home);
  const receipt = JSON.parse(read(parsed.receiptPath, 262144));
  const plan = proof7SplitPlan(receipt, { ...parsed, receiptPath: realpathSync(parsed.receiptPath) });
  const evidence = await runProof7Split(plan, defaultIo(receipt), parsed.output);
  const { verdict, failures, missing, premise, continuation } = evidence.result;
  console.log(JSON.stringify({ label, target: evidence.target, status: evidence.status, cleanup: evidence.cleanup,
    premise: premise.status, continuation: continuation.status, failures, missing,
    evidence: join(parsed.output, 'proof7-split.json') }));
  if (evidence.cleanup.status === 'unconfirmed') {
    console.error('lab proof7-split: the lab did not confirm the cut was healed; check the fault evidence logs.');
    return 1;
  }
  return proof7SplitExitCodes[verdict];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('lab proof7-split:', error.message);
    process.exitCode = 1;
  });
}
