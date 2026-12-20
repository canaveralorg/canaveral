// In-process tests for tools/lab/service-probe-analyze.mjs. The evidence comes
// from the probe client embedded in tools/lab/service-probe-guest.sh, loaded
// into this process and run with a virtual clock and fake transports, so the
// analyser reads the records the real client writes. They start no process,
// open no socket and only read files of this repository.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  BOOT_STEP_NS, EvidenceError, REPORT, UsageError, analyze, dnsClass, main, parseArgs, parseEvidence, readEvidence,
} from './service-probe-analyze.mjs';

const script = readFileSync(new URL('./service-probe-guest.sh', import.meta.url), 'utf8');
const begin = "  cat <<'CLIENT'\n";
const clientStart = script.indexOf(begin) + begin.length;
const source = script.slice(clientStart, script.indexOf('\nCLIENT\n', clientStart));
const probe = (() => {
  const module = { exports: {} };
  // eslint-disable-next-line no-new-func
  new Function('module', 'exports', 'require', source)(module, module.exports, createRequire(import.meta.url));
  return module.exports;
})();

const SERVICE = '01234567-0123-4567-89ab-0123456789ab';
const TASK = `cvl-${'0123456789abcdef'.repeat(4)}`;
const NAMESPACE = `org-${'a'.repeat(32)}`;
const BOOT = '11111111-2222-4333-8444-555555555555';
const OTHER_BOOT = '99999999-2222-4333-8444-555555555555';
const LOCAL = '10.81.0.10';
const REMOTE = '10.81.0.70';
const BOOT_BASE = 5_000_000_000n;
const s = seconds => BigInt(Math.round(seconds * 1000)) * 1_000_000n;
const u16 = value => { const b = Buffer.alloc(2); b.writeUInt16BE(value); return b; };
const u32 = value => { const b = Buffer.alloc(4); b.writeUInt32BE(value); return b; };

function reply(check, { rcode = 0, addresses = [] } = {}) {
  const header = Buffer.alloc(12);
  header.writeUInt16BE(7, 0);
  header.writeUInt16BE(0x8100 | rcode, 2);
  header.writeUInt16BE(1, 4);
  header.writeUInt16BE(addresses.length, 6);
  const records = addresses.map(address => Buffer.concat([Buffer.from([0xc0, 0x0c]), u16(1), u16(1), u32(0), u16(4),
    Buffer.from(address.split('.').map(Number))]));
  const buffer = Buffer.concat([header, probe.encodeName(check.name), u16(probe.TYPES[check.type]), u16(1), ...records]);
  return { kind: 'reply', reply: probe.decodeReply(buffer), elapsed_us: 150 };
}

function healthy(check) {
  if (check.kind === 'service' || check.kind === 'ordinal') return reply(check, { addresses: check.addresses });
  if (check.kind === 'empty') return reply(check);
  return reply(check, { rcode: check.kind === 'absent' ? 3 : 2 });
}
const ok200 = () => ({ connected: true, head: Buffer.from('HTTP/1.0 200 OK\r\n'), bytes: 900 });
const identity = probe.parseIdentity(['4242', '987654', '4026532999', `/canaveral/r-1/${TASK}`, '10.81.0.11',
  '10.81.0.1', 'cvl', BOOT, `${LOCAL},10.81.0.11`]);

// Runs the real probe loop on a virtual clock. `dns` and `http` see the
// virtual time the sample began; `cost` is charged once per sample and
// `oversleep` delays a sample past its slot.
async function record({ args = [], dns = (check, at) => healthy(check, at), http = ok200, cost = () => s(0.01),
  oversleep = () => 0n, inspection = () => 0n, alive = () => ({ alive: true }), stopAfter = Infinity } = {}) {
  const plan = probe.parsePlan(['cnv-lab-c2', NAMESPACE, TASK, SERVICE, LOCAL, REMOTE, '0', ...args]);
  let now = 0n;
  let at = 0n;
  let seq = 0;
  let charged = false;
  const lines = [];
  const charge = () => { if (!charged) { charged = true; now += cost(seq); } };
  const io = {
    runtime: () => ({ node: 'test', uid: 65534, gid: 65534 }),
    clock: () => ({ boot_id: BOOT, boottime_ns: String(((BOOT_BASE + now) / BOOT_STEP_NS) * BOOT_STEP_NS),
      realtime_ns: String(1_800_000_000_000_000_000n + now), monotonic_ns: String(now) }),
    monotonicNs: () => now,
    stopped: () => seq >= stopAfter,
    write: entry => lines.push(JSON.stringify(entry)),
    sleepUntil: async due => { if (due > now) now = due; now += oversleep(seq + 1); },
    clientAlive: () => { seq += 1; charged = false; at = now; now += inspection(seq); return alive(seq); },
    dns: async check => { charge(); return dns(check, at); },
    http: async target => { charge(); return http(target, at); },
  };
  const code = await probe.runProbe(plan, identity, io);
  return { code, text: `${lines.join('\n')}\n`, lines };
}

const boot = seconds => BOOT_BASE + s(seconds);
const outage = (start, end, cut = '40s', extra = {}) => ({ boot_id: BOOT, start_ns: boot(start), end_ns: boot(end), cut,
  guest: null, ...extra });
const run = (text, window) => analyze(parseEvidence(text), window);
const codes = report => report.findings.map(finding => finding.code);
const edit = (text, line, change) => {
  const lines = text.trimEnd().split('\n');
  const index = line < 0 ? lines.length + line : line;
  const entry = JSON.parse(lines[index]);
  change(entry);
  lines[index] = JSON.stringify(entry);
  return `${lines.join('\n')}\n`;
};

// A 40 s cut at 20 s healed by cleanup at 60 s. The remote replica's answer
// and HTTP stay lost until 62 s; the local name and the resolver stay up.
const remoteLoss = { dns: (check, at) => {
  const cut = at >= s(20) && at < s(62);
  if (!cut) return healthy(check);
  if (check.kind === 'service') return reply(check, { addresses: [LOCAL] });
  if (check.kind === 'ordinal' && check.addresses[0] === REMOTE) return reply(check, { rcode: 2 });
  return healthy(check);
}, http: (target, at) => (target.role === 'remote' && at >= s(20) && at < s(62) ? { timed_out: true, connected: false }
  : ok200()) };
const cut40 = ['--samples', '400', '--interval-ms', '250', '--timeout-ms', '200'];

test('service probe analysis splits a full-set 40 s cut into baseline, during and after windows and keeps the remote answer apart from the local name', async () => {
  const { code, text } = await record({ args: ['--samples', '300', '--interval-ms', '375', '--timeout-ms', '300',
    '--set', 'full'], ...remoteLoss });
  assert.equal(code, 1);
  const report = run(text, outage(20, 60));
  assert.equal(report.report, REPORT);
  assert.equal(report.status, 'analyzed');
  assert.deepEqual(report.findings, []);
  assert.equal(report.complete, true);
  assert.equal(report.probe.set, 'full');
  assert.deepEqual([report.outage.window_ms, report.outage.beyond_cut_ms], [40000, 0]);
  const { baseline, during, after } = report.windows;
  assert.equal(baseline.failed_samples, 0);
  assert.equal(during.failed_samples, during.samples);
  assert.equal(during.signals.remote_answer_lost, during.samples);
  assert.equal(during.signals.http_remote_unreachable, during.samples);
  assert.equal(during.signals.servfail, during.samples);
  assert.deepEqual([during.signals.local_name_lost, during.signals.resolver_silent, during.signals.http_local_unreachable],
    [0, 0, 0]);
  assert.equal(after.signals.remote_answer_lost > 0, true);
  const checks = report.checks;
  assert.deepEqual(checks['service.cvl'].windows.during.failures, { lost_remote: during.samples });
  assert.deepEqual(checks['ordinal1.cvl'].windows.during.failures, { servfail: during.samples });
  assert.equal(checks['ordinal1.cvl'].role, 'remote');
  assert.equal(checks['ordinal0.cnv'].role, 'local');
  assert.equal(checks['ordinal0.cvl'].windows.during.fail, 0);
  assert.equal(checks['unknown.cvl'].role, 'control');
  assert.deepEqual(checks['http.remote'].windows.during.failures, { connect_timeout: during.samples });
  assert.equal(checks['http.local'].longest_failing_run, null);
});

test('service probe analysis reports first recovery and the longest failing run with bounds the rapid sampling allows', async () => {
  const { text } = await record({ args: [...cut40, '--set', 'rapid', '--http', 'remote'], ...remoteLoss });
  const report = run(text, outage(20, 60));
  assert.deepEqual(report.findings, []);
  assert.deepEqual(Object.keys(report.checks), ['service.cvl', 'service.cnv', 'ordinal0.cvl', 'ordinal1.cvl', 'http.remote']);
  assert.deepEqual([report.windows.baseline.samples, report.windows.during.samples, report.windows.after.samples,
    report.windows.edge_start.samples, report.windows.edge_end.samples], [80, 160, 160, 0, 0]);
  const service = report.checks['service.cvl'];
  assert.deepEqual(service.onset, { seq: 81, from_start_ms: 0 });
  // Last failing sample at 61.75 s, first passing one at 62.00 s plus its
  // 10 ms boot step and 10 ms of work.
  assert.deepEqual(service.first_recovery, { seq: 249, from_start_ms: [41750, 42020], from_end_ms: [1750, 2020] });
  assert.equal(service.failures_after_first_recovery, 0);
  assert.equal(service.unrecovered, false);
  assert.deepEqual(service.longest_failing_run, { samples: 168, first_seq: 81, last_seq: 248, first_from_start_ms: 0,
    last_from_start_ms: 41750, failing_span_min_ms: 41730, failing_span_max_ms: 42270, open: null });
  assert.equal(report.checks['ordinal0.cvl'].onset, null);
  assert.equal(report.checks['ordinal0.cvl'].first_recovery, null);
});

test('service probe analysis tells resolver silence from SERVFAIL and a lost local name', async () => {
  const silent = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'],
    dns: (check, at) => (at >= s(20) && at < s(30) ? { kind: 'timeout', elapsed_us: 200000 } : healthy(check)) });
  const quiet = run(silent.text, outage(20, 30, '10s'));
  assert.equal(quiet.windows.during.signals.resolver_silent, quiet.windows.during.samples);
  assert.deepEqual([quiet.windows.during.signals.servfail, quiet.windows.during.signals.remote_answer_lost,
    quiet.windows.during.signals.local_name_lost], [0, 0, 0]);
  assert.deepEqual(quiet.checks['service.cnv'].windows.during.failures, { silent: quiet.windows.during.samples });

  for (const [rcode, expected] of [[2, 'servfail'], [3, 'nxdomain']]) {
    const errors = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'],
      dns: (check, at) => (check.kind === 'service' && at >= s(20) && at < s(30) ? reply(check, { rcode }) : healthy(check)) });
    const report = run(errors.text, outage(20, 30, '10s'));
    const { signals, samples } = report.windows.during;
    assert.equal(signals.servfail, rcode === 2 ? samples : 0);
    assert.deepEqual([signals.local_name_lost, signals.remote_answer_lost], [0, 0]);
    assert.deepEqual(report.checks['service.cvl'].windows.during.failures, { [expected]: samples });
  }

  const local = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'],
    dns: (check, at) => {
      if (at < s(20) || at >= s(30)) return healthy(check);
      if (check.kind === 'service') return reply(check, { addresses: [REMOTE] });
      return check.addresses[0] === LOCAL ? reply(check, { rcode: 3 }) : healthy(check);
    } });
  const lost = run(local.text, outage(20, 30, '10s'));
  assert.equal(lost.windows.during.signals.local_name_lost, lost.windows.during.samples);
  assert.equal(lost.windows.during.signals.remote_answer_lost, 0);
  assert.deepEqual(lost.checks['service.cvl'].windows.during.failures, { lost_local: lost.windows.during.samples });
  assert.deepEqual(lost.checks['ordinal0.cvl'].windows.during.failures, { nxdomain: lost.windows.during.samples });

  const check = { id: 'service.cvl', role: 'service', expect: 'NOERROR', addresses: [LOCAL, REMOTE] };
  const entry = (status, addresses = [], partial = false) => ({ verdict: 'fail', status, addresses, partial,
    answered: !['timeout', 'unreachable', 'error', 'malformed'].includes(status) });
  assert.equal(dnsClass(entry('SERVFAIL'), check), 'servfail');
  assert.equal(dnsClass(entry('unreachable'), check), 'transport');
  assert.equal(dnsClass(entry('malformed'), check), 'malformed');
  assert.equal(dnsClass(entry('REFUSED'), check), 'rcode');
  assert.equal(dnsClass(entry('NOERROR'), check), 'no_address');
  assert.equal(dnsClass(entry('NOERROR', [REMOTE, LOCAL]), check), 'wrong_answer');
  assert.equal(dnsClass(entry('NOERROR', [LOCAL], true), check), 'wrong_answer');
});

test('service probe analysis classes the windows by boot clock and flags thin coverage against the run guidance', async () => {
  const { text } = await record({ args: ['--samples', '200', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'] });
  // Inspection of the client's PID and a fraction of a microsecond spent in
  // the sample both count against the time available before the outage.
  const slow = await record({ args: ['--samples', '60', '--interval-ms', '1000'],
    inspection: () => 20_000_001n });
  assert.equal(JSON.parse(slow.lines[1]).elapsed_us, 30_001);
  assert.equal(run(slow.text, outage(5.03, 45.03)).windows.edge_start.samples, 1);

  // The samples run from 0 to 49.75 s on the virtual clock.
  const straddle = run(text, outage(5.005, 45.005));
  assert.deepEqual([straddle.windows.edge_start.samples, straddle.windows.edge_end.samples], [1, 1]);
  assert.deepEqual(codes(straddle), ['baseline_short', 'after_short']);
  assert.deepEqual(codes(run(text, outage(-1, 39))), ['no_baseline_coverage', 'after_short']);
  assert.deepEqual(codes(run(text, outage(10, 60))), ['no_after_coverage']);
  const quiet = run(text, outage(10, 50));
  assert.equal(quiet.windows.during.leading_unobserved_ms, 0);
  assert.equal(quiet.windows.during.max_sample_gap_ms, 250);
});

test('service probe analysis reports skipped, late and overrunning samples and infers no pass across the gap', async () => {
  // Recovery at 31 s; the sample at 30.75 s overruns by 1.2 s, so the next
  // observation is 32.0 s and the recovery bounds widen to match.
  const { text } = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'],
    dns: (check, at) => (at >= s(20) && at < s(31) ? { kind: 'timeout', elapsed_us: 200000 } : healthy(check)),
    cost: seq => (seq === 123 ? s(1.2) : s(0.01)), oversleep: seq => (seq === 30 ? s(0.3) : 0n) });
  const report = run(text, outage(20, 30, '10s'));
  assert.deepEqual(codes(report), ['slots_skipped', 'samples_late', 'samples_overran', 'after_short']);
  const skipped = report.findings[0];
  assert.equal(skipped.count, skipped.slots.reduce((sum, [a, b]) => sum + b - a + 1, 0));
  assert.deepEqual(report.findings[2].seqs, [123]);
  assert.ok(report.sampling.max_lateness_ms >= 300);
  const recovery = report.checks['service.cvl'].first_recovery;
  assert.deepEqual(recovery.from_end_ms, [750, 2020]);
  assert.equal(report.windows.after.max_sample_gap_ms, 1250);
});

test('service probe analysis reports a missing summary, a cut-off line, an interruption and a changed client', async () => {
  const { text } = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'] });
  const lines = text.trimEnd().split('\n');
  const withoutSummary = `${lines.slice(0, -1).join('\n')}\n`;
  assert.deepEqual(codes(run(withoutSummary, outage(10, 20, '10s'))), ['summary_missing']);
  const cutOff = `${lines.slice(0, -1).join('\n')}\n${lines.at(-1).slice(0, 40)}`;
  assert.deepEqual(codes(run(cutOff, outage(10, 20, '10s'))), ['truncated_last_line', 'summary_missing']);
  const shortRun = `${lines.slice(0, 101).join('\n')}\n`;
  assert.deepEqual(codes(run(shortRun, outage(10, 20, '10s'))), ['summary_missing', 'unsampled_tail', 'after_short']);

  const stopped = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'],
    stopAfter: 200 });
  assert.deepEqual(codes(run(stopped.text, outage(10, 20, '10s'))), ['run_interrupted', 'unsampled_tail', 'after_short']);

  const replaced = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'],
    alive: seq => (seq >= 150 ? { alive: false, reason: 'replaced' } : { alive: true }) });
  const changed = run(replaced.text, outage(10, 20, '10s'));
  assert.deepEqual(codes(changed), ['client_changed']);
  assert.deepEqual(changed.findings[0].reasons, ['replaced']);
  assert.equal(changed.windows.after.client_gone_samples, 91);

  const single = await record({ args: ['--label', 'once'] });
  assert.equal(single.code, 0);
  assert.equal(codes(run(single.text, outage(10, 20, '10s'))).includes('unsampled_tail'), false);
});

test('service probe analysis refuses a changed boot or guest and accepts a guest of any name', async () => {
  const { text } = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'] });
  assert.throws(() => run(text, { ...outage(10, 20, '10s'), boot_id: OTHER_BOOT }), /another boot than the outage/);
  assert.throws(() => run(edit(text, 50, entry => { entry.boot_id = OTHER_BOOT; }), outage(10, 20, '10s')),
    /line 51: the sample ran on another boot/);
  assert.throws(() => run(edit(text, 0, entry => { entry.client.boot_id = OTHER_BOOT; }), outage(10, 20, '10s')),
    /client identity names another boot/);
  assert.throws(() => run(edit(text, -1, entry => { entry.boot_id = OTHER_BOOT; }), outage(10, 20, '10s')),
    /summary names another boot/);
  assert.throws(() => run(text, outage(10, 20, '10s', { guest: 'cnv-lab-c3' })), /another guest/);
  const renamed = edit(text, 0, entry => { entry.guest = 'lab-c2'; });
  assert.equal(run(renamed, outage(10, 20, '10s', { guest: 'lab-c2' })).probe.guest, 'lab-c2');
  const away = run(edit(text, 0, entry => { entry.locality_matches = false; }), outage(10, 20, '10s'));
  assert.deepEqual(codes(away), ['locality_mismatch']);
});

test('service probe analysis refuses malformed or inconsistent evidence', async () => {
  const { text } = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'] });
  const window = outage(10, 20, '10s');
  const lines = text.trimEnd().split('\n');
  const bad = [
    [`${lines[0]}\nnot json\n${lines.slice(1).join('\n')}\n`, /line 2: not JSON/],
    [`${lines.slice(1).join('\n')}\n`, /does not begin with a start record/],
    [`${lines[0]}\n${lines[1]}\n${lines.slice(1).join('\n')}\n`, /seq 1 is out of order or repeated/],
    [`${text}${lines[5]}\n`, /a record follows the summary/],
    [edit(text, 0, entry => { entry.checks[0].expect = 'SERVFAIL'; }), /unexpected status expectation/],
    [edit(text, 3, entry => { entry.schema = 'other/v1'; }), /line 4: not a/],
    [edit(text, 3, entry => { entry.kind = 'note'; }), /unknown record kind/],
    [edit(text, 3, entry => { entry.verdict = 'fail'; }), /verdict disagrees with its records/],
    [edit(text, 3, entry => { entry.dns[0].verdict = 'fail'; }), /verdict disagrees with its reasons/],
    [edit(text, 3, entry => { entry.dns[0].status = 'SERVFAIL'; }), /passes with an unexpected status/],
    [edit(text, 3, entry => { entry.dns[0].status = 'gone'; }), /unknown status/],
    [edit(text, 3, entry => { entry.dns.pop(); }), /DNS records differ/],
    [edit(text, 3, entry => { entry.label = 'other'; }), /carries another label/],
    [edit(text, 3, entry => { entry.slot = 1; }), /slot 1 is out of order/],
    [edit(text, 3, entry => { entry.boottime_ns = '1'; }), /boot clock went backwards/],
    [edit(text, 3, entry => { entry.monotonic_ns = '1'; }), /monotonic clock did not advance/],
    [edit(text, 4, entry => { entry.boottime_ns = String(BigInt(entry.boottime_ns) - 40_000_000n); }),
      /boot clock advanced less than the monotonic clock/],
    [edit(text, 0, entry => { entry.checks.pop(); }), /checks differ from the rapid set/],
    [edit(text, 0, entry => { entry.checks[0].addresses.reverse(); }), /check service.cvl expects other addresses/],
    [edit(text, 0, entry => { entry.ordinals[1].declared_local = true; }), /replica ordinals/],
    [edit(text, -1, entry => { entry.samples_failed = 1; }), /summary disagrees with the samples: samples_failed/],
    [edit(text, -1, entry => { entry.checks['service.cvl'].pass -= 1; }), /checks.service.cvl/],
    [edit(text, -1, entry => { entry.slots_skipped = 3; }), /slots_skipped/],
    [edit(text, -1, entry => { entry.verdict = 'pass'; entry.interrupted = true; }), /verdict/],
  ];
  for (const [evidence, message] of bad) {
    assert.throws(() => run(evidence, window), error => error instanceof EvidenceError && message.test(error.message),
      String(message));
  }
  // A guest suspended for a second: the boot clock runs ahead from line 101.
  const suspended = lines.map((line, i) => {
    if (i < 100 || i === lines.length - 1) return line;
    const entry = JSON.parse(line);
    entry.boottime_ns = String(BigInt(entry.boottime_ns) + 1_000_000_000n);
    return JSON.stringify(entry);
  });
  const jump = run(`${suspended.join('\n')}\n`, window);
  assert.deepEqual(codes(jump), ['boot_clock_jump']);
  assert.deepEqual(jump.findings[0].seqs, [100]);
  const refused = JSON.stringify({ kind: 'refused', schema: 'canaveral-lab-service-probe/v1', stage: 'guard',
    reason: 'requires a Linux ARM64 guest', boot_id: BOOT, boottime_ns: '1', realtime_ns: '1' });
  assert.equal(run(`${refused}\n`, window).status, 'probe_refused');
  assert.throws(() => parseEvidence(`${refused}\n${lines[0]}\n`), /a refused probe writes nothing else/);
});

test('service probe analysis arguments bind the outage to one boot and a scoped cut', () => {
  const ok = ['probe.jsonl', '--boot-id', BOOT, '--outage-start-ns', '20000000000', '--outage-end-ns', '60500000000',
    '--cut', '40s'];
  const parsed = parseArgs(ok);
  assert.deepEqual(parsed.outage, { boot_id: BOOT, start_ns: 20_000_000_000n, end_ns: 60_500_000_000n, cut: '40s',
    guest: null });
  assert.equal(parseArgs([...ok, '--guest', 'lab-c2']).outage.guest, 'lab-c2');
  const swap = (key, value) => ok.map((arg, i) => (ok[i - 1] === key ? value : arg));
  for (const args of [
    ok.slice(1), [...ok, 'other.jsonl'], ['https://example.invalid/p', ...ok.slice(1)], swap('--boot-id', 'BOOT'),
    swap('--outage-start-ns', '-1'), swap('--outage-end-ns', '20000000000'), swap('--outage-end-ns', '29000000000'),
    swap('--cut', '20s'), [...ok, '--cut', '10s'], [...ok, '--samples', '3'], [...ok, '-x', '1'], [...ok, '--guest'],
    [...ok, '--guest', 'Bad_Name'],
  ]) {
    assert.throws(() => parseArgs(args), UsageError, JSON.stringify(args));
  }
  assert.throws(() => parseArgs(swap('--outage-end-ns', '25000000000')), /shorter than the 40s cut/);
});

test('service probe analysis command reads one local regular file and prints one report with documented exit codes', async () => {
  const { text } = await record({ args: ['--samples', '240', '--interval-ms', '250', '--timeout-ms', '200', '--set', 'rapid'] });
  const args = ['probe.jsonl', '--boot-id', BOOT, '--outage-start-ns', String(boot(10)), '--outage-end-ns', String(boot(20)),
    '--cut', '10s'];
  const call = (evidence, argv = args) => {
    const out = [];
    const err = [];
    const code = main(argv, { read: () => evidence, log: line => out.push(line), warn: line => err.push(line) });
    return { code, out: out.map(line => JSON.parse(line)), err };
  };
  const complete = call(text);
  assert.equal(complete.code, 0);
  assert.equal(complete.out.length, 1);
  assert.equal(complete.out[0].status, 'analyzed');
  assert.equal(call(`${text.trimEnd().split('\n').slice(0, -1).join('\n')}\n`).code, 1);
  const invalid = call('{}\n');
  assert.deepEqual([invalid.code, invalid.out[0].status], [3, 'invalid']);
  const usage = call(text, args.slice(1));
  assert.deepEqual([usage.code, usage.out[0].status], [2, 'usage']);
  const refused = JSON.stringify({ kind: 'refused', schema: 'canaveral-lab-service-probe/v1', stage: 'usage', reason: 'x' });
  assert.equal(call(`${refused}\n`).code, 3);

  // The real reader: a regular file reads, a directory or a missing path is refused.
  const self = fileURLToPath(import.meta.url);
  assert.match(readEvidence(self), /service-probe-analyze/);
  assert.throws(() => readEvidence(fileURLToPath(new URL('.', import.meta.url))), UsageError);
  const missing = main([fileURLToPath(new URL('./no-such-probe.jsonl', import.meta.url)), ...args.slice(1)],
    { log: () => {}, warn: () => {} });
  assert.equal(missing, 2);
  const module = readFileSync(new URL('./service-probe-analyze.mjs', import.meta.url), 'utf8');
  assert.deepEqual([...module.matchAll(/^import .* from '([^']+)';$/gm)].map(match => match[1]),
    ['node:fs', 'node:path', 'node:url']);
  assert.doesNotMatch(module, /writeFile|appendFile|child_process|node:net|node:dgram|node:http|fetch\(|spawn|exec\(/);
});
