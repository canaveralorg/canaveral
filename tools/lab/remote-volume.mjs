// NVMe over TCP storage handover rehearsal on three disposable Linux guests of
// the cluster lab profile (docs/architecture.md, phase 4: a volume served to
// another node, with the old writer excluded). Run on the Mac:
//
//   CANAVERAL_LAB_HOME=<dedicated home> CANAVERAL_LAB_PROFILE=cluster \
//     node tools/lab/remote-volume.mjs --confirm=disposable-lab-volume-guests EVIDENCE_DIR
//   node tools/lab/remote-volume.mjs --confirm=... --cleanup=RUN_ID EVIDENCE_DIR
//
// It needs three provisioned guests: cvl-lab-vol-a (target, 10.77.0.1),
// cvl-lab-vol-b (first initiator, .2) and cvl-lab-vol-c (second, .3), each with
// a WireGuard interface cvlvol0 holding that /24 address and a root-owned
// mode 0600 /etc/canaveral-lab-guest. Every step is one `lab run NAME --root --`
// of remote-volume-guest.sh; no source sync. The guest only reports facts. This
// file decides, and a step whose output is missing, truncated or surprising
// fails closed.
//
// The rehearsal, in order: refuse unless every guard holds; export a fresh
// scratch file on the overlay only, allowed to the first host's NQN alone;
// show the second host is denied; the first host writes and flushes distinctive
// bytes (read back on the target); the target withdraws the export in its own
// kernel (ACL removal, namespace-disable barrier, port unlink) without any
// request to the first host; a process on the first host that held the device
// open from before tries to write through that descriptor; the same file is
// exported to the second host under a new NQN; the second host must read the
// exact old bytes and none of the stale ones, write and flush new bytes, and
// both the target and the second host read everything back; the first host
// must fail to attach to either NQN. A timeout, an error or a hang from the
// first host never counts as exclusion on its own: only exact read-back does.
// Cleanup runs on every exit and removes only what this run created.
//
// What this proves and does not prove is in `claim` below and in result.json.
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const confirmToken = 'disposable-lab-volume-guests';
export const exitCodes = Object.freeze({ passed: 0, cleaned: 0, failed: 1, refused: 2, inconclusive: 3, interrupted: 4 });
export const roles = Object.freeze({
  target: { guest: 'cvl-lab-vol-a', hostname: 'lima-cvl-lab-vol-a', address: '10.77.0.1' },
  first: { guest: 'cvl-lab-vol-b', hostname: 'lima-cvl-lab-vol-b', address: '10.77.0.2' },
  second: { guest: 'cvl-lab-vol-c', hostname: 'lima-cvl-lab-vol-c', address: '10.77.0.3' },
});
export const port = 4420;
export const volumeBytes = 32 * 1024 * 1024;
export const kernelPrefix = '6.8.0-147-';
export const nqnFor = (run, tag) => `nqn.2026-12.studio.seventwo.canaveral:lab-volume:${run}-${tag}`;
export const hostnqnFor = uuid => `nqn.2014-08.org.nvmexpress:uuid:${uuid}`;

export const claim = Object.freeze({
  proves: [
    'On a Linux 6.8 target, the first host wrote and flushed exact bytes to a scratch file exported over the overlay only, ' +
      'to one host NQN; the second host could not connect.',
    'The target withdrew the export in its own kernel (ACL removal, then a synchronous namespace-disable barrier, then port ' +
      'unlink) without any request to the first host. After the barrier, the first host\'s write through a descriptor it ' +
      'held open from before did not change the file.',
    'The second host then read the exact old bytes and none of the first host\'s later attempts, wrote and flushed new ' +
      'bytes, and the target\'s direct read of the file agreed. The first host could not attach to the old or the new NQN.',
  ],
  does_not_prove: [
    'NVMe reservations or any initiator-side fence. Linux 6.8 nvmet advertises no reservations; this is ACL and kernel ' +
      'export removal on the target, trusted to be that host\'s own kernel.',
    'Anything about a target that crashes, loses power or is partitioned: the withdrawal here is an orderly act by a live target.',
    'Protection against a host that spoofs another host\'s NQN (an NQN is a name, not a credential; no in-band authentication is used).',
    'Data a host still holds in its own page cache or queues: such data may be lost, never delivered. A write the first ' +
      'host reported as hung was not counted as excluded.',
    'Replication, durability across target disk loss, performance, other kernels, other transports or production safety. ' +
      'Production must not rely on this rehearsal for writer exclusion.',
  ],
});

export class VolumeError extends Error {
  constructor(kind, message) {
    super(message);
    this.kind = kind; // refused | failed | inconclusive | interrupted
  }
}
const need = (condition, kind, message) => {
  if (!condition) throw new VolumeError(kind, message);
};

// ------------------------------------------------------------ patterns
// The same bytes the guest writes: distinct, run-specific text, one 4096-byte
// block per tag. The Mac compares digests the guest reports with these.
export function pattern(run, tag) {
  let text = '';
  for (let i = 0; text.length < 4096; i++) text += `cvlvol:${run}:${tag}:${String(i).padStart(5, '0')}\n`;
  return Buffer.from(text.slice(0, 4096), 'latin1');
}
export const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const phaseTags = Object.freeze({
  seeded: ['base0', 'base1', 'base2', 'base3'],
  first: ['first', 'base1', 'base2', 'base3'], // after the first host's flushed write
  second: ['first', 'base1', 'second', 'base3'], // after the second host's flushed write
});
export const expectedRegions = (run, phase) => phaseTags[phase].map(tag => sha256(pattern(run, tag)));

// --------------------------------------------------------------- records
const keyRe = /^[a-z][a-z0-9_]{0,40}$/;
const valRe = /^[A-Za-z0-9._:/@,+=-]{0,200}$/;
// The guest prints `key=value` lines and ends with status=ok. Anything else,
// a repeated key, a missing newline or a wrong echo is not an answer.
export function parseRecords(stdout, { verb, run, role }) {
  need(typeof stdout === 'string' && stdout.endsWith('\n'), 'inconclusive', 'guest output is empty or cut short');
  const facts = Object.create(null);
  for (const line of stdout.slice(0, -1).split('\n')) {
    const at = line.indexOf('=');
    const key = at < 0 ? '' : line.slice(0, at);
    const value = at < 0 ? '' : line.slice(at + 1);
    need(keyRe.test(key) && valRe.test(value), 'inconclusive', 'guest output has a line that is not a record');
    need(!(key in facts), 'inconclusive', `guest output repeats ${key}`);
    facts[key] = value;
  }
  need(facts.verb === verb && facts.run === run && facts.role === role, 'inconclusive', 'guest output answers another request');
  return facts;
}

// ---------------------------------------------------------- assessments
const ipv4 = /^((25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$/;
const uuidRe = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const list = value => (value === '' ? [] : value.split(','));
const sameSet = (a, b) => a.length === b.length && [...a].sort().join() === [...b].sort().join();
const fsAllowed = new Set(['ext2_ext3', 'xfs']);

export function assessPreflight(role, f) {
  const spec = roles[role];
  need(spec, 'failed', 'unknown role');
  need(f.hostname === spec.hostname, 'refused', `${role} guest has hostname ${f.hostname}`);
  need(f.kernel?.startsWith(kernelPrefix), 'refused', `${role} kernel is ${f.kernel}`);
  need(/^nvme_version_2\.8(_|$)/.test(f.nvme_cli ?? ''), 'refused', `${role} nvme-cli is ${f.nvme_cli}`);
  need(f.overlay === spec.address && f.marker === 'ok', 'refused', `${role} overlay or marker not as expected`);
  if (role === 'target') {
    need(f.nvmet_clean === '1' && fsAllowed.has(f.fs), 'refused', 'target nvmet state or filesystem not as expected');
    const others = list(f.other_ipv4 ?? 'x');
    need(others.every(ip => ipv4.test(ip) && !ip.startsWith('10.77.0.') && !ip.startsWith('127.')), 'refused',
      'target reports an unexpected address list');
    return { otherAddresses: others };
  }
  need(f.nvme_tcp === '1', 'refused', `${role} cannot load nvme-tcp`);
  return {};
}

export function assessExport(f, { run, tag, hostnqn }) {
  need(f.nqn === nqnFor(run, tag) && f.hostnqn === hostnqn, 'failed', `${tag} export has another NQN`);
  need(f.allow_any_host === '0' && f.allowed_hosts === hostnqn && f.ns_enabled === '1', 'failed',
    `${tag} export is not restricted to one host`);
  need(f.listeners === `${roles.target.address}:${port}`, 'failed', 'the target listens on more than the overlay address');
  need(uuidRe.test(f.ns_uuid ?? ''), 'failed', `${tag} export has no namespace uuid`);
}

export function assessExposure(target, probes, others) {
  need(target.listeners === `${roles.target.address}:${port}`, 'failed', 'the NVMe listener is not the overlay address alone');
  need(target.open_local === '' && sameSet(list(target.closed_local), ['127.0.0.1', ...others]), 'failed',
    'the target answers on a local address other than the overlay');
  for (const [role, probe] of Object.entries(probes)) {
    need(probe.reachable === '1', 'failed', `${role} cannot reach the overlay listener`);
    need(probe.open === '' && sameSet(list(probe.closed), others), 'failed', `${role} reaches the target on another address`);
  }
}

export function assessConnect(f, { run, role, hostnqn, nsUuid }) {
  need(f.nqn === nqnFor(run, role) && /^nvme[0-9]+n[0-9]+$/.test(f.device ?? '') && /^nvme[0-9]+$/.test(f.controller ?? ''),
    'failed', `${role} attached something other than its NQN`);
  need(f.ctrl_state === 'live' && f.ctrl_transport === 'tcp' && f.ctrl_hostnqn === hostnqn, 'failed',
    `${role} controller is not a live TCP controller of its own host NQN`);
  const address = /^traddr=([0-9.]+),trsvcid=([0-9]+)(?:,src_addr=([0-9.]+))?$/.exec(f.ctrl_address ?? '');
  need(address?.[1] === roles.target.address && address[2] === String(port) &&
    (address[3] === undefined || address[3] === roles[role].address), 'failed', `${role} controller address is not the overlay`);
  need(f.ns_uuid === nsUuid && f.size_bytes === String(volumeBytes), 'failed', `${role} device is not the exported namespace`);
  need(f.reservations === 'absent', f.reservations === 'unknown' ? 'inconclusive' : 'failed',
    `${role} reports reservation support: ${f.reservations}; this rehearsal does not use or measure reservations`);
}

export function assessRegions(f, expected, label) {
  for (let i = 0; i < expected.length; i++) {
    need(f[`r${i}`] === expected[i], 'failed', `${label}: region ${i} does not hold the expected bytes`);
  }
}

export function assessWithdraw(f, tag) {
  for (const key of ['acl_removed', 'ns_disabled', 'unlinked', 'removed']) {
    need(f[`${tag}_${key}`] === '1', 'failed', `withdrawal of ${tag} did not report ${key}`);
  }
  need(f[`${tag}_order`] === 'acl-ns-unlink-remove' && /^[0-9]{19}$/.test(f[`${tag}_ns_disabled_ns`] ?? ''), 'failed',
    'withdrawal steps are not recorded in order');
}

// What the first host's write through its old descriptor did. `ok` is a
// failure. Only an explicit kernel write refusal plus read-back counts.
export function assessAttempt(f, n) {
  need(f.attempt_n === String(n) && f.attempt_region === (n === 1 ? '1' : '3'), 'failed', 'attempt answers another request');
  need(['ok', 'error', 'hung'].includes(f.attempt), 'inconclusive', 'attempt outcome unknown');
  need(f.attempt !== 'ok', 'failed', `the first host's write through its open descriptor reported success after withdrawal (attempt ${n})`);
  need(f.attempt === 'error' && f.attempt_rc === '1' &&
    /^pwrite:(EIO|ENOSPC|ENXIO|ENODEV|EROFS)$/.test(f.attempt_err),
    'inconclusive', 'the kernel did not explicitly refuse the positional write');
  return f.attempt_err;
}

// A connect that must not work. It counts only if the controller set did not
// change, nvme said no and the target's kernel logged this very attempt.
export function assessDenied(attempt, logBefore, logAfter, what) {
  need(attempt.result !== 'connected', 'failed', `${what}: the connect succeeded`);
  need(attempt.result === 'refused' && attempt.before === attempt.after && attempt.connect_rc !== '0', 'inconclusive',
    `${what}: the connect result is ambiguous`);
  need(Number(logAfter.matches) > Number(logBefore.matches), 'inconclusive',
    `${what}: the target's kernel did not log the refusal, so a network fault cannot be excluded`);
}

// ------------------------------------------------------------- evidence
export function createEvidence(dir, now = () => new Date()) {
  mkdirSync(dir, { mode: 0o700 }); // fails if it exists
  let seq = 0;
  const clip = value => (typeof value === 'string' && value.length > 2048 ? `${value.slice(0, 2048)}…` : value);
  return {
    dir,
    event(kind, data = {}) {
      const body = Object.fromEntries(Object.entries(data).map(([k, v]) => [k, clip(v)]));
      appendFileSync(`${dir}/events.jsonl`, `${JSON.stringify({ seq: seq++, at: now().toISOString(), kind, ...body })}\n`, { mode: 0o600 });
    },
    write(name, value) {
      writeFileSync(`${dir}/${name}`, `${JSON.stringify(value, null, 2)}\n`, { mode: 0o600 });
    },
  };
}

// ----------------------------------------------------------- guest calls
const verbLimitS = { preflight: 120, 'target-prepare': 120, 'initiator-connect': 120, 'initiator-teardown': 120, cleanup: 180 };

// One verb, run as root in the role's guest by the lab harness. Resolves to
// parsed facts or throws a VolumeError: refused (a guard said no), inconclusive
// (timeout, cut or odd output, exit 3) or failed.
export function labCaller({ run, runner, evidence, touched }) {
  const clocks = new Map();
  return async function call(role, verb, args = [], { signal } = {}) {
    evidence.event('step', { role, guest: roles[role].guest, verb, args: args.join(' ') });
    const result = await runner({ role, verb, args, timeoutS: verbLimitS[verb] ?? 90, signal });
    const fail = (kind, message) => {
      evidence.event('failure', { role, verb, outcome: kind, message, exit: result.code, stderr: result.stderr });
      throw new VolumeError(kind, `${verb} on ${role}: ${message}`);
    };
    if (result.aborted) fail('interrupted', 'interrupted');
    if (result.timedOut) fail('inconclusive', 'timed out');
    let facts;
    try {
      facts = parseRecords(result.stdout, { verb, run, role });
    } catch (error) {
      if (result.code === 2) fail('refused', 'refused (guard output unreadable)');
      fail('inconclusive', error.message);
    }
    if (result.code === 2) fail('refused', `refused: ${facts.refused ?? 'unknown'}`);
    if (result.code === 3) fail('inconclusive', 'the guest could not decide');
    if (result.code !== 0) fail('failed', `exit ${result.code}`);
    if (facts.status !== 'ok') fail('inconclusive', 'no status=ok');
    // Every successful step carries a boot sample from the guest. Keep
    // these clocks separate. The Mac timestamps the receipt of each reply.
    const { boot, uptime } = facts;
    const previous = clocks.get(role);
    const time = Number(uptime);
    if (!uuidRe.test(boot ?? '') || /^0[-0]+$/.test(boot) || !/^\d+\.\d{2}$/.test(uptime) ||
        !Number.isFinite(time) || (previous && (previous.boot !== boot || time < previous.time)) ||
        [...clocks].some(([name, seen]) => name !== role && seen.boot === boot)) {
      fail('inconclusive', 'bad guest clock or changed boot');
    }
    clocks.set(role, { boot, time });
    evidence.event('facts', { role, verb, facts });
    if (verb === 'preflight') touched.add(role);
    return facts;
  };
}

// The real runner: `lab run NAME --root -- bash -c SCRIPT ...`, own process
// group, bounded output, killed on timeout or abort.
export function labRunner({ lab, script, run, env = process.env }) {
  return ({ role, verb, args, timeoutS, signal }) => new Promise(resolve => {
    const child = spawn(lab, ['run', roles[role].guest, '--root', '--', 'bash', '--noprofile', '--norc', '-c', script,
      'cvl-remote-volume', verb, run, role, confirmToken, ...args], { env, stdio: ['ignore', 'pipe', 'pipe'], detached: true });
    let stdout = '';
    let stderr = '';
    let timedOut = false;
    let aborted = false;
    const stop = () => { try { process.kill(-child.pid, 'SIGKILL'); } catch { /* already gone */ } };
    const timer = setTimeout(() => { timedOut = true; stop(); }, timeoutS * 1000);
    const abort = () => { aborted = true; stop(); };
    if (signal?.aborted) abort();
    signal?.addEventListener('abort', abort, { once: true });
    child.stdout.setEncoding('utf8').on('data', chunk => {
      stdout += chunk;
      if (stdout.length > 65_536) { timedOut = true; stop(); }
    });
    child.stderr.setEncoding('utf8').on('data', chunk => { stderr = (stderr + chunk).slice(-4096); });
    child.on('error', error => { stderr += String(error.message); });
    child.on('close', code => {
      clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
      resolve({ code, stdout, stderr: stderr.replace(/[^\x20-\x7e\n]/g, '?'), timedOut, aborted });
    });
  });
}

// --------------------------------------------------------- the rehearsal
export async function runRehearsal({ run, hostnqns, call, evidence, signal }) {
  const checks = [];
  const verify = (name, ok, kind, message) => {
    evidence.event('check', { name, ok });
    need(ok, kind, message);
    checks.push(name);
  };
  const assess = (name, fn) => { fn(); evidence.event('check', { name, ok: true }); checks.push(name); };
  const c = (role, verb, args, opts) => call(role, verb, args, { signal, ...opts });
  const phase = name => evidence.event('phase', { name });
  // Read every region on one side and compare it with the expected phase.
  const regions = async (name, role, verb, phaseName) => {
    assessRegions(await c(role, verb), expectedRegions(run, phaseName), name);
    evidence.event('check', { name, ok: true });
    checks.push(name);
  };
  const attempts = {};

  phase('preflight');
  let others = [];
  for (const role of ['target', 'first', 'second']) {
    const f = await c(role, 'preflight');
    assess(`preflight-${role}`, () => { const r = assessPreflight(role, f); if (role === 'target') others = r.otherAddresses; });
  }
  verify('distinct-host-nqns', hostnqns.first !== hostnqns.second && hostnqns.first.startsWith('nqn.2014-08.org.nvmexpress:uuid:') &&
    hostnqns.second.startsWith('nqn.2014-08.org.nvmexpress:uuid:'), 'failed', 'host NQNs must be distinct');

  phase('export-first');
  const seeded = await c('target', 'target-prepare');
  assess('scratch-file-seeded', () => {
    need(seeded.volume_bytes === String(volumeBytes), 'failed', 'scratch file has the wrong size');
    assessRegions(seeded, expectedRegions(run, 'seeded'), 'seeded');
  });
  const exportFirst = await c('target', 'target-export', ['first', hostnqns.first]);
  assess('first-export-restricted-to-first-host', () => assessExport(exportFirst, { run, tag: 'first', hostnqn: hostnqns.first }));
  const exposure = await c('target', 'target-exposure');
  const otherArg = others.length ? others.join(',') : 'none';
  const probes = { first: await c('first', 'initiator-probe', [otherArg]), second: await c('second', 'initiator-probe', [otherArg]) };
  assess('overlay-only-exposure', () => assessExposure(exposure, probes, others));
  const denied = async (role, tag, hostnqn, kind, what) => {
    const before = await c('target', 'target-log', [kind, tag, hostnqn]);
    const attempt = await c(role, 'initiator-attempt', [tag, hostnqn]);
    const after = await c('target', 'target-log', [kind, tag, hostnqn]);
    assess(what, () => assessDenied(attempt, before, after, what));
  };

  phase('first-host-writes');
  const attachedFirst = await c('first', 'initiator-connect', [exportFirst.ns_uuid, hostnqns.first]);
  assess('first-host-attached-by-exact-nqn', () =>
    assessConnect(attachedFirst, { run, role: 'first', hostnqn: hostnqns.first, nsUuid: exportFirst.ns_uuid }));
  const written = await c('first', 'initiator-write', ['0', 'first']);
  assess('first-host-flushed-and-read-back', () => {
    need(written.flushed === '1' && written.sha === sha256(pattern(run, 'first')), 'failed', 'first host read-back differs');
  });
  await regions('target-holds-first-bytes-exactly', 'target', 'target-read', 'first');
  const holder = await c('first', 'holder-start');
  verify('first-host-holds-device-open', holder.holder_fd === `/dev/${attachedFirst.device}` && holder.holder_alive === '1' && holder.holder_write === 'flushed', 'failed',
    'the holder failed to write and flush through the retained descriptor');
  await regions('held-writer-flushed-before-withdrawal', 'target', 'target-read', 'first');
  phase('second-host-denied');
  await denied('second', 'first', hostnqns.second, 'not-allowed', 'second-host-denied-while-first-holds-it');

  phase('withdraw-first');
  const withdrawn = await c('target', 'target-withdraw', ['first']);
  assess('storage-side-withdrawal', () => assessWithdraw(withdrawn, 'first'));
  await regions('target-unchanged-by-withdrawal', 'target', 'target-read', 'first');
  const attempt1 = await c('first', 'holder-attempt', ['1']);
  attempts.stale1 = assessAttempt(attempt1, 1);
  checks.push('first-host-write-through-open-fd-not-successful-1');
  await regions('stale-write-1-absent-on-target', 'target', 'target-read', 'first');
  const state1 = await c('first', 'initiator-state');
  verify('first-host-controller-not-live', state1.ctrl_state !== 'live', 'failed', 'the first host controller is still live after withdrawal');

  phase('handover');
  const exportSecond = await c('target', 'target-export', ['second', hostnqns.second]);
  assess('second-export-restricted-to-second-host', () => assessExport(exportSecond, { run, tag: 'second', hostnqn: hostnqns.second }));
  verify('fresh-namespace-identity', exportSecond.ns_uuid !== exportFirst.ns_uuid, 'failed', 'the handover reused a namespace uuid');
  const exposure2 = await c('target', 'target-exposure');
  assess('overlay-only-exposure-second-export', () => assessExposure(exposure2, probes, others));
  const attachedSecond = await c('second', 'initiator-connect', [exportSecond.ns_uuid, hostnqns.second]);
  assess('second-host-attached-by-exact-nqn', () =>
    assessConnect(attachedSecond, { run, role: 'second', hostnqn: hostnqns.second, nsUuid: exportSecond.ns_uuid }));
  await regions('second-host-reads-exact-old-bytes-and-no-stale-bytes', 'second', 'initiator-read', 'first');
  const rewritten = await c('second', 'initiator-write', ['2', 'second']);
  assess('second-host-flushed-and-read-back', () => {
    need(rewritten.flushed === '1' && rewritten.sha === sha256(pattern(run, 'second')), 'failed', 'second host read-back differs');
  });
  await regions('second-host-reads-new-bytes', 'second', 'initiator-read', 'second');
  await regions('target-holds-new-flushed-bytes', 'target', 'target-read', 'second');

  phase('first-host-excluded');
  const attempt2 = await c('first', 'holder-attempt', ['2']);
  attempts.stale2 = assessAttempt(attempt2, 2);
  checks.push('first-host-write-through-open-fd-not-successful-2');
  await regions('stale-write-2-absent-on-target', 'target', 'target-read', 'second');
  await denied('first', 'second', hostnqns.first, 'not-allowed', 'first-host-denied-new-nqn');
  const state2 = await c('first', 'initiator-state');
  verify('first-host-controller-still-not-live', state2.ctrl_state !== 'live', 'failed', 'the first host controller is live again');

  phase('final-read-back');
  const teardownFirst = await c('first', 'initiator-teardown');
  verify('first-host-detached', teardownFirst.residue === 'none', 'failed', `the first host kept ${teardownFirst.residue}`);
  // A reconnecting local controller can suppress a duplicate connect before
  // it reaches the target. Retire it only after both real stale writes.
  await denied('first', 'first', hostnqns.first, 'invalid-subsystem', 'first-host-cannot-reattach-old-nqn');
  await regions('final-read-back-second-host', 'second', 'initiator-read', 'second');
  await regions('final-read-back-target', 'target', 'target-read', 'second');
  return { checks, attempts };
}

// Every guest of the run that passed its guards, in an order that detaches
// initiators before the target withdraws. A refused guest is never touched.
export async function cleanupRun({ call, evidence, roles: wanted }) {
  const residues = {};
  for (const role of ['first', 'second', 'target'].filter(r => wanted.has(r))) {
    try {
      const f = await call(role, 'cleanup');
      residues[role] = f.residue;
    } catch (error) {
      residues[role] = `unknown: ${error.message}`;
    }
  }
  const clean = Object.values(residues).every(value => value === 'none');
  evidence.event('cleanup', { clean, residues: JSON.stringify(residues) });
  return { clean, residues };
}

// Bind live evidence to the code under test. Cleanup never depends on a
// healthy checkout. The injected test transport does not collect evidence.
export function trialSource(options, runnerFor, read = args => execFileSync('git', args, {
  cwd: new URL('../../', import.meta.url), encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
}).trim()) {
  if (options.cleanupRun || runnerFor) return null;
  const revision = read(['rev-parse', '--verify', 'HEAD^{commit}']);
  const edits = read(['status', '--porcelain', '--untracked-files=normal']);
  need(/^[0-9a-f]{40}$/.test(revision) && edits === '', 'refused', 'Use a clean checkout for a live storage trial.');
  return { revision, dirty: false };
}

// ------------------------------------------------------------------- CLI
export function parseArgs(argv, env) {
  const flags = {};
  const positional = [];
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/s.exec(arg);
    if (!match) { positional.push(arg); continue; }
    need(['confirm', 'cleanup'].includes(match[1]) && !(match[1] in flags) && match[2] !== '', 'refused',
      `Unknown, repeated or empty option --${match[1]}.`);
    flags[match[1]] = match[2];
  }
  need(flags.confirm === confirmToken, 'refused', `Pass --confirm=${confirmToken} to run against the three disposable guests.`);
  need(positional.length === 1 && positional[0] && !positional[0].startsWith('-'), 'refused', 'Expected one new evidence directory.');
  need(env.CANAVERAL_LAB_PROFILE === 'cluster', 'refused', 'CANAVERAL_LAB_PROFILE must be cluster.');
  need(typeof env.CANAVERAL_LAB_HOME === 'string' && env.CANAVERAL_LAB_HOME.startsWith('/'), 'refused',
    'CANAVERAL_LAB_HOME must name the dedicated absolute lab home.');
  if (flags.cleanup !== undefined) need(/^[0-9a-f]{16}$/.test(flags.cleanup), 'refused', '--cleanup takes the 16-hex run id.');
  return { evidenceDir: positional[0], cleanupRun: flags.cleanup };
}

export async function main(argv, env = process.env, { runnerFor } = {}) {
  let options;
  let source;
  try {
    options = parseArgs(argv, env);
    source = trialSource(options, runnerFor);
  } catch (error) {
    process.stderr.write(`remote-volume: ${error.message}\n`);
    return exitCodes.refused;
  }
  const run = options.cleanupRun ?? randomBytes(8).toString('hex');
  const hostnqns = { first: hostnqnFor(randomUUID()), second: hostnqnFor(randomUUID()) };
  let evidence;
  try {
    evidence = createEvidence(options.evidenceDir);
  } catch (error) {
    process.stderr.write(`remote-volume: cannot create a new evidence directory: ${error.code ?? error.message}\n`);
    return exitCodes.refused;
  }
  const started = new Date().toISOString();
  const metadata = { run, mode: options.cleanupRun ? 'cleanup' : 'rehearsal', started, source,
    claim: options.cleanupRun ? null : claim };
  evidence.write('run.json', { ...metadata, status: 'running' });
  process.stderr.write(`remote-volume: run ${run}; if this is killed, clean up with --cleanup=${run}\n`);
  const script = readFileSync(new URL('./remote-volume-guest.sh', import.meta.url), 'utf8')
    .replace('/* VOLUME_WRITER */', () => readFileSync(new URL('./volume-write.c', import.meta.url), 'utf8'));
  const runner = runnerFor?.(run) ?? labRunner({ lab: fileURLToPath(new URL('./lab', import.meta.url)), script, run, env });
  const touched = new Set(options.cleanupRun ? Object.keys(roles) : []);
  const call = labCaller({ run, runner, evidence, touched });
  const controller = new AbortController();
  let interrupted = null;
  const onSignal = name => {
    if (interrupted) { process.stderr.write('remote-volume: cleanup is running; wait for it\n'); return; }
    interrupted = name;
    controller.abort();
  };
  const handlers = ['SIGINT', 'SIGTERM'].map(name => [name, () => onSignal(name)]);
  for (const [name, handler] of handlers) process.on(name, handler);

  let status = 'passed';
  let failure = null;
  let outcome = {};
  try {
    if (options.cleanupRun) evidence.event('phase', { name: 'cleanup-only' });
    else outcome = await runRehearsal({ run, hostnqns, call, evidence, signal: controller.signal });
  } catch (error) {
    status = interrupted ? 'interrupted' : error instanceof VolumeError ? error.kind : 'failed';
    failure = { kind: status, message: error.message };
    evidence.event('failure', { outcome: status, message: error.message });
  }
  // Cleanup is never aborted by the signal that ended the run.
  const cleanup = await cleanupRun({ call: (role, verb) => call(role, verb), evidence, roles: touched });
  for (const [name, handler] of handlers) process.off(name, handler);
  if (!cleanup.clean) {
    if (status === 'passed') status = 'failed';
    failure ??= { kind: 'failed', message: 'cleanup left residue; rerun with --cleanup after fixing the guest' };
  }
  if (status === 'passed' && options.cleanupRun) status = 'cleaned';
  evidence.write('result.json', {
    ...metadata, status, finished: new Date().toISOString(), failure, checks: outcome.checks ?? [],
    stale_write_attempts: outcome.attempts ?? {}, cleanup,
  });
  evidence.write('run.json', { ...metadata, status });
  process.stderr.write(`remote-volume: ${status}${failure ? `: ${failure.message}` : ''}\n`);
  return exitCodes[status] ?? exitCodes.failed;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = await main(process.argv.slice(2));
}
