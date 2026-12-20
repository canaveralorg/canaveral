// Offline tests for the phase1 netem soak. None starts Lima, a guest or tc.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { assessSoak, runSoak, soakLimits, soakLinkFor, soakPlan, soakProfile } from './soak.mjs';
import { timingSummary } from './loss-timing.mjs';

const guestScript = fileURLToPath(new URL('./soak-guest.sh', import.meta.url));
const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cvl-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const execution = '40000000-0000-0000-0000-000000000001';
const profile = {
  version: 3, provenance: 'measured-lab', evidence: 'synthetic fixture only',
  executions: { [execution]: { slowHostPpm: 990000, fastControllerPpm: 1010000,
    stopHostNs: 500000000, lostHostNs: 250000000, initiationRealNs: 300000000, controllerErrorNs: 5000000 } },
  meshDrain: { slowSurvivorPpm: 990000, fastObserverPpm: 1010000, survivorClockLossNs: 15000000, observerErrorNs: 2000000 },
};
const applied = timingSummary(profile);
const workload = '50000000-0000-0000-0000-000000000001';
const soakId = 'c'.repeat(32);
const qdiscs = [{ kind: 'fq_codel', handle: '0:', parent: null, root: true }];

// Dedicated layout: SSH on its own link, user-v2 gateway .1, guests .2 to .7.
// Shared layout (Lima 2.3.1): SSH over eth0 through gateway .2, guests .1 and .3 to .7.
const dedicatedAddresses = [2, 3, 4, 5, 6, 7];
const sharedAddresses = [1, 3, 4, 5, 6, 7];
const links = {
  dedicated: { iface: 'lima0', link: { mode: 'dedicated', gateway: '192.168.104.1', ssh_client: '192.168.5.2' } },
  shared: { iface: 'eth0', link: { mode: 'shared', gateway: '192.168.104.2', ssh_client: '192.168.104.2' } },
};

function receipt(options = {}, addresses = dedicatedAddresses) {
  return {
    status: 'deployed', build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40),
    installation_id: '30000000-0000-0000-0000-000000000001',
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: false, ...options },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 4 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${addresses[i]}`, mesh: { endpoint: `198.18.124.${i + 1}` },
      ...(i >= 4 && { placement: { roster_loaded: true } }),
    })),
  };
}

test('phase1 soak plan requires default timings, a placed host and a bounded duration', () => {
  const plan = soakPlan(receipt(), 'cvl-lab-h1', workload, 300);
  assert.equal(plan.host.guest, 'cvl-lab-h1');
  assert.deepEqual(plan.guests[0].targets, ['192.168.104.3', '198.18.124.2', '192.168.104.4', '198.18.124.3',
    '192.168.104.5', '198.18.124.4', '192.168.104.6', '198.18.124.5', '192.168.104.7', '198.18.124.6']);
  assert.ok(plan.guests.every(slot => slot.targets.length === 10 &&
    !slot.targets.includes(slot.management_ipv4) && !slot.targets.includes(slot.endpoint)));
  assert.throws(() => soakPlan(receipt({ labLossTiming: true }), 'cvl-lab-h1', workload, 300), /default timings/);
  assert.throws(() => soakPlan(receipt({ labLossTiming: undefined }), 'cvl-lab-h1', workload, 300), /default timings/);
  assert.throws(() => soakPlan(receipt({ protectedHostFailover: false }), 'cvl-lab-h1', workload, 300), /failover/);
  for (const host of ['cvl-lab-c1', 'cvl-lab-h3']) {
    assert.throws(() => soakPlan(receipt(), host, workload, 300), /VM host/);
  }
  const unplaced = receipt();
  delete unplaced.guests[5].placement;
  assert.throws(() => soakPlan(unplaced, 'cvl-lab-h2', workload, 300), /VM host/);
  for (const seconds of [299, 3601, 300.5]) {
    assert.throws(() => soakPlan(receipt(), 'cvl-lab-h1', workload, seconds), /300 to 3600/);
  }
  assert.throws(() => soakPlan(receipt(), 'cvl-lab-h1', 'vm', 300), /UUID/);
  const foreign = receipt();
  foreign.guests[2].guest = 'cvl-lab-x1';
  assert.throws(() => soakPlan(foreign, 'cvl-lab-h1', workload, 300), /six-guest/);
  const shared = receipt();
  shared.guests[3].management_ipv4 = shared.guests[2].management_ipv4;
  assert.throws(() => soakPlan(shared, 'cvl-lab-h1', workload, 300), /six-guest/);
});

test('phase1 soak plan accepts the shared-link addresses and refuses malformed or gateway-ambiguous ones', () => {
  const plan = soakPlan(receipt({}, sharedAddresses), 'cvl-lab-h1', workload, 300);
  assert.deepEqual(plan.guests.map(slot => slot.management_ipv4), sharedAddresses.map(n => `192.168.104.${n}`));
  assert.ok(plan.guests.every(slot => !slot.targets.includes('192.168.104.2') && slot.targets.length === 10));
  assert.ok(plan.guests[1].targets.includes('192.168.104.1'));
  // A receipt with both .1 and .2 has a guest on a gateway address in either layout.
  for (const address of ['192.168.104.2', '192.168.104.0', '192.168.104.255', '192.168.104.02', '192.168.104.1000',
    '192.168.105.3', ' 192.168.104.3', '192.168.104.3/32', '198.18.124.3', '']) {
    const bad = receipt({}, sharedAddresses);
    bad.guests[3].management_ipv4 = address;
    assert.throws(() => soakPlan(bad, 'cvl-lab-h1', workload, 300), /six-guest/, JSON.stringify(address));
  }
  const both = receipt();
  both.guests[5].management_ipv4 = '192.168.104.1';
  assert.throws(() => soakPlan(both, 'cvl-lab-h1', workload, 300), /six-guest/);
});

// A synthetic run: one boot clock per guest equal to the Mac's monotonic
// clock, rounded like /proc/uptime. Every guest call takes 20 ms.
function harness(scenario = {}) {
  const layout = scenario.layout ?? 'dedicated';
  const { iface, link } = links[layout];
  const plan = soakPlan(receipt({}, layout === 'shared' ? sharedAddresses : dedicatedAddresses), 'cvl-lab-h1', workload, 300);
  const calls = [];
  const signals = new EventEmitter();
  const written = {};
  let clock = 5_000_000_000n;
  let now = 0;
  const started = {};
  const healed = {};
  const rounded = () => String(clock - clock % 10_000_000n);
  const stamp = slot => ({ boot: slot.boot_id, boottime_ns: rounded(), realtime_ns: String(1_766_000_000_000_000_000n + clock) });
  const step = () => { clock += 20_000_000n; now += 20; };
  let rounds = 0;
  const io = {
    calls, signals, written,
    hrtime: () => (clock += 1000n),
    now: () => now,
    utc: () => new Date(Number(clock / 1_000_000n)).toISOString(),
    sleep: async (ms, signal) => {
      if (signal?.aborted) return;
      now += ms;
      clock += BigInt(Math.round(ms * 1e6));
    },
    mkdir: path => { calls.push(['mkdir', path]); },
    write: (path, text) => { written[path] = JSON.parse(text); },
    id: () => soakId,
    async deploy(slot, operation, ...args) {
      calls.push(['deploy', slot.guest, operation, ...args]);
      step();
      switch (operation) {
        case 'status':
          if (slot.guest === 'cvl-lab-c1' && started[slot.guest]) {
            rounds++;
            if (rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
            if (rounds === scenario.failRound) throw new Error('Guest transfer or verification failed.');
          }
          return { boot_id: slot.boot_id, service_state: 'active',
            ...(slot.role === 'control' && { raftLeader: { status: 'known', nodeId: node(1), term: 3 },
              lossTiming: scenario.timing ? scenario.timing(slot, rounds) : applied }) };
        case 'proof4-clock':
          return { boot: slot.boot_id, boottime_ns: rounded(), monotonic_ns: String(clock),
            monotonic_after_ns: String(clock + 1n), realtime_ns: stamp(slot).realtime_ns,
            discipline: { tick_us: 10_000, frequency_scaled_ppm: 0, time_daemons: ['systemd-timesyncd'] } };
        case 'proof4-receipts': {
          if (scenario.noGrant) return [];
          const row = (at, extra = {}) => ({ workloadId: workload, executionId: execution, sender: { nodeId: node(5) },
            hostBootId: boot(5), stage: 'renewal', outcome: 'granted', received: { boot_id: slot.boot_id, boot_ns: String(at) },
            grantDeadlineHostBootNs: String(at + 90_000_000_000n), ...extra });
          if (!started[slot.guest]) return [row(clock - 1_000_000_000n)];
          if (slot.guest !== 'cvl-lab-c1') return [];
          const rows = [];
          for (let at = started[slot.guest] + 1_000_000_000n; at < healed[slot.guest]; at += 5_000_000_000n) rows.push(row(at));
          if (scenario.replacement) rows.push(row(started[slot.guest] + 2n, { sender: { nodeId: node(6) }, executionId: '40000000-0000-0000-0000-000000000002' }));
          return rows;
        }
        case 'proof4-supervisor':
          return [{ execution, boot: boot(5), deadline_ns: String((healed['cvl-lab-h1'] ?? clock) + 60_000_000_000n) },
            ...(scenario.stopped && healed['cvl-lab-h1'] ? [{ execution, boot: boot(5), stopped_ns: String(clock) }] : [])];
        case 'proof4-scope':
          return { populated: !(scenario.emptyScope && started['cvl-lab-h1']) };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async soak(slot, operation, ...args) {
      calls.push(['soak', slot.guest, operation, ...args]);
      step();
      switch (operation) {
        case 'check':
          return { guest: slot.guest, iface, address: args[0], link: scenario.checkLink?.(slot) ?? link, qdiscs, at: stamp(slot) };
        case 'start': {
          if (scenario.failStart === slot.guest) throw new Error('Guest transfer or verification failed.');
          const before = stamp(slot);
          started[slot.guest] = BigInt(before.boottime_ns);
          step();
          const receipt = { id: args[1], iface, link, profile: { ...soakProfile }, targets: args.slice(3),
            original_qdiscs: qdiscs, before, after: stamp(slot) };
          scenario.startReceipt?.(slot, receipt);
          return receipt;
        }
        case 'heal':
          healed[slot.guest] = clock;
          return { id: args[1], iface, present: Boolean(started[slot.guest]),
            netem: started[slot.guest] ? { packets: 400, drops: 8 } : null,
            recovery: started[slot.guest] ? { id: args[1], by: 'heal', restored: true, qdiscs_after: qdiscs } : null,
            qdiscs_after: qdiscs, at: stamp(slot) };
        case 'conditions':
          return {
            core: scenario.loss && slot.guest === 'cvl-lab-c1' ? [{ condition: 'protected_host_loss_recorded', node: node(5),
              realtime_us: String((1_766_000_000_000_000_000n + clock) / 1000n) }] : [],
            supervisor: slot.role === 'host' ? [] : null,
          };
        default: throw new Error('unexpected soak operation ' + operation);
      }
    },
  };
  return { io, plan, calls, signals, written };
}

const options = (output, addresses = dedicatedAddresses) =>
  ({ receipt: receipt({ labLossTiming: true }, addresses), hostName: 'cvl-lab-h1', workload, output, seconds: 300,
    timingProfile: Buffer.from(JSON.stringify(profile)) });

test('phase1 soak runner checks every guest before impairing and records both ends of a full run', async () => {
  const { io, calls, signals, written } = harness();
  const evidence = await runSoak(options('/evidence'), io);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result));
  assert.equal(evidence.cleanup_status, 'removed');
  assert.equal(evidence.execution, execution);
  assert.equal(evidence.rounds.length, 300 / soakLimits.round_s);
  assert.equal(evidence.result.renewals.refused, 0);
  assert.ok(evidence.result.renewals.granted > 50);
  const order = calls.map(([, , operation]) => operation);
  assert.ok(order.lastIndexOf('check') < order.indexOf('start'));
  const starts = calls.filter(call => call[2] === 'start');
  assert.equal(starts.length, 6);
  for (const [, guest, , address, id, seconds, ...targets] of starts) {
    const slot = receipt().guests.find(row => row.guest === guest);
    assert.deepEqual([address, id, seconds, targets.length], [slot.management_ipv4, soakId, '300', 10]);
  }
  assert.equal(calls.filter(call => call[2] === 'heal').length, 6);
  for (const guest of ['cvl-lab-h1', 'cvl-lab-c1', 'cvl-lab-c4']) {
    const clock = evidence.clocks[guest];
    assert.ok(!clock.error, clock.error);
    assert.ok(BigInt(clock.impaired_from.earliest_ns) < BigInt(clock.impaired_until.latest_ns));
    assert.ok(evidence.starts[guest].mac_sent_ns && evidence.starts[guest].before.realtime_ns);
    assert.ok(evidence.heals[guest].mac_received_ns && evidence.heals[guest].at.boottime_ns);
  }
  assert.equal(written['/evidence/soak.json'].status, 'passed');
  assert.equal(signals.listenerCount('SIGTERM'), 0);
});

test('phase1 soak binds each round to a measured loss profile for the running execution', async () => {
  const baseline = harness({ timing: () => ({ status: 'absent' }) });
  const unqualified = await runSoak({ ...options('/evidence'), receipt: receipt(), timingProfile: undefined }, baseline.io);
  assert.equal(unqualified.status, 'inconclusive');
  assert.equal(unqualified.loss_timing['cvl-lab-c1'].status, 'absent');
  assert.match(unqualified.result.missing.join(' '), /Failover eligibility/);
  const unknown = harness({ timing: () => undefined });
  await assert.rejects(runSoak(options('/evidence'), unknown.io), /exact measured loss profile/);
  assert.ok(!unknown.calls.some(call => call[2] === 'start'));
  const other = { ...profile, executions: { [node(1)]: profile.executions[execution] } };
  const wrong = harness({ timing: () => timingSummary(other) });
  await assert.rejects(runSoak({ ...options('/evidence'), timingProfile: Buffer.from(JSON.stringify(other)) },
    wrong.io), /does not cover the protected execution/);
  assert.ok(!wrong.calls.some(call => call[2] === 'start'));
  const changed = harness({ timing: (slot, round) => slot.guest === 'cvl-lab-c2' && round === 2
    ? { ...applied, sha256: '0'.repeat(64) } : applied });
  const during = await runSoak(options('/evidence'), changed.io);
  assert.equal(during.status, 'inconclusive');
  assert.match(during.result.missing.join(' '), /no longer confirms the loss profile/);
});

test('phase1 soak runner reports false loss, replacement and stop as failures', async () => {
  for (const [scenario, field] of [[{ loss: true }, 'false_loss'], [{ replacement: true }, 'replacement'],
    [{ emptyScope: true }, 'stop'], [{ stopped: true }, 'stop']]) {
    const { io } = harness(scenario);
    const evidence = await runSoak(options('/evidence'), io);
    assert.equal(evidence.status, 'failed', JSON.stringify(scenario));
    assert.ok(evidence.result[field].length > 0, JSON.stringify(evidence.result));
    assert.equal(evidence.cleanup_status, 'removed');
  }
});

test('phase1 soak runner removes the impairment when interrupted or when a start fails', async () => {
  const interrupted = harness({ interruptAtRound: 3 });
  const evidence = await runSoak(options('/evidence'), interrupted.io);
  assert.equal(evidence.status, 'inconclusive');
  assert.equal(evidence.interrupted.signal, 'SIGTERM');
  assert.ok(evidence.rounds.length <= 3);
  assert.equal(interrupted.calls.filter(call => call[2] === 'heal').length, 6);
  assert.equal(evidence.cleanup_status, 'removed');
  assert.match(evidence.result.missing.join('\n'), /interrupted/);

  const failed = harness({ failStart: 'cvl-lab-c3' });
  const partial = await runSoak(options('/evidence'), failed.io);
  assert.equal(partial.status, 'inconclusive');
  assert.equal(partial.rounds.length, 0);
  assert.deepEqual(failed.calls.filter(call => call[2] === 'heal').map(call => call[1]), names);
  assert.match(partial.result.missing.join('\n'), /cvl-lab-c3: impairment start failed/);

  const gap = await runSoak(options('/evidence'), harness({ failRound: 4 }).io);
  assert.equal(gap.status, 'inconclusive');
  assert.match(gap.result.missing.join('\n'), /Round 3: 1 observation/);
});

test('phase1 soak runner refuses before any change without a live protected execution or default timings', async () => {
  const refused = harness({ noGrant: true });
  await assert.rejects(runSoak(options('/evidence'), refused.io), /no renewal grant/);
  assert.ok(!refused.calls.some(call => call[2] === 'start' || call[2] === 'heal'));
  assert.equal(refused.written['/evidence/soak.json'].status, 'refused');
  const lab = harness();
  await assert.rejects(runSoak({ ...options('/evidence'), timingProfile: undefined }, lab.io), /default timings/);
  await assert.rejects(runSoak({ ...options('/evidence'), receipt: receipt() }, lab.io), /lab loss timing enabled/);
  assert.deepEqual(lab.calls, []);
});

test('phase1 soak runner accepts only a known link whose gateway no start can impair', async () => {
  const shared = harness({ layout: 'shared' });
  const evidence = await runSoak(options('/evidence', sharedAddresses), shared.io);
  assert.equal(evidence.status, 'passed', JSON.stringify(evidence.result));
  const starts = shared.calls.filter(call => call[2] === 'start');
  assert.equal(starts.length, 6);
  assert.ok(starts.every(call => !call.includes('192.168.104.2')));
  assert.ok(Object.values(evidence.checks).every(check => check.link.mode === 'shared' && check.iface === 'eth0'));

  const plan = soakPlan(receipt({}, sharedAddresses), 'cvl-lab-h1', workload, 300);
  const dedicatedPlan = soakPlan(receipt(), 'cvl-lab-h1', workload, 300);
  const check = (iface, link) => ({ iface, link });
  assert.ok(soakLinkFor(check('eth0', links.shared.link), plan.guests));
  assert.ok(soakLinkFor(check('lima0', links.dedicated.link), dedicatedPlan.guests));
  for (const [value, guests] of [
    [check('lima0', links.shared.link), plan.guests],
    [check('eth0', { ...links.shared.link, gateway: '192.168.104.1' }), plan.guests],
    [check('eth0', { ...links.shared.link, ssh_client: '192.168.104.3' }), plan.guests],
    [check('eth0', { ...links.shared.link, extra: true }), plan.guests],
    [check('eth0', { ...links.shared.link, mode: 'bridged' }), plan.guests],
    [check('lima0', { ...links.dedicated.link, gateway: '192.168.104.2' }), dedicatedPlan.guests],
    [check('lima0', { ...links.dedicated.link, ssh_client: '192.168.104.3' }), dedicatedPlan.guests],
    [check('lima0', { ...links.dedicated.link, ssh_client: 1 }), dedicatedPlan.guests],
    // The receipt's guests own .2 here, so a shared-link gateway would be a target.
    [check('eth0', links.shared.link), dedicatedPlan.guests],
    // The receipt's guests own .1 here, so a dedicated-link gateway would be a target.
    [check('lima0', links.dedicated.link), plan.guests],
    [check('eth0', null), plan.guests], [{}, plan.guests], [undefined, plan.guests],
  ]) assert.equal(soakLinkFor(value, guests), false, JSON.stringify(value));

  const refused = harness({ checkLink: slot => slot.guest === 'cvl-lab-c3' ? { ...links.dedicated.link, gateway: '192.168.104.4' } : undefined });
  await assert.rejects(runSoak(options('/evidence'), refused.io), /cvl-lab-c3: the preflight reported an unexpected user-v2 link/);
  assert.ok(!refused.calls.some(call => call[2] === 'start' || call[2] === 'heal'));

  for (const change of [
    receipt => { receipt.link = links.shared.link; },
    receipt => { receipt.targets = [...receipt.targets.slice(1), '192.168.104.1']; },
    receipt => { receipt.original_qdiscs = []; },
    receipt => { receipt.iface = 'eth1'; },
  ]) {
    const odd = harness({ startReceipt: (slot, receipt) => { if (slot.guest === 'cvl-lab-c2') change(receipt); } });
    const partial = await runSoak(options('/evidence'), odd.io);
    assert.equal(partial.status, 'inconclusive');
    assert.equal(partial.rounds.length, 0);
    assert.match(partial.result.missing.join('\n'), /cvl-lab-c2: impairment start failed: unexpected receipt/);
    assert.equal(odd.calls.filter(call => call[2] === 'heal').length, 6);
  }
});

test('phase1 soak assessment needs every observation for a pass', () => {
  const plan = soakPlan(receipt(), 'cvl-lab-h1', workload, 300);
  const at = n => ({ boot: '', boottime_ns: String(n), realtime_ns: String(1_766_000_000_000_000_000n + BigInt(n)) });
  const base = () => ({
    host: plan.host, workload, execution, controls: plan.controls, guests: plan.guests, seconds: 300, expectedTiming: applied,
    rounds: Array.from({ length: 20 }, (_, index) => ({ index, guests: plan.guests.map(slot =>
      ({ boot_id: slot.boot_id, service_state: 'active', lossTiming: applied })), scope: { populated: true } })),
    starts: Object.fromEntries(plan.guests.map(slot => [slot.guest,
      { profile: soakProfile, before: { ...at(1_000_000_000), boot: slot.boot_id } }])),
    heals: Object.fromEntries(plan.guests.map(slot => [slot.guest,
      { present: true, netem: { packets: 10 }, recovery: { by: 'heal', restored: true, qdiscs_after: qdiscs },
        qdiscs_after: qdiscs, at: { ...at(400_000_000_000), boot: slot.boot_id } }])),
    checks: Object.fromEntries(plan.guests.map(slot => [slot.guest, { qdiscs }])),
    receipts: Object.fromEntries(plan.controls.map(slot => [slot.guest, slot.guest !== 'cvl-lab-c1' ? [] : [
      { workloadId: workload, executionId: execution, sender: { nodeId: node(5) }, stage: 'renewal', outcome: 'granted',
        received: { boot_id: slot.boot_id, boot_ns: '2000000000' } },
      { workloadId: workload, executionId: execution, sender: { nodeId: node(5) }, stage: 'renewal', outcome: 'granted',
        received: { boot_id: slot.boot_id, boot_ns: '7000000000' } }]])),
    conditions: Object.fromEntries(plan.guests.map(slot => [slot.guest, { core: [], supervisor: slot.role === 'host' ? [] : null }])),
    supervisor: [{ execution, boot: boot(5), deadline_ns: '450000000000' }],
    finalScope: { populated: true }, clocks: {}, interrupted: false,
  });
  const result = assessSoak(base());
  assert.equal(result.verdict, 'passed', result.missing.join('\n'));
  assert.deepEqual(result.renewals, { granted: 2, refused: 0, max_grant_gap_ns: { 'cvl-lab-c1': '5000000000' } });

  const gaps = [
    [sample => { sample.heals['cvl-lab-c2'].present = false; }, /gone before the soak ended/],
    [sample => { Object.assign(sample.heals['cvl-lab-c2'], { present: false, recovery: { by: 'timer', restored: true } }); },
      /cvl-lab-c2: the impairment was gone before the soak ended \(removed by timer\)/],
    [sample => { sample.heals['cvl-lab-c2'].recovery.restored = false; }, /cvl-lab-c2: removal did not restore the original qdiscs/],
    [sample => { sample.heals['cvl-lab-c2'].recovery = null; }, /cvl-lab-c2: removal did not restore the original qdiscs/],
    [sample => { sample.heals['cvl-lab-c2'].netem = { packets: 0 }; }, /no impaired packets/],
    [sample => { sample.heals['cvl-lab-h2'].qdiscs_after = []; }, /qdiscs after removal differ/],
    [sample => { delete sample.heals['cvl-lab-c3']; }, /removal was not confirmed/],
    [sample => { sample.receipts['cvl-lab-c2'] = undefined; }, /no heartbeat receipts/],
    [sample => { sample.conditions['cvl-lab-c4'] = undefined; }, /no daemon loss conditions/],
    [sample => { sample.conditions['cvl-lab-h1'].supervisor = undefined; }, /no supervisor records/],
    [sample => { sample.supervisor = undefined; }, /No supervisor evidence/],
    [sample => { sample.supervisor[0].deadline_ns = '300000000000'; }, /extends past the end/],
    [sample => { sample.finalScope = { error: 'timeout' }; }, /final VM scope/],
    [sample => { sample.rounds.length = 10; }, /10 of 20 observation rounds/],
    [sample => { sample.rounds[2].scope = { error: 'timeout' }; }, /Round 2: 1 observation/],
    [sample => { sample.receipts['cvl-lab-c1'] = []; }, /No renewal grant/],
    [sample => { sample.clocks['cvl-lab-h1'] = { error: 'guest suspend' }; }, /clock calibration guest suspend/],
    [sample => { sample.starts['cvl-lab-c1'].profile = { netem: 'delay 1ms' }; }, /unexpected netem profile/],
  ];
  for (const [change, message] of gaps) {
    const sample = base();
    change(sample);
    const outcome = assessSoak(sample);
    assert.equal(outcome.verdict, 'inconclusive', message.source);
    assert.match(outcome.missing.join('\n'), message);
  }

  for (const condition of ['no_qualified_timing_profile', 'loss_timing_profile_lab_only',
    'loss_timing_profile_incomplete', 'loss_raft_admission_refused']) {
    const sample = base();
    sample.conditions['cvl-lab-c2'].core = [{ condition, node: node(5), realtime_us: '1766000001000000' }];
    const blocked = assessSoak(sample);
    assert.equal(blocked.verdict, condition === 'loss_raft_admission_refused' ? 'passed' : 'inconclusive');
    assert.equal(blocked.blocked_loss.length, 1);
    assert.deepEqual(blocked.false_loss, [], 'refusal is distinct from a recorded loss');
    const unqualified = assessSoak({ ...sample, expectedTiming: undefined });
    assert.equal(unqualified.verdict, 'inconclusive');
    assert.equal(unqualified.blocked_loss.length, 1);
    sample.conditions['cvl-lab-c2'].core.push({ condition: 'protected_host_loss_recorded',
      node: node(5), realtime_us: '1766000002000000' });
    assert.equal(assessSoak(sample).verdict, 'failed', 'a recorded loss still fails the run');
    delete sample.starts['cvl-lab-c2'];
    assert.equal(assessSoak(sample).verdict, 'inconclusive', 'preflight history cannot prove an in-window fault');
  }
  const suspect = base();
  suspect.conditions['cvl-lab-c1'].core = [{ condition: 'protected_host_suspect', node: node(5), realtime_us: '1766000001000000' }];
  suspect.conditions['cvl-lab-c2'].core = [{ condition: 'protected_host_loss_recorded', node: node(5), realtime_us: '1766000000000000' }];
  const early = assessSoak(suspect);
  assert.equal(early.verdict, 'passed', 'a loss before the impairment and a suspicion do not fail the soak');
  assert.equal(early.suspects.length, 1);
  const untimed = base();
  untimed.conditions['cvl-lab-c2'].core = [{ condition: 'protected_vm_replacement', node: node(5) }];
  assert.equal(assessSoak(untimed).verdict, 'failed');
  const rebooted = base();
  rebooted.rounds[5].guests[1] = { boot_id: boot(9), service_state: 'active' };
  assert.deepEqual(assessSoak(rebooted).disruption, ['Round 5: cvl-lab-c2 boot or daemon changed.']);
  // A reboot clears the impairment; the guest's heal reports the new boot.
  const restarted = base();
  Object.assign(restarted.heals['cvl-lab-c3'], { present: false, recovery: null, at: { ...at(400_000_000_000), boot: boot(9) } });
  const afterBoot = assessSoak(restarted);
  assert.equal(afterBoot.verdict, 'failed');
  assert.deepEqual(afterBoot.disruption, ['cvl-lab-c3: guest boot changed during the soak.']);
});

// Source the guest script with stubbed system tools. Bash functions shadow
// tc, ip, systemd-run, systemctl, journalctl and date. tc keeps the root
// qdisc in $dir/root and the applied filters in $dir/filters, and prints the
// JSON and u32 text shapes iproute2 does; environment variables bend them.
const sharedRoute = address =>
  JSON.stringify([{ dst: 'default', gateway: '192.168.104.2', dev: 'eth0', protocol: 'dhcp', prefsrc: address, metric: 100, flags: [] }]);

function guest(t, body, { layout = 'dedicated', address = '192.168.104.6', root = 'fq_codel 0:', ssh, route, addresses, env = {} } = {}) {
  const directory = mkdtempSync('/tmp/cvl-soak-guest.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  mkdirSync(join(directory, 'proc/sys/kernel/random'), { recursive: true });
  writeFileSync(join(directory, 'proc/uptime'), '1234.56 9.00\n');
  writeFileSync(join(directory, 'proc/sys/kernel/random/boot_id'), `${boot(5)}\n`);
  writeFileSync(join(directory, 'marker'), '');
  writeFileSync(join(directory, 'owner'), JSON.stringify({ build_sha256: 'a'.repeat(64), guest: 'cvl-lab-h1', address }));
  writeFileSync(join(directory, 'root'), root);
  const shared = layout === 'shared';
  const stub = {
    ADDRESSES: JSON.stringify(addresses ?? (shared
      ? [{ ifname: 'eth0', addr_info: [{ local: address, prefixlen: 24 }] }]
      : [{ ifname: 'lima0', addr_info: [{ local: address, prefixlen: 24 }] },
        { ifname: 'eth0', addr_info: [{ local: '192.168.5.15', prefixlen: 24 }] }])),
    ROUTE: route ?? (shared ? sharedRoute(address) : JSON.stringify([{ dst: 'default', gateway: '192.168.5.2', dev: 'eth0' }])),
  };
  const result = spawnSync('bash', ['-c', `
    source "$1"
    dir=$2
    proc=$dir/proc marker=$dir/marker owner=$dir/owner state=$dir/state
    SSH_CONNECTION=$3
    log() { printf '%s\\n' "$*" >> "$dir/log"; }
    date() { echo 1766000000123456789; }
    modinfo() { echo /lib/modules/sch_netem.ko; }
    ip() {
      case "$*" in
        '-j -4 address show scope global') printf '%s\\n' "$ADDRESSES" ;;
        '-j -4 route get '*) echo '[{"dev":"eth0"}]' ;;
        '-j -4 route show default') printf '%s\\n' "$ROUTE" ;;
        *) return 9 ;;
      esac
    }
    tc() {
      local kind handle target priomap
      case "$1 $2 \${3:-}" in
        '-j qdisc show'|'-s -j qdisc')
          [[ \${TC_SHOW_FAIL:-} != 1 ]] || return 2
          read -r kind handle < "$dir/root"
          if [[ $kind != prio && -n \${PRE_JSON:-} ]]; then printf '%s\\n' "$PRE_JSON"; return; fi
          if [[ $kind == prio && -n \${APPLIED_JSON:-} ]]; then printf '%s\\n' "$APPLIED_JSON"; return; fi
          printf '[{"kind":"%s","handle":"%s","root":true,"packets":40,"drops":1' "$kind" "$handle"
          if [[ $kind == prio ]]; then
            priomap=\${PRIOMAP:-1,2,2,2,1,2,0,0,1,1,1,1,1,1,1,1}
            printf ',"options":{"bands":%s,"priomap":[%s],"multiqueue":false}}' "\${BANDS:-4}" "$priomap"
            printf ',{"kind":"netem","handle":"c5a2:","parent":"%s","packets":40,"drops":1}' "\${NETEM_PARENT:-c5a1:4}"
            printf '%s' "\${EXTRA_QDISC:-}"
          else
            printf '}'
          fi
          printf ']\\n' ;;
        '-batch '*)
          log "tc batch"; cat "$2" >> "$dir/log"
          [[ \${TC_FAIL:-} != 1 ]] || return 1
          echo 'prio c5a1:' > "$dir/root"
          sed -n 's/^filter add .* match ip dst \\([0-9.]*\\)\\/32 .*/\\1/p' "$2" > "$dir/filters"
          [[ \${TC_PARTIAL:-} != 1 ]] ;;
        'filter show dev')
          [[ \${FILTER_FAIL:-} != 1 && $5 == parent && $6 == c5a1: ]] || return 2
          echo 'filter protocol ip pref 1 u32 chain 0 '
          echo 'filter protocol ip pref 1 u32 chain 0 fh 800: ht divisor 1 '
          while read -r target; do
            [[ \${DROP_FILTER:-} != "$target" ]] || continue
            echo "filter protocol ip pref 1 u32 chain 0 fh 800::800 order 2048 key ht 800 bkt 0 flowid \${FILTER_FLOWID:-c5a1:4} not_in_hw "
            echo "  match $(hex_ip "$target")/\${FILTER_MASK:-ffffffff} at \${FILTER_OFF:-16}"
          done < "$dir/filters"
          printf '%b' "\${EXTRA_FILTER:-}" ;;
        'qdisc del dev') log "tc $*"; [[ \${TC_DEL_FAIL:-} != 1 ]] || return 2; echo "\${RESTORE_ROOT:-fq_codel 0:}" > "$dir/root" ;;
        *) return 9 ;;
      esac
    }
    systemd-run() { log "systemd-run $*"; [[ \${TIMER_FAIL:-} != 1 ]] && echo loaded > "$dir/timer"; }
    systemctl() {
      if [[ $1 == show ]]; then cat "$dir/timer" 2>/dev/null || echo not-found; else log "systemctl $*"; rm -f "$dir/timer"; fi
    }
    ${body}
  `, 'bash', guestScript, directory, ssh ?? (shared ? `192.168.104.2 40000 ${address} 22` : '192.168.5.2 40000 192.168.5.15 22')],
  { encoding: 'utf8', env: { ...process.env, ...stub, ...env } });
  let log = '';
  try { log = spawnSync('cat', [join(directory, 'log')], { encoding: 'utf8' }).stdout; } catch {}
  return { ...result, log, directory };
}

const peers = '192.168.104.2 198.18.124.1 192.168.104.7 198.18.124.6';
const sharedPeers = '192.168.104.1 198.18.124.1 192.168.104.7 198.18.124.6';
const pin = 'a'.repeat(64);
const defaultQdiscs = [{ kind: 'fq_codel', handle: '0:', parent: null, root: true }];
const noChange = (result, label) => assert.doesNotMatch(result.log, /systemd-run|tc /, label);

test('phase1 soak guest registers its timer first and impairs only cluster peers on a default root', t => {
  const started = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers}
    bash -n "$state/cleanup"; cat "$state/active"; cat "$state/cleanup" | grep -c 'handle=c5a1'`);
  assert.equal(started.status, 0, started.stderr);
  const receipt = JSON.parse(started.stdout.split('\n')[0]);
  assert.equal(receipt.profile.netem, soakProfile.netem);
  assert.deepEqual(receipt.targets, peers.split(' '));
  assert.deepEqual(receipt.link, links.dedicated.link);
  assert.deepEqual(receipt.original_qdiscs, defaultQdiscs);
  assert.equal(receipt.cleanup_after_s, 300 + soakLimits.cleanup_margin_s);
  assert.equal(receipt.before.boottime_ns, '1234560000000');
  assert.match(started.stdout, new RegExp(`${soakId} lima0`));
  const lines = started.log.trim().split('\n');
  assert.match(lines[0], new RegExp(`^systemd-run --quiet --collect --unit=canaveral-lab-soak-${soakId} --on-active=390s .* /bin/bash .*/state/cleanup ${soakId}$`));
  assert.equal(lines[1], 'tc batch');
  assert.equal(lines[2], 'qdisc add dev lima0 root handle c5a1: prio bands 4 priomap 1 2 2 2 1 2 0 0 1 1 1 1 1 1 1 1');
  assert.equal(lines[3], `qdisc add dev lima0 parent c5a1:4 handle c5a2: netem ${soakProfile.netem}`);
  assert.deepEqual(lines.slice(4), peers.split(' ').map(peer =>
    `filter add dev lima0 parent c5a1: protocol ip prio 1 u32 match ip dst ${peer}/32 flowid c5a1:4`));

  const failed = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, { env: { TC_FAIL: '1' } });
  assert.notEqual(failed.status, 0);
  assert.match(failed.stderr, /partial change was removed/);
  assert.match(failed.log, new RegExp(`systemctl stop canaveral-lab-soak-${soakId}.timer`));
});

test('phase1 soak guest refuses unowned slots, other root qdiscs, SSH on the link and invalid peers', t => {
  const cases = [
    [`start ${pin} cvl-lab-h2 192.168.104.6 ${soakId} 300 ${peers}`, {}, /not the deployed slot/],
    [`start ${'f'.repeat(64)} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, {}, /not the deployed slot/],
    [`start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, { root: 'netem 8001:' }, /non-default root qdisc/],
    [`start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, { ssh: '192.168.104.1 4000 192.168.104.6 22' }, /SSH gateway/],
    [`start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 192.168.104.6`, {}, /invalid soak peer/],
    [`start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 10.0.0.1`, {}, /invalid soak peer/],
    // On a dedicated link .1 is Lima's gateway: never a peer or a guest.
    [`start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 192.168.104.1 192.168.104.7`, {}, /refusing to impair the user-v2 gateway/],
    [`start ${pin} cvl-lab-h1 192.168.104.1 ${soakId} 300 192.168.104.7`, { address: '192.168.104.1' }, /management address is the user-v2 gateway/],
    [`start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 299 ${peers}`, {}, /invalid soak duration/],
    [`mkdir "$state"; start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, {}, /earlier soak is still recorded/],
    [`start ${pin} cvl-lab-h1 192.168.104.9 ${soakId} 300 ${peers}`, {}, /deployed slot|exactly one user-v2 interface/],
    [`rm "$marker"; check ${pin} cvl-lab-h1 192.168.104.6`, {}, /managed, provisioned/],
  ];
  for (const [body, options, message] of cases) {
    const result = guest(t, body, options);
    assert.notEqual(result.status, 0, body);
    assert.match(result.stderr, message, body);
    noChange(result, body);
  }
  const checked = guest(t, `check ${pin} cvl-lab-h1 192.168.104.6`);
  assert.equal(checked.status, 0, checked.stderr);
  assert.deepEqual(JSON.parse(checked.stdout).qdiscs, defaultQdiscs);
  assert.deepEqual(JSON.parse(checked.stdout).link, links.dedicated.link);
});

test('phase1 soak guest on a shared user-v2 link never impairs the observed SSH gateway', t => {
  const checked = guest(t, `check ${pin} cvl-lab-h1 192.168.104.6`, { layout: 'shared' });
  assert.equal(checked.status, 0, checked.stderr);
  assert.deepEqual(JSON.parse(checked.stdout), { guest: 'cvl-lab-h1', iface: 'eth0', address: '192.168.104.6',
    link: links.shared.link, qdiscs: defaultQdiscs, at: JSON.parse(checked.stdout).at });

  const started = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${sharedPeers}`, { layout: 'shared' });
  assert.equal(started.status, 0, started.stderr);
  const receipt = JSON.parse(started.stdout);
  assert.deepEqual(receipt.link, links.shared.link);
  assert.equal(receipt.iface, 'eth0');
  const filters = started.log.split('\n').filter(line => line.startsWith('filter add'));
  assert.deepEqual(filters, sharedPeers.split(' ').map(peer =>
    `filter add dev eth0 parent c5a1: protocol ip prio 1 u32 match ip dst ${peer}/32 flowid c5a1:4`));
  assert.ok(!started.log.includes('192.168.104.2'), 'nothing names the SSH gateway');
  assert.match(started.log, /prio bands 4 priomap 1 2 2 2 1 2 0 0 1 1 1 1 1 1 1 1$/m);

  // Lima gives the shared layout's first guest .1; only there is it a peer and an owner.
  const first = guest(t, `start ${pin} cvl-lab-h1 192.168.104.1 ${soakId} 300 192.168.104.3 198.18.124.2`,
    { layout: 'shared', address: '192.168.104.1' });
  assert.equal(first.status, 0, first.stderr);

  // Every user-v2 address is a valid peer except the guest's own and the observed gateway.
  const sweep = guest(t, `soak_link eth0 192.168.104.6
    for n in $(seq 0 256); do
      if (valid_peers 192.168.104.6 192.168.104.$n && safe_peers 192.168.104.$n) 2>/dev/null; then echo "ok $n"; fi
    done`, { layout: 'shared' });
  assert.equal(sweep.status, 0, sweep.stderr);
  assert.deepEqual(sweep.stdout.trim().split('\n').map(line => Number(line.split(' ')[1])),
    Array.from({ length: 254 }, (_, i) => i + 1).filter(n => n !== 2 && n !== 6));

  const route = changes => JSON.stringify([{ ...JSON.parse(sharedRoute('192.168.104.6'))[0], ...changes }]);
  const cases = [
    [{ ssh: '192.168.104.1 40000 192.168.104.6 22' }, /SSH gateway on the shared link/],
    [{ ssh: '192.168.104.3 40000 192.168.104.6 22' }, /SSH gateway on the shared link/],
    [{ ssh: '192.168.104.2 40000 192.168.104.7 22' }, /SSH gateway on the shared link/],
    [{ ssh: '192.168.5.2 40000 192.168.104.6 22' }, /SSH gateway on the shared link/],
    [{ ssh: '::ffff:192.168.104.2 40000 192.168.104.6 22' }, /SSH gateway on the shared link/],
    [{ ssh: '192.168.104.2 40000 192.168.104.6 2222' }, /SSH endpoints/],
    [{ ssh: '192.168.104.2 0 192.168.104.6 22' }, /SSH endpoints/],
    [{ ssh: '192.168.104.2 70000 192.168.104.6 22' }, /SSH endpoints/],
    [{ ssh: '192.168.104.2 40000 192.168.104.6 22 x' }, /SSH endpoints/],
    [{ ssh: '192.168.104.2  40000 192.168.104.6 22' }, /SSH endpoints/],
    [{ ssh: '' }, /SSH endpoints/],
    [{ route: route({ gateway: '192.168.104.1' }) }, /sole default route/],
    [{ route: route({ dev: 'lima0' }) }, /sole default route/],
    [{ route: route({ prefsrc: '192.168.104.7' }) }, /sole default route/],
    [{ route: route({ gateway: undefined, nexthops: [{ gateway: '192.168.104.2', dev: 'eth0' }] }) }, /sole default route/],
    [{ route: JSON.stringify([...JSON.parse(route({})), { ...JSON.parse(route({}))[0], metric: 200 }]) }, /sole default route/],
    [{ route: '[]' }, /sole default route/],
    [{ route: 'not json' }, /sole default route/],
    [{ addresses: [{ ifname: 'lima0', addr_info: [{ local: '192.168.104.6', prefixlen: 24 }] }] }, /SSH gateway on the shared link/],
  ];
  for (const [options, message] of cases) {
    const result = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${sharedPeers}`, { layout: 'shared', ...options });
    assert.notEqual(result.status, 0, JSON.stringify(options));
    assert.match(result.stderr, message, JSON.stringify(options));
    noChange(result, JSON.stringify(options));
  }
  // The gateway as a peer, as the guest itself, and malformed peer identities.
  const peerCases = [
    [`192.168.104.2`, /refusing to impair the user-v2 gateway or SSH client 192.168.104.2/],
    [`192.168.104.7 192.168.104.2`, /refusing to impair the user-v2 gateway/],
    ...['192.168.104.02', '192.168.104.0', '192.168.104.255', '192.168.104.1000', '192.168.104.3/32',
      '192.168.104.0/24', '198.18.124.7', '198.18.124.0', '::1', '"192.168.104.3 "', '" 192.168.104.3"', '""',
      '"192.168.104.3\n"', '192.168.104.7 192.168.104.7', '192.168.104.6', '192.168.104.x', '-1']
      .map(peer => [peer, /invalid soak peer/]),
    [Array.from({ length: 11 }, (_, i) => `192.168.104.${i + 10}`).join(' '), /one to ten peer/],
  ];
  for (const [peer, message] of peerCases) {
    const result = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peer}`, { layout: 'shared' });
    assert.notEqual(result.status, 0, peer);
    assert.match(result.stderr, message, peer);
    noChange(result, peer);
  }
  const gateway = guest(t, `start ${pin} cvl-lab-h1 192.168.104.2 ${soakId} 300 192.168.104.7`,
    { layout: 'shared', address: '192.168.104.2' });
  assert.match(gateway.stderr, /management address is the user-v2 gateway/);
  noChange(gateway, 'gateway owner');
});

test('phase1 soak guest refuses tc errors and unexpected qdisc or filter shapes', t => {
  const run = (env, extra = '') => guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${sharedPeers}${extra}`,
    { layout: 'shared', env });
  // Before any change.
  for (const [env, message] of [
    [{ TC_SHOW_FAIL: '1' }, /cannot read the user-v2 qdiscs/],
    [{ PRE_JSON: '{"kind":"fq_codel","handle":"0:","root":true}' }, /cannot read the user-v2 qdiscs/],
    [{ PRE_JSON: 'garbage' }, /cannot read the user-v2 qdiscs/],
    [{ PRE_JSON: '[{"kind":"fq_codel","handle":"0:","root":true},{"kind":"fq_codel","handle":"0:","root":true}]' }, /non-default root qdisc on eth0: invalid/],
    [{ PRE_JSON: '[]' }, /non-default root qdisc on eth0: invalid/],
    [{ PRE_JSON: '[{"kind":"prio","handle":"c5a1:","root":true}]' }, /non-default root qdisc/],
    [{ TIMER_FAIL: '1' }, /could not register the cleanup timer/],
  ]) {
    const result = run(env, '; test ! -e "$state"');
    assert.notEqual(result.status, 0, JSON.stringify(env));
    assert.match(result.stderr, message, JSON.stringify(env));
    assert.doesNotMatch(result.log, /tc /, JSON.stringify(env));
  }
  // After the timer: each applied shape that could reach the default bands,
  // match more than one peer or match the gateway is rolled back.
  const gatewayFilter = 'filter protocol ip pref 1 u32 chain 0 fh 800::801 order 2049 key ht 800 bkt 0 flowid c5a1:4 \\n  match c0a86802/ffffffff at 16\\n';
  for (const env of [
    { TC_PARTIAL: '1' },
    { PRIOMAP: '1,2,2,2,1,2,0,0,1,1,1,1,1,1,1,3' },
    { PRIOMAP: '1,2,2' },
    { PRIOMAP: '"1","2","2","2","1","2","0","0","1","1","1","1","1","1","1","1"' },
    { BANDS: '3' },
    { NETEM_PARENT: 'c5a1:1' },
    { NETEM_PARENT: 'root' },
    { EXTRA_QDISC: ',{"kind":"netem","handle":"8001:","parent":"c5a1:2"}' },
    { EXTRA_QDISC: ',{"kind":"pfifo","handle":"8002:","parent":"8001:1"}' },
    { APPLIED_JSON: '[{"kind":"prio","handle":"c5a1:","root":true}]' },
    { EXTRA_FILTER: gatewayFilter },
    { EXTRA_FILTER: '  match c0a86803/ffffffff at 16\\n' },
    { FILTER_MASK: 'ffffff00' },
    { FILTER_OFF: '12' },
    { FILTER_FLOWID: 'c5a1:1' },
    { DROP_FILTER: '192.168.104.7' },
    { FILTER_FAIL: '1' },
  ]) {
    const result = run(env, '; echo unreachable');
    assert.notEqual(result.status, 0, JSON.stringify(env));
    assert.doesNotMatch(result.stdout, /unreachable/);
    assert.match(result.stderr, /(tc refused the soak qdiscs|differ from the plan); the partial change was removed/, JSON.stringify(env));
    assert.match(result.log, /tc qdisc del dev eth0 root/, JSON.stringify(env));
    assert.match(result.log, new RegExp(`systemctl stop canaveral-lab-soak-${soakId}.timer`), JSON.stringify(env));
  }
  // A failed or unverifiable rollback keeps the timer.
  for (const env of [{ TC_PARTIAL: '1', TC_DEL_FAIL: '1' }, { APPLIED_JSON: '{}' }]) {
    const stuck = run(env);
    assert.match(stuck.stderr, new RegExp(`removal failed, so canaveral-lab-soak-${soakId}.timer still removes it`));
    assert.doesNotMatch(stuck.log, /systemctl stop/);
  }
  // A failed heal keeps the timer and the record.
  const unhealed = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${sharedPeers} >/dev/null
    TC_DEL_FAIL=1; ! (heal 192.168.104.6 ${soakId}); cat "$state/active"; cat "$dir/timer"`, { layout: 'shared' });
  assert.equal(unhealed.status, 0, unhealed.stderr);
  assert.match(unhealed.stderr, /could not remove the soak qdiscs; retry heal/);
  assert.match(unhealed.stdout, new RegExp(`${soakId} eth0\nloaded`));
  assert.doesNotMatch(unhealed.log, /systemctl stop/);
});

test('phase1 soak guest cleanup removes only its own root and heal reports netem counters', t => {
  const healed = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers} >/dev/null
    heal 192.168.104.6 ${soakId}; test ! -e "$state"`);
  assert.equal(healed.status, 0, healed.stderr);
  const receipt = JSON.parse(healed.stdout);
  assert.equal(receipt.present, true);
  assert.equal(receipt.netem.packets, 40);
  assert.deepEqual(receipt.qdiscs_after, defaultQdiscs);
  assert.deepEqual(receipt.recovery, { id: soakId, by: 'heal', restored: true, qdiscs_after: defaultQdiscs });
  assert.match(healed.log, new RegExp(`tc qdisc del dev lima0 root\nsystemctl stop canaveral-lab-soak-${soakId}.timer`));

  // The timer's script ignores another soak's record and someone else's root.
  const other = guest(t, `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${peers} >/dev/null
    export dir; export -f tc log
    bash "$state/cleanup" ${'d'.repeat(32)}; test -e "$state/active"
    echo 'netem 8001:' > "$dir/root"
    ! bash "$state/cleanup" ${soakId}; test -e "$state/active"; cat "$dir/root"`);
  assert.equal(other.status, 0, other.stderr);
  assert.doesNotMatch(other.log, /qdisc del/);
  assert.match(other.stdout, /netem 8001:/);
  assert.match(other.stderr, /could not restore the default root qdisc/);

  const repeated = guest(t, `heal 192.168.104.6 ${soakId}`);
  assert.equal(repeated.status, 0, repeated.stderr);
  assert.equal(JSON.parse(repeated.stdout).present, false);
  assert.equal(JSON.parse(repeated.stdout).recovery, null);
  const orphan = guest(t, `heal 192.168.104.6 ${soakId}`, { root: 'prio c5a1:' });
  assert.notEqual(orphan.status, 0);
  assert.match(orphan.stderr, /has no record/);
});

test('phase1 soak guest records every recovery of the original qdiscs', t => {
  const start = `start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${sharedPeers} >/dev/null`;
  // The timer removed it first: heal reports that, then clears the record.
  const timed = guest(t, `${start}
    export dir; export -f tc log; bash "$state/cleanup" ${soakId} >&2; rm -f "$dir/timer"
    test ! -e "$state/active"; heal 192.168.104.6 ${soakId}; test ! -e "$state"`, { layout: 'shared' });
  assert.equal(timed.status, 0, timed.stderr);
  assert.match(timed.stderr, new RegExp(`id=${soakId} removed by timer; original qdiscs restored: true`));
  const byTimer = JSON.parse(timed.stdout);
  assert.equal(byTimer.present, false);
  assert.deepEqual(byTimer.recovery, { id: soakId, by: 'timer', restored: true, qdiscs_after: defaultQdiscs });

  // A rolled-back start leaves its recovery for the runner's heal.
  const rolled = guest(t, `! (start ${pin} cvl-lab-h1 192.168.104.6 ${soakId} 300 ${sharedPeers})
    heal 192.168.104.6 ${soakId}`, { layout: 'shared', env: { PRIOMAP: '3,3,3,3,3,3,3,3,3,3,3,3,3,3,3,3' } });
  assert.equal(rolled.status, 0, rolled.stderr);
  assert.equal(JSON.parse(rolled.stdout).recovery.by, 'rollback');

  // The kernel restored a default root of another kind: recorded, not hidden.
  const changed = guest(t, `${start}; heal 192.168.104.6 ${soakId}`, { layout: 'shared', env: { RESTORE_ROOT: 'pfifo_fast 0:' } });
  assert.equal(changed.status, 0, changed.stderr);
  const after = JSON.parse(changed.stdout);
  assert.equal(after.recovery.restored, false);
  assert.deepEqual(after.qdiscs_after, [{ kind: 'pfifo_fast', handle: '0:', parent: null, root: true }]);

  // A reboot clears /run, the transient timer and the qdisc; heal reports the new boot.
  const rebooted = guest(t, `${start}
    rm -rf "$state" "$dir/timer"; echo 'fq_codel 0:' > "$dir/root"; echo ${boot(9)} > "$proc/sys/kernel/random/boot_id"
    heal 192.168.104.6 ${soakId}`, { layout: 'shared' });
  assert.equal(rebooted.status, 0, rebooted.stderr);
  const afterBoot = JSON.parse(rebooted.stdout);
  assert.deepEqual([afterBoot.present, afterBoot.recovery, afterBoot.at.boot], [false, null, boot(9)]);
  assert.doesNotMatch(rebooted.log, /qdisc del|systemctl stop/);

  // Another soak's recovery, or a malformed one, is never consumed.
  for (const record of [`{"id":"${'d'.repeat(32)}","by":"timer","restored":true,"qdiscs_after":[]}`,
    `{"id":"${soakId}","by":"someone","restored":true,"qdiscs_after":[]}`, `{"id":"${soakId}"}`, 'garbage']) {
    const foreign = guest(t, `mkdir "$state"; printf '%s' '${record}' > "$state/recovery"
      ! (heal 192.168.104.6 ${soakId}); test -e "$state/recovery"`, { layout: 'shared' });
    assert.equal(foreign.status, 0, record + foreign.stderr);
    assert.match(foreign.stderr, /another soak recovery is recorded/, record);
  }
});

test('phase1 soak guest reads loss, replacement and suspicion conditions from the daemon journal', t => {
  const line = (fields, extra = {}) => JSON.stringify({ MESSAGE: JSON.stringify({ fields }), _BOOT_ID: 'b',
    __REALTIME_TIMESTAMP: '1766000000000001', __MONOTONIC_TIMESTAMP: '9', ...extra });
  const journal = [
    line({ condition: 'protected_host_loss_recorded', node: node(5), incarnation: 1 }),
    line({ condition: 'protected_vm_replacement', node: node(5), step: 'Started' }),
    line({ condition: 'protected_host_suspect', node: node(5) }),
    line({ condition: 'loss_timing_profile_conflict', version: 1 }),
    line({ message: 'unrelated' }),
    JSON.stringify({ MESSAGE: [1, 2, 3] }),
  ].join('\n');
  const result = guest(t, `journalctl() {
      if [[ $* == *canaveral-supervisor.service* ]]; then
        printf '%s\\n' '{"target":"canaveral::vm_placement_evidence","fields":{"execution":"e","boot":"b","deadline_ns":"5"}}' 'noise'
      else
        printf '%s\\n' "$JOURNAL"
      fi
    }
    conditions cvl-lab-h1 1766000000
    ! (conditions cvl-lab-h1 17660)`, { env: { JOURNAL: journal } });
  assert.equal(result.status, 0, result.stderr);
  const seen = JSON.parse(result.stdout.split('\n')[0]);
  assert.deepEqual(seen.core.map(row => row.condition), ['protected_host_loss_recorded', 'protected_vm_replacement',
    'protected_host_suspect', 'loss_timing_profile_conflict']);
  assert.equal(seen.core[0].realtime_us, '1766000000000001');
  assert.equal(seen.core[1].step, 'Started');
  assert.deepEqual(seen.supervisor, [{ execution: 'e', boot: 'b', deadline_ns: '5', stopped_ns: null }]);
});
