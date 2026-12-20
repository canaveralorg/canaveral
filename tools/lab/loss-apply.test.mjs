// Offline tests for applying a phase1 lab loss timing profile. None starts
// Lima or a guest: a simulated cluster stands in for the guests, and the
// guest script runs against stubbed system tools in a temporary directory.
// The bound values below are test inputs, not measurements.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { applyDeployment, applyLossTiming, classifyTiming, exitCodes, lossTimingEnvelope, main } from './loss-apply.mjs';
import { main as measure } from './loss-clock-measure.mjs';
import { main as compose } from './loss-profile-compose.mjs';
import {
  boundRules, canonicalProfile, main as plan, measurementKind, measurementSetReference, parseLossTimingProfile, timingSummary,
} from './loss-timing.mjs';

const guestScript = fileURLToPath(new URL('./loss-apply-guest.sh', import.meta.url));
const profileFixture = new URL('../../src/apps/daemon/tests/fixtures/lab-loss-timing.json', import.meta.url);
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const installation = '30000000-0000-0000-0000-000000000001';
const e1 = '40000000-0000-0000-0000-000000000001';
const e2 = '40000000-0000-0000-0000-000000000002';
const workload = '50000000-0000-0000-0000-000000000001';
const pin = 'a'.repeat(64);
const commit = 'b'.repeat(40);
const limits = { poll_ms: 1000, stable_polls: 3, ready_ms: 20_000, confirm_ms: 10_000 };
const voterNames = ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4'];

function receipt({ voters = 4, labControls = { raftCuts: false, lossTimingProfile: true }, ...options } = {}) {
  const names = [...Array.from({ length: voters }, (_, i) => `cvl-lab-c${i + 1}`), 'cvl-lab-h1', 'cvl-lab-h2'];
  const endpoints = [...Array.from({ length: voters }, (_, i) => i + 1), 5, 6];
  return {
    status: 'deployed', build_sha256: pin, commit, installation_id: installation, voters,
    ...(labControls !== null && { lab_controls: labControls }),
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true, ...options },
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
const mesh = { slowSurvivorPpm: 999_000, fastObserverPpm: 1_001_000, survivorClockLossNs: 60_000_000, observerErrorNs: 90_000_000 };
const measured = {
  slowHostPpm: '999500', fastControllerPpm: '1000500', stopHostNs: '1500000000', lostHostNs: '50000000',
  initiationRealNs: '400000000', controllerErrorNs: '80000000', slowSurvivorPpm: '999500', fastObserverPpm: '1000500',
  survivorClockLossNs: '50000000', observerErrorNs: '80000000',
};

function measurement(bound, n) {
  return Buffer.from(JSON.stringify({
    kind: measurementKind, schema: 1, provenance: 'measured-lab', installation_id: installation, build_sha256: pin,
    commit, bound, subject: { node_id: node(n), boot_id: boot(n) }, conservative_value: measured[bound], samples: 40,
    method: 'Boot clock against Mac monotonic brackets.',
  }));
}

function measurements({ skip = [] } = {}) {
  const list = [];
  for (const [bound, rule] of Object.entries(boundRules)) {
    const subjects = rule.subjects === 'host' ? [5, 6] : rule.subjects === 'voters' ? [1, 2, 3, 4] : [1, 2, 3, 4, 5, 6];
    for (const n of subjects) if (!skip.includes(`${bound} ${n}`)) list.push(measurement(bound, n));
  }
  return list;
}

const reference = list => measurementSetReference(list.map(bytes => ({ sha256: sha(bytes) })));
function profile({ list = measurements(), version = 2, ...fields } = {}) {
  return Buffer.from(JSON.stringify({ version, provenance: 'measured-lab', evidence: `lab run 7 ${reference(list)}`,
    executions: { [e2]: bounds, [e1]: bounds }, meshDrain: mesh, ...fields }));
}
const expected = timingSummary(parseLossTimingProfile(profile()));

// A simulated healthy deployment: c1 leads in term 4, e1 runs on h1 and e2
// on h2. A restarted voter reads its file; the leader's restart elects c2,
// which commits the profile it loaded.
function cluster(scenario = {}) {
  const calls = [];
  const want = scenario.expected ?? expected;
  const sim = {
    leader: node(1), term: 4, clock: 0, committed: scenario.committed === undefined ? { status: 'absent' } : scenario.committed,
    voters: Object.fromEntries(voterNames.map((guest, i) => [guest, {
      node: node(i + 1), file: scenario.files?.[guest] ?? 'absent', invocation: `${i + 1}`.repeat(32), starting: 0,
      loaded: scenario.loaded?.[guest] ?? { state: 'absent' },
    }])),
  };
  const peers = Array.from({ length: 5 }, () => ({ directPathVerified: true }));
  return {
    calls, sim,
    async deploy(slot, operation) {
      assert.equal(operation, 'status');
      calls.push(['status', slot.guest]);
      const voter = sim.voters[slot.guest];
      if (voter?.unreachable > 0) { voter.unreachable -= 1; throw new Error('Guest transfer or verification failed.'); }
      if (voter?.starting > 0) { voter.starting -= 1; return { service_state: 'activating' }; }
      const state = { service_state: 'active', boot_id: slot.boot_id, daemonRunning: true, mesh: { gate: 'open', peers } };
      if (slot.role === 'control') {
        Object.assign(state, {
          storePresent: true, raftRunning: true, raftLeader: { status: 'known', nodeId: sim.leader, term: sim.term },
          bootstrapOptions: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true },
          renewalRosterPin: { revision: { term: 2, index: 9, leader: node(1) }, membershipChanged: false },
          ...(!scenario.noTiming && { lossTiming: sim.committed }),
        });
      } else {
        Object.assign(state, { storePresent: false, raftRunning: false, memberRunning: true });
      }
      scenario.onStatus?.(sim, slot, state);
      return state;
    },
    async observe(slot) {
      calls.push(['observe', slot.guest]);
      const host = slot.role === 'host';
      return {
        guest: slot.guest, role: host ? 'host' : 'voter', boot_id: slot.boot_id,
        identity: { installation_id: installation, node_id: slot.node_id },
        unit: { active: 'active', managed_fragment: true, drop_ins: false, managed_executable: true,
          profile_configured: { process_environment: scenario.configured === slot.guest, manager_environment: false,
            config_field: false } },
        renewals: host ? null : [
          { execution: e1, node: node(5), host_boot: boot(5), workload, grants: 12 },
          { execution: e2, node: node(6), host_boot: boot(6), workload, grants: 3 },
          ...(scenario.stranger ? [{ execution: e2, node: node(3), host_boot: boot(3), workload, grants: 1 }] : []),
        ],
        conditions: host ? null : scenario.conditions?.[slot.guest] ?? [],
        executions: !host ? null : slot.guest === 'cvl-lab-h1'
          ? [{ execution: e1, deadline: true, stopped: scenario.stopped ?? false }]
          : [{ execution: e2, deadline: true, stopped: scenario.stopped ?? false }],
      };
    },
    async inspect({ slot, version, envelopeSha, profileSha }) {
      calls.push(['inspect', slot.guest]);
      assert.equal(version, 2);
      assert.equal(profileSha, want.sha256);
      assert.match(envelopeSha, /^[0-9a-f]{64}$/);
      if (scenario.inspectFails === slot.guest) throw new Error('Guest transfer or verification failed.');
      const voter = sim.voters[slot.guest];
      return { guest: slot.guest, invocation: voter.invocation, directory: voter.file === 'absent' ? 'absent' : 'trusted',
        file: voter.file, loaded: voter.loaded };
    },
    async place({ slot, envelopeSha }, envelope) {
      calls.push(['place', slot.guest]);
      assert.equal(sha(envelope), envelopeSha);
      const parsed = JSON.parse(envelope);
      assert.deepEqual(Object.keys(parsed), ['installationId', 'profile']);
      assert.equal(parsed.installationId, installation);
      const voter = sim.voters[slot.guest];
      const previous = voter.file;
      voter.file = 'current';
      return { placed: true, previous };
    },
    async restart({ slot, version, profileSha }, invocation) {
      calls.push(['restart', slot.guest]);
      const voter = sim.voters[slot.guest];
      assert.equal(invocation, voter.invocation);
      assert.equal(voter.file, 'current');
      if (scenario.restartFails === slot.guest) throw new Error('Guest transfer or verification failed.');
      voter.invocation = voter.invocation.replace(/^./, 'f');
      voter.loaded = { state: 'loaded', version: String(version), digest: `sha256:${profileSha}` };
      voter.starting = 1;
      voter.unreachable = 1;
      if (voter.node === sim.leader) {
        sim.term += 1;
        sim.leader = node(2);
        if (!scenario.neverCommit) sim.committed = { ...want };
      }
      scenario.afterRestart?.(sim, slot.guest);
      return { restarted: true, invocation: voter.invocation, loaded: voter.loaded };
    },
    sleep: async ms => { sim.clock += ms; },
    now: () => sim.clock,
  };
}

const input = fields => ({ receipt: receipt(), profileBytes: profile(), version: 2, measurementBytes: measurements(), ...fields });
const changes = io => io.calls.filter(([verb]) => verb === 'place' || verb === 'restart');

test('phase1 loss timing apply restarts followers before the leader and confirms every voter', async () => {
  const io = cluster();
  const result = await applyLossTiming(input(), io, limits);
  assert.equal(result.status, 'applied', result.error);
  assert.equal(result.applied, true);
  assert.equal(result.changed, true);
  assert.deepEqual(result.order, ['cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4', 'cvl-lab-c1']);
  assert.deepEqual(changes(io), ['c2', 'c3', 'c4', 'c1'].flatMap(slot => [['place', `cvl-lab-${slot}`], ['restart', `cvl-lab-${slot}`]]));
  // Every voter is inspected before the first change.
  const firstChange = io.calls.findIndex(([verb]) => verb === 'place');
  assert.deepEqual(io.calls.slice(0, firstChange).filter(([verb]) => verb === 'inspect').length, 4 + 1);
  assert.deepEqual(result.steps.map(step => [step.guest, step.placed, step.restarted, step.ready]),
    result.order.map(guest => [guest, true, true, true]));
  assert.deepEqual(result.leader.before, { nodeId: node(1), term: 4 });
  assert.deepEqual(result.leader.after, { nodeId: node(2), term: 5 });
  assert.deepEqual(Object.keys(result.confirmed), voterNames);
  for (const summary of Object.values(result.confirmed)) assert.deepEqual(summary, expected);
  assert.equal(result.profile.sha256, expected.sha256);
  // The envelope is the canonical profile, so its digest is what status reports.
  const envelope = lossTimingEnvelope(installation, parseLossTimingProfile(profile()));
  assert.equal(result.profile.envelope_sha256, sha(envelope));
  assert.equal(sha(Buffer.from(JSON.stringify(JSON.parse(envelope).profile))), expected.sha256);
  assert.deepEqual(Object.keys(JSON.parse(envelope).profile.executions), [e1, e2]);
  assert.doesNotMatch(JSON.stringify(result), /lab run 7/);
});

test('phase1 loss timing apply is idempotent and continues a partial application', async () => {
  const done = cluster({ committed: { ...expected } });
  const again = await applyLossTiming(input(), done, limits);
  assert.equal(again.status, 'applied');
  assert.equal(again.changed, false);
  assert.deepEqual(done.calls.filter(([verb]) => !['status', 'observe'].includes(verb)), []);

  // A rerun after the committed line was logged is a retry, not a stale version.
  const logged = cluster({ committed: { ...expected }, conditions: { 'cvl-lab-c2': [{ condition: 'loss_timing_profile_committed',
    version: 2, digest: `sha256:${expected.sha256}`, count: 1 }] } });
  assert.equal((await applyLossTiming(input(), logged, limits)).status, 'applied');

  // c2 holds and loaded the profile and c3 holds it from an earlier run.
  const loaded = { state: 'loaded', version: '2', digest: `sha256:${expected.sha256}` };
  const partial = cluster({ files: { 'cvl-lab-c2': 'current', 'cvl-lab-c3': 'current', 'cvl-lab-c4': 'stale' },
    loaded: { 'cvl-lab-c2': loaded }, committed: { status: 'applied', version: '1', provenance: 'measured-lab',
      sha256: 'c'.repeat(64), meshDrain: true } });
  const continued = await applyLossTiming(input(), partial, limits);
  assert.equal(continued.status, 'applied', continued.error);
  assert.deepEqual(changes(partial), [['restart', 'cvl-lab-c3'], ['place', 'cvl-lab-c4'], ['restart', 'cvl-lab-c4'],
    ['place', 'cvl-lab-c1'], ['restart', 'cvl-lab-c1']]);
  assert.deepEqual(continued.steps[0], { guest: 'cvl-lab-c2', leader: false, placed: false, restarted: false, ready: true });

  const ignored = cluster({ files: { 'cvl-lab-c2': 'stale' }, loaded: { 'cvl-lab-c2': { state: 'stale' } } });
  const reapplied = await applyLossTiming(input(), ignored, limits);
  assert.equal(reapplied.status, 'applied', reapplied.error);
  assert.deepEqual(changes(ignored).slice(0, 2), [['place', 'cvl-lab-c2'], ['restart', 'cvl-lab-c2']]);

  // Every voter loaded it and the leader's proposal is in flight: nothing restarts and the term stays.
  const pending = cluster({ files: Object.fromEntries(voterNames.map(guest => [guest, 'current'])),
    loaded: Object.fromEntries(voterNames.map(guest => [guest, loaded])),
    onStatus: sim => { if (sim.clock >= 3000) sim.committed = { ...expected }; } });
  const proposed = await applyLossTiming(input(), pending, limits);
  assert.equal(proposed.status, 'applied', proposed.error);
  assert.deepEqual(changes(pending), []);
  assert.equal(proposed.changed, false);
  assert.deepEqual(proposed.leader.after, { nodeId: node(1), term: 4 });
});

test('phase1 loss timing apply refuses before any change', async () => {
  const refusals = [
    [{ receipt: receipt({ voters: 2 }) }, {}, /at least three/],
    [{ receipt: receipt({ protectedHostFailover: false }) }, {}, /protected host failover/],
    [{ receipt: receipt({ labControls: null }) }, {}, /lab_controls/],
    [{ receipt: receipt({ labControls: { raftCuts: true, lossTimingProfile: false } }) }, {}, /lab_controls/],
    [{ receipt: receipt({ labControls: { raftCuts: 'yes', lossTimingProfile: true } }) }, {}, /lab_controls/],
    [{ receipt: receipt({ labControls: { raftCuts: true, lossTimingProfile: true, extra: 1 } }) }, {}, /lab_controls/],
    [{ receipt: receipt({ labLossTiming: false }) }, {}, /--lab-loss-timing/],
    [{ profileBytes: profile({ meshDrain: undefined }) }, {}, /meshDrain bounds/],
    [{ profileBytes: profile({ provenance: 'measured-native' }) }, {}, /measured-native/],
    [{ version: 3 }, {}, /not the expected 3/],
    [{ measurementBytes: [] }, {}, /measurement receipts/],
    [{}, { stopped: true }, /No execution the profile covers is live/],
    [{}, { configured: 'cvl-lab-c3' }, /cvl-lab-c3: a loss timing profile is already configured/],
    [{}, { stranger: true }, /granted renewal to node .* not a host/],
    [{}, { noTiming: true }, /does not report lossTiming/],
    [{}, { committed: { ...expected, version: '3', sha256: 'd'.repeat(64) } }, /newer profile version/],
    [{}, { committed: { ...expected, sha256: 'd'.repeat(64) } }, /different profile with version 2/],
    [{}, { committed: { ...expected, extra: true } }, /invalid lossTiming/],
    [{}, { conditions: { 'cvl-lab-c1': [{ condition: 'loss_timing_profile_committed', version: 3, digest: null, count: 1 }] } },
      /only newer versions/],
    [{}, { inspectFails: 'cvl-lab-c4' }, /Guest transfer/],
    [{}, { onStatus: (sim, slot, state) => { if (slot.guest === 'cvl-lab-h2' && sim.clock > 0) state.boot_id = boot(9); } },
      /cvl-lab-h2 booted again/],
    [{}, { onStatus: (sim, slot, state) => { if (sim.clock > 0 && slot.role === 'control') state.raftLeader.term = 5; } }, /leader changed/],
    [{}, { onStatus: (sim, slot, state) => { if (slot.role === 'host') state.mesh.gate = 'closed'; } }, /not ready in 20 s.*open mesh gate/],
  ];
  for (const [fields, scenario, message] of refusals) {
    const io = cluster(scenario);
    await assert.rejects(applyLossTiming(input(fields), io, limits), message, String(message));
    assert.deepEqual(changes(io), [], String(message));
  }
  const missing = cluster();
  const list = measurements({ skip: ['lostHostNs 6'] });
  const result = await applyLossTiming(input({ measurementBytes: list, profileBytes: profile({ list }) }), missing, limits);
  assert.equal(result.status, 'missing_evidence');
  assert.equal(result.measured_voters, null);
  assert.deepEqual(result.missing, [`lostHostNs for cvl-lab-h2 (execution ${e2}).`]);
  assert.deepEqual(missing.calls.filter(([verb]) => verb === 'inspect' || verb === 'place' || verb === 'restart'), []);
});

test('phase1 loss timing apply aborts at the first change and reports partial work', async () => {
  const election = cluster({ afterRestart: (sim, guest) => { if (guest === 'cvl-lab-c3') { sim.term = 5; sim.leader = node(4); } } });
  const aborted = await applyLossTiming(input(), election, limits);
  assert.equal(aborted.status, 'aborted');
  assert.match(aborted.error, /After cvl-lab-c3: the leader changed to .*4 in term 5/);
  assert.deepEqual(aborted.steps.map(step => [step.guest, step.placed, step.restarted, step.ready ?? false]),
    [['cvl-lab-c2', true, true, true], ['cvl-lab-c3', true, true, false]]);
  assert.equal(changes(election).length, 4);
  assert.match(aborted.recovery, /Rerun the same apply/);

  const failed = cluster({ restartFails: 'cvl-lab-c4' });
  const stopped = await applyLossTiming(input(), failed, limits);
  assert.equal(stopped.status, 'aborted');
  assert.deepEqual(changes(failed).at(-1), ['restart', 'cvl-lab-c4']);

  const stuck = cluster({ afterRestart: (sim, guest) => { if (guest === 'cvl-lab-c2') sim.voters[guest].starting = 1e6; } });
  const slow = await applyLossTiming(input(), stuck, limits);
  assert.equal(slow.status, 'aborted');
  assert.match(slow.error, /After cvl-lab-c2: not ready in 20 s.*cvl-lab-c2: active service/);
  assert.equal(changes(stuck).length, 2);

  const repinned = cluster({ onStatus: (sim, slot, state) => {
    if (slot.guest === 'cvl-lab-c4' && sim.voters['cvl-lab-c2'].file === 'current') state.renewalRosterPin.membershipChanged = true;
  } });
  const pinned = await applyLossTiming(input(), repinned, limits);
  assert.equal(pinned.status, 'aborted');
  assert.match(pinned.error, /cvl-lab-c4 renewal pin changed/);

  const silent = cluster({ neverCommit: true });
  const unconfirmed = await applyLossTiming(input(), silent, limits);
  assert.equal(unconfirmed.status, 'unconfirmed');
  assert.deepEqual(unconfirmed.observed['cvl-lab-c1'], { status: 'absent' });
  assert.equal(exitCodes.unconfirmed, 2);
});

test('phase1 loss timing apply classifies the status summary exactly', () => {
  assert.equal(classifyTiming(undefined, expected), 'unknown');
  assert.equal(classifyTiming(null, expected), 'unknown');
  assert.equal(classifyTiming({ status: 'absent' }, expected), 'absent');
  assert.equal(classifyTiming({ status: 'absent', version: '1' }, expected), 'invalid');
  assert.equal(classifyTiming({ ...expected }, expected), 'current');
  assert.equal(classifyTiming({ ...expected, meshDrain: false }, expected), 'conflict');
  assert.equal(classifyTiming({ ...expected, version: 2 }, expected), 'invalid');
  assert.equal(classifyTiming({ ...expected, version: '10' }, expected), 'newer');
  assert.equal(classifyTiming({ ...expected, version: '1' }, expected), 'older');
  assert.equal(classifyTiming({ ...expected, sha256: `sha256:${expected.sha256}` }, expected), 'invalid');
  assert.equal(classifyTiming('applied', expected), 'invalid');
  assert.throws(() => applyDeployment(receipt({ voters: 1 })), /at least three/);
  assert.equal(applyDeployment(receipt({ voters: 3 })).voters, 3);
});

// The same compact profile is serialized by the Rust status test. Its u64
// version exceeds the safe JS range. Check ordering with version 1 and
// restore the exact version bytes before checking the pinned digest.
test('phase1 loss timing apply serializes and digests a profile as the daemon does', () => {
  const rust = readFileSync(profileFixture, 'utf8').trimEnd();
  const pinned = 'cf64fbf387e078c8c270dc6fc2ccd02e962804aefb24364c122a0ec249f7ca29';
  assert.equal(sha(Buffer.from(rust)), pinned);

  const largest = '"version":18446744073709551615,';
  assert.ok(rust.includes(largest));
  assert.throws(() => parseLossTimingProfile(Buffer.from(rust)), /positive integer/);
  const small = rust.replace(largest, '"version":1,');
  const reversed = value => value !== null && typeof value === 'object'
    ? Object.fromEntries(Object.entries(value).reverse().map(([key, item]) => [key, reversed(item)])) : value;
  const profile = parseLossTimingProfile(Buffer.from(JSON.stringify(reversed(JSON.parse(small)))));
  const canonical = JSON.stringify(canonicalProfile(profile));
  assert.equal(canonical, small);
  assert.equal(sha(Buffer.from(canonical.replace('"version":1,', largest))), pinned);
  assert.equal(timingSummary(profile).sha256, sha(Buffer.from(small)));
  assert.equal(lossTimingEnvelope(installation, profile).toString(),
    `{"installationId":"${installation}","profile":${small}}`);
});

test('phase1 loss timing apply command validates its arguments and the lab home before any guest call', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-apply.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const files = { receipt: join(directory, 'receipt.json'), profile: join(directory, 'profile.json') };
  writeFileSync(files.receipt, JSON.stringify(receipt()));
  writeFileSync(files.profile, profile());
  const paths = measurements().map((bytes, i) => { const path = join(directory, `m${i}.json`); writeFileSync(path, bytes); return path; });
  let output;
  assert.equal(await main(['apply', files.receipt, files.profile, '2', ...paths], { io: cluster(), limits,
    log: text => { output = text; } }), 0);
  assert.equal(JSON.parse(output).status, 'applied');
  const election = cluster({ afterRestart: (sim, guest) => { if (guest === 'cvl-lab-c2') sim.term = 9; } });
  assert.equal(await main(['apply', files.receipt, files.profile, '2', ...paths], { io: election, limits, log: () => {} }), 2);
  const partial = measurements({ skip: ['lostHostNs 6'] });
  writeFileSync(join(directory, 'partial.json'), profile({ list: partial }));
  const partialPaths = paths.filter((_, i) => !measurements()[i].equals(measurement('lostHostNs', 6)));
  assert.equal(partialPaths.length, partial.length);
  assert.equal(await main(['apply', files.receipt, join(directory, 'partial.json'), '2', ...partialPaths],
    { io: cluster(), limits, log: () => {} }), 3);
  for (const args of [['plan', files.receipt, files.profile, '2', ...paths], ['apply', files.receipt, files.profile, '2'],
    ['apply', files.receipt, files.profile, '02', ...paths], ['apply', files.receipt, files.profile]]) {
    await assert.rejects(main(args, { io: cluster(), log: () => {} }), /usage/);
  }
  const env = { CANAVERAL_LAB_HOME: join(directory, 'missing'), LIMA_INSTANCE: 'x' };
  await assert.rejects(main(['apply', files.receipt, files.profile, '2', ...paths], { env, log: () => {} }),
    /Not a phase1 lab home/);
});

// Source the guest script against a temporary root. Bash functions shadow
// systemctl, journalctl, runuser, readlink and, off Linux, GNU stat and mv.
function guest(t, body, env = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-apply-guest.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  mkdirSync(join(directory, 'proc/sys/kernel/random'), { recursive: true });
  mkdirSync(join(directory, 'proc/77'), { recursive: true });
  writeFileSync(join(directory, 'proc/sys/kernel/random/boot_id'), `${boot(1)}\n`);
  writeFileSync(join(directory, 'proc/77/environ'), 'PATH=/usr/bin\0HOME=/var/lib/canaveral-core\0');
  writeFileSync(join(directory, 'marker'), '');
  writeFileSync(join(directory, 'owner'), JSON.stringify({ build_sha256: pin, guest: 'cvl-lab-c1', address: '192.168.104.2' }));
  writeFileSync(join(directory, 'identity.json'), JSON.stringify({ installationId: installation, nodeId: node(1), epoch: 1 }));
  const config = Buffer.from(JSON.stringify({ installed_join: false, control: true, host: false, lab_loss_timing_profile: true }));
  writeFileSync(join(directory, 'config.json'), config);
  writeFileSync(join(directory, 'manifest.json'), JSON.stringify({ schema: 1, active: true, operation: null,
    config_sha256: sha(config), deployment: { mode: 'bootstrap', network: { replication_bind: '0.0.0.0:7000',
      lab_loss_timing_profile: true } } }));
  const envelope = lossTimingEnvelope(installation, parseLossTimingProfile(profile()));
  writeFileSync(join(directory, 'envelope.json'), envelope);
  const args = [pin, 'cvl-lab-c1', '192.168.104.2', installation, node(1), boot(1), '2', sha(envelope), expected.sha256];
  const result = spawnSync('bash', ['-c', `
    source "$1"
    dir=$2
    shift 2
    pin=$1 name=$2 address=$3 installation=$4 node=$5 expected_boot=$6 version=$7 envelope_sha=$8 profile_sha=$9
    args=("$@")
    proc=$dir/proc marker=$dir/marker owner=$dir/owner config=$dir/config.json state=$dir manifest=$dir/manifest.json
    directory=$dir/run/canaveral-lab file=$directory/loss-timing.json root_owner="$(id -u):$(id -g)"
    mkdir -p "$dir/run"
    log() { printf '%s\\n' "$*" >> "$dir/log"; }
    pause() { log pause; }
    runuser() { shift 3; "$@"; }
    readlink() { echo /usr/lib/canaveral-core/canaverald; }
    command -v sha256sum >/dev/null || sha256sum() { shasum -a 256 "$@"; }
    if ! command stat --version >/dev/null 2>&1; then
      stat() {
        local format=$2; shift 2; [[ $1 == -- ]] && shift
        format=\${format//%a/%Lp}; format=\${format//%h/%l}; format=\${format//%s/%z}
        command stat -f "$format" "$1"
      }
      mv() { [[ $1 == -fT ]] && shift; [[ $1 == -- ]] && shift; command mv -f "$@"; }
      sync() { :; }
    fi
    invocation=\${INVOCATION:-${'a'.repeat(32)}}
    systemctl() {
      log "systemctl $*"
      case "$1" in
        show)
          if [[ $* == *'--value'* && $* == *InvocationID* ]]; then echo "$invocation"
          elif [[ $* == *'--value'* ]]; then echo "\${UNIT_STATE:-active}"
          else printf 'ActiveState=active\\nFragmentPath=/etc/systemd/system/canaveral-core.service\\nDropInPaths=%s\\nMainPID=77\\nInvocationID=%s\\n' "\${DROP_IN:-}" "$invocation"
          fi ;;
        show-environment) printf 'LANG=C.UTF-8\\n%s' "\${MANAGER_ENV:-}" ;;
        restart) invocation=\${NEXT_INVOCATION:-${'b'.repeat(32)}} ;;
        *) return 9 ;;
      esac
    }
    journalctl() {
      log "journalctl $*"
      if [[ $* == *"_SYSTEMD_INVOCATION_ID=${'b'.repeat(32)}"* ]]; then printf '%s\\n' "$LOADED"; fi
    }
    ${body}
  `, 'bash', guestScript, directory, ...args], {
    encoding: 'utf8', env: { ...process.env, LOADED: '', ...env },
  });
  let log = '';
  try { log = readFileSync(join(directory, 'log'), 'utf8'); } catch {}
  return { ...result, log, directory, envelope };
}

const loadedLine = (fields = {}) => JSON.stringify({ fields: { condition: 'lab_loss_timing_profile_loaded', version: 2,
  digest: `sha256:${expected.sha256}`, ...fields } });
// The daemon logs a stale file and then, having ignored it, an absent profile.
const staleLines = [
  { level: 'WARN', fields: { message: 'the lab timing profile names another installation and is ignored',
    condition: 'lab_loss_timing_profile_stale', version: 2 } },
  { level: 'INFO', fields: { condition: 'lab_loss_timing_profile_absent' } },
].map(line => JSON.stringify(line)).join('\n');

test('phase1 loss timing apply guest places the canonical envelope atomically in a trusted directory', t => {
  const placed = guest(t, `
    inspect > "$dir/before"
    place "$(wc -c < "$dir/envelope.json" | tr -d ' ')" < "$dir/envelope.json" > "$dir/placed"
    place "$(wc -c < "$dir/envelope.json" | tr -d ' ')" < "$dir/envelope.json" > "$dir/again"
    inspect`, { LOADED: loadedLine() });
  assert.equal(placed.status, 0, placed.stderr);
  const read = name => JSON.parse(readFileSync(join(placed.directory, name), 'utf8'));
  assert.deepEqual(read('before'), { guest: 'cvl-lab-c1', invocation: 'a'.repeat(32), directory: 'absent', file: 'absent',
    loaded: { state: 'unknown' } });
  assert.deepEqual(read('placed'), { placed: true, previous: 'absent' });
  assert.deepEqual(read('again'), { placed: false, previous: 'current' });
  assert.equal(JSON.parse(placed.stdout).file, 'current');
  const target = join(placed.directory, 'run/canaveral-lab/loss-timing.json');
  assert.deepEqual(readFileSync(target), placed.envelope);
  assert.equal(statSync(target).mode & 0o777, 0o644);
  assert.equal(statSync(join(placed.directory, 'run/canaveral-lab')).mode & 0o777, 0o755);
  assert.doesNotMatch(placed.stdout + placed.stderr, /lab run 7/);
  assert.doesNotMatch(placed.log, /systemctl restart/);

  // A stale envelope from another installation, or an older version, is replaced.
  const staleEnvelope = JSON.stringify({ installationId: node(9), profile: { version: 7, provenance: 'measured-lab' } });
  const olderEnvelope = JSON.stringify({ installationId: installation, profile: { version: 1, provenance: 'measured-lab' } });
  for (const [previous, bytes] of [['stale', staleEnvelope], ['older', olderEnvelope]]) {
    const replaced = guest(t, `
      install -d -m 0755 "$directory"; printf '%s' '${bytes}' > "$file"; chmod 0644 "$file"
      place "$(wc -c < "$dir/envelope.json" | tr -d ' ')" < "$dir/envelope.json"`);
    assert.equal(replaced.status, 0, replaced.stderr);
    assert.deepEqual(JSON.parse(replaced.stdout), { placed: true, previous });
  }

  const ignored = guest(t, 'inspect', { INVOCATION: 'b'.repeat(32), LOADED: staleLines });
  assert.equal(ignored.status, 0, ignored.stderr);
  assert.deepEqual(JSON.parse(ignored.stdout).loaded, { state: 'stale' });

  // Restart only the inspected invocation, and only once the new one loaded this profile.
  const restarted = guest(t, `
    place "$(wc -c < "$dir/envelope.json" | tr -d ' ')" < "$dir/envelope.json" > /dev/null
    restart ${'a'.repeat(32)}`, { LOADED: loadedLine() });
  assert.equal(restarted.status, 0, restarted.stderr);
  assert.deepEqual(JSON.parse(restarted.stdout), { restarted: true, invocation: 'b'.repeat(32),
    loaded: { state: 'loaded', version: '2', digest: `sha256:${expected.sha256}` } });
  assert.equal(restarted.log.match(/systemctl restart/g).length, 1);
});

test('phase1 loss timing apply guest refuses foreign files, unmanaged installs and unexpected restarts', t => {
  const size = '"$(wc -c < "$dir/envelope.json" | tr -d \' \')"';
  const cases = [
    ['mkdir -p "$directory"; chmod 0775 "$directory"; inspect', /foreign \/run\/canaveral-lab/],
    ['ln -s "$dir" "$directory"; inspect', /foreign \/run\/canaveral-lab/],
    ['install -d -m 0755 "$directory"; echo "{}" > "$file"; chmod 0644 "$file"; inspect', /foreign loss-timing.json/],
    ['install -d -m 0755 "$directory"; echo "{}" > "$file"; chmod 0664 "$file"; inspect', /foreign loss-timing.json/],
    ['install -d -m 0755 "$directory"; ln -s "$dir/envelope.json" "$file"; inspect', /foreign loss-timing.json/],
    ['install -d -m 0755 "$directory"; cp "$dir/envelope.json" "$file"; chmod 0644 "$file"; ln "$file" "$dir/hard"; inspect',
      /foreign loss-timing.json/],
    [`install -d -m 0755 "$directory"; printf '%s' '{"installationId":"${installation}","profile":{"version":3,"provenance":"measured-lab"}}' > "$file"; chmod 0644 "$file"; inspect`,
      /newer profile version/],
    [`install -d -m 0755 "$directory"; printf '%s' '{"installationId":"${installation}","profile":{"version":2,"provenance":"measured-lab"}}' > "$file"; chmod 0644 "$file"; inspect`,
      /different profile with the same version/],
    ['echo 2 > "$proc/sys/kernel/random/boot_id"; inspect', /booted again/],
    [`echo '{"installationId":"${node(9)}","nodeId":"${node(1)}"}' > "$state/identity.json"; inspect`, /replica identity differs/],
    ['echo "{}" > "$owner"; inspect', /not the deployed slot/],
    ['rm "$marker"; inspect', /managed, provisioned/],
    [`jq -c '.active = false' "$manifest" > "$dir/m" && mv "$dir/m" "$manifest"; inspect`, /not a control replica opted into/],
    [`jq -c '.deployment.network.lab_loss_timing_profile = null' "$manifest" > "$dir/m" && mv "$dir/m" "$manifest"; inspect`,
      /not a control replica opted into/],
    ['echo "{}" >> "$config"; inspect', /configuration differs from the managed installation record/],
    ['DROP_IN=/etc/x.conf; inspect', /not the managed unit/],
    ['MANAGER_ENV=CANAVERAL_CORE_LOSS_TIMING_PROFILE=/x; inspect', /service manager sets a timing profile path/],
    ['printf "CANAVERAL_CORE_LOSS_TIMING_PROFILE=/y\\0" > "$proc/77/environ"; inspect', /daemon process sets a timing profile path/],
    [`printf 'x' | place 1`, /received envelope differs/],
    [`place 0`, /invalid envelope length/],
    [`restart ${'a'.repeat(32)}`, /envelope is not in place/],
    [`place ${size} < "$dir/envelope.json" > /dev/null; restart ${'c'.repeat(32)}`, /restarted since the Mac inspected it/],
    [`place ${size} < "$dir/envelope.json" > /dev/null; LOADED='{"fields":{"condition":"lab_loss_timing_profile_absent"}}'; restart ${'a'.repeat(32)}`,
      /did not load this profile/],
    [`place ${size} < "$dir/envelope.json" > /dev/null; LOADED='${loadedLine({ version: 1 })}'; restart ${'a'.repeat(32)}`,
      /did not load this profile/],
    [`place ${size} < "$dir/envelope.json" > /dev/null; LOADED='${staleLines}'; restart ${'a'.repeat(32)}`,
      /ignored the profile as stale/],
    [`place ${size} < "$dir/envelope.json" > /dev/null; UNIT_STATE=failed; restart ${'a'.repeat(32)}`,
      /did not stay active/],
    [`place ${size} < "$dir/envelope.json" > /dev/null; UNIT_STATE=inactive; restart ${'a'.repeat(32)}`,
      /did not stay active/],
    [`place ${size} < "$dir/envelope.json" > /dev/null; load_wait=2; restart ${'a'.repeat(32)}`, /did not report loading/],
    [`loss_apply_main ${pin} cvl-lab-h1 192.168.104.6 inspect ${installation} ${node(5)} ${boot(5)} 2 ${'a'.repeat(64)} ${'a'.repeat(64)}`,
      /control slot/],
    [`loss_apply_main ${pin} cvl-lab-c1 192.168.104.2 delete ${installation} ${node(1)} ${boot(1)} 2 ${'a'.repeat(64)} ${'a'.repeat(64)}`,
      /unknown apply-timing operation/],
    [`loss_apply_main ${pin} cvl-lab-c1 192.168.104.2 inspect ${installation} ${node(1)} ${boot(1)} 0 ${'a'.repeat(64)} ${'a'.repeat(64)}`,
      /invalid profile identity/],
  ];
  for (const [body, message] of cases) {
    const result = guest(t, body);
    assert.notEqual(result.status, 0, body);
    assert.match(result.stderr, message, body);
    if (!body.includes('restart')) assert.doesNotMatch(result.log, /systemctl restart/, body);
  }
  // A foreign file is never replaced.
  const foreign = guest(t, `install -d -m 0755 "$directory"; echo '{"other":1}' > "$file"; chmod 0644 "$file"
    (place ${size} < "$dir/envelope.json") || true; cat "$file"`);
  assert.equal(foreign.stdout.trim(), '{"other":1}');
});

// Proof 6's three-voter deployment with its spare cvl-lab-c4 staged as a
// learner (node 4, boot 4) that replicates whatever the voters commit.
const receipt3 = () => ({ ...receipt({ voters: 3 }), roster: { membership: { voterSets: [[node(1), node(2), node(3)]] } } });
const spareInspection = (fields = {}) => ({
  build_sha256: pin, address: '192.168.104.5', boot_id: boot(4), active: true,
  identity: { installation_id: installation, node_id: node(4), epoch: 1, replicated: true }, replicated: true,
  pending: false, replacing_build: false, mesh_endpoints: null,
  lab_settings: { lab_raft_cuts: false, lab_loss_timing_profile: true }, lab_guest: true, ...fields,
});
const candidate = Object.freeze({ guest: 'cvl-lab-c4', role: 'control', node_id: node(4), boot_id: boot(4),
  management_ipv4: '192.168.104.5' });
// c4 measures voter bounds only; survivor bounds come from the mesh guests.
function spareMeasurements() {
  const list = [];
  for (const [bound, rule] of Object.entries(boundRules)) {
    const subjects = rule.subjects === 'host' ? [5, 6] : rule.subjects === 'voters' ? [1, 2, 3, 4] : [1, 2, 3, 5, 6];
    for (const n of subjects) list.push(measurement(bound, n));
  }
  return list;
}
const spareExpected = timingSummary(parseLossTimingProfile(profile({ list: spareMeasurements() })));
function spareCluster(scenario = {}, { inspection = spareInspection(), learner } = {}) {
  const peers = Array.from({ length: 4 }, () => ({ directPathVerified: true }));
  const io = cluster({ expected: spareExpected, ...scenario, onStatus(sim, slot, state) {
    state.mesh = { gate: 'open', peers };
    state.lastApplied = 815;
    if (slot.guest === 'cvl-lab-c4') {
      Object.assign(state, { identity: { installation_id: installation, node_id: node(4) }, controlJoinRole: 'learner',
        raftLeader: { status: 'unknown', reason: 'quorum_unavailable' } });
      learner?.(sim, state);
    }
    scenario.onStatus?.(sim, slot, state);
  } });
  io.inspectSpare = async () => { io.calls.push(['inspectSpare']); return inspection; };
  return io;
}

test('phase1 loss timing apply with a candidate learner confirms it before and after and never restarts it', async () => {
  const list = spareMeasurements();
  const spareInput = fields => input({ receipt: receipt3(), profileBytes: profile({ list }), measurementBytes: list,
    candidate, ...fields });
  // The learner catches up one poll after the commit.
  let lag = 1;
  const io = spareCluster({}, { learner(sim, state) {
    if (sim.committed.status === 'applied' && lag-- > 0) state.lossTiming = { status: 'absent' };
  } });
  const result = await applyLossTiming(spareInput(), io, limits);
  assert.equal(result.status, 'applied', result.error);
  assert.deepEqual(result.deployment.voters, 3);
  assert.deepEqual(result.order, ['cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c1']);
  assert.deepEqual(changes(io), ['c2', 'c3', 'c1'].flatMap(slot => [['place', `cvl-lab-${slot}`], ['restart', `cvl-lab-${slot}`]]));
  assert.ok(!io.calls.some(([verb, guest]) => verb !== 'status' && guest === 'cvl-lab-c4'));
  assert.deepEqual(io.calls[0], ['inspectSpare']);
  assert.deepEqual(result.candidate, { ...candidate, role: 'learner' });
  assert.deepEqual(result.measured_voters, ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.deepEqual(Object.keys(result.confirmed), ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  for (const summary of Object.values(result.confirmed)) assert.deepEqual(summary, spareExpected);
  assert.equal(lag, -1, 'the confirmation waited for the learner');

  // A rerun with every voter current still confirms the learner and changes nothing.
  const again = spareCluster({ committed: { ...spareExpected } });
  const rerun = await applyLossTiming(spareInput(), again, limits);
  assert.equal(rerun.status, 'applied', rerun.error);
  assert.equal(rerun.changed, false);
  assert.deepEqual(changes(again), []);
  assert.ok(!again.calls.some(([verb]) => verb === 'inspect'));
  assert.deepEqual(rerun.confirmed['cvl-lab-c4'], spareExpected);
  const behind = spareCluster({ committed: { ...spareExpected } }, { learner(sim, state) { state.lossTiming = { status: 'absent' }; } });
  const waited = await applyLossTiming(spareInput(), behind, limits);
  assert.equal(waited.status, 'unconfirmed');
  assert.deepEqual(waited.observed['cvl-lab-c4'], { status: 'absent' });

  // Before any change: the live spare must still be the candidate.
  for (const [inspection, error] of [
    [spareInspection({ boot_id: boot(9) }), /live spare is not the candidate/],
    [spareInspection({ address: '192.168.104.9' }), /live spare is not the candidate/],
    [spareInspection({ build_sha256: 'c'.repeat(64) }), /staged build/],
    [spareInspection({ active: false }), /service must be active/],
  ]) {
    const refused = spareCluster({}, { inspection });
    await assert.rejects(applyLossTiming(spareInput(), refused, limits), error);
    assert.deepEqual(changes(refused), []);
  }
  for (const [learner, error] of [
    [(sim, state) => { state.controlJoinRole = 'voter'; }, /not learner/],
    [(sim, state) => { state.boot_id = boot(9); }, /candidate's boot or daemon changed/],
  ]) {
    const refused = spareCluster({}, { learner });
    await assert.rejects(applyLossTiming(spareInput(), refused, limits), error);
    assert.deepEqual(changes(refused), []);
  }
  // Without opt-in the spare's receipts are refused as before.
  await assert.rejects(applyLossTiming(spareInput({ candidate: undefined }), spareCluster(), limits), /outside this deployment/);

  // A profile report alone is insufficient if the learner has fallen behind.
  const stalePosition = await applyLossTiming(spareInput(), spareCluster({}, { learner(sim, state) {
    if (sim.committed.status === 'applied') state.lastApplied = 814;
  } }), limits);
  assert.equal(stalePosition.status, 'unconfirmed');

  // A learner promoted or rebooted while confirming aborts after the change.
  for (const [learner, error] of [
    [(sim, state) => { if (sim.committed.status === 'applied') state.controlJoinRole = 'voter'; }, /cvl-lab-c4 became a voter/],
    [(sim, state) => { if (sim.committed.status === 'applied') state.boot_id = boot(9); }, /cvl-lab-c4 booted again/],
  ]) {
    const promoted = await applyLossTiming(spareInput(), spareCluster({}, { learner }), limits);
    assert.equal(promoted.status, 'aborted');
    assert.match(promoted.error, error);
  }
});

test('phase1 spare commands reject an old deployment before inspecting the new guest', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'cvl-spare-receipt.'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const receiptPath = join(dir, 'receipt.json');
  const profilePath = join(dir, 'profile.json');
  const measurement = join(dir, 'measurement.json');
  const output = join(dir, 'output');
  const list = spareMeasurements();
  writeFileSync(profilePath, profile({ list }));
  writeFileSync(measurement, list[0]);
  const spare = '--spare=cvl-lab-c4';
  const calls = [
    [main, ['apply', spare, receiptPath, profilePath, '2', measurement]],
    [plan, ['plan', spare, receiptPath, profilePath, '2', measurement]],
    [compose, [spare, receiptPath, '2', output, measurement]],
    [measure, ['measure', spare, receiptPath, output]],
  ];
  for (const index of [0, 4]) {
    const old = receipt3();
    old.guests[index].guest = old.guests[index].guest.replace('cvl-lab-', 'cnv-lab-');
    writeFileSync(receiptPath, JSON.stringify(old));
    for (const [run, args] of calls) {
      const io = spareCluster();
      await assert.rejects(run(args, { io, log: () => {} }), /managed phase1 slots in order/);
      assert.deepEqual(io.calls, [], args[0]);
    }
  }
});

test('phase1 apply-timing with --spare reads the candidate from the live spare', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'cvl-loss-apply-spare.'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const list = spareMeasurements();
  const paths = list.map((bytes, i) => { const path = join(directory, `m${i}.json`); writeFileSync(path, bytes); return path; });
  writeFileSync(join(directory, 'receipt.json'), JSON.stringify(receipt3()));
  writeFileSync(join(directory, 'profile.json'), profile({ list }));
  let printed;
  const args = ['apply', '--spare=cvl-lab-c4', join(directory, 'receipt.json'), join(directory, 'profile.json'), '2', ...paths];
  const io = spareCluster();
  assert.equal(await main(args, { io, log: text => { printed = text; }, limits }), 0);
  const result = JSON.parse(printed);
  assert.equal(result.status, 'applied');
  assert.deepEqual(result.candidate, { ...candidate, role: 'learner' });
  assert.equal(io.calls.filter(([verb]) => verb === 'inspectSpare').length, 2, 'read for the candidate, then confirmed');
  const plain = spareCluster();
  await assert.rejects(main(args.filter(arg => !arg.startsWith('--spare')), { io: plain, log: () => {}, limits }),
    /outside this deployment/);
  assert.ok(!plain.calls.some(([verb]) => verb === 'inspectSpare'));
  await assert.rejects(main(['apply', '--spare=cvl-lab-c2', ...args.slice(2)], { io: plain, log: () => {}, limits }),
    /takes only cvl-lab-c4/);
});
