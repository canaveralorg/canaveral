// The two relay cases and the live session use different libtest output
// and different timing limits. Check each against its fixed test on the
// pinned build. None of their receipts is a renewal measurement.

const tests = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::';

export const maintenanceKind = 'lab-maintenance-probe';

// Transfer timeouts are the guest unit's runtime limit plus 90 seconds, as
// for the renewal probe.
export const maintenanceCases = Object.freeze({
  'pre-ack': Object.freeze({
    test: tests + 'pre_ack::real_kvm_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement',
    timeoutMs: 510_000,
  }),
  extension: Object.freeze({
    test: tests + 'extension::real_kvm_outlives_the_ordinary_deadline_on_an_installed_extension_without_control',
    timeoutMs: 570_000,
  }),
  session: Object.freeze({
    test: 'node_enrolment::supervisor::sessions::live::tests::maintenance::socket::kvm::a_native_session_installs_a_store_activation_and_outlives_its_ordinary_lease_without_control',
    timeoutMs: 510_000,
  }),
});

export function maintenanceCase(name) {
  if (typeof name !== 'string' || !Object.hasOwn(maintenanceCases, name)) {
    throw new Error('Invalid maintenance probe case.');
  }
  return maintenanceCases[name];
}

const SECOND = 1_000_000_000n;
const LEASE = 90n * SECOND;
const BOOT_WINDOW = 30n * SECOND;
const EARLIEST_RENEWAL = 12n * SECOND;
// Initiation (200 ms at the nominal rate) plus completion (2 s).
const COMPLETION = 2_200_000_000n;
// The fixtures' synthetic maintenance clock bound.
const LOST = SECOND;
const PREPARED = 600n * SECOND - LOST;
const EXTENDED = 120n * SECOND - LOST;
const U64 = 0xffffffffffffffffn;

const n = '(0|[1-9][0-9]{0,19})';
const g = '([a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12})';
const line = text => new RegExp(`^${text.replaceAll('(', '\\(').replaceAll(')', '\\)')
  .replaceAll('\\(G\\)', g).replaceAll('\\(N\\)', n)}$`);
const formats = {
  session: line('live session QEMU confirmations 1 gate no_qualified_timing ordinary sent (N) due (N) complete_by (N) maintenance sent (N) due (N) complete_by (N) running (N) last_execution_by (N) stopped (N)'),
  boot: line('QEMU run (G) boot marker observed at boot-clock (N) ns (first due (N) ns)'),
  prepared: line('run (G) prepared maintenance due (N) ns without activation; armed due stays (N) ns'),
  renewedRunning: line('QEMU run (G) reported Running at boot-clock (N) ns (first due (N) ns, renewed due (N) ns)'),
  renewedHalt: line('QEMU run (G) halt record observed at boot-clock (N) ns (renewed completion bound (N) ns); Stopped observed at (N) ns'),
  installed: line('run (G) installed maintenance due (N) ns (completion bound (N) ns) past the ordinary due (N) ns (completion bound (N) ns)'),
  extendedRunning: line('QEMU run (G) reported Running at boot-clock (N) ns past the ordinary completion bound (N) ns (ordinary due (N) ns, extended due (N) ns)'),
  extendedHalt: line('QEMU run (G) halt record observed at boot-clock (N) ns (extended due (N) ns, extended completion bound (N) ns); Stopped observed at (N) ns'),
};

const invalid = () => { throw new Error('Invalid maintenance KVM observations.'); };
const need = ok => { if (!ok) invalid(); };

// Control prints its start line, then the supervisor and relay children
// print theirs into the same output; their writes can share a line. Control
// kills the relay, so the supervisor's `ok` follows the last start line, its
// summary follows, then Control's own `ok` and summary.
export function libtestPassed(test, lines) {
  const fail = () => { throw new Error('Expected passing supervisor child and Control tests.'); };
  if (!Array.isArray(lines) || lines.length > 8 || !lines.every(s => typeof s === 'string' && s.length <= 4096)) fail();
  const start = `test ${test} ... `;
  const summary = /^test result: ok\. 1 passed; 0 failed; 0 ignored;/;
  const starts = new RegExp(`^(?:${start.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')})+(?:ok)?$`);
  const summaries = [];
  let begun = 0;
  let childOk = -1;
  let controlOk = -1;
  lines.forEach((text, i) => {
    if (text.startsWith('test result:')) {
      if (!summary.test(text)) fail();
      summaries.push(i);
    } else if (text === 'ok') {
      if (controlOk !== -1) fail();
      controlOk = i;
    } else {
      if (!starts.test(text)) fail();
      if (begun === 0 && text !== start) fail();
      begun += text.split(start).length - 1;
      if (text.endsWith('ok')) {
        if (childOk !== -1) fail();
        childOk = i;
      }
    }
  });
  if (begun !== 3 || summaries.length !== 2 || childOk === -1 || controlOk === -1 ||
      !(childOk < summaries[0] && summaries[0] < controlOk && controlOk < summaries[1]) ||
      lines.slice(childOk + 1).some(text => text.startsWith('test ') && !text.startsWith('test result:'))) fail();
}

function parse(observations, keys) {
  need(Array.isArray(observations) && observations.length === 4 && observations.every(s => typeof s === 'string'));
  const rows = keys.map((key, i) => formats[key].exec(observations[i]));
  need(rows.every(Boolean));
  const generation = rows[0][1];
  need(!/^0+$/.test(generation.replaceAll('-', '')) && rows.every(row => row[1] === generation));
  const values = rows.map(row => row.slice(2).map(BigInt));
  need(values.flat().every(value => value <= U64));
  return { generation, rows: rows.map(row => row.slice(2)), values };
}

// Before the renewal: the boot marker within 30 seconds of the first grant
// and a renewal sent no earlier than 12 seconds after it, after the marker
// and before the first deadline. The renewed lease lasts 90 seconds.
function renewalWindow(marker, first, renewed) {
  const start = first - LEASE;
  need(start >= 0n && marker >= start && marker < start + BOOT_WINDOW &&
    renewed - LEASE >= start + EARLIEST_RENEWAL && renewed - LEASE >= marker && renewed < first + LEASE);
}

const decimal = values => Object.fromEntries(Object.entries(values).map(([key, value]) => [key, String(value)]));

// The relay dies after the supervisor durably prepared an offer that a
// second host never acknowledges. The ordinary renewed deadline still
// halts the same generation; the prepared deadline, 599 seconds after a
// maintenance request sent between the renewal and the live observation,
// is never armed.
function preAck(observations) {
  const { generation, rows, values } = parse(observations, ['boot', 'prepared', 'renewedRunning', 'renewedHalt']);
  const [[marker, first], [prepared, renewed], [running], [halt, bound, stopped]] = values;
  // Running repeats the first and renewed due times.
  need(rows[2][1] === rows[0][1] && rows[2][2] === rows[1][1]);
  renewalWindow(marker, first, renewed);
  need(running > first && running < renewed && bound === renewed + COMPLETION &&
    halt >= renewed && halt <= bound && stopped >= halt && stopped <= bound &&
    prepared > bound && prepared - PREPARED >= renewed - LEASE && prepared - PREPARED < running);
  return {
    generation,
    times: decimal({
      boot: marker, first_due: first, renewed_due: renewed, prepared_due: prepared, running,
      halt_record: halt, renewed_complete_by: bound, stopped,
    }),
  };
}

// The supervisor installed a committed one-host extension before the relay
// died. The same generation reports Running past the ordinary completion
// bound and the watchdog halts it at the extended deadline, 119 seconds
// after a maintenance request sent between the renewal and its due time.
function extension(observations) {
  const { generation, rows, values } = parse(observations, ['boot', 'installed', 'extendedRunning', 'extendedHalt']);
  const [[marker, first], [extended, extendedBound, ordinary, ordinaryBound], [running], [halt, , , stopped]] = values;
  // Running and the halt repeat the installed and ordinary times.
  need(rows[2][1] === rows[1][3] && rows[2][2] === rows[1][2] && rows[2][3] === rows[1][0] &&
    rows[3][1] === rows[1][0] && rows[3][2] === rows[1][1]);
  renewalWindow(marker, first, ordinary);
  need(ordinaryBound === ordinary + COMPLETION && extendedBound === extended + COMPLETION &&
    extended - EXTENDED >= ordinary - LEASE && extended - EXTENDED < ordinary &&
    extended > ordinaryBound && running > ordinaryBound && running < extended &&
    halt >= extended && halt <= extendedBound && stopped >= halt && stopped <= extendedBound);
  return {
    generation,
    times: decimal({
      boot: marker, first_due: first, ordinary_due: ordinary, ordinary_complete_by: ordinaryBound,
      extended_due: extended, extended_complete_by: extendedBound, running, halt_record: halt, stopped,
    }),
  };
}

// This test uses one worker thread and a session socket. The line emitted
// before cleanup counts only together with the final passing summary.
function session(test, { libtest, observations }) {
  need(Array.isArray(libtest) && libtest.length === 2 && libtest[0] === `test ${test} ... ok` &&
    typeof libtest[1] === 'string' && /^test result: ok\. 1 passed; 0 failed; 0 ignored;/.test(libtest[1]));
  need(Array.isArray(observations) && observations.length === 1 && typeof observations[0] === 'string');
  const row = formats.session.exec(observations[0]);
  need(row);
  const values = row.slice(1).map(BigInt);
  need(values.every(value => value <= U64));
  const [sent, ordinary, ordinaryBound, request, extended, extendedBound, running, by, stopped] = values;
  // live::spawn_run rounds down to 25 ms and allows 500 ms at 1,001,000
  // ppm for initiation, then 8 s for completion. The session may take one
  // more driver call (6 s) to observe the stop.
  const quantum = 25_000_000n;
  const due = t => t - t % quantum;
  const completion = 8_500_500_000n;
  need(sent > 0n && ordinary === due(sent + LEASE - 250_000_000n) && ordinaryBound === ordinary + completion);
  need(request >= sent && request < ordinary && extended === due(request + EXTENDED) &&
    extendedBound === extended + completion);
  need(running > ordinaryBound && running < extended);
  need(by >= extended && by <= extendedBound && stopped >= extended && stopped <= extendedBound + 6n * SECOND);
  return {
    confirmations: 1, shutdown_refusal: 'no_qualified_timing',
    maintenance_boot_clock_ns: decimal({
      ordinary_sent: sent, ordinary_due: ordinary, ordinary_complete_by: ordinaryBound,
      maintenance_sent: request, extended_due: extended, extended_complete_by: extendedBound,
      running, last_execution_by: by, stopped,
    }),
  };
}

// Check one guest reply for `name` and return the fields it adds to the
// receipt. The caller has already matched the build, media and binaries.
export function maintenanceEvidence(name, reply) {
  const { test } = maintenanceCase(name);
  if (reply === null || typeof reply !== 'object' || reply.case !== name || reply.result !== `${test} passed` ||
      ![reply.helper_sha256, reply.supervisor_sha256].every(s => typeof s === 'string' && /^[a-f0-9]{64}$/.test(s))) {
    throw new Error('Guest did not confirm the requested maintenance-probe.');
  }
  if (name === 'session') return session(test, reply);
  libtestPassed(test, reply.libtest);
  const { generation, times } = (name === 'pre-ack' ? preAck : extension)(reply.observations);
  return { generation, maintenance_boot_clock_ns: times };
}

// The receipt leads with its own kind and case and keeps its times under a
// key the renewal-probe readers do not know.
export function maintenanceReceipt(name, base, evidence) {
  return {
    kind: maintenanceKind, schema: 1, case: name, ...base, ...evidence,
    scope: (name === 'session'
      ? 'ignored KVM session socket fixture with a test clock bound and store solicitation, '
      : 'ignored KVM fixture with a test clock bound and direct binding calls, ') +
      'no planned shutdown, qualified maintenance timing or permission to run with maintenance open',
  };
}
