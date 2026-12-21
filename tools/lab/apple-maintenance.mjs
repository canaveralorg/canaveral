// Grading for `tools/lab/apple ... maintenance`: the opt-in Apple cases of the
// pre-acknowledgement harness, run one after the other on the same helper,
// media and test binary.
//
//   node apple-maintenance.mjs name CASE            libtest function name
//   node apple-maintenance.mjs entry CASE LIST_FILE exact libtest entry from --list
//   node apple-maintenance.mjs grade CASE TEST LOG  graded line from a --nocapture run
//
// Each case runs three libtest processes that share one stream: Control (the
// parent), the supervisor with the real helper, and the relay. Control kills
// the relay with SIGKILL, so it never prints a result: it has a start and
// nothing else. The one exception is `restart`, where the relay survives until
// Control is done. It can then see its channel close and finish cleanly, or be
// killed first, so that case accepts two or three results. The supervisor is
// always the first to finish and Control the last of the two that must.
//
// All the Apple evidence is the supervisor's: `APPLE_RENEWAL` and
// `APPLE_MAINTENANCE` lines from `apple_tests.rs`, and the two summary lines of
// `pre_ack_tests.rs`. Each case has a fixed sequence of them. The Rust test
// makes every detailed assertion; the relations here only tie the lines to one
// another and to the guest's single generation and helper. Nothing is trusted
// that was not observed: a missing, extra or malformed line is a failure. Only
// the numeric boot-clock fields are returned, never an identifier.

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { checkRecord, exactEntry, recordLine } from './apple-renewal.mjs';

export const maintenanceCases = Object.freeze({
  pre_ack: 'real_apple_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement',
  extension: 'real_apple_outlives_the_ordinary_deadline_on_an_installed_extension_without_control',
  restart: 'real_apple_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline',
});
export const maintenanceOrder = Object.freeze(Object.keys(maintenanceCases));

const U64 = 0xffffffffffffffffn;
const LIMIT = { n: U64, p: 0xffffffffn };
const TYPES = {
  n: '(0|[1-9][0-9]{0,19})',
  p: '([1-9][0-9]{0,9})',
  g: '([0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})',
};

const fail = message => { throw new Error(`Apple maintenance: ${message}`); };
const must = (condition, message) => { if (!condition) fail(message); };
const escape = text => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

// `{name:t}` is a field: n a 64-bit counter, p a process id, g a lowercase UUID.
function format(template) {
  const names = [];
  const types = [];
  let source = '^';
  template.split(/\{(\w+):([npg])\}/).forEach((part, index) => {
    if (index % 3 === 0) source += escape(part);
    else if (index % 3 === 1) names.push(part);
    else { types.push(part); source += TYPES[part]; }
  });
  return { names, types, pattern: new RegExp(`${source}$`) };
}

const formats = {
  renewal: format('APPLE_RENEWAL first_due_ns={first:n} renewed_due_ns={renewed:n} echo_ns={echo:n} ' +
    'proof_seen_ns={proof:n} complete_by_ns={by:n} stopped_seen_ns={stopped:n}'),
  extension: format('APPLE_MAINTENANCE phase=extension generation={generation:g} ordinary_due_ns={ordinaryDue:n} ' +
    'ordinary_complete_by_ns={ordinaryBy:n} extended_due_ns={extendedDue:n} extended_complete_by_ns={extendedBy:n}'),
  live: format('APPLE_MAINTENANCE phase=live window={window:n} generation={generation:g} helper_pid={helper:p} ' +
    'window_due_ns={windowDue:n} window_complete_by_ns={windowBy:n} later_due_ns={later:n} echo_ns={echo:n} running_ns={running:n}'),
  halt: format('APPLE_MAINTENANCE phase=halt generation={generation:g} helper_pid={helper:p} running_ns={running:n} ' +
    'armed_due_ns={due:n} complete_by_ns={by:n} proof_seen_ns={proof:n} stopped_seen_ns={stopped:n}'),
  prepared: format('run {generation:g} prepared maintenance due {prepared:n} ns without activation; armed due stays {armed:n} ns'),
  installed: format('run {generation:g} installed maintenance due {extendedDue:n} ns (completion bound {extendedBy:n} ns) ' +
    'past the ordinary due {ordinaryDue:n} ns (completion bound {ordinaryBy:n} ns)'),
};
const CANDIDATE = /APPLE_(?:RENEWAL|MAINTENANCE)|^run \S+ (?:prepared|installed) maintenance/;

function evidence(rest) {
  for (const [kind, { names, types, pattern }] of Object.entries(formats)) {
    const match = pattern.exec(rest);
    if (!match) continue;
    const line = { kind };
    names.forEach((name, index) => {
      line[name] = types[index] === 'g' ? match[index + 1] : BigInt(match[index + 1]);
      must(types[index] === 'g' || line[name] <= LIMIT[types[index]], 'a counter is out of range');
    });
    return line;
  }
  return fail('malformed evidence line');
}

// The libtest processes and the evidence lines, in order. The relay's start is
// the only one that never finishes, so `prefixes` counts all three.
function scan(test, output) {
  must(typeof test === 'string' && test !== '' && typeof output === 'string', 'invalid grading input');
  must(output.length <= 8 << 20, 'output is larger than the grading bound');
  const prefix = `test ${test} ... `;
  const bare = prefix.trimEnd();
  const summary = /^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out(?:;|$)/;
  const prefixed = new RegExp(`^(?:${escape(prefix)})+`);
  const found = { prefixes: 0, oks: [], summaries: [], lines: [] };
  output.split('\n').forEach((raw, index) => {
    const text = raw.replace(/\r$/, '');
    const at = text.indexOf('test result:');
    if (at >= 0) {
      must(text.slice(0, at).trim() === '' || prefixed.test(text), 'unexpected text before a libtest summary');
      must(summary.test(text.slice(at)), 'a libtest process did not report exactly one pass');
      found.summaries.push(index);
      return;
    }
    must(!/\bFAILED\b|\bpanicked\b|\.\.\. failed\b/.test(text), 'the output reports a failure');
    const other = text.replace(prefixed, '');
    must(!/^test \S+ \.\.\.(?: |$)/.test(other), 'another test ran');
    let rest = text;
    while (rest.startsWith(prefix)) { rest = rest.slice(prefix.length); found.prefixes += 1; }
    if (rest === bare) { found.prefixes += 1; return; }
    if (rest === 'ok') { found.oks.push(index); return; }
    if (CANDIDATE.test(rest)) found.lines.push({ ...evidence(rest), index });
  });
  return found;
}

// Every line that names one agrees on it; the shapes say which lines must.
const only = (values, message) => must(new Set(values).size <= 1, message);

// A guest answer, then the Running observation, after one window's completion
// bound and before the next deadline.
function live(line, ordinal) {
  must(line.window === ordinal, 'the live windows are out of order');
  must(line.windowDue <= line.windowBy && line.windowBy < line.echo && line.echo <= line.running &&
    line.running < line.later, 'a live observation is outside its window');
}

// The halt at the armed deadline: the proof and then Stopped, inside its bound.
function halt(line, running) {
  must(line.running === running, 'the halt does not follow the last live observation');
  must(line.running < line.due && line.due <= line.proof && line.proof <= line.stopped && line.stopped <= line.by,
    'the halt is outside its deadline and completion bound');
}

const shapes = {
  pre_ack: {
    lines: ['prepared', 'renewal'],
    completed: [2],
    check: ([prepared, renewal]) => {
      const record = checkRecord([renewal.first, renewal.renewed, renewal.echo, renewal.proof, renewal.by, renewal.stopped]);
      must(prepared.armed === record.renewed_due_ns, 'the unactivated offer moved the armed deadline');
      must(prepared.prepared > record.complete_by_ns, 'the prepared deadline does not pass the renewed completion bound');
      return `${recordLine(record).replace('APPLE_RENEWAL ', '')} prepared_due_ns=${prepared.prepared}`;
    },
  },
  extension: {
    lines: ['installed', 'extension', 'live', 'halt'],
    completed: [2],
    check: ([installed, extension, first, last]) => {
      for (const key of ['ordinaryDue', 'ordinaryBy', 'extendedDue', 'extendedBy']) {
        must(installed[key] === extension[key], 'the installed and extension lines disagree');
      }
      must(extension.ordinaryDue <= extension.ordinaryBy && extension.ordinaryBy < extension.extendedDue &&
        extension.extendedDue <= extension.extendedBy, 'the extension does not pass the ordinary completion bound');
      live(first, 1n);
      must(first.windowDue === extension.ordinaryDue && first.windowBy === extension.ordinaryBy &&
        first.later === extension.extendedDue, 'the live window is not the ordinary lease');
      halt(last, first.running);
      must(last.due === extension.extendedDue && last.by === extension.extendedBy, 'the halt is not at the extension');
      return fields({
        ordinary_due_ns: extension.ordinaryDue, ordinary_complete_by_ns: extension.ordinaryBy,
        extended_due_ns: extension.extendedDue, extended_complete_by_ns: extension.extendedBy,
        echo_ns: first.echo, running_ns: first.running, proof_seen_ns: last.proof, stopped_seen_ns: last.stopped,
      });
    },
  },
  restart: {
    lines: ['live', 'live', 'halt'],
    // The relay may see Control's channel close and finish before it is killed.
    completed: [2, 3],
    check: ([outage, renewed, last]) => {
      live(outage, 1n);
      live(renewed, 2n);
      must(renewed.windowDue === outage.later, 'the second window is not the first one\'s extension');
      halt(last, renewed.running);
      must(last.due === renewed.later, 'the halt is not at the renewed deadline');
      return fields({
        ordinary_due_ns: outage.windowDue, ordinary_complete_by_ns: outage.windowBy,
        extended_due_ns: outage.later, extended_complete_by_ns: renewed.windowBy,
        outage_echo_ns: outage.echo, outage_running_ns: outage.running,
        renewed_due_ns: renewed.later, renewed_echo_ns: renewed.echo, renewed_running_ns: renewed.running,
        renewed_complete_by_ns: last.by, proof_seen_ns: last.proof, stopped_seen_ns: last.stopped,
      });
    },
  },
};

const fields = record => Object.entries(record).map(([key, value]) => `${key}=${value}`).join(' ');

export function maintenanceName(kind) {
  must(Object.hasOwn(maintenanceCases, kind), 'unknown case');
  return maintenanceCases[kind];
}

// The exact libtest entry for `kind` among the ignored tests of a binary.
export const maintenanceEntry = (kind, listing) => exactEntry(listing, maintenanceName(kind));

// Check three libtest processes and the case's evidence. `test` is the full
// exact entry. Returns the case's graded numeric fields as one line.
export function gradeMaintenance(kind, test, output) {
  maintenanceName(kind);
  const shape = shapes[kind];
  const { prefixes, oks, summaries, lines } = scan(test, output);
  must(prefixes === 3, `expected three libtest starts (Control, supervisor and relay), saw ${prefixes}`);
  must(oks.length === summaries.length && shape.completed.includes(oks.length),
    `saw ${oks.length} ok and ${summaries.length} summary lines; the killed relay finishes none`);
  must(summaries[0] < oks[1], 'the supervisor did not finish first');
  must(oks.every((ok, index) => ok < summaries[index]), 'libtest results are out of order');
  must(lines.map(line => line.kind).join() === shape.lines.join(),
    `expected the evidence lines ${shape.lines.join(', ')}, saw ${lines.map(line => line.kind).join(', ') || 'none'}`);
  must(lines.every(line => line.index < oks[0]), 'an evidence line follows the supervisor\'s result');
  only(lines.filter(line => line.generation).map(line => line.generation), 'the lines name more than one generation');
  only(lines.filter(line => line.helper).map(line => line.helper), 'the lines name more than one helper');
  return `APPLE_MAINTENANCE_RESULT case=${kind} ${shape.check(lines)}`;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    const [command, kind, first, second, extra] = process.argv.slice(2);
    if (command === 'name' && kind && first === undefined) {
      process.stdout.write(`${maintenanceName(kind)}\n`);
    } else if (command === 'entry' && kind && first && second === undefined) {
      process.stdout.write(`${maintenanceEntry(kind, readFileSync(first, 'utf8'))}\n`);
    } else if (command === 'grade' && kind && first && second && extra === undefined) {
      process.stdout.write(`${gradeMaintenance(kind, first, readFileSync(second, 'utf8'))}\n`);
    } else {
      fail('usage: apple-maintenance.mjs name CASE | entry CASE LIST_FILE | grade CASE TEST LOG_FILE');
    }
  } catch (error) {
    process.stderr.write(`${error.message}\n`);
    process.exit(1);
  }
}
