// Measures guest clock bounds for a measured-lab loss timing profile on the
// managed phase1 deployment. See docs/lab.md#lab-loss-clock-measurement.
//
// It changes no guest: each guest runs a read-only sampler that answers
// bracketed clock requests. It writes one evidence file with every raw
// sample, and one measurement receipt per bound and guest whose window
// passed every check. A refused window gets no receipt. Values are
// measured-lab only: the guests share the Mac's counter, CPU and power, so
// nothing here certifies native hardware.
import { spawn } from 'node:child_process';
import { lstatSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import { guestClockBounds, macSleepCheck, timerPeriodMs } from './loss-clock-bounds.mjs';
import { candidateSlot, inspectSpare, proof6Candidate, spareOption } from './loss-timing.mjs';
import { legacyHomeMessage, legacyLabEntries } from './legacy-slots.mjs';
import { digest, read } from './phase1-transfer.mjs';

const label = 'linux-arm64-vm-lab-loss-clock';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const hex64 = /^[0-9a-f]{64}$/;
const exitCodes = { measured: 0, refused: 1, interrupted: 1, partial: 3 };
const scope = 'Measured-lab clock bounds of Lima VMs on one Mac, against the Mac monotonic clock. Not native ' +
  'certification: production profiles need measured-native trials on real machines.';

export const measurementKind = 'canaveral-lab-loss-timing-measurement';
export const evidenceKind = 'canaveral-lab-loss-clock-evidence';
// An accepted window spans at least three 90-second leases (minimum_window_s);
// a run is a little longer so its last sample still clears that.
export const lossClockLimits = Object.freeze({
  minimum_window_s: 270, min_s: 300, max_s: 14_400, default_s: 1800, min_interval_ms: 250, max_interval_ms: 10_000,
  default_interval_ms: 1000, max_samples: 20_000, reply_ms: 5000, hello_ms: 60_000,
});

// Which profile bounds each guest's window supplies, and from which value.
// stopHostNs and initiationRealNs are not clock bounds; another tool
// observes them. An opted-in candidate learner has no mesh, so it supplies
// only the voter bounds.
export const boundSources = Object.freeze({
  host: { slowHostPpm: 'slow_ppm', lostHostNs: 'lost_ns', slowSurvivorPpm: 'slow_ppm', survivorClockLossNs: 'lost_ns' },
  control: {
    fastControllerPpm: 'fast_ppm', controllerErrorNs: 'controller_error_ns', fastObserverPpm: 'fast_ppm',
    observerErrorNs: 'observer_error_ns', slowSurvivorPpm: 'slow_ppm', survivorClockLossNs: 'lost_ns',
  },
  candidate: {
    fastControllerPpm: 'fast_ppm', controllerErrorNs: 'controller_error_ns', fastObserverPpm: 'fast_ppm',
    observerErrorNs: 'observer_error_ns',
  },
});
const sourcesOf = slot => boundSources[slot.candidate ? 'candidate' : slot.role];
export const notMeasuredHere = Object.freeze({
  stopHostNs: 'Deadline to an empty VM scope; observed by the stop latency measurement, not this tool.',
  initiationRealNs: 'Deadline to supervisor stop initiation; observed by the stop latency measurement, not this tool.',
});
const descriptions = {
  slow_ppm: 'Slowest guest boot clock rate: whole-window lower bound, at most 1000000',
  lost_ns: 'Largest guest clock time missing against the reported slow rate over any sampled interval, both brackets included',
  fast_ppm: 'Fastest guest boot clock rate: whole-window upper bound, at least 1000000',
  observer_error_ns: 'Largest guest boot clock gain over the reported fast rate over any sampled interval, both ' +
    'brackets and undetectable boot offset growth included',
  controller_error_ns: 'Largest guest boot clock gain over the reported fast rate, as for observerErrorNs, plus the ' +
    'largest 5 s userspace timer wake deviation (proxy for the daemon timer)',
};
export const assumptions = Object.freeze([
  'Real time is the Mac monotonic clock (process.hrtime). Every measured-lab bound uses this reference and the loss ' +
    'wait compares guest clocks through it, so a uniform rate error of the Mac clock cancels. That rate is not measured.',
  `A Mac sleep or clock step refuses a window: consecutive samples whose wall clock elapsed differs from monotonic ` +
    `elapsed by more than ${macSleepCheck.slew_ppm} ppm (NTP slew limit) plus ${macSleepCheck.resolution_ns} ns ` +
    '(two millisecond wall clock reads).',
  'Each guest CLOCK_MONOTONIC reading happened between the Mac send and receive stamps of its request, so real ' +
    'time between two readings lies within the later send minus the earlier receive and the later receive minus the ' +
    'earlier send.',
  'The daemon clock is CLOCK_BOOTTIME, which equals CLOCK_MONOTONIC plus an offset that only grows at suspend. ' +
    '/proc/uptime bounds that offset to 10 ms per sample; a window whose bounds do not overlap is refused. Monotonic ' +
    'readings can only understate a slow rate and overstate missing time. Fast errors charge, for every pair of ' +
    'samples, the largest offset growth their bounds cannot rule out.',
  'A rate and its allowance are a pair computed for the reported rate. A profile may use a slower slow rate or a ' +
    'faster fast rate; that never needs a larger allowance.',
  'controllerErrorNs includes the largest deviation of a guest userspace timer (Node setTimeout, CLOCK_MONOTONIC) ' +
    `from its ${timerPeriodMs} ms period. It is a proxy: the daemon's own timers are not instrumented.`,
  'The tool neither loads nor pauses guests. The operator-stated condition is recorded. Behaviour outside the ' +
    'observed window, condition and boot is not covered; a guest reboot invalidates every receipt for it.',
]);

function need(condition, message) {
  if (!condition) throw new Error(message);
}

const cleanText = (value, limit) => typeof value === 'string' && value.trim() !== '' &&
  Buffer.byteLength(value) <= limit && !/\p{Cc}/u.test(value);

// The managed phase1 topology bootstrapped for lab loss timing: c1..cN
// then both hosts, the shape the loss timing plan accepts. A candidate, by
// explicit opt-in only, is the spare cvl-lab-c4 learner of a three-voter
// deployment (see proof6Candidate in loss-timing.mjs). It is sampled as a
// separate subject after the guests.
export function lossClockDeployment(receipt, { candidate } = {}) {
  const voters = receipt?.voters;
  need(receipt?.status === 'deployed' && hex64.test(receipt.build_sha256 ?? '') &&
    /^[0-9a-f]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Number.isSafeInteger(voters) && voters >= 1 && voters <= 4 && Array.isArray(receipt.guests) &&
    receipt.guests.length === voters + 2, 'Expected a managed phase1 deployment receipt.');
  const names = [...Array.from({ length: voters }, (_, i) => `cvl-lab-c${i + 1}`), 'cvl-lab-h1', 'cvl-lab-h2'];
  const endpoints = [...Array.from({ length: voters }, (_, i) => i + 1), 5, 6];
  need(receipt.guests.every((slot, i) => slot?.guest === names[i] &&
    slot.expected_role === (i < voters ? 'control' : 'host') && uuid.test(slot.boot_id ?? '') &&
    uuid.test(slot.node_id ?? '') && /^192\.168\.104\.\d{1,3}$/.test(slot.management_ipv4 ?? '') &&
    slot.mesh?.endpoint === `198.18.124.${endpoints[i]}`) &&
    new Set(receipt.guests.map(slot => slot.node_id)).size === names.length &&
    new Set(receipt.guests.map(slot => slot.management_ipv4)).size === names.length,
  'The receipt does not describe the managed phase1 slots in order.');
  need(receipt.bootstrap_options?.labLossTiming === true,
    'Measured-lab bounds are only usable in a deployment bootstrapped with --lab-loss-timing.');
  const guests = receipt.guests.map(slot => ({
    guest: slot.guest, role: slot.expected_role, node_id: slot.node_id, boot_id: slot.boot_id,
    management_ipv4: slot.management_ipv4,
  }));
  let spare = null;
  if (candidate !== undefined) {
    const { guest, role, node_id, boot_id, management_ipv4 } = candidateSlot(candidate, { voters, guests });
    spare = { guest, role, node_id, boot_id, management_ipv4, candidate: true };
  }
  return {
    build_sha256: receipt.build_sha256, commit: receipt.commit, installation_id: receipt.installation_id, voters,
    guests, candidate: spare,
  };
}
const sampled = deployment => (deployment.candidate ? [...deployment.guests, deployment.candidate] : deployment.guests);

// The guest's first line must name this slot, boot and daemon identity.
function checkHello(hello, slot, deployment) {
  need(hello?.kind === 'hello' && hello.guest === slot.guest, 'the guest did not identify its slot');
  need(hello.boot_id === slot.boot_id, 'the guest boot differs from the deployment receipt');
  need(hello.identity?.installation_id === deployment.installation_id && hello.identity?.node_id === slot.node_id,
    'the guest identity differs from the deployment receipt');
  need(hello.timer_ms === timerPeriodMs, 'the guest timer period differs');
}

// Sample every guest in rounds. One request per guest is outstanding at a
// time, stamped on the Mac immediately before sending and on arrival.
export async function measureLossClocks({ deployment, seconds, intervalMs, condition }, io) {
  let interrupted = false;
  const stop = () => { interrupted = true; };
  io.signals.on('SIGINT', stop);
  io.signals.on('SIGTERM', stop);
  const guests = sampled(deployment).map(slot => ({ slot, session: null, hello: null, samples: [], error: null,
    end_discipline: null }));
  const started_utc = io.utc();
  try {
    await Promise.all(guests.map(async entry => {
      try {
        entry.session = io.open(entry.slot, seconds);
        const { value } = await entry.session.next(lossClockLimits.hello_ms);
        entry.hello = value;
        checkHello(value, entry.slot, deployment);
      } catch (error) {
        entry.error = `hello: ${error.message}`;
        entry.session?.close();
      }
    }));
    const start = io.hrtime();
    const duration = BigInt(seconds) * 1_000_000_000n;
    const period = BigInt(intervalMs) * 1_000_000n;
    for (let seq = 1; !interrupted; seq++) {
      const active = guests.filter(entry => !entry.error);
      if (!active.length) break;
      await Promise.all(active.map(async entry => {
        try {
          const mac_sent_ns = io.hrtime();
          const mac_wall_sent_ms = io.wallMs();
          const { value, received_ns, wall_ms } = await entry.session.request(`s ${seq}`, lossClockLimits.reply_ms);
          entry.samples.push({ seq, mac_sent_ns: String(mac_sent_ns), mac_received_ns: String(received_ns),
            mac_wall_sent_ms, mac_wall_received_ms: wall_ms, reply: value });
          need(value?.seq === seq, 'reply out of sequence');
          need(value.boot === entry.slot.boot_id, 'the guest rebooted during the run');
        } catch (error) {
          entry.error = `sample ${seq}: ${error.message}`;
          entry.session.close();
        }
      }));
      const next = start + BigInt(seq) * period;
      if (next - start > duration || interrupted) break;
      await io.sleepUntil(next);
    }
    if (!interrupted) {
      await Promise.all(guests.filter(entry => !entry.error).map(async entry => {
        try { entry.end_discipline = (await entry.session.request('d', lossClockLimits.reply_ms)).value?.discipline ?? null; }
        catch (error) { entry.end_discipline = { error: error.message }; }
      }));
    }
  } finally {
    for (const entry of guests) entry.session?.close();
    io.signals.off('SIGINT', stop);
    io.signals.off('SIGTERM', stop);
  }
  return { interrupted, started_utc, finished_utc: io.utc(), guests };
}

function receiptMethod(source, analysis, run, guest, evidenceSha) {
  const minutes = (Number(BigInt(analysis.derivation.window_mac_ns.inner) / 1_000_000_000n) / 60).toFixed(1);
  const text = `${descriptions[source]}. ${analysis.samples} bracketed samples over ${minutes} min on ${guest}, ` +
    `condition ${run.condition}. Evidence sha256:${evidenceSha}.`;
  need(cleanText(text, 512), 'receipt method exceeds 512 bytes');
  return text;
}

// Analyse every window and lay out the evidence, receipts and index. The
// receipts name the evidence digest; the index names every file digest.
export function lossClockOutputs(deployment, run, parameters) {
  const minimumNs = BigInt(lossClockLimits.minimum_window_s) * 1_000_000_000n;
  const missing = [];
  const guests = run.guests.map(({ slot, hello, samples, error, end_discipline }) => {
    let analysis = null;
    let refusal = error;
    if (!refusal && run.interrupted) refusal = 'the run was interrupted';
    if (!refusal) {
      try { analysis = guestClockBounds(samples, { boot: slot.boot_id, minimumNs }); }
      catch (failure) { refusal = failure.message; }
    }
    for (const [bound, source] of Object.entries(sourcesOf(slot))) {
      if (!analysis) missing.push(`${bound} for ${slot.guest}: ${refusal}.`);
      else if (analysis.bounds[source] === null) {
        missing.push(`${bound} for ${slot.guest}: ${analysis.derivation.timer.refused}.`);
      }
    }
    return { guest: slot.guest, role: slot.role, ...(slot.candidate && { candidate: true }), node_id: slot.node_id,
      boot_id: slot.boot_id, hello,
      end_discipline, refusal, derivation: analysis?.derivation ?? null, bounds: analysis?.bounds ?? null,
      accepted_samples: analysis?.samples ?? 0, samples };
  });
  const evidence = {
    kind: evidenceKind, schema: 1, label, provenance: 'measured-lab', scope,
    installation_id: deployment.installation_id, build_sha256: deployment.build_sha256, commit: deployment.commit,
    condition: parameters.condition, started_utc: run.started_utc, finished_utc: run.finished_utc,
    interrupted: run.interrupted,
    parameters: { seconds: parameters.seconds, interval_ms: parameters.intervalMs, timer_period_ms: timerPeriodMs,
      reply_timeout_ms: lossClockLimits.reply_ms, minimum_window_s: lossClockLimits.minimum_window_s },
    reference: { clock: 'Mac process.hrtime (monotonic, stops in Mac sleep)', wall: 'Mac Date.now', mac_sleep_check: macSleepCheck },
    assumptions, not_measured_here: notMeasuredHere,
    ...(deployment.candidate && { candidate: candidateRecord(deployment.candidate) }), guests,
  };
  const evidenceBytes = Buffer.from(`${JSON.stringify(evidence)}\n`);
  const evidenceSha = digest(evidenceBytes);
  const receipts = [];
  for (const entry of guests) {
    if (!entry.bounds) continue;
    for (const [bound, source] of Object.entries(sourcesOf(entry))) {
      const value = entry.bounds[source];
      if (value === null) continue;
      const receipt = {
        kind: measurementKind, schema: 1, provenance: 'measured-lab', installation_id: deployment.installation_id,
        build_sha256: deployment.build_sha256, commit: deployment.commit, bound,
        subject: { node_id: entry.node_id, boot_id: entry.boot_id }, conservative_value: value,
        samples: entry.accepted_samples,
        method: receiptMethod(source, { samples: entry.accepted_samples, derivation: entry.derivation }, parameters,
          entry.guest, evidenceSha),
      };
      const bytes = Buffer.from(`${JSON.stringify(receipt, null, 2)}\n`);
      receipts.push({ path: `receipts/${entry.guest}.${bound}.json`, bytes, bound, guest: entry.guest, value });
    }
  }
  const status = run.interrupted ? 'interrupted' : missing.length ? 'partial' : 'measured';
  const index = {
    label, status, provenance: 'measured-lab', scope,
    certification: 'none: measured-lab receipts never qualify a measured-native profile',
    evidence: { path: 'evidence.json', sha256: `sha256:${evidenceSha}` },
    receipts: receipts.map(({ path, bytes, bound, guest, value }) =>
      ({ path, sha256: `sha256:${digest(bytes)}`, bound, guest, conservative_value: value })),
    missing, not_measured_here: notMeasuredHere,
    ...(deployment.candidate && { candidate: candidateRecord(deployment.candidate) }),
  };
  return { status, evidenceBytes, receipts, index };
}

const candidateRecord = ({ guest, node_id, boot_id, management_ipv4 }) => ({ guest, role: 'learner', node_id, boot_id,
  management_ipv4, supplies: Object.keys(boundSources.candidate),
  note: 'A staged learner outside the voter set, sampled so voter bounds also cover it if it is promoted.' });

// Run only against the lab's own Lima home, the same check tools/lab/lab makes.
export function labHome(env = process.env) {
  const home = env.CANAVERAL_LAB_HOME ?? join(homedir(), '.lima-cvl');
  need(home.startsWith('/'), 'CANAVERAL_LAB_HOME must be absolute.');
  const stat = lstatSync(home, { throwIfNoEntry: false });
  const marker = join(home, '.canaveral-lab-home');
  const markerStat = lstatSync(marker, { throwIfNoEntry: false });
  need(stat?.isDirectory() && stat.uid === process.getuid() && (stat.mode & 0o777) === 0o700 &&
    markerStat?.isFile() && readFileSync(marker, 'utf8').trim() === 'phase1',
  `Not a phase1 lab home: ${home}`);
  const legacy = legacyLabEntries(home);
  need(legacy.length === 0, legacyHomeMessage(home, legacy));
  return home;
}

// A line-oriented session with the guest sampler over Lima's SSH. The Mac
// stamps a reply on arrival, before parsing it. Closing kills only this
// session's process group; the sampler also exits on EOF and its lifetime.
export function openSession(guest, args, clock, { command = 'limactl' } = {}) {
  const receiver = readFileSync(new URL('./loss-clock-guest.sh', import.meta.url), 'utf8');
  const child = spawn(command, [
    '--tty=false', 'shell', '--start=false', '--reconnect=false', '--workdir', '/opt/canaveral-lab',
    guest, '/bin/bash', '-c', receiver, 'loss-clock-guest', ...args,
  ], { env: { ...process.env, SSH: 'ssh' }, stdio: ['pipe', 'pipe', 'inherit'], detached: true });
  let buffer = '';
  let waiter = null;
  let failure = null;
  const fail = error => {
    failure ??= error;
    if (waiter) { const { reject } = waiter; waiter = null; reject(failure); }
  };
  let killed = false;
  const close = () => {
    if (killed || !child.pid || child.exitCode !== null || child.signalCode !== null) return;
    killed = true;
    // macOS reports EPERM for a group whose members have all exited.
    try { process.kill(-child.pid, 'SIGKILL'); }
    catch (error) { if (error.code !== 'ESRCH' && error.code !== 'EPERM') throw error; }
  };
  child.on('error', error => fail(error));
  child.on('close', () => fail(new Error('the guest session ended')));
  child.stdin.on('error', () => {});
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', chunk => {
    const received_ns = clock.hrtime();
    const wall_ms = clock.wallMs();
    buffer += chunk;
    if (buffer.length > 65536) { fail(new Error('oversized guest reply')); close(); return; }
    for (let at = buffer.indexOf('\n'); at >= 0; at = buffer.indexOf('\n')) {
      const line = buffer.slice(0, at);
      buffer = buffer.slice(at + 1);
      if (!waiter) { fail(new Error('unexpected guest output')); close(); return; }
      const { resolve: done } = waiter;
      waiter = null;
      try { done({ value: JSON.parse(line), received_ns, wall_ms }); }
      catch { fail(new Error('invalid guest reply')); close(); return; }
    }
  });
  const next = timeoutMs => new Promise((resolveNext, reject) => {
    if (failure) { reject(failure); return; }
    need(!waiter, 'a guest request is already outstanding');
    const timer = setTimeout(() => { fail(new Error('the guest did not reply in time')); close(); }, timeoutMs);
    waiter = {
      resolve: value => { clearTimeout(timer); resolveNext(value); },
      reject: error => { clearTimeout(timer); reject(error); },
    };
  });
  return {
    next,
    request(text, timeoutMs) {
      const reply = next(timeoutMs);
      if (!failure) child.stdin.write(`${text}\n`);
      return reply;
    },
    close,
  };
}

export function defaultIo(deployment) {
  const clock = { hrtime: () => process.hrtime.bigint(), wallMs: () => Date.now() };
  return {
    ...clock,
    utc: () => new Date().toISOString(),
    async sleepUntil(target) {
      const remaining = target - clock.hrtime();
      if (remaining > 0n) await sleep(Number(remaining / 1_000_000n));
    },
    open: (slot, seconds) => openSession(slot.guest,
      [deployment.build_sha256, slot.guest, slot.management_ipv4, String(seconds)], clock),
    inspectSpare: () => inspectSpare(deployment),
    signals: process,
  };
}

const usage = 'usage: loss-clock-measure.mjs measure [--spare=cvl-lab-c4] DEPLOY_RECEIPT OUTPUT_DIR ' +
  '[SECONDS [INTERVAL_MS [CONDITION]]]';

export async function main(argv, { env = process.env, io, log = console.log } = {}) {
  const { spare, rest: args } = spareOption(argv);
  const [verb, receiptPath, outputPath, secondsText, intervalText, condition = 'unstated', ...rest] = args;
  need(verb === 'measure' && receiptPath && outputPath && !rest.length, usage);
  const seconds = secondsText === undefined ? lossClockLimits.default_s : Number(secondsText);
  const intervalMs = intervalText === undefined ? lossClockLimits.default_interval_ms : Number(intervalText);
  need(Number.isSafeInteger(seconds) && /^[1-9][0-9]*$/.test(String(seconds)) &&
    seconds >= lossClockLimits.min_s && seconds <= lossClockLimits.max_s,
  `SECONDS must be from ${lossClockLimits.min_s} to ${lossClockLimits.max_s}. ${usage}`);
  need(Number.isSafeInteger(intervalMs) && intervalMs >= lossClockLimits.min_interval_ms &&
    intervalMs <= lossClockLimits.max_interval_ms,
  `INTERVAL_MS must be from ${lossClockLimits.min_interval_ms} to ${lossClockLimits.max_interval_ms}. ${usage}`);
  need(Math.floor((seconds * 1000) / intervalMs) + 1 <= lossClockLimits.max_samples,
    `At most ${lossClockLimits.max_samples} samples per guest. ${usage}`);
  need(/^[a-z][a-z0-9-]{0,31}$/.test(condition), `CONDITION must be a short lowercase label. ${usage}`);
  const receipt = JSON.parse(read(receiptPath, 262144));
  let deployment = lossClockDeployment(receipt);
  const output = resolve(outputPath);
  need(lstatSync(dirname(output), { throwIfNoEntry: false })?.isDirectory(), 'The output parent must exist.');
  need(!lstatSync(output, { throwIfNoEntry: false }), 'The output directory must not exist.');
  let runIo = io;
  if (!runIo) {
    env.LIMA_HOME = labHome(env);
    for (const key of Object.keys(env)) if (key.startsWith('LIMA_') && key !== 'LIMA_HOME') delete env[key];
    runIo = defaultIo(deployment);
  }
  // The candidate is read live from the spare before any sample. Its
  // sampler then refuses another slot, address, boot or identity.
  if (spare) deployment = lossClockDeployment(receipt, { candidate: proof6Candidate(receipt, await runIo.inspectSpare()) });
  mkdirSync(output, { mode: 0o700 });
  const parameters = { seconds, intervalMs, condition };
  const run = await measureLossClocks({ deployment, ...parameters }, runIo);
  const { status, evidenceBytes, receipts, index } = lossClockOutputs(deployment, run, parameters);
  writeFileSync(join(output, 'evidence.json'), evidenceBytes, { flag: 'wx', mode: 0o600 });
  if (receipts.length) mkdirSync(join(output, 'receipts'), { mode: 0o700 });
  for (const { path, bytes } of receipts) writeFileSync(join(output, path), bytes, { flag: 'wx', mode: 0o600 });
  const indexBytes = `${JSON.stringify(index, null, 2)}\n`;
  writeFileSync(join(output, 'index.json'), indexBytes, { flag: 'wx', mode: 0o600 });
  log(indexBytes.trimEnd());
  return exitCodes[status];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.log(JSON.stringify({ label, status: 'refused', error: error.message }));
    console.error('lab loss-clock:', error.message);
    process.exitCode = exitCodes.refused;
  });
}
