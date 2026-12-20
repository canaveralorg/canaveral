// Offline analysis of one tools/lab/service-probe-guest.sh run around an
// operator-recorded outage. See
// tools/lab/service-probe.md#analyse-an-interruption.
//
// It reads one local JSONL file and prints one JSON report. It opens no
// socket, starts no process, writes no file and changes no state. It reports
// what the samples observed before, during and after the outage window on the
// probe guest's own boot clock. It infers no pass between samples, grades
// nothing against a timing budget and decides nothing for anyone.
import { closeSync, constants, fstatSync, openSync, readSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

export const SCHEMA = 'canaveral-lab-service-probe/v1';
export const REPORT = 'canaveral-lab-service-probe-analysis/v1';
// The probe stamps CLOCK_BOOTTIME in the 10 ms steps of /proc/uptime.
export const BOOT_STEP_NS = 10_000_000n;
// The controlled cuts this analysis covers, each healed by normal cleanup.
export const CUTS = Object.freeze({ '10s': 10_000_000_000n, '40s': 40_000_000_000n });
// The run guidance of service-probe.md: sample at least 10 s before the cut
// and at least 30 s after it heals. Used for coverage only, never for grading.
export const GUIDANCE = Object.freeze({ before_ns: 10_000_000_000n, after_ns: 30_000_000_000n });
export const MAX_BYTES = 64 * 1024 * 1024;
const MAX_LINE = 1024 * 1024;
const LIST_CAP = 20;
const FULL = ['service.cvl', 'service.cnv', 'ordinal0.cvl', 'ordinal1.cvl', 'ordinal0.cnv', 'ordinal1.cnv', 'aaaa.cvl',
  'bad-label.cvl', 'unknown.cvl'];
const RAPID = ['service.cvl', 'service.cnv', 'ordinal0.cvl', 'ordinal1.cvl'];
const HTTP_IDS = { both: ['http.local', 'http.remote'], remote: ['http.remote'], none: [] };
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const NS_RE = /^(0|[1-9][0-9]{0,19})$/;
const LABEL_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;
// Any single DNS label: the guest naming is being migrated, so no prefix.
const GUEST_RE = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;
const ANSWERED_RE = /^(NOERROR|FORMERR|SERVFAIL|NXDOMAIN|NOTIMP|REFUSED|RCODE[0-9]{1,2})$/;
const UNANSWERED = new Set(['timeout', 'unreachable', 'error', 'malformed']);
const HTTP_OUTCOMES = new Set(['response', 'timeout', 'timeout_after_connect', 'refused', 'unreachable', 'reset', 'error',
  'malformed']);
const WINDOWS = ['baseline', 'edge_start', 'during', 'edge_end', 'after'];
const SIGNALS = ['local_name_lost', 'remote_answer_lost', 'resolver_silent', 'servfail', 'dns_transport',
  'http_local_unreachable', 'http_remote_unreachable', 'http_status'];

export class UsageError extends Error {}
export class EvidenceError extends Error {}

const isObject = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const isCount = value => Number.isSafeInteger(value) && value >= 0;
const ms = ns => Math.round(Number(ns) / 1000) / 1000;
const capped = list => (list.length > LIST_CAP ? [...list.slice(0, LIST_CAP), `+${list.length - LIST_CAP}`] : list);

function need(condition, message) {
  if (!condition) throw new EvidenceError(message);
}

// --- Parsing -----------------------------------------------------------

function parseStart(r, lineNo) {
  const at = message => `line ${lineNo}: start ${message}`;
  need(LABEL_RE.test(r.label ?? ''), at('has no valid label'));
  need(typeof r.guest === 'string' && GUEST_RE.test(r.guest), at('has no valid guest'));
  need(UUID_RE.test(r.boot_id ?? ''), at('has no boot ID'));
  need(NS_RE.test(r.boottime_ns ?? ''), at('has no boot time'));
  const c = r.client;
  need(isObject(c) && typeof c.namespace === 'string' && typeof c.task === 'string' && Number.isSafeInteger(c.pid) &&
    NS_RE.test(c.start_ticks ?? '') && NS_RE.test(c.netns_inode ?? ''), at('has no complete client identity'));
  need(c.boot_id === r.boot_id, at('client identity names another boot'));
  need(UUID_RE.test(r.service ?? ''), at('has no service UUID'));
  const p = r.plan;
  need(isObject(p) && Number.isSafeInteger(p.samples) && p.samples >= 1 && Number.isSafeInteger(p.interval_ms) &&
    p.interval_ms >= 1 && Number.isSafeInteger(p.timeout_ms) && ['full', 'rapid'].includes(p.set) &&
    Object.hasOwn(HTTP_IDS, p.http), at('has no valid plan'));
  const o = r.ordinals;
  need(Array.isArray(o) && o.length === 2 && o.every((entry, i) => isObject(entry) && entry.ordinal === i &&
    typeof entry.address === 'string' && typeof entry.declared_local === 'boolean') &&
    o[0].declared_local !== o[1].declared_local && o[0].address !== o[1].address, at('has no valid replica ordinals'));
  const local = o.find(entry => entry.declared_local).address;
  const remote = o.find(entry => !entry.declared_local).address;
  const ids = p.set === 'full' ? FULL : RAPID;
  need(Array.isArray(r.checks) && r.checks.length === ids.length && r.checks.every((check, i) => isObject(check) &&
    check.id === ids[i] && typeof check.expect === 'string' && Array.isArray(check.addresses)),
  at(`checks differ from the ${p.set} set`));
  const checks = r.checks.map(check => {
    const status = check.id === 'bad-label.cvl' ? 'NXDOMAIN' : check.id === 'unknown.cvl' ? 'SERVFAIL' : 'NOERROR';
    need(check.expect === status, at(`check ${check.id} has an unexpected status expectation`));
    const expected = check.id.startsWith('service.') ? [local, remote]
      : check.id.startsWith('ordinal') ? [o[Number(check.id[7])].address] : [];
    need(check.addresses.join(',') === expected.join(','), at(`check ${check.id} expects other addresses`));
    const role = check.id.startsWith('service.') ? 'service' : !expected.length ? 'control'
      : expected[0] === local ? 'local' : 'remote';
    return { id: check.id, role, expect: check.expect, addresses: expected };
  });
  const targets = HTTP_IDS[p.http];
  need(Array.isArray(r.http_targets) && r.http_targets.length === targets.length &&
    r.http_targets.every((target, i) => isObject(target) && target.id === targets[i] &&
      target.address === (target.id === 'http.local' ? local : remote)), at('HTTP targets differ from the plan'));
  return {
    label: r.label, guest: r.guest, boot_id: r.boot_id, service: r.service, set: p.set, planned: p.samples,
    interval_ns: BigInt(p.interval_ms) * 1_000_000n, interval_ms: p.interval_ms, timeout_ms: p.timeout_ms, http: p.http,
    client: { namespace: c.namespace, task: c.task, pid: c.pid, start_ticks: c.start_ticks, netns_inode: c.netns_inode },
    local, remote, locality_matches: r.locality_matches === true, checks,
    targets: targets.map(id => ({ id, role: id === 'http.local' ? 'http_local' : 'http_remote' })),
  };
}

function entryVerdict(entry, at) {
  need(Array.isArray(entry.reasons) && entry.reasons.every(reason => typeof reason === 'string'), at('has no reasons'));
  need(entry.verdict === (entry.reasons.length ? 'fail' : 'pass'), at('verdict disagrees with its reasons'));
}

function parseSample(r, probe, lineNo) {
  const at = message => `line ${lineNo}: sample ${message}`;
  need(Number.isSafeInteger(r.seq) && Number.isSafeInteger(r.slot) && r.slot >= 0 && r.slot < probe.planned,
    at('has no valid seq or slot'));
  need(r.label === probe.label, at('carries another label'));
  need(UUID_RE.test(r.boot_id ?? ''), at('has no boot ID'));
  need(NS_RE.test(r.boottime_ns ?? '') && NS_RE.test(r.monotonic_ns ?? ''), at('has no boot or monotonic time'));
  need(isCount(r.elapsed_us), at('has no elapsed time'));
  need(isObject(r.client) && typeof r.client.alive === 'boolean', at('has no client state'));
  need(Array.isArray(r.dns) && r.dns.length === probe.checks.length, at('DNS records differ from the start checks'));
  const dns = r.dns.map((entry, i) => {
    const check = probe.checks[i];
    const where = message => at(`${check.id} ${message}`);
    need(isObject(entry) && entry.id === check.id, at('DNS records differ from the start checks'));
    need(typeof entry.status === 'string' && (ANSWERED_RE.test(entry.status) || UNANSWERED.has(entry.status)),
      where('has an unknown status'));
    need(Array.isArray(entry.answers) && entry.answers.every(answer => isObject(answer) && isCount(answer.ttl) &&
      (answer.address === null || typeof answer.address === 'string')) && isCount(entry.answer_count) &&
      entry.answer_count >= entry.answers.length, where('has malformed answers'));
    need(!UNANSWERED.has(entry.status) || entry.answer_count === 0, where('has answers without a reply'));
    entryVerdict(entry, where);
    need(entry.verdict === 'fail' || entry.status === check.expect, where('passes with an unexpected status'));
    return { id: check.id, status: entry.status, verdict: entry.verdict, answered: ANSWERED_RE.test(entry.status),
      addresses: entry.answers.map(answer => answer.address), partial: entry.answer_count > entry.answers.length };
  });
  need(Array.isArray(r.http) && r.http.length === probe.targets.length, at('HTTP records differ from the start targets'));
  const http = r.http.map((entry, i) => {
    const target = probe.targets[i];
    const where = message => at(`${target.id} ${message}`);
    need(isObject(entry) && entry.id === target.id, at('HTTP records differ from the start targets'));
    need(HTTP_OUTCOMES.has(entry.outcome), where('has an unknown outcome'));
    need(entry.outcome === 'response' ? Number.isSafeInteger(entry.status_code) : entry.status_code === null,
      where('status code disagrees with its outcome'));
    entryVerdict(entry, where);
    need(entry.verdict === 'fail' || entry.status_code === 200, where('passes without status 200'));
    return { id: target.id, outcome: entry.outcome, status_code: entry.status_code, verdict: entry.verdict };
  });
  const failed = [...(r.client.alive ? [] : ['client']), ...[...dns, ...http].filter(e => e.verdict === 'fail').map(e => e.id)];
  need(Array.isArray(r.failed) && r.failed.join(',') === failed.join(','), at('failed list disagrees with its records'));
  need(r.verdict === (failed.length ? 'fail' : 'pass'), at('verdict disagrees with its records'));
  return { line: lineNo, seq: r.seq, slot: r.slot, boot_id: r.boot_id, t: BigInt(r.boottime_ns),
    mono: BigInt(r.monotonic_ns), elapsed_ns: BigInt(r.elapsed_us) * 1000n, alive: r.client.alive,
    client_reason: typeof r.client.reason === 'string' ? r.client.reason : null, verdict: r.verdict, dns, http };
}

// Splits the JSONL into the start, samples and summary of one run, or one
// refusal. A final line with no newline that does not parse is a cut-off
// write, reported rather than refused; any other unparsable line refuses.
export function parseEvidence(text) {
  need(typeof text === 'string' && text.length > 0, 'the evidence is empty');
  const lines = text.split('\n');
  let truncated = false;
  if (lines.at(-1) === '') lines.pop();
  else {
    try { JSON.parse(lines.at(-1)); } catch { truncated = true; lines.pop(); }
  }
  const records = lines.map((line, i) => {
    need(line.length <= MAX_LINE, `line ${i + 1}: longer than ${MAX_LINE} bytes`);
    let record;
    try { record = JSON.parse(line); } catch { throw new EvidenceError(`line ${i + 1}: not JSON`); }
    need(isObject(record) && record.schema === SCHEMA, `line ${i + 1}: not a ${SCHEMA} record`);
    need(['start', 'sample', 'summary', 'refused'].includes(record.kind), `line ${i + 1}: unknown record kind`);
    return record;
  });
  need(records.length > 0, 'the evidence holds no complete record');
  if (records[0].kind === 'refused') {
    need(records.length === 1, 'line 2: a refused probe writes nothing else');
    const r = records[0];
    return { refused: { stage: String(r.stage ?? ''), reason: String(r.reason ?? ''),
      boot_id: UUID_RE.test(r.boot_id ?? '') ? r.boot_id : null }, truncated };
  }
  need(records[0].kind === 'start', 'line 1: the evidence does not begin with a start record');
  const probe = parseStart(records[0], 1);
  const samples = [];
  let summary = null;
  records.slice(1).forEach((record, i) => {
    const lineNo = i + 2;
    need(summary === null, `line ${lineNo}: a record follows the summary`);
    need(record.kind !== 'start' && record.kind !== 'refused', `line ${lineNo}: a second ${record.kind} record`);
    if (record.kind === 'summary') { summary = { record, line: lineNo }; return; }
    const sample = parseSample(record, probe, lineNo);
    const previous = samples.at(-1);
    need(sample.seq === samples.length + 1, `line ${lineNo}: sample seq ${sample.seq} is out of order or repeated`);
    need(previous ? sample.slot > previous.slot : sample.slot === 0, `line ${lineNo}: sample slot ${sample.slot} is out of order`);
    need(!previous || sample.mono > previous.mono, `line ${lineNo}: the monotonic clock did not advance`);
    need(!previous || sample.t >= previous.t, `line ${lineNo}: the boot clock went backwards`);
    samples.push(sample);
  });
  return { probe, samples, summary, truncated };
}

// --- Analysis ------------------------------------------------------------

function present(entry, address) {
  if (entry.addresses.includes(address)) return true;
  return entry.partial ? null : false;
}

// Why one DNS record failed, in terms of what was lost.
export function dnsClass(entry, check) {
  if (entry.verdict === 'pass') return 'pass';
  if (entry.status === 'timeout') return 'silent';
  if (entry.status === 'malformed') return 'malformed';
  if (!entry.answered) return 'transport';
  if (entry.status !== check.expect) {
    return entry.status === 'SERVFAIL' ? 'servfail' : entry.status === 'NXDOMAIN' ? 'nxdomain' : 'rcode';
  }
  const lost = check.addresses.filter(address => present(entry, address) === false);
  if (lost.length === 2) return 'no_address';
  // A service answer lists the local address first, then the remote one.
  if (lost.length === 1) {
    if (check.role !== 'service') return `lost_${check.role}`;
    return lost[0] === check.addresses[0] ? 'lost_local' : 'lost_remote';
  }
  return 'wrong_answer';
}

export function httpClass(entry) {
  if (entry.verdict === 'pass') return 'pass';
  if (entry.outcome === 'response') return 'status';
  return { timeout: 'connect_timeout', timeout_after_connect: 'stalled' }[entry.outcome] ?? entry.outcome;
}

// What one sample observed, across checks: a name or answer is lost only
// when a successful reply omits it. Count resolver errors separately.
function signals(sample, probe) {
  const seen = new Set();
  sample.dns.forEach((entry, i) => {
    const check = probe.checks[i];
    if (entry.status === 'timeout') seen.add('resolver_silent');
    else if (entry.status === 'unreachable' || entry.status === 'error' || entry.status === 'malformed') seen.add('dns_transport');
    if (entry.answered && entry.status === 'SERVFAIL' && check.expect !== 'SERVFAIL') seen.add('servfail');
    if (!entry.answered || entry.status !== check.expect) return;
    if (check.addresses.includes(probe.local) && present(entry, probe.local) === false) seen.add('local_name_lost');
    if (check.addresses.includes(probe.remote) && present(entry, probe.remote) === false) seen.add('remote_answer_lost');
  });
  for (const entry of sample.http) {
    if (entry.outcome !== 'response') seen.add(entry.id === 'http.local' ? 'http_local_unreachable' : 'http_remote_unreachable');
    else if (entry.verdict === 'fail') seen.add('http_status');
  }
  return seen;
}

// The instant a sample's work could have happened lies in [t, end(t)]: its
// boot stamp is truncated to a 10 ms step and its queries take elapsed time.
const end = sample => sample.t + BOOT_STEP_NS + sample.elapsed_ns;

function windowOf(sample, start, stop) {
  if (end(sample) <= start) return 'baseline';
  if (sample.t < start) return 'edge_start';
  if (end(sample) <= stop) return 'during';
  if (sample.t < stop) return 'edge_end';
  return 'after';
}

function entryOf(sample, id) {
  return sample.dns.find(entry => entry.id === id) ?? sample.http.find(entry => entry.id === id);
}

function bounds(lo, hi, start, stop) {
  return { from_start_ms: [ms(lo - start), ms(hi - start)], from_end_ms: [ms(lo - stop), ms(hi - stop)] };
}

// Recovery and the longest failing run of one check, with the honest
// bounds the sampling allows. Nothing between two samples is assumed.
function checkTimeline(samples, id, classify, start, stop) {
  const fails = samples.map(sample => classify(entryOf(sample, id)) !== 'pass');
  const onsetIndex = samples.findIndex((sample, i) => fails[i] && end(sample) > start);
  let recovery = null;
  let relapses = 0;
  if (onsetIndex >= 0) {
    const passIndex = fails.findIndex((failed, i) => i > onsetIndex && !failed);
    if (passIndex >= 0) {
      recovery = { seq: samples[passIndex].seq, ...bounds(samples[passIndex - 1].t, end(samples[passIndex]), start, stop) };
      relapses = fails.filter((failed, i) => i > passIndex && failed).length;
    }
  }
  let longest = null;
  for (let i = 0; i < samples.length;) {
    if (!fails[i]) { i += 1; continue; }
    let j = i;
    while (j + 1 < samples.length && fails[j + 1]) j += 1;
    const first = samples[i];
    const last = samples[j];
    const min = last.t - end(first) > 0n ? last.t - end(first) : 0n;
    const before = i > 0 ? samples[i - 1] : null;
    const after = j + 1 < samples.length ? samples[j + 1] : null;
    const run = { samples: j - i + 1, first_seq: first.seq, last_seq: last.seq, first_from_start_ms: ms(first.t - start),
      last_from_start_ms: ms(last.t - start), failing_span_min_ms: ms(min),
      failing_span_max_ms: before && after ? ms(end(after) - before.t) : null,
      open: !before && !after ? 'both' : !before ? 'start' : !after ? 'end' : null, minNs: min };
    if (!longest || run.minNs > longest.minNs || (run.minNs === longest.minNs && run.samples > longest.samples)) longest = run;
    i = j + 1;
  }
  if (longest) delete longest.minNs;
  return {
    onset: onsetIndex >= 0 ? { seq: samples[onsetIndex].seq, from_start_ms: ms(samples[onsetIndex].t - start) } : null,
    first_recovery: recovery,
    failures_after_first_recovery: relapses,
    unrecovered: fails.length > 0 && fails.at(-1) && onsetIndex >= 0,
    longest_failing_run: longest,
  };
}

function summaryFindings(summary, probe, samples, finding) {
  if (!summary) { finding('summary_missing', 'no summary record: the run ended without one, its tail is unknown'); return; }
  const s = summary.record;
  const at = message => `line ${summary.line}: summary ${message}`;
  need(s.label === probe.label, at('carries another label'));
  need(s.boot_id === undefined || s.boot_id === probe.boot_id, at('names another boot'));
  need(isCount(s.slots) && isCount(s.samples) && isCount(s.slots_skipped) && isCount(s.samples_failed) &&
    isCount(s.client_gone_samples) && typeof s.interrupted === 'boolean' && isObject(s.checks), at('is incomplete'));
  const failed = samples.filter(sample => sample.verdict === 'fail').length;
  const gaps = samples.reduce((sum, sample, i) => sum + (i ? sample.slot - samples[i - 1].slot - 1 : 0), 0);
  const tail = samples.length ? probe.planned - 1 - samples.at(-1).slot : probe.planned;
  const problems = [];
  if (s.slots !== probe.planned) problems.push('slots');
  if (s.samples !== samples.length) problems.push('samples');
  if (s.samples_failed !== failed) problems.push('samples_failed');
  if (s.client_gone_samples !== samples.filter(sample => !sample.alive).length) problems.push('client_gone_samples');
  if (s.slots_skipped < gaps || s.slots_skipped > gaps + tail) problems.push('slots_skipped');
  const ids = [...probe.checks.map(check => check.id), ...probe.targets.map(target => target.id)];
  if (Object.keys(s.checks).sort().join(',') !== [...ids].sort().join(',')) problems.push('checks');
  else {
    for (const id of ids) {
      const stat = s.checks[id];
      const entries = samples.map(sample => entryOf(sample, id));
      const statuses = {};
      let run = 0;
      let longest = 0;
      for (const entry of entries) {
        const key = entry.status ?? entry.outcome;
        statuses[key] = (statuses[key] ?? 0) + 1;
        run = entry.verdict === 'fail' ? run + 1 : 0;
        longest = Math.max(longest, run);
      }
      const pass = entries.filter(entry => entry.verdict === 'pass').length;
      const sameStatuses = isObject(stat?.statuses) && Object.keys(stat.statuses).length === Object.keys(statuses).length &&
        Object.entries(statuses).every(([key, count]) => stat.statuses[key] === count);
      if (stat?.pass !== pass || stat?.fail !== entries.length - pass || !sameStatuses || stat?.longest_failure_run !== longest) {
        problems.push(`checks.${id}`);
      }
    }
  }
  const complete = s.samples === s.slots && !s.interrupted && !s.aborted;
  const verdict = s.samples_failed > 0 || s.aborted ? 'fail' : complete ? 'pass' : 'incomplete';
  if (s.verdict !== verdict) problems.push('verdict');
  need(!problems.length, at(`disagrees with the samples: ${problems.join(', ')}`));
  if (s.interrupted) finding('run_interrupted', 'a signal stopped the run before its planned slots');
  if (s.aborted) finding('run_aborted', `a sample failed to complete: ${String(s.aborted).slice(0, 64)}`);
}

function windowStats(list, probe, lo, hi) {
  const stats = { samples: list.length, failed_samples: list.filter(sample => sample.verdict === 'fail').length,
    client_gone_samples: list.filter(sample => !sample.alive).length,
    first_from_start_ms: null, last_from_start_ms: null, max_sample_gap_ms: null, leading_unobserved_ms: null,
    trailing_unobserved_ms: null, signals: Object.fromEntries(SIGNALS.map(name => [name, 0])) };
  for (const sample of list) for (const name of signals(sample, probe)) stats.signals[name] += 1;
  if (!list.length) return stats;
  let gap = 0n;
  list.forEach((sample, i) => { if (i && sample.t - list[i - 1].t > gap) gap = sample.t - list[i - 1].t; });
  stats.max_sample_gap_ms = list.length > 1 ? ms(gap) : null;
  if (lo !== null) stats.leading_unobserved_ms = ms(list[0].t - lo > 0n ? list[0].t - lo : 0n);
  if (hi !== null) stats.trailing_unobserved_ms = ms(hi - end(list.at(-1)) > 0n ? hi - end(list.at(-1)) : 0n);
  return stats;
}

// `outage` is { boot_id, start_ns, end_ns, cut, guest? }: BigInt boot-clock
// times of the cut and of its normal cleanup on the probe guest.
export function analyze(evidence, outage) {
  if (evidence.refused) {
    return { report: REPORT, status: 'probe_refused', refusal: evidence.refused, findings: [] };
  }
  const { probe, samples, summary, truncated } = evidence;
  const start = outage.start_ns;
  const stop = outage.end_ns;
  need(probe.boot_id === outage.boot_id, 'the probe ran on another boot than the outage times name');
  need(!outage.guest || probe.guest === outage.guest, 'the probe ran on another guest than the one named');
  const mismatched = samples.find(sample => sample.boot_id !== outage.boot_id);
  need(!mismatched, `line ${mismatched?.line}: the sample ran on another boot`);
  const findings = [];
  const finding = (code, detail, extra = {}) => findings.push({ code, detail, ...extra });

  if (truncated) finding('truncated_last_line', 'the last line was cut off mid-write and is ignored');
  summaryFindings(summary, probe, samples, finding);
  if (!probe.locality_matches) finding('locality_mismatch', 'the declared local replica was not seen on the probe guest');

  // Skipped slots, a missing tail, late or overrunning samples.
  const skipped = [];
  samples.forEach((sample, i) => {
    if (i && sample.slot > samples[i - 1].slot + 1) skipped.push([samples[i - 1].slot + 1, sample.slot - 1]);
  });
  if (skipped.length) {
    finding('slots_skipped', 'slots with no sample: nothing is known of them', { slots: capped(skipped),
      count: skipped.reduce((sum, [a, b]) => sum + b - a + 1, 0) });
  }
  const unsampled = probe.planned - 1 - (samples.at(-1)?.slot ?? -1);
  if (unsampled > 0) finding('unsampled_tail', 'planned slots after the last sample were never sampled', { count: unsampled });
  const anchor = samples.reduce((min, sample) => {
    const due = sample.mono - BigInt(sample.slot) * probe.interval_ns;
    return min === null || due < min ? due : min;
  }, null);
  let maxLate = 0n;
  const late = [];
  const overran = [];
  for (const sample of samples) {
    const lateness = sample.mono - anchor - BigInt(sample.slot) * probe.interval_ns;
    if (lateness > maxLate) maxLate = lateness;
    if (probe.planned > 1 && lateness >= probe.interval_ns) late.push(sample.seq);
    if (probe.planned > 1 && sample.elapsed_ns > probe.interval_ns) overran.push(sample.seq);
  }
  if (late.length) finding('samples_late', 'samples began a whole interval or more after their slot', { seqs: capped(late) });
  if (overran.length) finding('samples_overran', 'samples took longer than the interval', { seqs: capped(overran) });
  const jumps = [];
  samples.forEach((sample, i) => {
    if (!i) return;
    const drift = (sample.t - samples[i - 1].t) - (sample.mono - samples[i - 1].mono);
    need(drift >= -2n * BOOT_STEP_NS, `line ${sample.line}: the boot clock advanced less than the monotonic clock`);
    if (drift > 2n * BOOT_STEP_NS) jumps.push(sample.seq);
  });
  if (jumps.length) {
    finding('boot_clock_jump', 'the boot clock ran ahead of the monotonic clock (a suspended guest?)', { seqs: capped(jumps) });
  }
  const gone = samples.filter(sample => !sample.alive);
  if (gone.length) {
    finding('client_changed', 'the client task was gone or replaced: those samples are not of the same client',
      { seqs: capped(gone.map(sample => sample.seq)), reasons: [...new Set(gone.map(sample => sample.client_reason))] });
  }

  // Windows on the boot clock, with coverage against the run guidance.
  const byWindow = Object.fromEntries(WINDOWS.map(name => [name, []]));
  for (const sample of samples) byWindow[windowOf(sample, start, stop)].push(sample);
  const windows = {
    baseline: windowStats(byWindow.baseline, probe, null, start),
    edge_start: windowStats(byWindow.edge_start, probe, null, null),
    during: windowStats(byWindow.during, probe, start, stop),
    edge_end: windowStats(byWindow.edge_end, probe, null, null),
    after: windowStats(byWindow.after, probe, stop, null),
  };
  for (const name of ['baseline', 'during', 'after']) {
    if (!byWindow[name].length) finding(`no_${name}_coverage`, `no sample lies wholly in the ${name} window`);
  }
  if (byWindow.baseline.length && start - byWindow.baseline[0].t < GUIDANCE.before_ns) {
    finding('baseline_short', 'sampling began less than 10 s before the outage start');
  }
  if (byWindow.after.length && byWindow.after.at(-1).t - stop < GUIDANCE.after_ns) {
    finding('after_short', 'sampling ended less than 30 s after the outage end');
  }

  const checks = {};
  const all = [...probe.checks.map(check => ({ ...check, classify: entry => dnsClass(entry, check) })),
    ...probe.targets.map(target => ({ ...target, classify: httpClass }))];
  for (const check of all) {
    const perWindow = {};
    for (const name of WINDOWS) {
      const classes = {};
      let pass = 0;
      for (const sample of byWindow[name]) {
        const kind = check.classify(entryOf(sample, check.id));
        if (kind === 'pass') pass += 1; else classes[kind] = (classes[kind] ?? 0) + 1;
      }
      perWindow[name] = { pass, fail: byWindow[name].length - pass, failures: classes };
    }
    checks[check.id] = { role: check.role, windows: perWindow,
      ...checkTimeline(samples, check.id, check.classify, start, stop) };
  }

  const evidenceFindings = findings.length;
  return {
    report: REPORT,
    status: 'analyzed',
    complete: evidenceFindings === 0,
    probe: { label: probe.label, guest: probe.guest, boot_id: probe.boot_id, service: probe.service, set: probe.set,
      http: probe.http, interval_ms: probe.interval_ms, timeout_ms: probe.timeout_ms, planned_slots: probe.planned,
      client: probe.client, local_address: probe.local, remote_address: probe.remote },
    outage: { boot_id: outage.boot_id, cut: outage.cut, start_boottime_ns: String(start), end_boottime_ns: String(stop),
      window_ms: ms(stop - start), beyond_cut_ms: ms(stop - start - CUTS[outage.cut]) },
    sampling: { samples: samples.length, failed_samples: samples.filter(sample => sample.verdict === 'fail').length,
      summary: summary ? 'present' : 'missing', max_lateness_ms: ms(maxLate),
      boot_step_ms: ms(BOOT_STEP_NS) },
    windows,
    checks,
    findings,
  };
}

// --- Command line --------------------------------------------------------

export const USAGE = 'usage: service-probe-analyze.mjs PROBE_JSONL --boot-id UUID --outage-start-ns N ' +
  '--outage-end-ns N --cut 10s|40s [--guest NAME]';
const OPTIONS = new Set(['boot-id', 'outage-start-ns', 'outage-end-ns', 'cut', 'guest']);

export function parseArgs(args) {
  const values = {};
  const positional = [];
  for (let i = 0; i < args.length; i += 1) {
    const arg = String(args[i]);
    if (!arg.startsWith('-')) { positional.push(arg); continue; }
    const key = arg.slice(2);
    if (!arg.startsWith('--') || !OPTIONS.has(key)) throw new UsageError(`unknown option ${arg}`);
    if (Object.hasOwn(values, key)) throw new UsageError(`--${key} given twice`);
    if (i + 1 >= args.length) throw new UsageError(`--${key} needs a value`);
    values[key] = String(args[++i]);
  }
  if (positional.length !== 1) throw new UsageError(USAGE);
  const [path] = positional;
  if (path.includes('\0') || /^[a-z][a-z0-9+.-]*:/i.test(path)) throw new UsageError('PROBE_JSONL must be a local file path');
  if (!UUID_RE.test(values['boot-id'] ?? '')) throw new UsageError('--boot-id must be the probe guest boot UUID');
  for (const key of ['outage-start-ns', 'outage-end-ns']) {
    if (!NS_RE.test(values[key] ?? '')) throw new UsageError(`--${key} must be a boot-clock time in nanoseconds`);
  }
  if (!Object.hasOwn(CUTS, values.cut ?? '')) throw new UsageError('--cut must be 10s or 40s');
  if (values.guest !== undefined && !GUEST_RE.test(values.guest)) throw new UsageError('--guest must be a guest name');
  const startNs = BigInt(values['outage-start-ns']);
  const endNs = BigInt(values['outage-end-ns']);
  if (endNs <= startNs) throw new UsageError('the outage must end after it starts');
  if (endNs - startNs < CUTS[values.cut]) throw new UsageError(`the outage window is shorter than the ${values.cut} cut`);
  return { path, outage: { boot_id: values['boot-id'], start_ns: startNs, end_ns: endNs, cut: values.cut,
    guest: values.guest ?? null } };
}

// Reads one bounded regular file, never a link, a device or a pipe.
export function readEvidence(path) {
  const fd = openSync(resolve(path), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile()) throw new UsageError('PROBE_JSONL must be a regular file');
    if (stat.size === 0 || stat.size > MAX_BYTES) throw new UsageError(`PROBE_JSONL must hold 1 to ${MAX_BYTES} bytes`);
    const bytes = Buffer.alloc(stat.size);
    for (let at = 0; at < bytes.length;) {
      const n = readSync(fd, bytes, at, bytes.length - at, at);
      if (!n) throw new UsageError('PROBE_JSONL shrank while it was read');
      at += n;
    }
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } finally {
    closeSync(fd);
  }
}

// Exit 0: analysed, no evidence or coverage finding. 1: analysed with
// findings. 2: usage. 3: invalid evidence or a refused probe. No exit code
// says anything about whether the service behaved.
export function main(args, { read = readEvidence, log = console.log, warn = console.error } = {}) {
  const refuse = (status, message, code) => {
    log(JSON.stringify({ report: REPORT, status, error: message }));
    warn(`service-probe-analyze: ${message}`);
    if (status === 'usage') warn(USAGE);
    return code;
  };
  let parsed;
  let text;
  try {
    parsed = parseArgs(args);
    text = read(parsed.path);
  } catch (error) {
    if (error instanceof UsageError) return refuse('usage', error.message, 2);
    if (typeof error?.code === 'string') return refuse('usage', `cannot read PROBE_JSONL: ${error.code}`, 2);
    if (error instanceof TypeError) return refuse('usage', 'PROBE_JSONL is not valid UTF-8', 2);
    throw error;
  }
  let report;
  try {
    report = analyze(parseEvidence(text), parsed.outage);
  } catch (error) {
    if (error instanceof EvidenceError) return refuse('invalid', error.message, 3);
    throw error;
  }
  log(JSON.stringify(report));
  if (report.status !== 'analyzed') return 3;
  return report.findings.length ? 1 : 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = main(process.argv.slice(2));
}
