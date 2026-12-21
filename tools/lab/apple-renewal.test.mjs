// The tests use synthetic transcripts and process listings. No VM or
// helper runs here.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { exactEntry, gradeRenewal, recordLine, renewalCase } from './apple-renewal.mjs';
// The maintenance mode's grader and script tests run with these.
import './apple-maintenance.test.mjs';

const path = `canaverald::node_enrolment::renewal_tests::vm_placement_tests::process::${renewalCase}`;
const start = `test ${path} ... `;
const summary = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out; finished in 120.00s';
const record = 'APPLE_RENEWAL first_due_ns=1000000000000 renewed_due_ns=1013000000000 echo_ns=1005000000000 ' +
  'proof_seen_ns=1013100000000 complete_by_ns=1015200000000 stopped_seen_ns=1013200000000';
// Both processes write one stream: the parent's start, the child's start with
// its output, the child's ok and summary, then the parent's ok and summary.
const body = (...middle) => [start + start + 'Apple run x ready', ...middle, 'ok', summary, 'ok', summary].join('\n');
const valid = body(record) + '\n';
const refuse = (text, pattern = /Apple renewal:/) => assert.throws(() => gradeRenewal(path, text), pattern);

test('Apple renewal lists exactly one libtest entry', () => {
  const list = `a::b::other: test\n${path}: test\n\n2 tests\n`;
  assert.equal(exactEntry(list), path);
  assert.equal(exactEntry(`${renewalCase}: test\n`), renewalCase);
  assert.throws(() => exactEntry(''), /found 0/);
  assert.throws(() => exactEntry(`${path}: test\nother::${renewalCase}: test\n`), /found 2/);
  assert.throws(() => exactEntry(`${path}_more: test\n`), /found 0/);
  assert.throws(() => exactEntry(`${path}: benchmark\n`), /found 0/);
  assert.throws(() => exactEntry(`x::not_${renewalCase}: test\n`), /found 0/);
});

test('Apple renewal grades two completed libtest processes and one timing line', () => {
  const graded = gradeRenewal(path, valid);
  assert.equal(recordLine(graded), record);
  assert.equal(graded.first_due_ns, 1_000_000_000_000n);
  // The line may follow one or both libtest prefixes, or stand alone.
  const first = [start + start + record, 'ok', summary, 'ok', summary].join('\n');
  assert.equal(recordLine(gradeRenewal(path, first)), record);
  assert.equal(recordLine(gradeRenewal(path, valid.replaceAll('\n', '\r\n'))), record);
});

test('Apple renewal refuses a run that is not exact success', () => {
  refuse('');
  refuse(valid.replace(record, 'no timing'));
  refuse(valid.replace('\nok\n', `\n${start}FAILED\n`));
  refuse(valid.replace('\nok\n', '\nfailed\n'));
    refuse(valid.replace('\nok\n', '\n'));
  refuse(valid.replace(summary, summary.replace('1 passed', '0 passed')));
  refuse(valid.replace(summary, summary.replace('0 failed', '1 failed')));
  refuse(valid.replace(summary, summary.replace('0 ignored', '1 ignored')));
  refuse(valid.replace(summary, 'test result: FAILED. 0 passed; 1 failed;'));
  refuse(valid + summary + '\n');
  refuse(valid + `test other::test ... ok\n`);
  refuse(valid.replace('Apple run x ready', "thread 'main' panicked at x"));
  // The orders are fixed: child ok and summary, then the parent's.
  refuse([start + start, record, summary, 'ok', summary, 'ok'].join('\n'));
  refuse([start + start, record, 'ok', 'ok', summary, summary].join('\n'));
  refuse([start + start, 'ok', summary, 'ok', summary, record].join('\n'));
  // The same test twice from a repeated invocation is not two processes.
  refuse(valid + valid);
  // A different or filtered entry is refused.
  assert.throws(() => gradeRenewal(`${path}_other`, valid), /^Error: Apple renewal:/);
  assert.throws(() => gradeRenewal(path, 7), /invalid grading input/);
});

test('Apple renewal needs one well-formed record with decimal counters', () => {
  const lines = (...records) => body(...records);
  refuse(lines());
  refuse(lines(record, record));
  const patch = (key, value) => record.replace(new RegExp(`${key}=\\d+`), `${key}=${value}`);
  for (const bad of ['01', '-1', '1.5', '0x10', '', '18446744073709551616', 'ten']) {
    refuse(lines(patch('echo_ns', bad)));
  }
  refuse(lines(record.replace(' stopped_seen_ns=1013200000000', '')));
  refuse(lines(record + ' extra=1'));
  refuse(lines(record.replace('first_due_ns', 'FIRST_due_ns')));
  refuse(lines('prefix ' + record));
  refuse(lines(record.replace(' echo_ns=1005000000000 proof_seen_ns=1013100000000',
    ' proof_seen_ns=1013100000000 echo_ns=1005000000000')));
});

test('Apple renewal checks the lease and stop relations', () => {
  const lines = text => body(text);
  const patch = (key, value) => record.replace(new RegExp(`${key}=\\d+`), `${key}=${value}`);
  gradeRenewal(path, lines(patch('proof_seen_ns', '1013000000000')));
  gradeRenewal(path, lines(patch('proof_seen_ns', '1015200000000').replace('stopped_seen_ns=1013200000000', 'stopped_seen_ns=1015200000000')));
  // The echo must follow the first lease and precede the renewed due.
  refuse(lines(patch('echo_ns', '1000000000000')));
  refuse(lines(patch('echo_ns', '999999999999')));
  refuse(lines(patch('echo_ns', '1013000000000')));
  // The renewal must outlast the first lease by a whole echo.
  refuse(lines(patch('renewed_due_ns', '1011999999999')));
  // The proof is not before the renewed due or after its completion bound.
  refuse(lines(patch('proof_seen_ns', '1012999999999')));
  refuse(lines(patch('proof_seen_ns', '1015200000001')));
  // Stopped is not seen before the proof.
  refuse(lines(patch('stopped_seen_ns', '1013099999999')));
  refuse(lines(patch('stopped_seen_ns', '1015200000001')));
});

test('Apple renewal command checks a list and a log without running anything', () => {
  const tool = fileURLToPath(new URL('./apple-renewal.mjs', import.meta.url));
  const run = (...args) => spawnSync(process.execPath, [tool, ...args], { encoding: 'utf8' });
  assert.equal(run().status, 1);
  assert.match(run('grade', path).stderr, /usage/);
  assert.equal(run('entry', '/nonexistent/apple-renewal-list').status, 1);
  assert.equal(run('grade', path, '/nonexistent/apple-renewal-log').status, 1);
});

test('tools/lab/apple opts in to renewal as a separate case and keeps the four relay cases', () => {
  const script = readFileSync(new URL('./apple', import.meta.url), 'utf8');
  assert.ok(script.includes('all) modes=(exchange half-close late-close control) ;;'));
  assert.ok(script.includes('exchange|half-close|late-close|control|renewal|macos) modes=("${4:-exchange}") ;;'));
  assert.ok(script.includes(`${renewalCase}`));
  assert.ok(script.includes('cargo test --locked -p canaverald --features native-host-fixture --bin canaverald --no-run'));
  assert.ok(script.includes('CNV_APPLE_DRIVER_RENEWAL=1'));
  assert.ok(script.indexOf('keep_work=true') > 0);
  assert.ok(script.indexOf('keep_work=true') < script.indexOf('CNV_APPLE_DRIVER_RENEWAL=1'));
  assert.ok(script.lastIndexOf('keep_work=false') > script.indexOf('renewal_quiet || fail'));
});

test('Apple renewal cleanup waits for two quiet observations and refuses uncertainty', () => {
  const script = readFileSync(new URL('./apple', import.meta.url), 'utf8');
  const guard = script.match(/^renewal_quiet\(\) \{[\s\S]*?^\}/m)?.[0];
  assert.ok(guard);
  const observe = list => spawnSync('bash', ['-euc', `
    set -o pipefail
    helper="/tmp/cvl trial (one)/helper"
    runner="/tmp/cvl trial (one)/runner"
    step=0
    sleep() { step=$((step + 1)); }
    ps() { ${list}; }
    ${guard}
    renewal_quiet
    echo "$step"
  `], { encoding: 'utf8' });
  const linger = observe('echo unrelated; if ((step == 1)); then echo "$runner --exact"; fi');
  assert.equal(linger.status, 0, linger.stderr);
  assert.equal(linger.stdout.trim(), '3');
  for (const list of ['echo "$helper"', 'echo "$runner --exact"', 'return 0', 'echo unrelated; return 2']) {
    assert.equal(observe(list).status, 1, list);
  }
  assert.equal(observe('echo "$helper-other"').status, 0);
});

test('tools/lab/apple renewal takes no extra arguments and still needs development signing first', () => {
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const env = { ...process.env, CNV_APPLE_SIGN_IDENTITY: '' };
  const missing = spawnSync(apple, ['/missing', 'HEAD', '/missing', 'renewal'], { env, encoding: 'utf8' });
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /CNV_APPLE_SIGN_IDENTITY is required/);
  const extra = spawnSync(apple, ['/missing', 'HEAD', '/missing', 'renewal', 'x'], { env, encoding: 'utf8' });
  assert.equal(extra.status, 2);
  assert.match(extra.stderr, /Usage:/);
});
