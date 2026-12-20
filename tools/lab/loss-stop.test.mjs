// Offline tests for the phase1 lab loss stop measurement. None starts Lima,
// a guest or a VM. Every time below is a test input, not a measurement.
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import {
  assessRuns, labHome, main, measurementKind, parseRun, readRuns, runKind, runSeries, stopDeployment,
} from './loss-stop.mjs';
import { digest } from './phase1-transfer.mjs';

const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const installation = '30000000-0000-0000-0000-000000000001';
const pin = 'a'.repeat(64);
const commit = 'b'.repeat(40);
const supervisorTest = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::' +
  'separate_supervisor_confirms_real_kvm_watchdog_halt';
// The keys loss-timing.mjs parseMeasurement accepts, and nothing else.
const receiptKeys = ['kind', 'schema', 'provenance', 'installation_id', 'build_sha256', 'commit', 'bound', 'subject',
  'conservative_value', 'samples', 'method'];

function receipt() {
  const names = ['cnv-lab-c1', 'cnv-lab-c2', 'cnv-lab-c3', 'cnv-lab-h1', 'cnv-lab-h2'];
  const endpoints = [1, 2, 3, 5, 6];
  return {
    status: 'deployed', build_sha256: pin, commit, installation_id: installation, voters: 3,
    bootstrap_options: { ordinaryRenewal: true, labLossTiming: true },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 3 ? 'control' : 'host', node_id: node(endpoints[i]), boot_id: boot(endpoints[i]),
      management_ipv4: `192.168.104.${endpoints[i] + 1}`, mesh: { endpoint: `198.18.124.${endpoints[i]}` },
    })),
  };
}
const deployment = stopDeployment(receipt(), 'cnv-lab-h1');

// A renewal-probe receipt whose halt record was first read `stopNs` after
// the renewed deadline.
function probe(i, stopNs, extra = {}) {
  const base = 10_000_000_000_000n + BigInt(i) * 1_000_000_000_000n;
  const due = base + 102_000_000_000n;
  const halt = due + BigInt(stopNs);
  return {
    guest: 'cnv-lab-h1', run_id: String(i).padStart(32, '0'), build_sha256: pin, commit,
    kernel_sha256: 'c'.repeat(64), initrd_sha256: 'd'.repeat(64), base_sha256: 'e'.repeat(64),
    marker: 'CANAVERAL_PHASE1_BOOT_' + 'f'.repeat(64), helper_sha256: '1'.repeat(64), supervisor_sha256: '2'.repeat(64),
    result: `${supervisorTest} passed`, generation: `40000000-0000-0000-0000-0000000000${String(i).padStart(2, '0')}`,
    boot_clock_ns: {
      boot: String(base + 1_000_000_000n), first_due: String(base + 90_000_000_000n),
      renewed_sent: String(base + 12_000_000_000n), renewed_due: String(due),
      running: String(base + 90_000_000_001n), halt_record: String(halt), complete_by: String(due + 2_200_000_000n),
      stopped: String(halt + 3_000_000n),
    },
    ...extra,
  };
}
const status = (extra = {}) => ({ service_state: 'active', boot_id: boot(5),
  identity: { installation_id: installation, node_id: node(5) }, raftLeader: null, ...extra });
const record = (index, probeReceipt, before = status(), after = status()) => Buffer.from(JSON.stringify({
  kind: runKind, schema: 1, index, host: 'cnv-lab-h1',
  before: { service_state: before.service_state, boot_id: before.boot_id, identity: before.identity },
  probe: probeReceipt, after: { service_state: after.service_state, boot_id: after.boot_id, identity: after.identity },
}));
const runsOf = stops => stops.map((stop, i) => parseRun(record(i + 1, probe(i + 1, stop)), deployment));

function rate(bound, value, extra = {}) {
  return Buffer.from(JSON.stringify({
    kind: measurementKind, schema: 1, provenance: 'measured-lab', installation_id: installation, build_sha256: pin,
    commit, bound, subject: { node_id: node(5), boot_id: boot(5) }, conservative_value: value, samples: 12,
    method: 'Boot clock against Mac monotonic brackets.', ...extra,
  }));
}
const rateValue = (bytes, value) => ({ value: BigInt(value), sha256: digest(bytes) });

function tempDir(t) {
  const dir = mkdtempSync(join(tmpdir(), 'cnv-loss-stop-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('phase1 loss stop deployment requires a managed host slot with its node, boot and endpoint', () => {
  assert.deepEqual(deployment, {
    installation_id: installation, build_sha256: pin, commit, guest: 'cnv-lab-h1', node_id: node(5), boot_id: boot(5),
    endpoint: '198.18.124.5',
  });
  assert.equal(stopDeployment(receipt(), 'cnv-lab-h2').boot_id, boot(6));
  assert.throws(() => stopDeployment(receipt(), 'cnv-lab-c1'), /cnv-lab-h1 or cnv-lab-h2/);
  const moved = receipt();
  moved.guests[3].mesh.endpoint = '198.18.124.6';
  assert.throws(() => stopDeployment(moved, 'cnv-lab-h1'), /no managed host slot/);
  const role = receipt();
  role.guests[3].expected_role = 'control';
  assert.throws(() => stopDeployment(role, 'cnv-lab-h1'), /no managed host slot/);
  assert.throws(() => stopDeployment({ ...receipt(), status: 'reset' }, 'cnv-lab-h1'), /deployment receipt/);
  assert.throws(() => stopDeployment({ ...receipt(), commit: 'short' }, 'cnv-lab-h1'), /deployment receipt/);
});

test('phase1 loss stop assessment bounds stop from the deadline to the halt record and emits a plan receipt', () => {
  const report = assessRuns(deployment, runsOf([310_000_000, 920_000_000, 450_000_001]));
  assert.equal(report.status, 'partial');
  assert.equal(report.runs, 3);
  assert.deepEqual(report.stop_host_ns.max_upper, '920000000');
  assert.deepEqual(report.stop_host_ns.min_upper, '310000000');
  assert.equal(report.censor_ns, '2200000000');
  assert.equal(report.samples[1].stop_host_upper_ns, '920000000');
  assert.equal(report.samples[1].initiation_host_upper_ns, '920000000');
  assert.equal(report.samples[1].initiation_host_lower_ns, '0');
  assert.equal(report.samples[1].observation_overstatement_ns.at_most, '50000000');
  assert.match(report.clock_domain.host, new RegExp(`CLOCK_BOOTTIME of cnv-lab-h1 boot ${boot(5)}`));
  const stop = report.receipts.stopHostNs;
  assert.deepEqual(Object.keys(stop).sort(), receiptKeys.slice().sort());
  assert.deepEqual(stop.subject, { node_id: node(5), boot_id: boot(5) });
  assert.equal(stop.kind, measurementKind);
  assert.equal(stop.provenance, 'measured-lab');
  assert.equal(stop.conservative_value, '920000000');
  assert.equal(stop.samples, 3);
  assert.ok(Buffer.byteLength(stop.method) <= 512);
  assert.equal(report.receipts.initiationRealNs, undefined);
  assert.match(report.missing[0], /slowHostPpm and lostHostNs/);
});

test('phase1 loss stop converts the initiation bound to real time only with this host rate and lost time', () => {
  const slow = rate('slowHostPpm', '999000');
  const lost = rate('lostHostNs', '50000000');
  const report = assessRuns(deployment, runsOf([310_000_000, 920_000_000]),
    { slowHostPpm: rateValue(slow, '999000'), lostHostNs: rateValue(lost, '50000000') });
  assert.equal(report.status, 'measured');
  // ceil((920000000 + 50000000) * 10^6 / 999000) = 970970971.
  assert.equal(report.receipts.initiationRealNs.conservative_value, '970970971');
  assert.equal(report.initiation.real_upper_ns, '970970971');
  assert.equal(report.initiation.slow_host_ppm_receipt, `sha256:${digest(slow)}`);
  assert.deepEqual(Object.keys(report.receipts.initiationRealNs).sort(), receiptKeys.slice().sort());
  assert.ok(Buffer.byteLength(report.receipts.initiationRealNs.method) <= 512);
  // A nominal clock and no lost time give the host bound unchanged.
  const exact = assessRuns(deployment, runsOf([920_000_000]),
    { slowHostPpm: { value: 1_000_000n, sha256: 'x' }, lostHostNs: { value: 0n, sha256: 'y' } });
  assert.equal(exact.receipts.initiationRealNs.conservative_value, '920000000');
});

test('phase1 loss stop refuses failed runs, gaps, other boots, builds, media and inconsistent times', () => {
  const runs = runsOf([310_000_000, 920_000_000]);
  assert.throws(() => assessRuns(deployment, [...runs, { index: 3, failed: 'lab renewal-probe exited with 1.' }]),
    /Run 3 failed .* no receipt/);
  assert.throws(() => assessRuns(deployment, [runs[0], { ...runs[1], index: 3 }]), /without gaps/);
  assert.throws(() => assessRuns(deployment, []), /1 to 50/);
  const twin = parseRun(record(2, probe(2, 5, { generation: probe(1, 5).generation })), deployment);
  assert.throws(() => assessRuns(deployment, [runs[0], twin]), /share a generation/);
  const media = parseRun(record(2, probe(2, 5, { kernel_sha256: '9'.repeat(64) })), deployment);
  assert.throws(() => assessRuns(deployment, [runs[0], media]), /different media/);
  assert.throws(() => parseRun(record(1, probe(1, 5), status({ boot_id: boot(9) })), deployment), /boot or identity/);
  assert.throws(() => parseRun(record(1, probe(1, 5), status(), status({ service_state: 'inactive' })), deployment),
    /managed daemon/);
  assert.throws(() => parseRun(record(1, probe(1, 5, { build_sha256: '0'.repeat(64) })), deployment), /deployed build/);
  assert.throws(() => parseRun(record(1, probe(1, 5, { result: 'real_qemu_kvm_boot passed' })), deployment),
    /passing renewal-probe/);
  const early = probe(1, 5);
  early.boot_clock_ns.halt_record = String(BigInt(early.boot_clock_ns.renewed_due) - 1n);
  assert.throws(() => parseRun(record(1, early), deployment), /inconsistent boot-clock/);
  const late = probe(1, 5);
  late.boot_clock_ns.stopped = String(BigInt(late.boot_clock_ns.complete_by) + 1n);
  assert.throws(() => parseRun(record(1, late), deployment), /inconsistent boot-clock/);
  const rounded = probe(1, 5);
  rounded.boot_clock_ns.halt_record = Number(rounded.boot_clock_ns.halt_record);
  assert.throws(() => parseRun(record(1, rounded), deployment), /passing renewal-probe/);
  assert.throws(() => parseRun(Buffer.from(JSON.stringify({ kind: runKind, schema: 1, index: 1, host: 'cnv-lab-h2' })),
    deployment), /this host/);
});

test('phase1 loss stop series brackets every probe with the deployed boot and stops at the first failure', async t => {
  const dir = tempDir(t);
  const calls = [];
  let boots = 0;
  const io = {
    async status(slot) {
      calls.push(['status', slot.guest]);
      boots += 1;
      return status(boots === 6 ? { boot_id: boot(9) } : {});
    },
    async probe(guest, args) {
      calls.push(['probe', guest, args.length]);
      return probe(calls.filter(call => call[0] === 'probe').length, 400_000_000);
    },
  };
  const runs = await runSeries({ deployment, runs: 5, dir, probeArgs: [pin, 'i', 'h', 'b', 's', 'p'] }, io);
  // The third run's closing status shows another boot, so it fails and ends the series.
  assert.deepEqual(calls.map(call => call[0]), ['status', 'probe', 'status', 'status', 'probe', 'status', 'status',
    'probe', 'status']);
  assert.deepEqual(readdirSync(dir).sort(), ['run-001.json', 'run-002.json', 'run-003.json']);
  assert.equal(runs[2].failed, 'cnv-lab-h1: the managed daemon, boot or identity differs from the deployment receipt.');
  assert.throws(() => assessRuns(deployment, runs), /Run 3 failed/);
  assert.equal(JSON.parse(readFileSync(join(dir, 'run-003.json'), 'utf8')).probe, undefined);
  const bad = tempDir(t);
  const refused = await runSeries({ deployment, runs: 2, dir: bad, probeArgs: [] },
    { status: async () => status(), probe: async () => { throw new Error('lab renewal-probe exited with 1.'); } });
  assert.deepEqual(refused, [{ index: 1, failed: 'lab renewal-probe exited with 1.' }]);
  await assert.rejects(runSeries({ deployment, runs: 51, dir: bad, probeArgs: [] }, io), /1 to 50/);
});

test('phase1 loss stop command validates arguments and the lab home before any guest call', async t => {
  const dir = tempDir(t);
  const receiptPath = join(dir, 'deploy.json');
  writeFileSync(receiptPath, JSON.stringify(receipt()));
  const calls = [];
  const io = { status: async () => { calls.push('status'); return status(); },
    probe: async () => { calls.push('probe'); return probe(1, 400_000_000); } };
  const media = ['image', 'c'.repeat(64), 'busybox', 'd'.repeat(64), 'phase1.json'];
  await assert.rejects(main(['run', receiptPath, 'cnv-lab-h1', '1', join(dir, 'out')], { io }), /usage/);
  await assert.rejects(main(['measure', receiptPath, 'cnv-lab-h1', join(dir, 'out')], { io }), /usage/);
  await assert.rejects(main(['run', receiptPath, 'cnv-lab-h1', '0', join(dir, 'out'), pin, ...media], { io }), /RUNS/);
  await assert.rejects(main(['run', receiptPath, 'cnv-lab-h1', '1', join(dir, 'out'), 'f'.repeat(64), ...media], { io }),
    /deployed build_sha256/);
  await assert.rejects(main(['run', receiptPath, 'cnv-lab-c1', '1', join(dir, 'out'), pin, ...media], { io }), /HOST/);
  mkdirSync(join(dir, 'used'));
  writeFileSync(join(dir, 'used', 'note'), '');
  await assert.rejects(main(['run', receiptPath, 'cnv-lab-h1', '1', join(dir, 'used'), pin, ...media], { io }), /empty/);
  const env = { CANAVERAL_LAB_HOME: join(dir, 'missing') };
  await assert.rejects(main(['run', receiptPath, 'cnv-lab-h1', '1', join(dir, 'home'), pin, ...media], { env }),
    /Not a phase1 lab home/);
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: 'relative' }), /absolute/);
  assert.deepEqual(calls, []);

  const logs = [];
  const out = join(dir, 'out');
  assert.equal(await main(['run', receiptPath, 'cnv-lab-h1', '1', out, pin, ...media], { io, log: s => logs.push(s) }), 3);
  assert.deepEqual(calls, ['status', 'probe', 'status']);
  const report = JSON.parse(logs[0]);
  assert.equal(report.status, 'partial');
  const stopPath = join(out, 'stopHostNs-cnv-lab-h1.json');
  assert.equal(report.receipt_files.stopHostNs.path, stopPath);
  assert.equal(report.receipt_files.stopHostNs.sha256, `sha256:${digest(readFileSync(stopPath))}`);
  assert.equal(JSON.parse(readFileSync(stopPath, 'utf8')).conservative_value, '400000000');

  const slow = join(dir, 'slow.json');
  const lost = join(dir, 'lost.json');
  writeFileSync(slow, rate('slowHostPpm', '1000000'));
  writeFileSync(lost, rate('lostHostNs', '0'));
  await assert.rejects(main(['assess', receiptPath, 'cnv-lab-h1', out, slow], { log: () => {} }), /usage/);
  logs.length = 0;
  assert.equal(await main(['assess', receiptPath, 'cnv-lab-h1', out, slow, lost], { log: s => logs.push(s) }), 0);
  assert.equal(JSON.parse(logs[0]).receipts.initiationRealNs.conservative_value, '400000000');
  assert.equal(readRuns(out, deployment).length, 1);
  writeFileSync(lost, rate('lostHostNs', '0', { subject: { node_id: node(6), boot_id: boot(6) } }));
  await assert.rejects(main(['assess', receiptPath, 'cnv-lab-h1', out, slow, lost], { log: () => {} }),
    /another deployment, host or boot/);
  writeFileSync(lost, rate('slowHostPpm', '0'));
  await assert.rejects(main(['assess', receiptPath, 'cnv-lab-h1', out, slow, lost], { log: () => {} }),
    /not a measured-lab lostHostNs/);
  writeFileSync(slow, rate('slowHostPpm', '0'));
  writeFileSync(lost, rate('lostHostNs', '0'));
  await assert.rejects(main(['assess', receiptPath, 'cnv-lab-h1', out, slow, lost], { log: () => {} }), /1 to 1000000/);
  // A receipt already written is never replaced by a different one.
  writeFileSync(slow, rate('slowHostPpm', '999999'));
  writeFileSync(join(out, 'initiationRealNs-cnv-lab-h1.json'), '{}\n');
  await assert.rejects(main(['assess', receiptPath, 'cnv-lab-h1', out, slow, lost], { log: () => {} }),
    /different receipt/);
});
