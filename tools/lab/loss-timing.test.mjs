// Offline tests for the phase1 lab loss timing plan. None starts Lima or a
// guest. The bound values below are test inputs, not measurements.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  application, boundRules, buildLossTimingProfile, labHome, lossTimingDeployment, main, measurementKind,
  measurementSetReference, parseLossTimingProfile, parseMeasurement, planLossTiming, profileCoverage, proof6Candidate,
  spareOption, timingSummary,
} from './loss-timing.mjs';
import { digest } from './phase1-transfer.mjs';

const guestScript = fileURLToPath(new URL('./loss-timing-guest.sh', import.meta.url));
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const installation = '30000000-0000-0000-0000-000000000001';
const e1 = '40000000-0000-0000-0000-000000000001';
const e2 = '40000000-0000-0000-0000-000000000002';
const workload = '50000000-0000-0000-0000-000000000001';
const pin = 'a'.repeat(64);
const commit = 'b'.repeat(40);

function receipt({ voters = 4, ...options } = {}) {
  const names = [...Array.from({ length: voters }, (_, i) => `cvl-lab-c${i + 1}`), 'cvl-lab-h1', 'cvl-lab-h2'];
  const endpoints = [...Array.from({ length: voters }, (_, i) => i + 1), 5, 6];
  return {
    status: 'deployed', build_sha256: pin, commit, installation_id: installation, voters,
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: false, labLossTiming: true, ...options },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < voters ? 'control' : 'host', node_id: node(endpoints[i]), boot_id: boot(endpoints[i]),
      management_ipv4: `192.168.104.${endpoints[i] + 1}`, mesh: { endpoint: `198.18.124.${endpoints[i]}` },
    })),
  };
}

const bounds = {
  slowHostPpm: 999_000, fastControllerPpm: 1_001_000, stopHostNs: 2_000_000_000, lostHostNs: 100_000_000,
  initiationRealNs: 500_000_000, controllerErrorNs: 100_000_000,
};
const measured = {
  slowHostPpm: '999500', fastControllerPpm: '1000500', stopHostNs: '1500000000', lostHostNs: '50000000',
  initiationRealNs: '400000000', controllerErrorNs: '80000000', slowSurvivorPpm: '999500', fastObserverPpm: '1000500',
  survivorClockLossNs: '50000000', observerErrorNs: '80000000',
};
const mesh = { slowSurvivorPpm: 999_000, fastObserverPpm: 1_001_000, survivorClockLossNs: 60_000_000, observerErrorNs: 90_000_000 };

function measurement(bound, n, extra = {}) {
  return Buffer.from(JSON.stringify({
    kind: measurementKind, schema: 1, provenance: 'measured-lab', installation_id: installation, build_sha256: pin,
    commit, bound, subject: { node_id: node(n), boot_id: boot(n) }, conservative_value: measured[bound], samples: 40,
    method: 'Boot clock against Mac monotonic brackets.', ...extra,
  }));
}

// Every receipt a two-execution profile needs, optionally with mesh drain.
function measurements({ withMesh = false, skip = [] } = {}) {
  const list = [];
  for (const [bound, rule] of Object.entries(boundRules)) {
    if (rule.mesh && !withMesh) continue;
    const subjects = rule.subjects === 'host' ? [5, 6] : rule.subjects === 'voters' ? [1, 2, 3, 4] : [1, 2, 3, 4, 5, 6];
    for (const n of subjects) if (!skip.includes(`${bound} ${n}`)) list.push(measurement(bound, n));
  }
  return list;
}

const reference = list => measurementSetReference(list.map(bytes => ({ sha256: digest(bytes) })));
function profile({ list = measurements(), executions = { [e1]: bounds, [e2]: bounds }, ...fields } = {}) {
  return Buffer.from(JSON.stringify({ version: 2, provenance: 'measured-lab', evidence: `lab run 7 ${reference(list)}`,
    executions, ...fields }));
}

// A synthetic, healthy deployment: e1 runs on h1 and e2 on h2.
function io(scenario = {}) {
  const calls = [];
  return {
    calls,
    async deploy(slot, operation) {
      calls.push(['deploy', slot.guest, operation]);
      assert.equal(operation, 'status');
      return {
        boot_id: scenario.rebooted === slot.guest ? boot(9) : slot.boot_id, service_state: 'active',
        ...(slot.role === 'control' && {
          raftLeader: { status: 'known', nodeId: node(scenario.split === slot.guest ? 2 : 1), term: 4 },
          bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: false, labLossTiming: true },
          lossTiming: scenario.committed && Object.hasOwn(scenario.committed, slot.guest)
            ? scenario.committed[slot.guest] : { status: 'absent' },
        }),
      };
    },
    async observe(slot) {
      calls.push(['observe', slot.guest]);
      const host = slot.role === 'host';
      return {
        guest: slot.guest, role: host ? 'host' : 'voter', boot_id: slot.boot_id,
        identity: { installation_id: installation, node_id: slot.node_id },
        unit: { active: 'active', managed_fragment: true, drop_ins: scenario.dropIn === slot.guest, managed_executable: true,
          profile_configured: { process_environment: false, manager_environment: false, config_field: false } },
        renewals: host ? null : [
          { execution: e1, node: node(5), host_boot: boot(5), workload, grants: 12 },
          { execution: e2, node: node(6), host_boot: boot(6), workload, grants: 3 },
          // A grant to a host boot from before the deployment is not actual.
          { execution: '40000000-0000-0000-0000-000000000009', node: node(5), host_boot: boot(8), workload, grants: 1 },
          ...(scenario.extra ? [{ execution: scenario.extra, node: node(6), host_boot: boot(6), workload, grants: 1 }] : []),
        ],
        conditions: host ? null : scenario.logged && slot.guest === 'cvl-lab-c1'
          ? [{ condition: scenario.loggedCondition ?? 'loss_timing_profile_conflict', version: scenario.logged,
            digest: scenario.loggedDigest ?? null, count: 1 }] : [],
        executions: !host ? null : slot.guest === 'cvl-lab-h1'
          ? [{ execution: e1, deadline: true, stopped: false }, { execution: '40000000-0000-0000-0000-000000000009', deadline: true, stopped: !scenario.orphan }]
          : [{ execution: e2, deadline: true, stopped: scenario.e2Stopped ?? false },
            ...(scenario.extra ? [{ execution: scenario.extra, deadline: true, stopped: false }] : [])],
      };
    },
  };
}

const plan = (input, scenario) => planLossTiming({
  receipt: receipt(), profileBytes: profile(), version: 2, measurementBytes: measurements(), ...input,
}, io(scenario));

test('phase1 loss timing deployment requires lab loss timing, renewal and the managed slots', () => {
  const deployment = lossTimingDeployment(receipt());
  assert.deepEqual(deployment.controls.map(slot => slot.guest), ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.deepEqual(deployment.hosts.map(slot => slot.node_id), [node(5), node(6)]);
  assert.equal(lossTimingDeployment(receipt({ voters: 2 })).guests.length, 4);
  assert.throws(() => lossTimingDeployment(receipt({ labLossTiming: false })), /--lab-loss-timing/);
  assert.throws(() => lossTimingDeployment(receipt({ labLossTiming: undefined })), /--lab-loss-timing/);
  assert.throws(() => lossTimingDeployment(receipt({ ordinaryRenewal: false })), /ordinary renewal/);
  const shifted = receipt();
  shifted.guests[4].guest = 'cvl-lab-h2';
  assert.throws(() => lossTimingDeployment(shifted), /managed phase1 slots/);
  const endpoint = receipt();
  endpoint.guests[1].mesh.endpoint = '198.18.124.3';
  assert.throws(() => lossTimingDeployment(endpoint), /managed phase1 slots/);
  assert.throws(() => lossTimingDeployment({ ...receipt(), voters: 5 }), /deployment receipt/);
  assert.throws(() => lossTimingDeployment({ ...receipt(), status: 'reset' }), /deployment receipt/);
});

test('phase1 loss timing profile refuses missing bounds, native or unqualified provenance and the wrong version', () => {
  assert.equal(parseLossTimingProfile(profile(), 2).version, 2);
  assert.equal(parseLossTimingProfile(profile({ meshDrain: mesh }), 2).meshDrain.fastObserverPpm, 1_001_000);
  const { lostHostNs, ...partial } = bounds;
  void lostHostNs;
  const cases = [
    [profile(), 3, /not the expected 3/],
    [profile({ provenance: 'measured-native' }), 2, /cannot claim measured-native/],
    [profile({ provenance: 'unqualified' }), 2, /only measured-lab/],
    [profile({ provenance: 'fixture' }), 2, /only measured-lab/],
    [profile({ executions: { [e1]: partial } }), 2, /must give exactly/],
    [profile({ executions: { [e1]: { ...bounds, extra: 1 } } }), 2, /must give exactly/],
    [profile({ executions: { [e1]: { ...bounds, stopHostNs: 0 } } }), 2, /stopHostNs must be positive/],
    [profile({ executions: { [e1]: { ...bounds, slowHostPpm: 1_000_001 } } }), 2, /slowHostPpm/],
    [profile({ executions: { [e1]: { ...bounds, fastControllerPpm: 999_999 } } }), 2, /fastControllerPpm/],
    [profile({ executions: { [e1]: { ...bounds, lostHostNs: 2 ** 60 } } }), 2, /below 2\^53/],
    [profile({ executions: { [e1]: { ...bounds, lostHostNs: '5' } } }), 2, /below 2\^53/],
    [profile({ executions: { "4000000A-0000-0000-0000-00000000000B": bounds } }), 2, /lowercase, non-nil/],
    [profile({ executions: { '00000000-0000-0000-0000-000000000000': bounds } }), 2, /lowercase, non-nil/],
    [profile({ executions: {} }), 2, /at least one execution/],
    [profile({ evidence: ' ' }), 2, /evidence/],
    [profile({ evidence: 'run\n7' }), 2, /evidence/],
    [profile({ meshDrain: { ...mesh, observerErrorNs: 0 } }), 2, /meshDrain bound/],
    [profile({ meshDrain: { slowSurvivorPpm: 1 } }), 2, /meshDrain must give exactly/],
    [profile({ unknown: true }), 2, /nothing else/],
    [Buffer.from('{'), 2, /not JSON/],
  ];
  for (const [bytes, version, message] of cases) assert.throws(() => parseLossTimingProfile(bytes, version), message);
});

test('phase1 loss timing measurements refuse fixtures, other builds and ineligible subjects', () => {
  const deployment = lossTimingDeployment(receipt());
  const parsed = parseMeasurement(measurement('stopHostNs', 5), deployment);
  assert.deepEqual([parsed.bound, parsed.guest, parsed.value], ['stopHostNs', 'cvl-lab-h1', '1500000000']);
  const cases = [
    [measurement('stopHostNs', 5, { fixture: true }), /fixture data/],
    [measurement('stopHostNs', 5, { test_data: {} }), /fixture data/],
    [measurement('stopHostNs', 5, { provenance: 'measured-native' }), /not measured-lab/],
    [measurement('stopHostNs', 5, { build_sha256: 'c'.repeat(64) }), /another installation or build/],
    [measurement('stopHostNs', 5, { installation_id: node(9) }), /another installation or build/],
    [measurement('stopHostNs', 5, { subject: { node_id: node(5), boot_id: boot(8) } }), /outside this deployment/],
    [measurement('stopHostNs', 1), /must be measured on a host/],
    [measurement('fastControllerPpm', 5), /must be measured on a voter/],
    [measurement('stopHostNs', 5, { conservative_value: 15 }), /decimal string/],
    [measurement('stopHostNs', 5, { samples: 0 }), /samples/],
    [measurement('stopHostNs', 5, { bound: 'guessNs' }), /unknown bound/],
    [measurement('stopHostNs', 5, { extra: 1 }), /unexpected fields/],
    [measurement('stopHostNs', 5, { kind: 'proof4' }), /schema 1 receipt/],
  ];
  for (const [bytes, message] of cases) assert.throws(() => parseMeasurement(bytes, deployment), message);
  assert.ok(parseMeasurement(measurement('survivorClockLossNs', 6), deployment));
});

test('phase1 loss timing plan qualifies only actual executions with every bound measured and applies nothing', async () => {
  const scenario = io();
  const list = measurements({ withMesh: true });
  const result = await planLossTiming({ receipt: receipt(), version: 2, measurementBytes: list,
    profileBytes: profile({ list, meshDrain: mesh }) }, scenario);
  assert.equal(result.status, 'qualified', JSON.stringify(result.missing));
  assert.equal(result.applied, false);
  assert.deepEqual(result.missing, []);
  assert.deepEqual(result.unused_measurements, []);
  assert.equal(result.measurement_set, reference(list));
  assert.deepEqual(result.profile.executions, [
    { execution: e1, host: 'cvl-lab-h1', workload, live: true },
    { execution: e2, host: 'cvl-lab-h2', workload, live: true },
  ]);
  assert.equal(result.application.status, 'not-performed');
  assert.equal(result.application.reason, application.reason);
  assert.deepEqual(result.application.order, ['cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4', 'cvl-lab-c1']);
  assert.match(result.application.quorum, /^kept/);
  assert.equal(result.commitment.status, 'unverified');
  assert.equal(result.logged_profile_version, null);
  // Only read-only status and observation calls reach the guests.
  assert.deepEqual([...new Set(scenario.calls.map(call => call.at(-1) === 'status' ? 'status' : call[0]))], ['status', 'observe']);
  assert.equal(scenario.calls.length, 12);

  const two = await planLossTiming({ receipt: receipt({ voters: 2 }), version: 2, profileBytes: profile({ list: measurements().filter(bytes =>
    ![3, 4].includes(Number(JSON.parse(bytes).subject.node_id.at(-1)))) }),
  measurementBytes: measurements().filter(bytes => ![3, 4].includes(Number(JSON.parse(bytes).subject.node_id.at(-1)))) }, io());
  assert.equal(two.status, 'qualified', JSON.stringify(two.missing));
  assert.match(two.application.quorum, /^lost/);
});

test('phase1 loss timing plan reports missing measurements and uncovered live executions', async () => {
  const none = await plan({ measurementBytes: [] });
  assert.equal(none.status, 'missing_evidence');
  assert.equal(none.missing.length, 2 * (4 + 2 * 4));
  assert.ok(none.missing.includes(`stopHostNs for cvl-lab-h1 (execution ${e1}).`));
  assert.ok(none.missing.includes(`fastControllerPpm for cvl-lab-c3 (execution ${e2}).`));

  const list = measurements({ skip: ['lostHostNs 6'] });
  const partial = await plan({ measurementBytes: list, profileBytes: profile({ list }) });
  assert.deepEqual(partial.missing, [`lostHostNs for cvl-lab-h2 (execution ${e2}).`]);

  const third = '40000000-0000-0000-0000-000000000003';
  const uncovered = await plan({}, { extra: third });
  assert.equal(uncovered.status, 'missing_evidence');
  assert.match(uncovered.missing[0], new RegExp(`live execution ${third} on cvl-lab-h2.*loss_timing_profile_incomplete`));

  const orphan = await plan({}, { orphan: true });
  assert.deepEqual(orphan.missing, ['A granted renewal on a voter for live execution 40000000-0000-0000-0000-000000000009 ' +
    'on cvl-lab-h1; without one its identity and coverage are unconfirmed.']);

  const meshList = measurements({ withMesh: true, skip: ['survivorClockLossNs 4'] });
  const meshMissing = await plan({ measurementBytes: meshList, profileBytes: profile({ list: meshList, meshDrain: mesh }) });
  assert.deepEqual(meshMissing.missing, ['survivorClockLossNs for cvl-lab-c4 (meshDrain).']);

  const host1 = measurements().filter(bytes => JSON.parse(bytes).subject.node_id !== node(6));
  const stopped = await plan({ measurementBytes: host1, profileBytes: profile({ list: host1, executions: { [e1]: bounds } }) },
    { e2Stopped: true });
  assert.equal(stopped.status, 'qualified', 'a stopped execution needs no bounds');
  assert.equal(stopped.unused_measurements.length, 0);
});

test('phase1 loss timing plan refuses unknown executions, tighter bounds, stale versions and changed guests', async () => {
  const unknown = '40000000-0000-0000-0000-000000000009';
  await assert.rejects(plan({ profileBytes: profile({ executions: { [e1]: bounds, [unknown]: bounds } }) }),
    /not an execution of this deployment/);
  await assert.rejects(plan({ profileBytes: profile({ executions: { [e1]: { ...bounds, stopHostNs: 1_000_000_000 } } }) }),
    /stopHostNs 1000000000 is tighter than the 1500000000 measured on cvl-lab-h1/);
  await assert.rejects(plan({ profileBytes: profile({ executions: { [e1]: { ...bounds, slowHostPpm: 999_900 } } }) }),
    /slowHostPpm 999900 is tighter/);
  await assert.rejects(plan({ profileBytes: profile({ executions: { [e1]: { ...bounds, fastControllerPpm: 1_000_000 } } }) }),
    /fastControllerPpm 1000000 is tighter than the 1000500 measured on cvl-lab-c1/);
  await assert.rejects(plan({ profileBytes: profile({ evidence: 'lab run 7' }) }), /evidence must contain lab-measurements:sha256:/);
  await assert.rejects(plan({ measurementBytes: [...measurements(), measurements()[0]] }), /given twice/);
  const duplicate = measurement('stopHostNs', 5, { samples: 41 });
  await assert.rejects(plan({ measurementBytes: [...measurements(), duplicate] }), /Two measurements of stopHostNs/);
  await assert.rejects(plan({}, { logged: 2 }), /only newer versions; voters have logged version 2/);
  assert.equal((await plan({}, { logged: 1 })).logged_profile_version, 1);
  // Only an apply retry may accept a committed line for exactly this version and digest.
  const own = `sha256:${timingSummary(parseLossTimingProfile(profile())).sha256}`;
  const committed = { logged: 2, loggedCondition: 'loss_timing_profile_committed', loggedDigest: own };
  await assert.rejects(plan({}, committed), /only newer versions/);
  const retry = await planLossTiming({ receipt: receipt(), profileBytes: profile(), version: 2,
    measurementBytes: measurements() }, io(committed), { allowCommitted: true });
  assert.equal(retry.status, 'qualified');
  await assert.rejects(planLossTiming({ receipt: receipt(), profileBytes: profile(), version: 2,
    measurementBytes: measurements() }, io({ ...committed, loggedDigest: `sha256:${pin}` }), { allowCommitted: true }),
  /only newer versions/);
  await assert.rejects(plan({}, { rebooted: 'cvl-lab-h2' }), /cvl-lab-h2: the guest boot or daemon changed/);
  await assert.rejects(plan({}, { split: 'cvl-lab-c3' }), /agree on one known leader/);
  await assert.rejects(plan({}, { dropIn: 'cvl-lab-c2' }), /not the managed unit/);
  await assert.rejects(plan({ receipt: receipt({ labLossTiming: false }) }), /--lab-loss-timing/);
});

test('phase1 loss timing plan takes committed versions from every voter and never from another installation', async () => {
  const applied = (version, sha256 = 'c'.repeat(64)) =>
    ({ status: 'applied', version: String(version), provenance: 'measured-lab', sha256, meshDrain: false });
  const all = value => Object.fromEntries([1, 2, 3, 4].map(n => [`cvl-lab-c${n}`, value]));
  const first = () => plan({ version: 1, profileBytes: profile({ version: 1 }) });

  // A new installation on the same boots: no voter holds a profile, so version 1 is current again.
  const fresh = await first();
  assert.equal(fresh.status, 'qualified', JSON.stringify(fresh.missing));
  assert.deepEqual(fresh.committed_profiles, all({ status: 'absent' }));
  const lagging = await plan({}, { committed: { 'cvl-lab-c2': applied(1) } });
  assert.equal(lagging.status, 'qualified');
  assert.deepEqual(lagging.committed_profiles['cvl-lab-c2'], applied(1));

  const own = applied(2, timingSummary(parseLossTimingProfile(profile())).sha256);
  const refusals = [
    [all(applied(3)), /cvl-lab-c1: a newer profile version is committed \(3\)/],
    [{ 'cvl-lab-c4': applied(3) }, /cvl-lab-c4: a newer profile version/],
    [{ 'cvl-lab-c3': applied(2) }, /cvl-lab-c3: a different profile with version 2/],
    [{ 'cvl-lab-c3': own }, /version 2 is already committed; the leader commits only newer versions/],
    [{ 'cvl-lab-c1': applied(1), 'cvl-lab-c2': applied(1, 'd'.repeat(64)) }, /different committed profiles with version 1/],
    [{ 'cvl-lab-c2': undefined }, /cvl-lab-c2: status --local does not report lossTiming/],
    [{ 'cvl-lab-c2': { status: 'applied', version: '1' } }, /cvl-lab-c2: status --local reports an invalid lossTiming/],
  ];
  for (const [committed, message] of refusals) await assert.rejects(plan({}, { committed }), message);

  const retry = (committed) => planLossTiming({ receipt: receipt(), profileBytes: profile(), version: 2,
    measurementBytes: measurements() }, io({ committed }), { allowCommitted: true });
  assert.equal((await retry(all(own))).status, 'qualified');
  await assert.rejects(retry(all(applied(2))), /different profile with version 2/);
});

test('phase1 loss timing command validates its arguments and the lab home before any guest call', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-timing.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const files = { receipt: join(directory, 'receipt.json'), profile: join(directory, 'profile.json') };
  writeFileSync(files.receipt, JSON.stringify(receipt()));
  writeFileSync(files.profile, profile());
  const list = measurements();
  const paths = list.map((bytes, i) => { const path = join(directory, `m${i}.json`); writeFileSync(path, bytes); return path; });
  let output;
  const code = await main(['plan', files.receipt, files.profile, '2', ...paths], { io: io(), log: text => { output = text; } });
  assert.equal(code, 0);
  assert.equal(JSON.parse(output).status, 'qualified');
  assert.equal(await main(['plan', files.receipt, files.profile, '2'], { io: io(), log: () => {} }), 3);
  for (const args of [['apply', files.receipt, files.profile, '2'], ['plan', files.receipt, files.profile, '0'],
    ['plan', files.receipt, files.profile]]) {
    await assert.rejects(main(args, { io: io(), log: () => {} }), /usage/);
  }

  const home = join(directory, 'home');
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: 'relative' }), /absolute/);
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: home }), /Not a phase1 lab home/);
  mkdirSync(home, { mode: 0o700 });
  writeFileSync(join(home, '.canaveral-lab-home'), 'ubuntu\n');
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: home }), /Not a phase1 lab home/);
  writeFileSync(join(home, '.canaveral-lab-home'), 'phase1\n');
  assert.equal(labHome({ CANAVERAL_LAB_HOME: home }), home);
  // D125: a guest or pending create of the previous prefix belongs to the older checkout.
  mkdirSync(join(home, 'cvl-lab-c1'));
  assert.equal(labHome({ CANAVERAL_LAB_HOME: home }), home);
  mkdirSync(join(home, '.canaveral-lab-pending'), { mode: 0o700 });
  writeFileSync(join(home, '.canaveral-lab-pending', 'cnv-lab-h2'), 'token x\n', { mode: 0o600 });
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: home }),
    /previous cnv-lab- guest prefix: \.canaveral-lab-pending\/cnv-lab-h2\. Finish[\s\S]*separate empty CANAVERAL_LAB_HOME/);
  mkdirSync(join(home, 'cnv-lab-c1'));
  assert.throws(() => labHome({ CANAVERAL_LAB_HOME: home }), /cnv-lab-h2 cnv-lab-c1\. Finish/);
  rmSync(join(home, 'cnv-lab-c1'), { recursive: true });
  rmSync(join(home, '.canaveral-lab-pending'), { recursive: true });
  assert.equal(labHome({ CANAVERAL_LAB_HOME: home }), home);
  const env = { CANAVERAL_LAB_HOME: join(directory, 'missing'), LIMA_INSTANCE: 'x' };
  await assert.rejects(main(['plan', files.receipt, files.profile, '2'], { env, log: () => {} }), /Not a phase1 lab home/);
});

// Source the guest script with stubbed system tools. Bash functions shadow
// systemctl, journalctl, runuser, readlink and stat. The journal returns the
// STALE_ lines of an earlier installation unless a read excludes them.
function guest(t, body, { DAEMON_ENV, CONFIG, SLOT_BOOT, ...env } = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-timing-guest.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  mkdirSync(join(directory, 'proc/sys/kernel/random'), { recursive: true });
  mkdirSync(join(directory, 'proc/77'), { recursive: true });
  writeFileSync(join(directory, 'proc/sys/kernel/random/boot_id'), `${boot(SLOT_BOOT ?? 1)}\n`);
  writeFileSync(join(directory, 'proc/77/environ'), DAEMON_ENV ?? 'PATH=/usr/bin\0HOME=/var/lib/canaveral-core\0');
  writeFileSync(join(directory, 'marker'), '');
  writeFileSync(join(directory, 'owner'), JSON.stringify({ build_sha256: pin, guest: 'cvl-lab-c1', address: '192.168.104.2' }));
  writeFileSync(join(directory, 'config.json'), CONFIG ?? '{"control":true}');
  writeFileSync(join(directory, 'identity.json'), JSON.stringify({ installationId: installation, nodeId: node(1), epoch: 1 }));
  const result = spawnSync('bash', ['-c', `
    source "$1"
    dir=$2
    proc=$dir/proc marker=$dir/marker owner=$dir/owner config=$dir/config.json state=$dir
    log() { printf '%s\\n' "$*" >> "$dir/log"; }
    runuser() { shift 3; "$@"; }
    invocation=\${INVOCATION-${'a'.repeat(32)}}
    stat() { [[ $* == "-c %W -- $state" ]] || return 9; printf '%s\\n' "\${BORN-1800000000}"; }
    readlink() { echo /usr/lib/canaveral-core/canaverald; }
    systemctl() {
      log "systemctl $*"
      case "$1" in
        show) if [[ $* == *--value* ]]; then echo "$invocation"; return; fi
          printf 'ActiveState=active\\nFragmentPath=/etc/systemd/system/canaveral-core.service\\nDropInPaths=%s\\nMainPID=77\\n' "\${DROP_IN:-}" ;;
        show-environment) printf 'LANG=C.UTF-8\\n%s' "\${MANAGER_ENV:-}" ;;
        *) return 9 ;;
      esac
    }
    journalctl() {
      log "journalctl $*"
      local since="--since=@\${BORN-1800000000}" current="_SYSTEMD_INVOCATION_ID=$invocation"
      if [[ $* == *canaveral-supervisor.service* ]]; then
        [[ $* == *"$since"* ]] || printf '%s\\n' "$STALE_SUPERVISOR"
        printf '%s\\n' "$SUPERVISOR"
      elif [[ $* == *'-o json'* ]]; then
        [[ $* == *"$current"* ]] || printf '%s\\n' "$STALE_CONDITIONS"
        printf '%s\\n' "$CONDITIONS"
      else
        [[ $* == *"$since"* ]] || printf '%s\\n' "$STALE_RECEIPTS"
        printf '%s\\n' "$RECEIPTS"
      fi
    }
    ${body}
  `, 'bash', guestScript, directory], {
    encoding: 'utf8', env: { ...process.env, RECEIPTS: '', CONDITIONS: '', SUPERVISOR: '', STALE_RECEIPTS: '',
      STALE_CONDITIONS: '', STALE_SUPERVISOR: '', ...env },
  });
  let log = '';
  try { log = spawnSync('cat', [join(directory, 'log')], { encoding: 'utf8' }).stdout; } catch {}
  return { ...result, log };
}

test('phase1 loss timing guest reports identity, unit, renewals and conditions without changing anything', t => {
  const heartbeat = (fields) => JSON.stringify({ target: 'canaveral::heartbeat_receipt', fields: { receipt: JSON.stringify(fields) } });
  const grant = { executionId: e1, sender: { nodeId: node(5) }, hostBootId: boot(5), workloadId: workload, outcome: 'granted' };
  const receipts = [heartbeat(grant), heartbeat(grant), heartbeat({ ...grant, outcome: 'refused' }),
    heartbeat({ ...grant, executionId: e2, sender: { nodeId: node(6) }, hostBootId: boot(6) }), 'noise canaveral::heartbeat_receipt'].join('\n');
  const line = fields => JSON.stringify({ MESSAGE: JSON.stringify({ fields }) });
  const conditions = [line({ condition: 'loss_timing_profile_conflict', version: 3 }),
    line({ condition: 'loss_timing_profile_committed', version: 2, digest: `sha256:${pin}`, term: 4 }),
    line({ condition: 'protected_host_loss_recorded', node: node(5), profile_version: 2 }),
    line({ condition: 'protected_host_loss_recorded', node: node(6), profile_version: 2 }),
    line({ condition: 'protected_host_suspect', node: node(5) }), line({ message: 'other' })].join('\n');
  const result = guest(t, `observe ${pin} cvl-lab-c1 192.168.104.2`, { RECEIPTS: receipts, CONDITIONS: conditions });
  assert.equal(result.status, 0, result.stderr);
  const seen = JSON.parse(result.stdout);
  assert.deepEqual(seen.identity, { installation_id: installation, node_id: node(1) });
  assert.equal(seen.boot_id, boot(1));
  assert.deepEqual(seen.unit, { active: 'active', managed_fragment: true, drop_ins: false, managed_executable: true,
    profile_configured: { process_environment: false, manager_environment: false, config_field: false } });
  assert.deepEqual(seen.renewals, [
    { execution: e1, node: node(5), host_boot: boot(5), workload, grants: 2 },
    { execution: e2, node: node(6), host_boot: boot(6), workload, grants: 1 },
  ]);
  assert.deepEqual(seen.conditions, [
    { condition: 'loss_timing_profile_committed', version: 2, digest: `sha256:${pin}`, count: 1 },
    { condition: 'loss_timing_profile_conflict', version: 3, digest: null, count: 1 },
    { condition: 'protected_host_loss_recorded', version: 2, digest: null, count: 2 },
  ]);
  assert.equal(seen.executions, null);
  // Reads only: no systemctl verb other than show and show-environment.
  assert.deepEqual([...new Set(result.log.trim().split('\n').map(entry => entry.split(' ').slice(0, 2).join(' ')))].sort(),
    ['journalctl -b', 'journalctl -q', 'systemctl show', 'systemctl show-environment']);

  const configured = guest(t, `observe ${pin} cvl-lab-c1 192.168.104.2`, {
    DAEMON_ENV: 'PATH=/usr/bin\0CANAVERAL_CORE_LOSS_TIMING_PROFILE=/secret/path\0',
    MANAGER_ENV: 'CANAVERAL_CORE_LOSS_TIMING_PROFILE=/x\n', CONFIG: '{"loss_timing_profile":"/y"}', DROP_IN: '/etc/x.d/a.conf',
  });
  assert.equal(configured.status, 0, configured.stderr);
  const unit = JSON.parse(configured.stdout).unit;
  assert.deepEqual(unit.profile_configured, { process_environment: true, manager_environment: true, config_field: true });
  assert.equal(unit.drop_ins, true);
  assert.doesNotMatch(configured.stdout, /secret|\/x|\/y/);
});

test('phase1 loss timing guest reads supervisor records on hosts and refuses unowned slots', t => {
  const supervisor = [
    JSON.stringify({ target: 'canaveral::vm_placement_evidence', fields: { execution: e1, boot: boot(5), deadline_ns: '9' } }),
    JSON.stringify({ target: 'canaveral::vm_placement_evidence', fields: { execution: e2, boot: boot(5), deadline_ns: '9' } }),
    JSON.stringify({ target: 'canaveral::vm_placement_evidence', fields: { execution: e2, boot: boot(5), stopped_ns: '12' } }),
    JSON.stringify({ target: 'canaveral::vm_placement_evidence', fields: { execution: e1, boot: boot(8), stopped_ns: '1' } }),
    'noise',
  ].join('\n');
  const host = guest(t, `
    echo '{"build_sha256":"${pin}","guest":"cvl-lab-h1","address":"192.168.104.6"}' > "$owner"
    echo '{"installation_id":"${installation}","node_id":"${node(5)}","phase":{"state":"enrolled"}}' > "$dir/node-enrolment.json"
    observe ${pin} cvl-lab-h1 192.168.104.6`, { SUPERVISOR: supervisor, SLOT_BOOT: 5 });
  assert.equal(host.status, 0, host.stderr);
  const seen = JSON.parse(host.stdout);
  assert.equal(seen.role, 'host');
  assert.deepEqual(seen.identity, { installation_id: installation, node_id: node(5) });
  assert.deepEqual(seen.executions, [
    { execution: e1, deadline: true, stopped: false },
    { execution: e2, deadline: true, stopped: true },
  ]);
  assert.equal(seen.renewals, null);

  const cases = [
    [`observe ${pin} cvl-lab-c2 192.168.104.2`, /not the deployed slot/],
    [`observe ${'f'.repeat(64)} cvl-lab-c1 192.168.104.2`, /not the deployed slot/],
    [`observe ${pin} cvl-lab-c1 192.168.104.9`, /not the deployed slot/],
    [`rm "$marker"; observe ${pin} cvl-lab-c1 192.168.104.2`, /managed, provisioned/],
    [`loss_timing_main ${pin} cvl-lab-c1 apply 192.168.104.2`, /unknown loss-timing operation/],
    [`loss_timing_main ${pin} cvl-lab-c1 observe 10.0.0.1`, /management address/],
    [`loss_timing_main ${pin} cvl-lab-x1 observe 192.168.104.2`, /phase1 slot/],
  ];
  for (const [body, message] of cases) {
    const result = guest(t, body);
    assert.notEqual(result.status, 0, body);
    assert.match(result.stderr, message, body);
    assert.doesNotMatch(result.log, /systemctl (start|stop|restart|set-environment|daemon-reload)/, body);
  }
});

test('phase1 loss timing guest reads only what the current installation logged on an unchanged boot', t => {
  const receipt = execution => JSON.stringify({ target: 'canaveral::heartbeat_receipt', fields: { receipt: JSON.stringify(
    { executionId: execution, sender: { nodeId: node(5) }, hostBootId: boot(5), workloadId: workload, outcome: 'granted' }) } });
  const committed = version => JSON.stringify({ MESSAGE: JSON.stringify(
    { fields: { condition: 'loss_timing_profile_committed', version } }) });
  const voter = guest(t, `observe ${pin} cvl-lab-c1 192.168.104.2`, {
    STALE_RECEIPTS: receipt(e2), RECEIPTS: receipt(e1), STALE_CONDITIONS: committed(7), CONDITIONS: committed(1),
  });
  assert.equal(voter.status, 0, voter.stderr);
  const seen = JSON.parse(voter.stdout);
  assert.deepEqual(seen.renewals.map(row => row.execution), [e1]);
  assert.deepEqual(seen.conditions.map(row => row.version), [1]);
  const none = guest(t, `observe ${pin} cvl-lab-c1 192.168.104.2`,
    { STALE_RECEIPTS: receipt(e2), STALE_CONDITIONS: committed(1) });
  assert.equal(none.status, 0, none.stderr);
  assert.deepEqual([JSON.parse(none.stdout).renewals, JSON.parse(none.stdout).conditions], [[], []]);

  const record = execution => JSON.stringify({ target: 'canaveral::vm_placement_evidence',
    fields: { execution, boot: boot(5), deadline_ns: '9' } });
  const host = guest(t, `
    echo '{"build_sha256":"${pin}","guest":"cvl-lab-h1","address":"192.168.104.6"}' > "$owner"
    echo '{"installation_id":"${installation}","node_id":"${node(5)}"}' > "$dir/node-enrolment.json"
    observe ${pin} cvl-lab-h1 192.168.104.6`, { STALE_SUPERVISOR: record(e2), SUPERVISOR: record(e1), SLOT_BOOT: 5 });
  assert.equal(host.status, 0, host.stderr);
  assert.deepEqual(JSON.parse(host.stdout).executions.map(row => row.execution), [e1]);

  // Without a certain boundary the guest reports nothing rather than the whole boot.
  for (const env of [{ BORN: '0' }, { BORN: '-' }, { BORN: '' }, { INVOCATION: '' }]) {
    const refused = guest(t, `observe ${pin} cvl-lab-c1 192.168.104.2`, env);
    assert.notEqual(refused.status, 0, JSON.stringify(env));
    assert.equal(refused.stdout, '');
    assert.match(refused.stderr, /installation began|invocation ID/);
  }
});

test('phase1 loss timing profile command writes each bound exactly from the receipts and refuses gaps', async t => {
  const list = measurements({ withMesh: true });
  const bytes = buildLossTimingProfile({ receipt: receipt(), version: 3, evidence: 'lab run 9', meshDrain: true,
    executions: { [e1]: 'cvl-lab-h1', [e2]: 'cvl-lab-h2' }, measurementBytes: list });
  const built = parseLossTimingProfile(bytes, 3);
  assert.equal(built.evidence, `lab run 9 ${reference(list)}`);
  assert.deepEqual(built.executions[e1], { slowHostPpm: 999_500, fastControllerPpm: 1_000_500, stopHostNs: 1_500_000_000,
    lostHostNs: 50_000_000, initiationRealNs: 400_000_000, controllerErrorNs: 80_000_000 });
  assert.deepEqual(built.meshDrain, { slowSurvivorPpm: 999_500, fastObserverPpm: 1_000_500,
    survivorClockLossNs: 50_000_000, observerErrorNs: 80_000_000 });
  // The slowest rate and the largest error win across subjects.
  const varied = measurements().map(item => {
    const parsed = JSON.parse(item);
    if (parsed.subject.node_id === node(3) && parsed.bound === 'fastControllerPpm') return measurement('fastControllerPpm', 3, { conservative_value: '1000900' });
    if (parsed.subject.node_id === node(2) && parsed.bound === 'controllerErrorNs') return measurement('controllerErrorNs', 2, { conservative_value: '90000000' });
    return item;
  });
  const wide = parseLossTimingProfile(buildLossTimingProfile({ receipt: receipt(), version: 3, evidence: 'run',
    executions: { [e1]: 'cvl-lab-h1', [e2]: 'cvl-lab-h2' }, measurementBytes: varied }), 3);
  assert.equal(wide.executions[e2].fastControllerPpm, 1_000_900);
  assert.equal(wide.executions[e2].controllerErrorNs, 90_000_000);
  // The built profile qualifies under the plan with the same receipts.
  const result = await planLossTiming({ receipt: receipt(), profileBytes: bytes, version: 3, measurementBytes: list }, io());
  assert.equal(result.status, 'qualified', JSON.stringify(result.missing));

  const build = fields => () => buildLossTimingProfile({ receipt: receipt(), version: 3, evidence: 'run',
    executions: { [e1]: 'cvl-lab-h1', [e2]: 'cvl-lab-h2' }, measurementBytes: measurements(), ...fields });
  assert.throws(build({ measurementBytes: measurements({ skip: ['lostHostNs 6'] }) }),
    new RegExp(`Missing measurements: lostHostNs for cvl-lab-h2 \\(execution ${e2}\\)`));
  assert.throws(build({ meshDrain: true }), /Missing measurements: slowSurvivorPpm/);
  assert.throws(build({ measurementBytes: list }), /Measurements no bound uses/);
  assert.throws(build({ executions: { [e1]: 'cvl-lab-h1' } }), /Measurements no bound uses/);
  assert.throws(build({ executions: { [e1]: 'cvl-lab-c1' } }), /must name a host/);
  assert.throws(build({ executions: {} }), /EXECUTION=HOST/);
  assert.throws(build({ evidence: 'a\nb' }), /EVIDENCE/);
  assert.throws(build({ measurementBytes: measurements().map(item => JSON.parse(item).bound === 'slowHostPpm'
    ? Buffer.from(JSON.stringify({ ...JSON.parse(item), conservative_value: '1000200' })) : item) }),
  /slowHostPpm must be from 1 to 1000000/);
  assert.throws(build({ measurementBytes: [...measurements(), measurements()[0]] }), /given twice/);
  assert.throws(build({ receipt: receipt({ labLossTiming: false }) }), /--lab-loss-timing/);

  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-profile.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const receiptPath = join(directory, 'receipt.json');
  writeFileSync(receiptPath, JSON.stringify(receipt()));
  const paths = list.map((item, i) => { const path = join(directory, `m${i}.json`); writeFileSync(path, item); return path; });
  let output;
  assert.equal(await main(['profile', receiptPath, '3', 'lab run 9', '--mesh-drain', `${e1}=cvl-lab-h1`,
    `${e2}=cvl-lab-h2`, '--', ...paths], { log: text => { output = text; } }), 0);
  assert.deepEqual(JSON.parse(output), built);
  for (const args of [[receiptPath, '3', 'run', `${e1}=cvl-lab-h1`, ...paths], [receiptPath, '3', 'run', '--', ...paths],
    [receiptPath, '0', 'run', `${e1}=cvl-lab-h1`, '--', ...paths], [receiptPath, '3', 'run', `${e1}=cvl-lab-c1`, '--', ...paths],
    [receiptPath, '3', 'run', `${e1}=cvl-lab-h1`, `${e1}=cvl-lab-h2`, '--', ...paths]]) {
    await assert.rejects(main(['profile', ...args], { log: () => {} }), /usage|named twice/);
  }
});

// The three-voter deployment proof 6 runs on, and its spare cvl-lab-c4 as a
// staged learner: node(4) on boot(4), at the address its slot would take.
function receipt3(options = {}) {
  return { ...receipt({ voters: 3, ...options }), lab_controls: { raftCuts: false, lossTimingProfile: true },
    roster: { membership: { voterSets: [[node(1), node(2), node(3)]] } } };
}
const spareInspection = (fields = {}) => ({
  build_sha256: pin, address: '192.168.104.5', boot_id: boot(4), active: true,
  identity: { installation_id: installation, node_id: node(4), epoch: 1, replicated: true }, replicated: true,
  pending: false, replacing_build: false, mesh_endpoints: null,
  lab_settings: { lab_raft_cuts: false, lab_loss_timing_profile: true }, lab_guest: true, ...fields,
});
const candidate = Object.freeze({ guest: 'cvl-lab-c4', role: 'control', node_id: node(4), boot_id: boot(4),
  management_ipv4: '192.168.104.5' });

test('phase1 loss timing candidate is the spare learner from a matching live inspection, by opt-in only', () => {
  assert.deepEqual(proof6Candidate(receipt3(), spareInspection()), candidate);
  const refused = [
    [{ build_sha256: 'c'.repeat(64) }, /staged build/],
    [{ boot_id: 'not-a-boot' }, /no boot ID/],
    [{ active: false }, /service must be active/],
    [{ pending: true }, /no pending enrolment/],
    [{ replacing_build: true }, /build change/],
    [{ replicated: false }, /replicated control store/],
    // An enrolment record (pending or host-only) is not a replica identity.
    [{ identity: { installation_id: installation, node_id: node(4), phase: 'active' } }, /replicated control store/],
    [{ identity: { installation_id: '30000000-0000-0000-0000-000000000009', node_id: node(4), replicated: true } },
      /replicated control store/],
    [{ identity: { installation_id: installation, node_id: node(1), replicated: true } }, /node ID of its own/],
    [{ mesh_endpoints: ['198.18.124.1'] }, /no mesh/],
    [{ lab_settings: null }, /lab control settings/],
    [{ lab_settings: { lab_raft_cuts: true, lab_loss_timing_profile: true } }, /lab control settings/],
    [{ lab_guest: false }, /lab control settings/],
    [{ address: '192.168.104.6' }, /shares a slot, node or address/],
    // .1 is a guest address only while the gateway can take .2, which c1 holds.
    [{ address: '192.168.104.1' }, /shares a slot, node or address/],
    [{ address: '10.0.0.4' }, /exactly \{guest/],
  ];
  for (const [fields, error] of refused) {
    assert.throws(() => proof6Candidate(receipt3(), spareInspection(fields)), error, JSON.stringify(fields));
  }
  assert.throws(() => proof6Candidate({ ...receipt({ voters: 4 }), roster: receipt3().roster }, spareInspection()),
    /three-voter receipt/);
  assert.throws(() => proof6Candidate({ ...receipt3(), roster: undefined }, spareInspection()), /roster/);
  assert.throws(() => proof6Candidate({ ...receipt3(), roster: { membership: { voterSets: [[node(1), node(2), node(4)]] } } },
    spareInspection()), /roster/);
  assert.throws(() => proof6Candidate({ ...receipt3(), lab_controls: { raftCuts: false } }, spareInspection()),
    /lab_controls/);
  // A receipt without lab controls installed none on the spare either.
  assert.deepEqual(proof6Candidate({ ...receipt3(), lab_controls: undefined },
    spareInspection({ lab_settings: { lab_raft_cuts: false, lab_loss_timing_profile: false }, lab_guest: false })), candidate);

  // The candidate is a separate subject: no guest, control, order or quorum.
  const plain = lossTimingDeployment(receipt3());
  assert.equal(plain.candidate, null);
  assert.equal(plain.voterSubjects, plain.controls);
  const opted = lossTimingDeployment(receipt3(), { candidate });
  assert.deepEqual(opted.guests, plain.guests);
  assert.deepEqual(opted.controls, plain.controls);
  assert.equal(opted.voters, 3);
  assert.deepEqual(opted.voterSubjects.map(slot => slot.guest), ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.deepEqual(opted.candidate, { ...candidate, endpoint: '198.18.124.4', candidate: true });
  assert.throws(() => lossTimingDeployment(receipt(), { candidate }), /three-voter deployment, not of 4/);
  for (const bad of [{ ...candidate, extra: true }, { ...candidate, role: 'host' }, { ...candidate, guest: 'cvl-lab-c3' },
    { ...candidate, node_id: 'x' }, null]) {
    assert.throws(() => lossTimingDeployment(receipt3(), { candidate: bad }), /candidate must be exactly/);
  }
  assert.throws(() => lossTimingDeployment(receipt3(), { candidate: { ...candidate, node_id: node(5) } }), /shares/);

  assert.deepEqual(spareOption(['plan', 'a']), { spare: false, rest: ['plan', 'a'] });
  assert.deepEqual(spareOption(['plan', '--spare=cvl-lab-c4', 'a']), { spare: true, rest: ['plan', 'a'] });
  assert.throws(() => spareOption(['--spare=cvl-lab-c3']), /takes only cvl-lab-c4/);
  assert.throws(() => spareOption(['--spare']), /takes only cvl-lab-c4/);
  assert.throws(() => spareOption(['--spare=cvl-lab-c4', '--spare=cvl-lab-c4']), /more than once/);
});

// Receipts for the three-voter deployment plus the candidate: c4 measures
// only voter bounds, and survivor bounds come from the five mesh guests.
function spareMeasurements({ skip = [], values = {}, hosts = [5, 6] } = {}) {
  const list = [];
  for (const [bound, rule] of Object.entries(boundRules)) {
    const subjects = rule.subjects === 'host' ? hosts : rule.subjects === 'voters' ? [1, 2, 3, 4] : [1, 2, 3, 5, 6];
    for (const n of subjects) {
      if (skip.includes(`${bound} ${n}`)) continue;
      const value = values[`${bound} ${n}`];
      list.push(measurement(bound, n, value === undefined ? {} : { conservative_value: value }));
    }
  }
  return list;
}
const withoutC4 = list => list.filter(bytes => JSON.parse(bytes).subject.node_id !== node(4));

test('phase1 loss timing candidate receipts count only by opt-in and in every voter bound', () => {
  const plain = lossTimingDeployment(receipt3());
  const opted = lossTimingDeployment(receipt3(), { candidate });
  // Without opt-in a spare receipt is refused exactly as before.
  assert.throws(() => parseMeasurement(measurement('fastControllerPpm', 4), plain), /outside this deployment/);
  assert.equal(parseMeasurement(measurement('fastControllerPpm', 4), opted).guest, 'cvl-lab-c4');
  assert.throws(() => parseMeasurement(measurement('slowSurvivorPpm', 4), opted), /supplies only voter bounds/);
  assert.throws(() => parseMeasurement(measurement('slowHostPpm', 4), opted), /supplies only voter bounds/);
  assert.throws(() => parseMeasurement(measurement('controllerErrorNs', 4, { subject: { node_id: node(4), boot_id: boot(9) } }),
    opted), /outside this deployment/);

  // The candidate's faster clock sets the voter bounds it takes part in.
  const values = { 'fastControllerPpm 4': '1000900', 'controllerErrorNs 4': '95000000', 'observerErrorNs 4': '97000000' };
  const build = (fields = {}) => buildLossTimingProfile({ receipt: receipt3(), version: 3, evidence: 'lab run 9',
    executions: { [e1]: 'cvl-lab-h1' }, meshDrain: true, measurementBytes: spareMeasurements({ values, hosts: [5] }),
    candidate, ...fields });
  const built = parseLossTimingProfile(build(), 3);
  assert.equal(built.executions[e1].fastControllerPpm, 1_000_900);
  assert.equal(built.executions[e1].controllerErrorNs, 95_000_000);
  assert.equal(built.meshDrain.observerErrorNs, 97_000_000);
  assert.equal(built.meshDrain.fastObserverPpm, 1_000_500);
  assert.throws(() => build({ candidate: undefined }), /outside this deployment/);
  assert.throws(() => build({ measurementBytes: spareMeasurements({ hosts: [5], skip: ['controllerErrorNs 4'] }) }),
    error => error.missing?.join(' ') === `controllerErrorNs for cvl-lab-c4 (execution ${e1}).`);

  // Offline coverage: which voters a profile's voter bounds cover.
  const list = spareMeasurements({ values });
  const wide = { ...bounds, fastControllerPpm: 1_000_900, controllerErrorNs: 95_000_000 };
  const executions = { [e1]: 'cvl-lab-h1', [e2]: 'cvl-lab-h2' };
  const coverageInput = (fields = {}) => ({ receipt: receipt3(), version: 2, measurementBytes: list,
    profileBytes: profile({ list, executions: { [e1]: wide, [e2]: wide }, meshDrain: { ...mesh, observerErrorNs: 97_000_000 } }),
    executions, candidate, ...fields });
  const covered = profileCoverage(coverageInput());
  assert.equal(covered.status, 'covered');
  assert.deepEqual(covered.measured_voters, ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.deepEqual(covered.candidate, { ...candidate, role: 'learner' });
  assert.deepEqual(covered.missing, []);
  assert.deepEqual(covered.unused_measurements, []);
  assert.throws(() => profileCoverage(coverageInput({ candidate: undefined })), /outside this deployment/);
  // The profile applied on c1 to c3 alone never covers the candidate.
  const three = withoutC4(spareMeasurements());
  const threeInput = fields => coverageInput({ measurementBytes: three, profileBytes: profile({ list: three, meshDrain: mesh }),
    ...fields });
  const old = profileCoverage(threeInput());
  assert.equal(old.status, 'missing_evidence');
  assert.equal(old.measured_voters, null);
  assert.ok(old.missing.includes(`controllerErrorNs for cvl-lab-c4 (execution ${e1}).`));
  assert.ok(old.missing.includes('observerErrorNs for cvl-lab-c4 (meshDrain).'));
  assert.ok(old.missing.every(line => line.includes('cvl-lab-c4')));
  assert.deepEqual(profileCoverage(threeInput({ candidate: undefined })).measured_voters,
    ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3']);
  assert.throws(() => profileCoverage(coverageInput({ profileBytes: profile({ list, meshDrain: mesh }) })),
    /meshDrain: observerErrorNs 90000000 is tighter than the 97000000 measured on cvl-lab-c4/);
  const tight = { ...wide, fastControllerPpm: 1_000_800 };
  assert.throws(() => profileCoverage(coverageInput({ profileBytes: profile({ list, executions: { [e1]: tight, [e2]: wide },
    meshDrain: { ...mesh, observerErrorNs: 97_000_000 } }) })), /fastControllerPpm 1000800 is tighter than the 1000900 measured on cvl-lab-c4/);
  assert.throws(() => profileCoverage(coverageInput({ executions: { [e1]: 'cvl-lab-h1' } })), /must name a host/);
});

// The plan's io with cvl-lab-c4 answering status as a learner of c1.
function spareIo(scenario = {}, spare = {}) {
  const base = io(scenario);
  const deploy = base.deploy;
  base.deploy = async (slot, operation) => {
    const state = await deploy(slot, operation);
    state.lastApplied = 815;
    if (slot.guest !== 'cvl-lab-c4') return state;
    return { ...state, identity: { installation_id: installation, node_id: node(4) }, controlJoinRole: 'learner',
      daemonRunning: true, storePresent: true, raftRunning: true,
      raftLeader: { status: 'unknown', reason: 'quorum_unavailable' }, ...spare };
  };
  return base;
}

test('phase1 loss timing plan with a candidate confirms the same learner and keeps the voters, order and quorum', async () => {
  // The test receipts measure voter bounds on nodes 1 to 4; node 4 is c4 here.
  const input = (list = measurements()) => ({ receipt: receipt3(), profileBytes: profile({ list }), version: 2,
    measurementBytes: list });
  const opened = spareIo();
  const result = await planLossTiming(input(), opened, { candidate });
  assert.equal(result.status, 'qualified', JSON.stringify(result.missing));
  assert.equal(result.applied, false);
  assert.equal(result.deployment.voters, 3);
  assert.deepEqual(result.candidate, { ...candidate, role: 'learner' });
  assert.deepEqual(result.measured_voters, ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.deepEqual(result.application.order, ['cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c1']);
  assert.match(result.application.quorum, /^kept/);
  assert.deepEqual(result.committed_profiles['cvl-lab-c4'], { status: 'absent' });
  assert.ok(opened.calls.some(call => call.join(' ') === 'deploy cvl-lab-c4 status'));
  assert.ok(!opened.calls.some(call => call[0] === 'observe' && call[1] === 'cvl-lab-c4'));
  // Without opt-in the same receipts are refused, as before.
  await assert.rejects(planLossTiming(input(), spareIo()), /outside this deployment/);
  const plain = await planLossTiming(input(withoutC4(measurements())), spareIo());
  assert.equal(plain.status, 'qualified');
  assert.deepEqual(plain.measured_voters, ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3']);
  assert.equal(plain.candidate, undefined);

  const gap = await planLossTiming(input(measurements({ skip: ['controllerErrorNs 4'] })), spareIo(), { candidate });
  assert.equal(gap.status, 'missing_evidence');
  assert.equal(gap.measured_voters, null);
  assert.deepEqual(gap.missing, [`controllerErrorNs for cvl-lab-c4 (execution ${e1}).`,
    `controllerErrorNs for cvl-lab-c4 (execution ${e2}).`]);

  const newer = { status: 'applied', version: '3', provenance: 'measured-lab', sha256: 'c'.repeat(64), meshDrain: false };
  for (const [spare, error] of [
    [{ controlJoinRole: 'voter' }, /controlJoinRole "voter", not learner/],
    [{ controlJoinRole: 'unverified' }, /not learner/],
    [{ boot_id: boot(9) }, /candidate's boot or daemon changed/],
    [{ service_state: 'inactive' }, /candidate's boot or daemon changed/],
    [{ identity: { installation_id: installation, node_id: node(7) } }, /candidate's identity differs/],
    [{ raftLeader: { status: 'known', nodeId: node(1), term: 5 } }, /learner read barrier/],
    [{ raftLeader: { status: 'unknown', reason: 'raft_unavailable' } }, /learner read barrier/],
    [{ raftLeader: null }, /learner read barrier/],
    [{ raftRunning: false }, /running Raft store/],
    [{ daemonRunning: false }, /running Raft store/],
    [{ storePresent: false }, /running Raft store/],
    [{ lastApplied: 814 }, /sampled applied position/],
    [{ lastApplied: null }, /sampled applied position/],
    [{ lastApplied: '815' }, /sampled applied position/],
    [{ bootstrapOptions: { labLossTiming: false } }, /does not report lab loss timing/],
    [{ lossTiming: newer }, /cvl-lab-c4: a newer profile version is committed/],
  ]) {
    await assert.rejects(planLossTiming(input(), spareIo({}, spare), { candidate }), error, JSON.stringify(spare));
  }
});
