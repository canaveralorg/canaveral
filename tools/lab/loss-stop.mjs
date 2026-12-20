// Measures the stopHostNs and initiationRealNs loss timing evidence of one
// phase1 host from repeated supervised watchdog expiries. See
// docs/lab.md#lab-loss-stop-measurement.
//
// `run` repeats `lab renewal-probe` on the host, bracketing each probe with
// the host's managed daemon status so every run is bound to the deployed
// boot. `assess` turns those records into measurement receipts offline. It
// never derives a value from an example, and it refuses to emit a receipt
// when any run failed, because the probe aborts a stop slower than its own
// completion bound and that failure would otherwise drop the worst case.
import { spawn } from 'node:child_process';
import { lstatSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { digest, read, transfer } from './phase1-transfer.mjs';

const label = 'linux-arm64-vm-lab-loss-stop';
export const measurementKind = 'canaveral-lab-loss-timing-measurement';
export const runKind = 'canaveral-lab-loss-stop-run';
const supervisorTest = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::' +
  'separate_supervisor_confirms_real_kvm_watchdog_halt';
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const hex64 = /^[0-9a-f]{64}$/;
const decimal = /^(0|[1-9][0-9]{0,19})$/;
const U64 = 0xffffffffffffffffn;
const NOMINAL = 1_000_000n;
export const MAX_RUNS = 50;
// The supervised test polls the halt record at this interval
// (POLL_INTERVAL in process/kvm_tests.rs).
export const POLL_NS = 50_000_000n;
const exitCodes = { measured: 0, refused: 1, partial: 3 };
const clockTimes = ['boot', 'first_due', 'renewed_sent', 'renewed_due', 'running', 'halt_record', 'complete_by',
  'stopped'];

function need(condition, message) {
  if (!condition) throw new Error(message);
}
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const exactKeys = (value, keys) => object(value) && Object.keys(value).length === keys.length &&
  keys.every(key => Object.hasOwn(value, key));

// The measured host must be a host slot of the managed phase1 deployment.
export function stopDeployment(receipt, host) {
  need(receipt?.status === 'deployed' && hex64.test(receipt.build_sha256 ?? '') &&
    /^[0-9a-f]{40}$/.test(receipt.commit ?? '') && uuid.test(receipt.installation_id ?? '') &&
    Array.isArray(receipt.guests), 'Expected a managed phase1 deployment receipt.');
  need(host === 'cnv-lab-h1' || host === 'cnv-lab-h2', 'HOST must be cnv-lab-h1 or cnv-lab-h2.');
  const matches = receipt.guests.filter(slot => slot?.guest === host);
  const slot = matches[0];
  need(matches.length === 1 && slot.expected_role === 'host' && uuid.test(slot.node_id ?? '') &&
    uuid.test(slot.boot_id ?? '') && slot.mesh?.endpoint === `198.18.124.${host === 'cnv-lab-h1' ? 5 : 6}`,
  `The deployment receipt has no managed host slot ${host}.`);
  return {
    installation_id: receipt.installation_id, build_sha256: receipt.build_sha256, commit: receipt.commit,
    guest: host, node_id: slot.node_id, boot_id: slot.boot_id, endpoint: slot.mesh.endpoint,
  };
}

// The managed daemon must run the deployed identity on the deployed boot.
// A boot cannot change and return, so equal statuses around a probe bind
// its boot-clock times to that boot.
function bracket(status, deployment) {
  need(object(status) && status.service_state === 'active' && status.boot_id === deployment.boot_id &&
    status.identity?.installation_id === deployment.installation_id &&
    status.identity?.node_id === deployment.node_id,
  `${deployment.guest}: the managed daemon, boot or identity differs from the deployment receipt.`);
  return { boot_id: status.boot_id, service_state: status.service_state,
    identity: { installation_id: status.identity.installation_id, node_id: status.identity.node_id } };
}

// One `lab renewal-probe` receipt. The probe has already checked the four
// observations against its own windows; this recheck keeps a record read
// back from disk honest.
function probeTimes(probe, deployment) {
  need(object(probe) && probe.guest === deployment.guest && probe.build_sha256 === deployment.build_sha256 &&
    probe.commit === deployment.commit && probe.result === `${supervisorTest} passed` &&
    uuid.test(probe.generation ?? '') && /^[0-9a-f]{32}$/.test(probe.run_id ?? '') &&
    [probe.helper_sha256, probe.supervisor_sha256, probe.kernel_sha256, probe.initrd_sha256, probe.base_sha256]
      .every(value => hex64.test(value ?? '')) && typeof probe.marker === 'string' &&
    exactKeys(probe.boot_clock_ns, clockTimes) &&
    clockTimes.every(key => typeof probe.boot_clock_ns[key] === 'string' && decimal.test(probe.boot_clock_ns[key])),
  `${deployment.guest}: not a passing renewal-probe receipt for the deployed build.`);
  const t = Object.fromEntries(clockTimes.map(key => [key, BigInt(probe.boot_clock_ns[key])]));
  need(clockTimes.every(key => t[key] <= U64) && t.first_due < t.running && t.running < t.renewed_due &&
    t.renewed_due <= t.halt_record && t.halt_record <= t.stopped && t.stopped <= t.complete_by,
  `${deployment.guest}: renewal-probe run ${probe.run_id} has inconsistent boot-clock times.`);
  return t;
}

export function parseRun(bytes, deployment) {
  let record;
  try { record = JSON.parse(bytes.toString('utf8')); }
  catch { throw new Error('A run record is not JSON.'); }
  need(object(record) && record.kind === runKind && record.schema === 1 && Number.isSafeInteger(record.index) &&
    record.index >= 1 && record.host === deployment.guest, 'Not a loss stop run record for this host.');
  if (Object.hasOwn(record, 'failed')) {
    need(typeof record.failed === 'string', `Run ${record.index} has an invalid failure.`);
    return { index: record.index, failed: record.failed };
  }
  need(exactKeys(record, ['kind', 'schema', 'index', 'host', 'before', 'probe', 'after']),
    `Run ${record.index} has missing or unexpected fields.`);
  bracket(record.before, deployment);
  bracket(record.after, deployment);
  return { index: record.index, probe: record.probe, times: probeTimes(record.probe, deployment) };
}

// The watchdog arms its CLOCK_BOOTTIME timer at the renewed deadline and
// acts only once that timer has expired, so the stop starts no earlier than
// `renewed_due`. It writes the halt record only after QEMU exited, its
// process group was empty and its cgroup (when configured) was emptied, so
// the stop completed no later than the first poll that read the record.
// The probe logs no initiation event: completion also bounds initiation.
export function runSample(times) {
  return {
    deadline_ns: String(times.renewed_due),
    completion_observed_ns: String(times.halt_record),
    stopped_confirmed_ns: String(times.stopped),
    stop_host_upper_ns: String(times.halt_record - times.renewed_due),
    initiation_host_upper_ns: String(times.halt_record - times.renewed_due),
    initiation_host_lower_ns: '0',
    // The record was written after the previous poll that missed it, so
    // the upper bounds overstate by at most one poll interval plus a read.
    observation_overstatement_ns: { at_most: String(POLL_NS), plus: 'one halt record read' },
    censor_ns: String(times.complete_by - times.renewed_due),
  };
}

function rateReceipt(bytes, deployment, bound) {
  let receipt;
  const name = `The ${bound} receipt sha256:${digest(bytes)}`;
  try { receipt = JSON.parse(bytes.toString('utf8')); }
  catch { throw new Error(`${name} is not JSON.`); }
  need(exactKeys(receipt, ['kind', 'schema', 'provenance', 'installation_id', 'build_sha256', 'commit', 'bound',
    'subject', 'conservative_value', 'samples', 'method']) && receipt.kind === measurementKind &&
    receipt.schema === 1 && receipt.provenance === 'measured-lab' && receipt.bound === bound,
  `${name} is not a measured-lab ${bound} receipt.`);
  need(receipt.installation_id === deployment.installation_id && receipt.build_sha256 === deployment.build_sha256 &&
    receipt.commit === deployment.commit && receipt.subject?.node_id === deployment.node_id &&
    receipt.subject?.boot_id === deployment.boot_id, `${name} was measured on another deployment, host or boot.`);
  need(typeof receipt.conservative_value === 'string' && decimal.test(receipt.conservative_value),
    `${name} has no decimal conservative_value.`);
  const value = BigInt(receipt.conservative_value);
  need(bound !== 'slowHostPpm' || (value >= 1n && value <= NOMINAL), `${name} must be from 1 to 1000000 ppm.`);
  return { value, sha256: digest(bytes) };
}

function measurement(deployment, bound, value, samples, method) {
  need(value <= U64 && Buffer.byteLength(method) <= 512, `Cannot express the ${bound} measurement.`);
  return {
    kind: measurementKind, schema: 1, provenance: 'measured-lab', installation_id: deployment.installation_id,
    build_sha256: deployment.build_sha256, commit: deployment.commit, bound,
    subject: { node_id: deployment.node_id, boot_id: deployment.boot_id }, conservative_value: String(value),
    samples, method,
  };
}

// Every run must have passed on the deployed boot with the same media and
// binaries. The receipt value is the largest per-run upper bound. It is not
// a tail bound beyond the runs taken.
export function assessRuns(deployment, runs, { slowHostPpm, lostHostNs } = {}) {
  need(runs.length >= 1 && runs.length <= MAX_RUNS, `Expected 1 to ${MAX_RUNS} run records.`);
  const indexes = runs.map(run => run.index).sort((a, b) => a - b);
  need(indexes.every((index, i) => index === i + 1), 'Run records must be numbered 1 to N without gaps.');
  const failed = runs.filter(run => run.failed);
  need(!failed.length, `Run ${failed[0]?.index} failed (${failed[0]?.failed}); a failed or censored expiry ` +
    'can hide the slowest stop, so no receipt is emitted.');
  for (const key of ['generation', 'run_id']) {
    need(new Set(runs.map(run => run.probe[key])).size === runs.length, `Two runs share a ${key}.`);
  }
  const media = run => ['kernel_sha256', 'initrd_sha256', 'base_sha256', 'marker', 'helper_sha256',
    'supervisor_sha256'].map(key => run.probe[key]).join(' ');
  need(new Set(runs.map(media)).size === 1, 'Runs used different media or supervised binaries.');
  const ordered = runs.slice().sort((a, b) => a.index - b.index);
  const samples = ordered.map(run => ({ index: run.index, generation: run.probe.generation,
    run_id: run.probe.run_id, ...runSample(run.times) }));
  const stops = samples.map(sample => BigInt(sample.stop_host_upper_ns));
  const max = stops.reduce((a, b) => (b > a ? b : a));
  const min = stops.reduce((a, b) => (b < a ? b : a));
  const censor = samples.map(sample => BigInt(sample.censor_ns)).reduce((a, b) => (b < a ? b : a));
  const n = runs.length;
  const domain = `CLOCK_BOOTTIME of ${deployment.guest} boot ${deployment.boot_id}`;
  const stopHostNs = measurement(deployment, 'stopHostNs', max, n,
    `lab loss-stop: ${n} supervised renewal-probe watchdog expiries on ${domain}. Max of first halt record poll ` +
    `(${POLL_NS / 1_000_000n} ms) minus armed deadline: deadline to exited QEMU process group. Probe aborts ` +
    `stops over ${censor} ns.`);
  const receipts = { stopHostNs };
  const missing = [];
  let initiation = null;
  if (slowHostPpm && lostHostNs) {
    // Real time over a host interval H with at most `lost` host time missing
    // and a clock no slower than a ppm is at most (H + lost) * 10^6 / a.
    const value = ((max + lostHostNs.value) * NOMINAL + slowHostPpm.value - 1n) / slowHostPpm.value;
    receipts.initiationRealNs = measurement(deployment, 'initiationRealNs', value, n,
      `lab loss-stop: ceil((${max} ns stop upper bound + lostHostNs ${lostHostNs.value}) * 1e6 / slowHostPpm ` +
      `${slowHostPpm.value}); receipts sha256:${slowHostPpm.sha256.slice(0, 16)}, ` +
      `sha256:${lostHostNs.sha256.slice(0, 16)}. No initiation event is logged; completion bounds it.`);
    initiation = { host_upper_ns: String(max), lost_host_ns: String(lostHostNs.value),
      slow_host_ppm: String(slowHostPpm.value), real_upper_ns: String(value),
      slow_host_ppm_receipt: `sha256:${slowHostPpm.sha256}`, lost_host_ns_receipt: `sha256:${lostHostNs.sha256}` };
  } else {
    missing.push('initiationRealNs needs this host\'s slowHostPpm and lostHostNs receipts to convert ' +
      'host time to real time.');
  }
  return {
    label, status: missing.length ? 'partial' : 'measured', host: deployment.guest,
    deployment: { installation_id: deployment.installation_id, build_sha256: deployment.build_sha256,
      commit: deployment.commit, node_id: deployment.node_id, boot_id: deployment.boot_id },
    clock_domain: { host: domain, deadline: 'renewed Deadline.due armed on the qemu-helper watchdog timerfd',
      real: initiation ? 'converted with the slowHostPpm and lostHostNs receipts' : 'not converted' },
    contract: {
      stopHostNs: 'Host time from the deadline to driver power-off. Measured from the deadline, so it also ' +
        'covers initiation.',
      initiationRealNs: 'Real time from the deadline to the watchdog starting the stop. Bounded by completion, ' +
        'because the probe observes no earlier stop event.',
    },
    runs: n,
    stop_host_ns: { min_upper: String(min), max_upper: String(max), widening_ns: '0',
      widening: 'Each sample is already an upper bound: the stop cannot start before the armed deadline and ' +
        'the clock is read after the record.' },
    censor_ns: String(censor),
    initiation,
    samples,
    receipts,
    missing,
  };
}

function writeOnce(path, bytes) {
  try { writeFileSync(path, bytes, { flag: 'wx', mode: 0o600 }); }
  catch (error) {
    need(error.code === 'EEXIST', `Cannot write ${path}: ${error.message}`);
    need(readFileSync(path).equals(bytes), `${path} already holds a different receipt.`);
  }
}

export function writeReceipts(dir, report) {
  const paths = {};
  for (const [bound, receipt] of Object.entries(report.receipts)) {
    const path = join(dir, `${bound}-${report.host}.json`);
    const bytes = Buffer.from(JSON.stringify(receipt, null, 2) + '\n');
    writeOnce(path, bytes);
    paths[bound] = { path, sha256: `sha256:${digest(bytes)}` };
  }
  return paths;
}

const runName = index => `run-${String(index).padStart(3, '0')}.json`;

export function readRuns(dir, deployment) {
  const names = readdirSync(dir).filter(name => /^run-\d{3}\.json$/.test(name)).sort();
  return names.map(name => {
    const run = parseRun(read(join(dir, name), 1 << 20), deployment);
    need(name === runName(run.index), `${name} holds run ${run.index}.`);
    return run;
  });
}

// Each run is recorded before the next starts. The first failure is
// recorded and ends the series.
export async function runSeries({ deployment, runs, dir, probeArgs }, io) {
  need(Number.isSafeInteger(runs) && runs >= 1 && runs <= MAX_RUNS, `RUNS must be from 1 to ${MAX_RUNS}.`);
  for (let index = 1; index <= runs; index++) {
    const record = { kind: runKind, schema: 1, index, host: deployment.guest };
    try {
      record.before = bracket(await io.status(deployment), deployment);
      record.probe = await io.probe(deployment.guest, probeArgs);
      probeTimes(record.probe, deployment);
      record.after = bracket(await io.status(deployment), deployment);
    } catch (error) {
      for (const key of ['before', 'probe', 'after']) delete record[key];
      record.failed = error.message;
    }
    writeOnce(join(dir, runName(index)), Buffer.from(JSON.stringify(record, null, 2) + '\n'));
    if (record.failed) break;
  }
  return readRuns(dir, deployment);
}

// Run only against the lab's own Lima home, the same check tools/lab/lab makes.
export function labHome(env = process.env) {
  const home = env.CANAVERAL_LAB_HOME ?? join(homedir(), '.lima-canaveral');
  need(home.startsWith('/'), 'CANAVERAL_LAB_HOME must be absolute.');
  const stat = lstatSync(home, { throwIfNoEntry: false });
  const marker = join(home, '.canaveral-lab-home');
  const markerStat = lstatSync(marker, { throwIfNoEntry: false });
  need(stat?.isDirectory() && stat.uid === process.getuid() && (stat.mode & 0o777) === 0o700 &&
    markerStat?.isFile() && readFileSync(marker, 'utf8').trim() === 'phase1',
  `Not a phase1 lab home: ${home}`);
  return home;
}

const lab = fileURLToPath(new URL('./lab', import.meta.url));

// The probe goes through tools/lab/lab, which holds the probe lock and
// checks the slot, profile and pinned inputs.
function probeThroughLab(guest, probeArgs, env) {
  return new Promise((resolve, reject) => {
    const child = spawn(lab, ['renewal-probe', guest, ...probeArgs], {
      env: { ...env, CANAVERAL_LAB_PROFILE: 'phase1' }, stdio: ['ignore', 'pipe', 'inherit'],
    });
    const forward = signal => () => child.kill(signal);
    const handlers = { SIGINT: forward('SIGINT'), SIGTERM: forward('SIGTERM') };
    for (const [signal, handler] of Object.entries(handlers)) process.once(signal, handler);
    let output = '';
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', chunk => { if (output.length < 65536) output += chunk; });
    child.on('error', reject);
    child.on('close', (code, signal) => {
      for (const [name, handler] of Object.entries(handlers)) process.off(name, handler);
      if (code !== 0) return reject(new Error(`lab renewal-probe exited with ${signal ?? code}.`));
      try { resolve(JSON.parse(output)); }
      catch { reject(new Error('lab renewal-probe returned an invalid receipt.')); }
    });
  });
}

export function defaultIo(env) {
  return {
    status: deployment => transfer(deployment.guest, 'phase1-deploy-guest',
      [deployment.build_sha256, deployment.guest, deployment.endpoint, 'status'], [], 7000, 4 << 20),
    probe: (guest, probeArgs) => probeThroughLab(guest, probeArgs, env),
  };
}

function rates(deployment, slowPath, lostPath) {
  need(Boolean(slowPath) === Boolean(lostPath), 'Give both the slowHostPpm and the lostHostNs receipt, or neither.');
  if (!slowPath) return {};
  return {
    slowHostPpm: rateReceipt(read(slowPath, 65536), deployment, 'slowHostPpm'),
    lostHostNs: rateReceipt(read(lostPath, 65536), deployment, 'lostHostNs'),
  };
}

const usage = 'usage: loss-stop.mjs run DEPLOY_RECEIPT HOST RUNS OUT_DIR PIN IMAGE IMAGE_SHA256 BUSYBOX ' +
  'BUSYBOX_SHA256 PHASE1_JSON\n       loss-stop.mjs assess DEPLOY_RECEIPT HOST RUN_DIR ' +
  '[SLOW_HOST_PPM_RECEIPT LOST_HOST_NS_RECEIPT]';

export async function main(args, { env = process.env, io, log = console.log } = {}) {
  const [verb, receiptPath, host, ...rest] = args;
  need((verb === 'run' && rest.length === 8) || (verb === 'assess' && (rest.length === 1 || rest.length === 3)),
    usage);
  const deployment = stopDeployment(JSON.parse(read(receiptPath, 262144)), host);
  let runs;
  let dir;
  if (verb === 'run') {
    const [count, out, pin, ...media] = rest;
    need(/^[1-9][0-9]?$/.test(count), `RUNS must be from 1 to ${MAX_RUNS}.`);
    need(pin === deployment.build_sha256, 'PIN must be the deployed build_sha256.');
    dir = out;
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    need(readdirSync(dir).length === 0, 'OUT_DIR must be new or empty.');
    let runIo = io;
    if (!runIo) {
      env.LIMA_HOME = labHome(env);
      for (const key of Object.keys(env)) if (key.startsWith('LIMA_') && key !== 'LIMA_HOME') delete env[key];
      runIo = defaultIo(env);
    }
    runs = await runSeries({ deployment, runs: Number(count), dir, probeArgs: [pin, ...media] }, runIo);
  } else {
    dir = rest[0];
    runs = readRuns(dir, deployment);
  }
  const report = assessRuns(deployment, runs, verb === 'assess' ? rates(deployment, rest[1], rest[2]) : {});
  report.receipt_files = writeReceipts(dir, report);
  log(JSON.stringify(report, null, 2));
  return exitCodes[report.status];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.log(JSON.stringify({ label, status: 'refused', error: error.message }));
    console.error('lab loss-stop:', error.message);
    process.exitCode = exitCodes.refused;
  });
}
