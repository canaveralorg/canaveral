// Grading for `tools/lab/apple ... renewal`: the opt-in Apple driver renewal
// echo and framework stop fixture in the daemon's supervisor-process harness.
//
//   node apple-renewal.mjs entry LIST_FILE   exact libtest entry from --list
//   node apple-renewal.mjs grade NAME LOG    graded line from a --nocapture run
//
// The harness runs two libtest processes, the parent (Control) and the child
// (the supervisor with the real helper). Both print to the same stream. A
// completed run therefore has exactly two prefixes, two ok markers and two
// summaries, and exactly one machine-readable timing line. Nothing here proves
// anything the test did not observe: a missing or malformed line is a failure.

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

export const renewalCase =
  'separate_supervisor_echoes_past_the_first_lease_after_renewal_then_confirms_apple_framework_stop';

const SECOND = 1_000_000_000n;
// The renewed lease must outlast the first by room for one echo with retries.
const AFTER_FIRST = 12n * SECOND;
const U64 = 0xffffffffffffffffn;
const KEYS = ['first_due_ns', 'renewed_due_ns', 'echo_ns', 'proof_seen_ns', 'complete_by_ns', 'stopped_seen_ns'];
const COUNTER = '(0|[1-9][0-9]{0,19})';
const RECORD = new RegExp(`APPLE_RENEWAL ${KEYS.map(key => `${key}=${COUNTER}`).join(' ')}$`);

const fail = message => { throw new Error(`Apple renewal: ${message}`); };
const escape = text => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

// `--list` prints `path::name: test`. The entry is the single listed test whose
// final path segment is the renewal case, so a run can use `--exact`.
export function exactEntry(listing, name = renewalCase) {
  if (typeof listing !== 'string' || listing.length > 1 << 20) fail('unreadable libtest list');
  const found = [];
  for (const raw of listing.split('\n')) {
    const text = raw.replace(/\r$/, '');
    const match = /^([A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)*): test$/.exec(text);
    if (!match) continue;
    const path = match[1];
    if (path === name || path.endsWith(`::${name}`)) found.push(path);
  }
  if (found.length !== 1) fail(`expected exactly one libtest entry for ${name}, found ${found.length}`);
  return found[0];
}

// Strip any number of leading libtest prefixes (`test NAME ... `) from a line.
function stripPrefixes(text, prefix) {
  let rest = text;
  let count = 0;
  while (rest.startsWith(prefix)) {
    rest = rest.slice(prefix.length);
    count += 1;
  }
  return { rest, count };
}

// Check the two libtest processes and return the single timing record. `test`
// is the full exact entry. Throws unless both completed with exact success.
export function gradeRenewal(test, output) {
  if (typeof test !== 'string' || test === '' || typeof output !== 'string') fail('invalid grading input');
  if (output.length > 8 << 20) fail('output is larger than the grading bound');
  const prefix = `test ${test} ... `;
  const bare = prefix.trimEnd();
  const summary = /^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out(?:;|$)/;
  const prefixed = new RegExp(`^(?:${escape(prefix)})+`);
  let prefixes = 0;
  const oks = [];
  const summaries = [];
  const records = [];
  const lines = output.split('\n').map(text => text.replace(/\r$/, ''));
  lines.forEach((text, index) => {
    if (/(^|\s)test result:/.test(text)) {
      const at = text.indexOf('test result:');
      const tail = text.slice(at);
      if (text.slice(0, at).trim() !== '' && !prefixed.test(text)) fail('unexpected text before a libtest summary');
      if (!summary.test(tail)) fail('a libtest process did not report exactly one pass');
      summaries.push(index);
      return;
    }
    if (/\bFAILED\b|\bpanicked\b|\.\.\. failed\b/.test(text)) fail('the output reports a failure');
    // Another libtest entry means another test ran.
    const other = text.replace(prefixed, '');
    if (/^test \S+ \.\.\. /.test(other) || /^test \S+ \.\.\.$/.test(other)) fail('another test ran');
    const { rest, count } = stripPrefixes(text, prefix);
    prefixes += count;
    if (rest === 'ok') {
      oks.push(index);
      return;
    }
    // A prefix cut short by the next process's output is still a prefix.
    if (rest === '' || rest === bare) {
      if (rest === bare) prefixes += 1;
      return;
    }
    const record = RECORD.exec(rest);
    if (rest.includes('APPLE_RENEWAL')) {
      if (!record || !rest.startsWith('APPLE_RENEWAL ')) fail('malformed APPLE_RENEWAL line');
      records.push({ index, rest, values: record.slice(1) });
    }
  });
  if (prefixes !== 2) fail(`expected two libtest starts for the exact entry, saw ${prefixes}`);
  if (oks.length !== 2) fail(`expected two completed ok results, saw ${oks.length}`);
  if (summaries.length !== 2) fail(`expected two libtest summaries, saw ${summaries.length}`);
  // The child finishes first and the parent, Control, last.
  if (!(oks[0] < summaries[0] && summaries[0] < oks[1] && oks[1] < summaries[1])) {
    fail('libtest results are out of order');
  }
  if (records.length !== 1) fail(`expected one APPLE_RENEWAL line, saw ${records.length}`);
  if (records[0].index > oks[0]) fail('the APPLE_RENEWAL line follows the child result');
  return checkRecord(records[0].values);
}

export function checkRecord(values) {
  const numbers = values.map(value => {
    const number = BigInt(value);
    if (number > U64) fail('a counter exceeds 64 bits');
    return number;
  });
  const [first, renewed, echo, proof, completeBy, stopped] = numbers;
  if (!(first < echo && echo < renewed)) fail('the echo is not past the first lease and inside the renewed one');
  if (renewed < first + AFTER_FIRST) fail('the renewed lease does not outlast the first by an echo');
  if (!(renewed <= proof && proof <= completeBy)) fail('the stop proof is outside the renewed completion window');
  if (!(proof <= stopped && stopped <= completeBy)) fail('Stopped was observed outside the proof window');
  return Object.fromEntries(KEYS.map((key, index) => [key, numbers[index]]));
}

export const recordLine = record => `APPLE_RENEWAL ${KEYS.map(key => `${key}=${record[key]}`).join(' ')}`;

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    const [command, first, second, extra] = process.argv.slice(2);
    if (command === 'entry' && first && second === undefined) {
      process.stdout.write(`${exactEntry(readFileSync(first, 'utf8'))}\n`);
    } else if (command === 'grade' && first && second && extra === undefined) {
      process.stdout.write(`${recordLine(gradeRenewal(first, readFileSync(second, 'utf8')))}\n`);
    } else {
      fail('usage: apple-renewal.mjs entry LIST_FILE | grade TEST LOG_FILE');
    }
  } catch (error) {
    process.stderr.write(`${error.message}\n`);
    process.exit(1);
  }
}
