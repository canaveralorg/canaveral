// Offline tests for the lab maintenance probe checks. None starts Lima, a
// guest, a VM or a process. Every time below is a test input, not a
// measurement.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  libtestPassed, maintenanceCase, maintenanceCases, maintenanceEvidence, maintenanceKind, maintenanceReceipt,
} from './maintenance-probe.mjs';
import { parseRun, runKind } from './loss-stop.mjs';

export const maintenanceGeneration = '3c0f7d1e-5b2a-4e8f-9a61-0d2c4b6e8f10';
const g = maintenanceGeneration;
const boot = `QEMU run ${g} boot marker observed at boot-clock 10000001000000000 ns (first due 10000090000000000 ns)`;
// Renewal sent 12 s + 1 ns after the first grant, the maintenance request
// half a second later.
export const maintenanceObservations = {
  session: ['live session QEMU confirmations 1 gate no_qualified_timing ordinary sent 10000000000000001 due 10000089750000000 complete_by 10000098250500000 maintenance sent 10000005000000002 due 10000124000000000 complete_by 10000132500500000 running 10000098250500001 last_execution_by 10000124010000000 stopped 10000124020000000'],
  'pre-ack': [
    boot,
    `run ${g} prepared maintenance due 10000611500000001 ns without activation; armed due stays 10000102000000001 ns`,
    `QEMU run ${g} reported Running at boot-clock 10000090000000001 ns (first due 10000090000000000 ns, renewed due 10000102000000001 ns)`,
    `QEMU run ${g} halt record observed at boot-clock 10000102000000001 ns (renewed completion bound 10000104200000001 ns); Stopped observed at 10000102000000003 ns`,
  ],
  extension: [
    boot,
    `run ${g} installed maintenance due 10000131500000001 ns (completion bound 10000133700000001 ns) past the ordinary due 10000102000000001 ns (completion bound 10000104200000001 ns)`,
    `QEMU run ${g} reported Running at boot-clock 10000104200000002 ns past the ordinary completion bound 10000104200000001 ns (ordinary due 10000102000000001 ns, extended due 10000131500000001 ns)`,
    `QEMU run ${g} halt record observed at boot-clock 10000131500000001 ns (extended due 10000131500000001 ns, extended completion bound 10000133700000001 ns); Stopped observed at 10000131500000003 ns`,
  ],
};

const summary = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 190.02s';
// Control's start line, the supervisor's, the relay's closed by the
// supervisor's ok, its summary, Control's ok and summary.
export const maintenanceLibtest = name => {
  const start = `test ${maintenanceCases[name].test} ... `;
  if (name === 'session') return [start + 'ok', summary];
  return [start, start, start + 'ok', summary, 'ok', summary];
};

const hash = c => c.repeat(64);
const reply = (name, patch = {}) => ({
  case: name, result: maintenanceCases[name].test + ' passed', libtest: maintenanceLibtest(name),
  observations: maintenanceObservations[name], helper_sha256: hash('c'), supervisor_sha256: hash('d'), ...patch,
});
const swap = (name, i, from, to) => maintenanceObservations[name].map((line, j) => {
  if (i !== j) return line;
  assert.ok(line.includes(from), `${from} in observation ${i}`);
  return line.replace(from, to);
});
// Replace a time wherever it appears, keeping the lines consistent.
const swapAll = (name, pairs) => maintenanceObservations[name].map(line =>
  pairs.reduce((text, [from, to]) => text.replaceAll(from, to), line));
const refused = /Invalid maintenance KVM observations/;

test('phase1 maintenance probe accepts only its fixed ignored tests', () => {
  assert.deepEqual(Object.keys(maintenanceCases), ['pre-ack', 'extension', 'session']);
  assert.equal(maintenanceCase('pre-ack').test, 'node_enrolment::control::renewal_tests::vm_placement_tests::process::' +
    'pre_ack::real_kvm_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement');
  assert.equal(maintenanceCase('extension').test, 'node_enrolment::control::renewal_tests::vm_placement_tests::process::' +
    'extension::real_kvm_outlives_the_ordinary_deadline_on_an_installed_extension_without_control');
  assert.equal(maintenanceCase('session').test, 'node_enrolment::supervisor::sessions::live::tests::maintenance::socket::kvm::a_native_session_installs_a_store_activation_and_outlives_its_ordinary_lease_without_control');
  for (const name of ['renewal', 'pre_ack', 'Extension', '__proto__', 'toString', '', undefined, '--ignored']) {
    assert.throws(() => maintenanceCase(name), /Invalid maintenance probe case/);
  }
  assert.ok(Object.isFrozen(maintenanceCases) && Object.isFrozen(maintenanceCases['pre-ack']));
});

test('phase1 maintenance probe pre-ack receipt keeps the ordinary deadline and never arms the prepared one', () => {
  const evidence = maintenanceEvidence('pre-ack', reply('pre-ack'));
  assert.deepEqual(evidence, {
    generation: g,
    maintenance_boot_clock_ns: {
      boot: '10000001000000000', first_due: '10000090000000000', renewed_due: '10000102000000001',
      prepared_due: '10000611500000001', running: '10000090000000001', halt_record: '10000102000000001',
      renewed_complete_by: '10000104200000001', stopped: '10000102000000003',
    },
  });
  for (const observations of [
    swap('pre-ack', 3, g, g.replace('3c0f', '3c0e')),
    swap('pre-ack', 0, g, '00000000-0000-0000-0000-000000000000'),
    // Halt before the renewed due time or after its completion bound.
    swap('pre-ack', 3, 'boot-clock 10000102000000001', 'boot-clock 10000102000000000'),
    swap('pre-ack', 3, 'Stopped observed at 10000102000000003', 'Stopped observed at 10000104200000002'),
    swap('pre-ack', 3, 'bound 10000104200000001', 'bound 10000104200000002'),
    // Running only after the first due time and before the renewed one.
    swap('pre-ack', 2, 'boot-clock 10000090000000001', 'boot-clock 10000090000000000'),
    swap('pre-ack', 2, 'first due 10000090000000000', 'first due 10000090000000001'),
    swap('pre-ack', 2, 'renewed due 10000102000000001', 'renewed due 10000102000000002'),
    // The prepared deadline: a request before the renewal or after Running.
    swap('pre-ack', 1, 'due 10000611500000001', 'due 10000611000000000'),
    swap('pre-ack', 1, 'due 10000611500000001', 'due 10000689000000001'),
    // A repeated renewed due time, a renewal earlier than 12 s, the marker
    // late, a leading zero.
    swap('pre-ack', 1, 'stays 10000102000000001', 'stays 10000102000000000'),
    swapAll('pre-ack', [['10000102000000001', '10000101999999999'], ['10000104200000001', '10000104199999999']]),
    swap('pre-ack', 0, 'boot-clock 10000001000000000', 'boot-clock 10000030000000000'),
    swap('pre-ack', 0, 'boot-clock 10000001000000000', 'boot-clock 010000001000000000'),
    maintenanceObservations.extension,
    maintenanceObservations['pre-ack'].slice(1),
    [...maintenanceObservations['pre-ack'], maintenanceObservations['pre-ack'][3]],
    [maintenanceObservations['pre-ack'][1], maintenanceObservations['pre-ack'][0],
      ...maintenanceObservations['pre-ack'].slice(2)],
  ]) {
    assert.throws(() => maintenanceEvidence('pre-ack', reply('pre-ack', { observations })), refused);
  }
});

test('phase1 maintenance probe extension receipt runs past the ordinary bound to the installed deadline', () => {
  const evidence = maintenanceEvidence('extension', reply('extension'));
  assert.deepEqual(evidence, {
    generation: g,
    maintenance_boot_clock_ns: {
      boot: '10000001000000000', first_due: '10000090000000000', ordinary_due: '10000102000000001',
      ordinary_complete_by: '10000104200000001', extended_due: '10000131500000001',
      extended_complete_by: '10000133700000001', running: '10000104200000002', halt_record: '10000131500000001',
      stopped: '10000131500000003',
    },
  });
  for (const observations of [
    swap('extension', 2, g, g.replace('8f10', '8f11')),
    // Running at the ordinary completion bound, or at the extended due time.
    swap('extension', 2, 'boot-clock 10000104200000002', 'boot-clock 10000104200000001'),
    swap('extension', 2, 'boot-clock 10000104200000002', 'boot-clock 10000131500000001'),
    // Halt before the extended due time or after its completion bound.
    swap('extension', 3, 'boot-clock 10000131500000001', 'boot-clock 10000131500000000'),
    swap('extension', 3, 'Stopped observed at 10000131500000003', 'Stopped observed at 10000133700000002'),
    // Repeated times must match the installed line.
    swap('extension', 2, 'bound 10000104200000001', 'bound 10000104200000003'),
    swap('extension', 2, 'extended due 10000131500000001', 'extended due 10000131500000002'),
    swap('extension', 3, 'extended due 10000131500000001', 'extended due 10000131500000002'),
    swap('extension', 3, 'completion bound 10000133700000001', 'completion bound 10000133700000002'),
    // Completion bounds are 2.2 s; the request falls between renewal and due.
    swap('extension', 1, '(completion bound 10000133700000001', '(completion bound 10000133700000002'),
    swap('extension', 1, '(completion bound 10000104200000001', '(completion bound 10000104200000002'),
    swap('extension', 1, 'due 10000131500000001', 'due 10000131000000000'),
    swap('extension', 1, 'ordinary due 10000102000000001', 'ordinary due 10000101000000001'),
    swapAll('extension', [['10000131500000001', '10000130900000001'], ['10000133700000001', '10000133100000001']]),
    swapAll('extension', [['10000131500000001', '10000221000000001'], ['10000133700000001', '10000223200000001'],
      ['10000131500000003', '10000221000000003']]),
    maintenanceObservations['pre-ack'],
    maintenanceObservations.extension.slice(0, 3),
  ]) {
    assert.throws(() => maintenanceEvidence('extension', reply('extension', { observations })), refused);
  }
});

test('phase1 maintenance probe checks both rounded session deadlines and the shutdown refusal', () => {
  const valid = reply('session');
  const result = maintenanceEvidence('session', valid);
  assert.equal(result.confirmations, 1);
  assert.equal(result.shutdown_refusal, 'no_qualified_timing');
  assert.equal(result.maintenance_boot_clock_ns.ordinary_sent, '10000000000000001');
  assert.equal(result.maintenance_boot_clock_ns.extended_due, '10000124000000000');
  const check = patch => maintenanceEvidence('session', reply('session', patch));
  for (const libtest of [[], maintenanceLibtest('extension'), valid.libtest.slice(0, 1),
    [...valid.libtest, summary], [valid.libtest[0], summary.replace('1 passed', '0 passed')]]) {
    assert.throws(() => check({ libtest }), refused);
  }
  for (const observations of [
    [], [...valid.observations, ...valid.observations], maintenanceObservations.extension,
    swap('session', 0, 'confirmations 1', 'confirmations 0'),
    swap('session', 0, 'no_qualified_timing', 'accepted'),
    swap('session', 0, '10000000000000001', '18446744073709551616'),
    swap('session', 0, '10000089750000000', '10000089750000001'),
    swap('session', 0, '10000098250500000', '10000098250499999'),
    swap('session', 0, '10000005000000002', '9999999999999999'),
    swap('session', 0, '10000124000000000', '10000123999999999'),
    swap('session', 0, '10000132500500000', '10000132500500001'),
    swap('session', 0, '10000098250500001', '10000098250500000'),
    swap('session', 0, '10000098250500001', '10000124000000000'),
    swap('session', 0, '10000124010000000', '10000123999999999'),
    swap('session', 0, '10000124010000000', '10000132500500001'),
    swap('session', 0, '10000124020000000', '10000123999999999'),
    swap('session', 0, '10000124020000000', '10000138500500001'),
  ]) assert.throws(() => check({ observations }), refused);
  check({ observations: swap('session', 0, '10000124020000000', '10000138500500000') });
});

test('phase1 maintenance probe requires a passing supervisor child and Control in one output', () => {
  for (const name of ['pre-ack', 'extension']) {
    const start = `test ${maintenanceCases[name].test} ... `;
    libtestPassed(maintenanceCases[name].test, maintenanceLibtest(name));
    // The supervisor's and relay's start lines can share a line.
    libtestPassed(maintenanceCases[name].test, [start, start + start + 'ok', summary, 'ok', summary]);
    const other = maintenanceCases[name === 'pre-ack' ? 'extension' : 'pre-ack'].test;
    for (const lines of [
      maintenanceLibtest(name === 'pre-ack' ? 'extension' : 'pre-ack'),
      [start, start + 'ok', summary, 'ok', summary],
      [start, start, start, start + 'ok', summary, 'ok', summary],
      [start, start, start, summary, 'ok', summary],
      [start + start, start + 'ok', summary, 'ok', summary],
      [start, start, start + 'ok', summary, 'ok'],
      [start, start, start + 'ok', summary, 'ok', summary, summary],
      [start, start, start + 'ok', 'ok', summary, summary],
      [start, start, start + 'ok', summary, summary, 'ok'],
      [start, start, start + 'ok', summary, 'ok', 'ok', summary],
      [start, start, start + 'ok', summary.replace('1 passed', '0 passed'), 'ok', summary],
      [start, start, start + 'ok', 'test result: FAILED. 0 passed; 1 failed; 0 ignored;', 'ok', summary],
      [start, start + 'ok', start, summary, 'ok', summary],
      [start, start, start + 'FAILED', summary, 'ok', summary],
      [start, start, `test ${other} ... ok`, summary, 'ok', summary],
      [start, start, start + 'ok', summary, 'ok', summary, 'x'],
      Array(9).fill('ok'),
      'test',
    ]) {
      assert.throws(() => libtestPassed(maintenanceCases[name].test, lines), /passing supervisor child and Control/);
    }
    assert.throws(() => maintenanceEvidence(name, reply(name, { libtest: [start, summary, 'ok', summary] })),
      /passing supervisor child and Control/);
  }
});

test('phase1 maintenance probe refuses a reply for another case, test or binary pin', () => {
  for (const [name, patch] of [
    ['pre-ack', { case: 'extension' }],
    ['pre-ack', { result: maintenanceCases.extension.test + ' passed' }],
    ['extension', { result: 'node_enrolment::control::renewal_tests::vm_placement_tests::process::' +
      'separate_supervisor_confirms_real_kvm_watchdog_halt passed' }],
    ['extension', { helper_sha256: 'C'.repeat(64) }],
    ['extension', { supervisor_sha256: undefined }],
  ]) {
    assert.throws(() => maintenanceEvidence(name, reply(name, patch)), /did not confirm the requested maintenance-probe/);
  }
  assert.throws(() => maintenanceEvidence('renewal', reply('pre-ack')), /Invalid maintenance probe case/);
  assert.throws(() => maintenanceEvidence('pre-ack', null), /did not confirm/);
});

test('phase1 maintenance probe receipts are never read as renewal probe measurements', () => {
  const deployment = {
    guest: 'cnv-lab-h1', build_sha256: hash('a'), commit: 'b'.repeat(40),
    installation_id: '30000000-0000-0000-0000-000000000001', node_id: '10000000-0000-0000-0000-000000000005',
    boot_id: '20000000-0000-0000-0000-000000000005',
  };
  const status = {
    service_state: 'active', boot_id: deployment.boot_id,
    identity: { installation_id: deployment.installation_id, node_id: deployment.node_id },
  };
  for (const name of Object.keys(maintenanceCases)) {
    const base = {
      guest: deployment.guest, run_id: '1'.repeat(32), build_sha256: deployment.build_sha256,
      kernel_sha256: hash('e'), initrd_sha256: hash('f'), base_sha256: hash('0'), marker: 'CANAVERAL_PHASE1_BOOT_' + hash('1'),
      commit: deployment.commit, helper_sha256: hash('c'), supervisor_sha256: hash('d'),
      result: maintenanceCases[name].test + ' passed',
    };
    const receipt = maintenanceReceipt(name, base, maintenanceEvidence(name, reply(name)));
    assert.deepEqual(Object.keys(receipt).slice(0, 3), ['kind', 'schema', 'case']);
    assert.equal(receipt.kind, maintenanceKind);
    assert.equal(receipt.case, name);
    assert.equal(receipt.generation, name === 'session' ? undefined : g);
    assert.ok(!Object.hasOwn(receipt, 'boot_clock_ns') && !Object.hasOwn(receipt, 'observations'));
    assert.match(receipt.scope, /no planned shutdown, qualified maintenance timing or permission/);
    // Neither as recorded nor with the renewal key and result swapped in.
    for (const probe of [receipt, { ...receipt, boot_clock_ns: receipt.maintenance_boot_clock_ns },
      { ...receipt, result: 'node_enrolment::control::renewal_tests::vm_placement_tests::process::' +
        'separate_supervisor_confirms_real_kvm_watchdog_halt passed' }]) {
      const record = { kind: runKind, schema: 1, index: 1, host: deployment.guest, before: status, probe, after: status };
      assert.throws(() => parseRun(Buffer.from(JSON.stringify(record)), deployment),
        /not a passing renewal-probe receipt/);
    }
  }
});
