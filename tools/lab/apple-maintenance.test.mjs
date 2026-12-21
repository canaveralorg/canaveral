// The tests use synthetic transcripts. No VM, helper or test binary runs here.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { gradeMaintenance, maintenanceCases, maintenanceEntry, maintenanceOrder } from './apple-maintenance.mjs';

const modules = { pre_ack: 'pre_ack_tests', extension: 'extension_tests', restart: 'restart_tests' };
const path = kind => `canaverald::node_enrolment::renewal_tests::vm_placement_tests::process::${modules[kind]}::${maintenanceCases[kind]}`;
const summary = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 14 filtered out; finished in 300.00s';
const G = '0b6f0a52-4f1d-4a7c-9a3e-0f5e6d7c8b9a';
const t = seconds => `${BigInt(Math.round(seconds * 1000)) * 1_000_000n}`;
const MAINTENANCE = 'APPLE_MAINTENANCE';

// Seconds, on one boot clock. The supervisor's evidence for each case, with
// every value a test can change. Anything not named keeps its default.
const preAck = (o = {}) => {
  const v = { first: 1000, renewed: 1013, echo: 1005, proof: 1013.1, by: 1016, stopped: 1013.2, prepared: 1100, armed: 1013, g: G, ...o };
  return [
    `run ${v.g} prepared maintenance due ${t(v.prepared)} ns without activation; armed due stays ${t(v.armed)} ns`,
    `APPLE_RENEWAL first_due_ns=${t(v.first)} renewed_due_ns=${t(v.renewed)} echo_ns=${t(v.echo)} ` +
      `proof_seen_ns=${t(v.proof)} complete_by_ns=${t(v.by)} stopped_seen_ns=${t(v.stopped)}`,
  ];
};
const liveLine = ({ window, g = G, pid = 4242, wd, wb, later, echo, running }) =>
  `${MAINTENANCE} phase=live window=${window} generation=${g} helper_pid=${pid} window_due_ns=${t(wd)} ` +
  `window_complete_by_ns=${t(wb)} later_due_ns=${t(later)} echo_ns=${t(echo)} running_ns=${t(running)}`;
const haltLine = ({ g = G, pid = 4242, running, due, by, proof, stopped }) =>
  `${MAINTENANCE} phase=halt generation=${g} helper_pid=${pid} running_ns=${t(running)} armed_due_ns=${t(due)} ` +
  `complete_by_ns=${t(by)} proof_seen_ns=${t(proof)} stopped_seen_ns=${t(stopped)}`;

const extension = (o = {}) => {
  const v = {
    od: 1013, ob: 1016, ed: 1100, eb: 1103, window: 1, wd: 1013, wb: 1016, echo: 1020, running: 1021,
    hrun: 1021, hdue: 1100, hby: 1103, proof: 1100.1, stopped: 1100.2, g: G, pid: 4242, ...o,
  };
  v.later ??= v.ed;
  v.idue ??= v.ed;
  return [
    `run ${v.g} installed maintenance due ${t(v.idue)} ns (completion bound ${t(v.eb)} ns) past the ordinary due ${t(v.od)} ns (completion bound ${t(v.ob)} ns)`,
    `${MAINTENANCE} phase=extension generation=${v.g} ordinary_due_ns=${t(v.od)} ordinary_complete_by_ns=${t(v.ob)} ` +
      `extended_due_ns=${t(v.ed)} extended_complete_by_ns=${t(v.eb)}`,
    liveLine(v),
    haltLine({ ...v, running: v.hrun, due: v.hdue, by: v.hby, pid: v.hpid ?? v.pid, g: v.hg ?? v.g }),
  ];
};

const restart = (o = {}) => {
  const v = {
    w1: 1, wd1: 1013, wb1: 1016, l1: 1100, echo1: 1020, run1: 1021,
    w2: 2, wd2: 1100, wb2: 1103, l2: 1190, echo2: 1110, run2: 1111,
    hrun: 1111, hdue: 1190, hby: 1193, proof: 1190.1, stopped: 1190.2, g: G, pid: 4242, ...o,
  };
  return [
    liveLine({ window: v.w1, wd: v.wd1, wb: v.wb1, later: v.l1, echo: v.echo1, running: v.run1, g: v.g, pid: v.pid }),
    liveLine({ window: v.w2, wd: v.wd2, wb: v.wb2, later: v.l2, echo: v.echo2, running: v.run2, g: v.g2 ?? v.g, pid: v.pid2 ?? v.pid }),
    haltLine({ ...v, running: v.hrun, due: v.hdue, by: v.hby, g: v.g3 ?? v.g, pid: v.pid3 ?? v.pid }),
  ];
};

const evidence = { pre_ack: preAck, extension, restart };

// One stream: Control starts, then the supervisor and the relay. The supervisor
// prints the evidence and finishes, then Control does. Control killed the relay,
// so it has a start and nothing else, unless a case lets it finish.
const transcript = (kind, lines = evidence[kind](), { relay = [], starts = 3 } = {}) => {
  const start = `test ${path(kind)} ... `;
  return [
    '', 'running 1 test', start,
    ...(starts > 1 ? ['', 'running 1 test', start + 'private supervisor fixture at /tmp/cvl-vm-AbC123'] : []),
    ...(starts > 2 ? ['', 'running 1 test', start] : []),
    ...lines,
    'ok', '', summary, ...relay, 'ok', '', summary, '',
  ].join('\n');
};
const finished = ['ok', '', summary];
const grade = (kind, text) => gradeMaintenance(kind, path(kind), text);
const refuse = (kind, text, pattern = /^Error: Apple (?:maintenance|renewal):/) =>
  assert.throws(() => grade(kind, text), pattern);

const results = {
  pre_ack: `APPLE_MAINTENANCE_RESULT case=pre_ack first_due_ns=${t(1000)} renewed_due_ns=${t(1013)} echo_ns=${t(1005)} ` +
    `proof_seen_ns=${t(1013.1)} complete_by_ns=${t(1016)} stopped_seen_ns=${t(1013.2)} prepared_due_ns=${t(1100)}`,
  extension: `APPLE_MAINTENANCE_RESULT case=extension ordinary_due_ns=${t(1013)} ordinary_complete_by_ns=${t(1016)} ` +
    `extended_due_ns=${t(1100)} extended_complete_by_ns=${t(1103)} echo_ns=${t(1020)} running_ns=${t(1021)} ` +
    `proof_seen_ns=${t(1100.1)} stopped_seen_ns=${t(1100.2)}`,
  restart: `APPLE_MAINTENANCE_RESULT case=restart ordinary_due_ns=${t(1013)} ordinary_complete_by_ns=${t(1016)} ` +
    `extended_due_ns=${t(1100)} extended_complete_by_ns=${t(1103)} outage_echo_ns=${t(1020)} outage_running_ns=${t(1021)} ` +
    `renewed_due_ns=${t(1190)} renewed_echo_ns=${t(1110)} renewed_running_ns=${t(1111)} renewed_complete_by_ns=${t(1193)} ` +
    `proof_seen_ns=${t(1190.1)} stopped_seen_ns=${t(1190.2)}`,
};

test('Apple maintenance runs the three cases in a fixed order with distinct exact names', () => {
  assert.deepEqual(maintenanceOrder, ['pre_ack', 'extension', 'restart']);
  assert.equal(new Set(Object.values(maintenanceCases)).size, 3);
  for (const name of Object.values(maintenanceCases)) assert.match(name, /^real_apple_[a-z_]+$/);
  const listing = ['a::b::other: test', ...maintenanceOrder.map(kind => `${path(kind)}: test`), '', '4 tests', ''].join('\n');
  for (const kind of maintenanceOrder) assert.equal(maintenanceEntry(kind, listing), path(kind));
  for (const kind of maintenanceOrder) {
    assert.throws(() => maintenanceEntry(kind, ''), /found 0/);
    assert.throws(() => maintenanceEntry(kind, `${path(kind)}: test\nx::${maintenanceCases[kind]}: test\n`), /found 2/);
    assert.throws(() => maintenanceEntry(kind, `${path(kind)}_more: test\n`), /found 0/);
    assert.throws(() => maintenanceEntry(kind, `${path(kind)}: benchmark\n`), /found 0/);
    // Another case's entry is not this one's.
    const other = maintenanceOrder.find(name => name !== kind);
    assert.throws(() => maintenanceEntry(kind, `${path(other)}: test\n`), /found 0/);
  }
  assert.throws(() => maintenanceEntry('renewal', listing), /unknown case/);
  assert.throws(() => maintenanceEntry('toString', listing), /unknown case/);
});

test('Apple maintenance grades each case and returns only numeric clock fields', () => {
  for (const kind of maintenanceOrder) {
    const graded = grade(kind, transcript(kind));
    assert.equal(graded, results[kind]);
    assert.match(graded, /^APPLE_MAINTENANCE_RESULT case=[a-z_]+(?: [a-z_]+=(?:0|[1-9][0-9]*))+$/);
    assert.ok(!graded.includes(G) && !graded.includes('4242') && !graded.includes('/tmp'));
    assert.equal(grade(kind, transcript(kind).replaceAll('\n', '\r\n')), graded);
    // The evidence may follow a start on one line.
    const [first, ...rest] = evidence[kind]();
    assert.equal(grade(kind, transcript(kind, [`test ${path(kind)} ... ${first}`, ...rest], { starts: 2 })), graded);
  }
});

test('Apple maintenance lets the restart relay finish before it is killed but no other', () => {
  const kind = 'restart';
  assert.equal(grade(kind, transcript(kind, undefined, { relay: finished })), results[kind]);
  // The relay and Control finish together: their lines may interleave.
  const lines = evidence[kind]();
  const mixed = [...transcript(kind, lines).split('\n')];
  mixed.splice(mixed.lastIndexOf('ok'), 0, 'ok');
  mixed.splice(mixed.lastIndexOf(summary), 0, summary);
  assert.equal(grade(kind, mixed.join('\n')), results[kind]);
  for (const other of ['pre_ack', 'extension']) {
    refuse(other, transcript(other, undefined, { relay: finished }), /killed relay finishes none/);
  }
  // Four finished processes are one too many.
  refuse(kind, transcript(kind, undefined, { relay: [...finished, ...finished] }), /killed relay finishes none/);
});

test('Apple maintenance requires Control, the supervisor and the killed relay, and exact success', () => {
  for (const kind of maintenanceOrder) {
    const text = transcript(kind);
    const start = `test ${path(kind)} ... `;
    refuse(kind, '');
    refuse(kind, transcript(kind, undefined, { starts: 2 }), /Control, supervisor and relay\), saw 2/);
    refuse(kind, transcript(kind, undefined, { starts: 1 }), /Control, supervisor and relay\), saw 1/);
    refuse(kind, text.replace(start, start + start), /Control, supervisor and relay\), saw 4/);
    // A repeated invocation is neither more processes nor a second success.
    refuse(kind, text + text);
    refuse(kind, text.replace('\nok\n', '\n'));
    refuse(kind, text.replace('\nok\n', `\n${start}FAILED\n`));
    refuse(kind, text.replace('\nok\n', '\nfailed\n'));
    refuse(kind, text.replace('\nok\n', '\n' + start + 'failed\n'));
    refuse(kind, text.replace(summary, summary.replace('1 passed', '0 passed')));
    refuse(kind, text.replace(summary, summary.replace('0 failed', '1 failed')));
    refuse(kind, text.replace(summary, summary.replace('0 ignored', '1 ignored')));
    refuse(kind, text.replace(summary, 'test result: FAILED. 0 passed; 1 failed;'));
    refuse(kind, text + summary + '\n');
    refuse(kind, text + 'test other::test ... ok\n');
    refuse(kind, text.replace('private supervisor', "thread 'main' panicked at x\nprivate supervisor"));
    refuse(kind, text.replace('fixture at', 'FAILED fixture at'));
    refuse(kind, text.replace('private supervisor', 'noise test result: ok. 1 passed'));
    // The order is fixed: the supervisor's ok and summary, then Control's.
    const marked = evidence[kind]();
    const order = (...tail) => [start, start, start, ...marked, ...tail].join('\n');
    refuse(kind, order(summary, 'ok', summary, 'ok'));
    refuse(kind, order('ok', 'ok', summary, summary));
    refuse(kind, order('ok', summary));
    // The evidence belongs to the supervisor's output, before it finished.
    refuse(kind, order('ok', summary, 'ok', summary, ...marked));
    // A different entry name is refused.
    assert.throws(() => gradeMaintenance(kind, `${path(kind)}_other`, text), /^Error: Apple maintenance:/);
    assert.throws(() => gradeMaintenance(kind, '', text), /invalid grading input/);
    assert.throws(() => gradeMaintenance(kind, path(kind), 7), /invalid grading input/);
  }
  assert.throws(() => gradeMaintenance('nope', 'x', ''), /unknown case/);
});

test('Apple maintenance needs the case\'s exact evidence lines in order', () => {
  const lines = Object.fromEntries(maintenanceOrder.map(kind => [kind, evidence[kind]()]));
  for (const kind of maintenanceOrder) {
    const list = lines[kind];
    refuse(kind, transcript(kind, []), /expected the evidence lines/);
    refuse(kind, transcript(kind, list.slice(1)));
    refuse(kind, transcript(kind, list.slice(0, -1)));
    refuse(kind, transcript(kind, [...list, list.at(-1)]));
    refuse(kind, transcript(kind, [list[0], ...list]));
    refuse(kind, transcript(kind, [...list].reverse()));
    // The same lines, as another case's evidence.
    for (const other of maintenanceOrder.filter(name => name !== kind)) refuse(kind, transcript(kind, lines[other]));
    list.forEach((line, index) => {
      // A change that does not apply to this line leaves it valid, so it is skipped.
      const bad = text => {
        if (text !== line) refuse(kind, transcript(kind, list.map((item, at) => (at === index ? text : item))));
      };
      bad(line + ' extra=1');
      bad('prefix ' + line);
      bad(line.replace(/ [a-z_]+=\d+$/, ''));
      bad(line.replace(/(\d+) ns/, '0$1 ns').replace(/=(\d+)/, '=0$1'));
      bad(line.replace(/\d{10,}/, '18446744073709551616'));
      bad(line.replace(/\d{10,}/, '-1'));
      bad(line.replace(G, G.toUpperCase()));
      bad(line.replace(G, 'not-a-uuid'));
      bad(line.replace(/helper_pid=\d+/, 'helper_pid=0').replace(/helper_pid=0/, 'helper_pid=4294967296'));
      bad(line.replace('APPLE_MAINTENANCE', 'APPLE_MAINTENANCE_X').replace('APPLE_RENEWAL', 'APPLE_RENEWAL_X'));
    });
  }
});

test('Apple maintenance checks the unacknowledged case against the renewal and the prepared deadline', () => {
  const ok = o => grade('pre_ack', transcript('pre_ack', preAck(o)));
  ok({ proof: 1013 });
  ok({ prepared: 1016.001 });
  // The renewal's own relations still hold.
  refuse('pre_ack', transcript('pre_ack', preAck({ echo: 1013 })));
  refuse('pre_ack', transcript('pre_ack', preAck({ echo: 1000 })));
  refuse('pre_ack', transcript('pre_ack', preAck({ renewed: 1011.999 })));
  refuse('pre_ack', transcript('pre_ack', preAck({ stopped: 1016.001 })));
  // An offer that never activates leaves the armed deadline at the renewed one.
  refuse('pre_ack', transcript('pre_ack', preAck({ armed: 1014 })), /moved the armed deadline/);
  refuse('pre_ack', transcript('pre_ack', preAck({ armed: 1100, prepared: 1200 })), /moved the armed deadline/);
  // The prepared deadline is past the renewed completion bound, never at it.
  refuse('pre_ack', transcript('pre_ack', preAck({ prepared: 1016 })), /does not pass/);
  refuse('pre_ack', transcript('pre_ack', preAck({ prepared: 1013 })), /does not pass/);
});

test('Apple maintenance checks the installed extension across both of its lines and the halt', () => {
  const ok = o => grade('extension', transcript('extension', extension(o)));
  ok({ proof: 1100 });
  ok({ proof: 1103, stopped: 1103 });
  ok({ running: 1099.999, hrun: 1099.999 });
  const no = (o, pattern) => refuse('extension', transcript('extension', extension(o)), pattern);
  // The installed line and the extension line are one deadline pair.
  no({ idue: 1101 }, /disagree/);
  // The extension passes the ordinary completion bound, with its own bound after its due.
  no({ ed: 1016, hdue: 1016, later: 1016, idue: 1016, running: 1015, hrun: 1015, echo: 1014 }, /does not pass the ordinary completion bound/);
  no({ eb: 1099 }, /ordinary completion bound/);
  no({ ob: 1012 }, /ordinary completion bound/);
  // The live window is the ordinary lease, then the extension's due.
  no({ window: 2 }, /out of order/);
  no({ wd: 1012 }, /not the ordinary lease/);
  no({ wb: 1017 }, /not the ordinary lease/);
  no({ later: 1101 }, /not the ordinary lease/);
  no({ echo: 1016 }, /outside its window/);
  no({ echo: 1022 }, /outside its window/);
  no({ running: 1016 }, /outside its window/);
  no({ running: 1100, hrun: 1100 }, /outside/);
  // The halt follows that observation and is at the extension.
  no({ hrun: 1022 }, /last live observation/);
  no({ hdue: 1101 }, /outside its deadline|not at the extension/);
  no({ hdue: 1013 }, /outside its deadline|not at the extension/);
  no({ hby: 1104 }, /not at the extension/);
  no({ proof: 1099.999 }, /outside its deadline/);
  no({ proof: 1103.001, stopped: 1103.002 }, /outside its deadline/);
  no({ stopped: 1100.05 }, /outside its deadline/);
  no({ stopped: 1103.001 }, /outside its deadline/);
});

test('Apple maintenance checks both windows and the halt of the restart', () => {
  const ok = o => grade('restart', transcript('restart', restart(o)));
  ok({ proof: 1190 });
  ok({ run2: 1189.999, hrun: 1189.999 });
  const no = (o, pattern) => refuse('restart', transcript('restart', restart(o)), pattern);
  no({ w1: 2 }, /out of order/);
  no({ w2: 1 }, /out of order/);
  no({ w2: 3 }, /out of order/);
  no({ echo1: 1016 }, /outside its window/);
  no({ echo1: 1022 }, /outside its window/);
  no({ run1: 1100 }, /outside its window/);
  no({ echo2: 1103 }, /outside its window/);
  no({ run2: 1190, hrun: 1190 }, /outside/);
  no({ wb2: 1099 }, /outside its window/);
  // The second window is the first one's extension, and its later deadline is the halt's.
  no({ wd2: 1099 }, /not the first one's extension/);
  no({ wd2: 1101 }, /not the first one's extension/);
  no({ hdue: 1191 }, /not at the renewed deadline|outside its deadline/);
  no({ l2: 1103 }, /outside its window/);
  no({ hrun: 1112 }, /last live observation/);
  no({ proof: 1189.999 }, /outside its deadline/);
  no({ stopped: 1193.001 }, /outside its deadline/);
  no({ stopped: 1190.05 }, /outside its deadline/);
});

test('Apple maintenance ties every line to one generation and one helper', () => {
  const other = '1b6f0a52-4f1d-4a7c-9a3e-0f5e6d7c8b9a';
  for (const [kind, build, changes] of [
    ['extension', extension, [{ g: other, hg: G }, { hg: other }, { hpid: 4243 }, { pid: 4243, hpid: 4242 }]],
    ['restart', restart, [{ g2: other }, { g3: other }, { pid2: 4243 }, { pid3: 4243 }]],
  ]) {
    for (const change of changes) refuse(kind, transcript(kind, build(change)), /more than one (?:generation|helper)/);
  }
  // The installed line is another run's.
  refuse('extension', transcript('extension', extension({ g: other, hg: other }).map((line, index) => (index === 0 ? line.replace(other, G) : line))),
    /more than one generation/);
});

test('Apple maintenance command checks a name, a list and a log without running anything', () => {
  const tool = fileURLToPath(new URL('./apple-maintenance.mjs', import.meta.url));
  const run = (...args) => spawnSync(process.execPath, [tool, ...args], { encoding: 'utf8' });
  assert.equal(run().status, 1);
  assert.match(run().stderr, /usage/);
  assert.equal(run('name', 'restart').stdout, `${maintenanceCases.restart}\n`);
  assert.equal(run('name', 'bogus').status, 1);
  assert.equal(run('name', 'restart', 'x').status, 1);
  assert.equal(run('entry', 'pre_ack').status, 1);
  assert.equal(run('entry', 'pre_ack', '/nonexistent/apple-maintenance-list').status, 1);
  assert.equal(run('grade', 'pre_ack', path('pre_ack')).status, 1);
  assert.equal(run('grade', 'pre_ack', path('pre_ack'), '/nonexistent/apple-maintenance-log').status, 1);
  assert.equal(run('grade', 'pre_ack', path('pre_ack'), '/nonexistent/log', 'x').status, 1);
});

const script = () => readFileSync(new URL('./apple', import.meta.url), 'utf8');

test('tools/lab/apple opts in to maintenance as a separate mode over the same three cases', () => {
  const text = script();
  assert.ok(text.includes(`maintenance_cases=(${maintenanceOrder.join(' ')})`));
  assert.ok(text.includes('maintenance) modes=("${maintenance_cases[@]/#/maintenance-}") ;;'));
  // It does not join all, and the renewal and macOS modes keep their own entries.
  assert.ok(text.includes('all) modes=(exchange half-close late-close control) ;;'));
  assert.ok(text.includes('exchange|half-close|late-close|control|renewal|macos) modes=("${4:-exchange}") ;;'));
  assert.ok(text.includes('tools/lab/apple WORKTREE REF EVIDENCE_DIRECTORY maintenance'));
  // One build for every case: a single test binary, then one run per case from the same prepared files.
  assert.equal(text.split('cargo test --locked -p canaverald --features native-host-fixture --bin canaverald --no-run').length, 2);
  assert.ok(text.includes('if [[ ${modes[0]} == renewal || ${modes[0]} == maintenance-* ]]; then daemon_case=true; fi'));
  // Every case gets the renewal case's checks.
  assert.equal(text.split('run_daemon_case || case_result=$?').length, 2);
  assert.ok(text.includes('node "$script_dir/apple-maintenance.mjs" name "$name"'));
  assert.ok(text.includes('missing+=("$test_name in src/apps/daemon/src")'));
  assert.ok(text.includes('"$runner" --exact "$full" --ignored --nocapture --test-threads=1'));
  assert.ok(text.includes('alarm shift; exec @ARGV or die "exec failed"\' "$renewal_timeout"'));
  assert.ok(text.indexOf('keep_work=true') < text.indexOf('CNV_APPLE_DRIVER_RENEWAL=1'));
  assert.ok(text.includes('state=$(mktemp -d /tmp/cvl-apple.XXXXXXXX)'));
  assert.ok(text.indexOf('case_evidence="$evidence/$mode"') < text.indexOf('state=$(mktemp -d /tmp/cvl-apple.XXXXXXXX)'));
  // No shortcut skips a check for a daemon case.
  assert.ok(text.includes('if $daemon_case; then\n    renewal_quiet || fail'));
  assert.ok(text.includes('if $daemon_case; then\n    keep_work=true'));
  assert.ok(text.includes(`ack_left=$(find "$state" -name 'cvl-ack-*' -print -quit)`));
  assert.ok(text.lastIndexOf('keep_work=false') > text.indexOf('renewal_quiet || fail'));
  assert.ok(!text.includes('modes=(exchange half-close late-close control maintenance'));
});

test('tools/lab/apple picks each case\'s entry and grader from its mode', () => {
  const text = script();
  const functions = ['daemon_entry', 'daemon_grade'].map(name => text.match(new RegExp(`^${name}\\(\\) \\{[\\s\\S]*?^\\}`, 'm'))?.[0]);
  assert.ok(functions.every(Boolean));
  const call = (mode, name, ...args) => spawnSync('bash', ['-euc', `
    node() { printf '%s\\n' "$*"; }
    script_dir=/s
    mode=$1
    shift
    ${functions.join('\n')}
    "$@"
  `, 'bash', mode, name, ...args], { encoding: 'utf8' });
  assert.equal(call('renewal', 'daemon_entry', 'LIST').stdout, '/s/apple-renewal.mjs entry LIST\n');
  assert.equal(call('renewal', 'daemon_grade', 'TEST', 'LOG').stdout, '/s/apple-renewal.mjs grade TEST LOG\n');
  for (const kind of maintenanceOrder) {
    assert.equal(call(`maintenance-${kind}`, 'daemon_entry', 'LIST').stdout, `/s/apple-maintenance.mjs entry ${kind} LIST\n`);
    assert.equal(call(`maintenance-${kind}`, 'daemon_grade', 'TEST', 'LOG').stdout, `/s/apple-maintenance.mjs grade ${kind} TEST LOG\n`);
  }
});

test('tools/lab/apple maintenance takes no extra arguments and still needs development signing first', () => {
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const env = { ...process.env, CNV_APPLE_SIGN_IDENTITY: '' };
  const missing = spawnSync(apple, ['/missing', 'HEAD', '/missing', 'maintenance'], { env, encoding: 'utf8' });
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /CNV_APPLE_SIGN_IDENTITY is required/);
  const adhoc = spawnSync(apple, ['/missing', 'HEAD', '/missing', 'maintenance'], {
    env: { ...env, CNV_APPLE_SIGN_IDENTITY: '-' }, encoding: 'utf8',
  });
  assert.equal(adhoc.status, 1);
  assert.match(adhoc.stderr, /development signing identity is required/);
  const extra = spawnSync(apple, ['/missing', 'HEAD', '/missing', 'maintenance', 'x'], { env, encoding: 'utf8' });
  assert.equal(extra.status, 2);
  assert.match(extra.stderr, /Usage:/);
  assert.match(extra.stderr, /EVIDENCE_DIRECTORY maintenance/);
});
