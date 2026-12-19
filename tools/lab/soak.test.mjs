// Offline tests for the phase1 netem soak. None starts Lima, a guest or tc.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { assessSoak, runSoak, soakLimits, soakPlan, soakProfile } from './soak.mjs';

const guestScript = fileURLToPath(new URL('./soak-guest.sh', import.meta.url));
const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(slot => 'cnv-lab-' + slot);
const node = n => `10000000-0000-0000-0000-00000000000${n}`;
const boot = n => `20000000-0000-0000-0000-00000000000${n}`;
const execution = '40000000-0000-0000-0000-000000000001';
const workload = '50000000-0000-0000-0000-000000000001';
const soakId = 'c'.repeat(32);
const qdiscs = [{ kind: 'fq_codel', handle: '0:', parent: null, root: true }];

function receipt(options = {}) {
  return {
    status: 'deployed', build_sha256: 'a'.repeat(64), commit: 'b'.repeat(40),
    installation_id: '30000000-0000-0000-0000-000000000001',
    bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: false, ...options },
    guests: names.map((guest, i) => ({
      guest, expected_role: i < 4 ? 'control' : 'host', node_id: node(i + 1), boot_id: boot(i + 1),
      management_ipv4: `192.168.104.${i + 2}`, mesh: { endpoint: `198.18.124.${i + 1}` },
      ...(i >= 4 && { placement: { roster_loaded: true } }),
    })),
  };
}

test('phase1 soak plan requires default timings, a placed host and a bounded duration', () => {
  const plan = soakPlan(receipt(), 'cnv-lab-h1', workload, 300);
  assert.equal(plan.host.guest, 'cnv-lab-h1');
  assert.deepEqual(plan.guests[0].targets, ['192.168.104.3', '198.18.124.2', '192.168.104.4', '198.18.124.3',
    '192.168.104.5', '198.18.124.4', '192.168.104.6', '198.18.124.5', '192.168.104.7', '198.18.124.6']);
  assert.ok(plan.guests.every(slot => slot.targets.length === 10 &&
    !slot.targets.includes(slot.management_ipv4) && !slot.targets.includes(slot.endpoint)));
  assert.throws(() => soakPlan(receipt({ labLossTiming: true }), 'cnv-lab-h1', workload, 300), /default timings/);
  assert.throws(() => soakPlan(receipt({ labLossTiming: undefined }), 'cnv-lab-h1', workload, 300), /default timings/);
  assert.throws(() => soakPlan(receipt({ protectedHostFailover: false }), 'cnv-lab-h1', workload, 300), /failover/);
  for (const host of ['cnv-lab-c1', 'cnv-lab-h3']) {
    assert.throws(() => soakPlan(receipt(), host, workload, 300), /VM host/);
  }
  const unplaced = receipt();
  delete unplaced.guests[5].placement;
  assert.throws(() => soakPlan(unplaced, 'cnv-lab-h2', workload, 300), /VM host/);
  for (const seconds of [299, 3601, 300.5]) {
    assert.throws(() => soakPlan(receipt(), 'cnv-lab-h1', workload, seconds), /300 to 3600/);
  }
  assert.throws(() => soakPlan(receipt(), 'cnv-lab-h1', 'vm', 300), /UUID/);
  const foreign = receipt();
  foreign.guests[2].guest = 'cnv-lab-x1';
  assert.throws(() => soakPlan(foreign, 'cnv-lab-h1', workload, 300), /six-guest/);
  const shared = receipt();
  shared.guests[3].management_ipv4 = shared.guests[2].management_ipv4;
  assert.throws(() => soakPlan(shared, 'cnv-lab-h1', workload, 300), /six-guest/);
});

// A synthetic run: one boot clock per guest equal to the Mac's monotonic
// clock, rounded like /proc/uptime. Every guest call takes 20 ms.
function harness(scenario = {}) {
  const plan = soakPlan(receipt(), 'cnv-lab-h1', workload, 300);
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
          if (slot.guest === 'cnv-lab-c1' && started[slot.guest]) {
            rounds++;
            if (rounds === scenario.interruptAtRound) signals.emit('SIGTERM');
            if (rounds === scenario.failRound) throw new Error('Guest transfer or verification failed.');
          }
          return { boot_id: slot.boot_id, service_state: 'active',
            ...(slot.role === 'control' && { raftLeader: { status: 'known', nodeId: node(1), term: 3 } }) };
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
          if (slot.guest !== 'cnv-lab-c1') return [];
          const rows = [];
          for (let at = started[slot.guest] + 1_000_000_000n; at < healed[slot.guest]; at += 5_000_000_000n) rows.push(row(at));
          if (scenario.replacement) rows.push(row(started[slot.guest] + 2n, { sender: { nodeId: node(6) }, executionId: '40000000-0000-0000-0000-000000000002' }));
          return rows;
        }
        case 'proof4-supervisor':
          return [{ execution, boot: boot(5), deadline_ns: String((healed['cnv-lab-h1'] ?? clock) + 60_000_000_000n) },
            ...(scenario.stopped && healed['cnv-lab-h1'] ? [{ execution, boot: boot(5), stopped_ns: String(clock) }] : [])];
        case 'proof4-scope':
          return { populated: !(scenario.emptyScope && started['cnv-lab-h1']) };
        default: throw new Error('unexpected deploy operation ' + operation);
      }
    },
    async soak(slot, operation, ...args) {
      calls.push(['soak', slot.guest, operation, ...args]);
      step();
      switch (operation) {
        case 'check':
          return { guest: slot.guest, iface: 'lima0', address: args[0], qdiscs, at: stamp(slot) };
        case 'start': {
          if (scenario.failStart === slot.guest) throw new Error('Guest transfer or verification failed.');
          const before = stamp(slot);
          started[slot.guest] = BigInt(before.boottime_ns);
          step();
          return { id: args[1], iface: 'lima0', profile: { ...soakProfile }, targets: args.slice(3), before, after: stamp(slot) };
        }
        case 'heal':
          healed[slot.guest] = clock;
          return { id: args[1], iface: 'lima0', present: Boolean(started[slot.guest]),
            netem: started[slot.guest] ? { packets: 400, drops: 8 } : null, qdiscs_after: qdiscs, at: stamp(slot) };
        case 'conditions':
          return {
            core: scenario.loss && slot.guest === 'cnv-lab-c1' ? [{ condition: 'protected_host_loss_recorded', node: node(5),
              realtime_us: String((1_766_000_000_000_000_000n + clock) / 1000n) }] : [],
            supervisor: slot.role === 'host' ? [] : null,
          };
        default: throw new Error('unexpected soak operation ' + operation);
      }
    },
  };
  return { io, plan, calls, signals, written };
}

const options = output => ({ receipt: receipt(), hostName: 'cnv-lab-h1', workload, output, seconds: 300 });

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
  for (const guest of ['cnv-lab-h1', 'cnv-lab-c1', 'cnv-lab-c4']) {
    const clock = evidence.clocks[guest];
    assert.ok(!clock.error, clock.error);
    assert.ok(BigInt(clock.impaired_from.earliest_ns) < BigInt(clock.impaired_until.latest_ns));
    assert.ok(evidence.starts[guest].mac_sent_ns && evidence.starts[guest].before.realtime_ns);
    assert.ok(evidence.heals[guest].mac_received_ns && evidence.heals[guest].at.boottime_ns);
  }
  assert.equal(written['/evidence/soak.json'].status, 'passed');
  assert.equal(signals.listenerCount('SIGTERM'), 0);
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

  const failed = harness({ failStart: 'cnv-lab-c3' });
  const partial = await runSoak(options('/evidence'), failed.io);
  assert.equal(partial.status, 'inconclusive');
  assert.equal(partial.rounds.length, 0);
  assert.deepEqual(failed.calls.filter(call => call[2] === 'heal').map(call => call[1]), names);
  assert.match(partial.result.missing.join('\n'), /cnv-lab-c3: impairment start failed/);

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
  await assert.rejects(runSoak({ ...options('/evidence'), receipt: receipt({ labLossTiming: true }) }, lab.io), /default timings/);
  assert.deepEqual(lab.calls, []);
});

test('phase1 soak assessment needs every observation for a pass', () => {
  const plan = soakPlan(receipt(), 'cnv-lab-h1', workload, 300);
  const at = n => ({ boot: '', boottime_ns: String(n), realtime_ns: String(1_766_000_000_000_000_000n + BigInt(n)) });
  const base = () => ({
    host: plan.host, workload, execution, controls: plan.controls, guests: plan.guests, seconds: 300,
    rounds: Array.from({ length: 20 }, (_, index) => ({ index, guests: plan.guests.map(slot =>
      ({ boot_id: slot.boot_id, service_state: 'active' })), scope: { populated: true } })),
    starts: Object.fromEntries(plan.guests.map(slot => [slot.guest,
      { profile: soakProfile, before: { ...at(1_000_000_000), boot: slot.boot_id } }])),
    heals: Object.fromEntries(plan.guests.map(slot => [slot.guest,
      { present: true, netem: { packets: 10 }, qdiscs_after: qdiscs, at: { ...at(400_000_000_000), boot: slot.boot_id } }])),
    checks: Object.fromEntries(plan.guests.map(slot => [slot.guest, { qdiscs }])),
    receipts: Object.fromEntries(plan.controls.map(slot => [slot.guest, slot.guest !== 'cnv-lab-c1' ? [] : [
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
  assert.deepEqual(result.renewals, { granted: 2, refused: 0, max_grant_gap_ns: { 'cnv-lab-c1': '5000000000' } });

  const gaps = [
    [sample => { sample.heals['cnv-lab-c2'].present = false; }, /gone before the soak ended/],
    [sample => { sample.heals['cnv-lab-c2'].netem = { packets: 0 }; }, /no impaired packets/],
    [sample => { sample.heals['cnv-lab-h2'].qdiscs_after = []; }, /qdiscs after removal differ/],
    [sample => { delete sample.heals['cnv-lab-c3']; }, /removal was not confirmed/],
    [sample => { sample.receipts['cnv-lab-c2'] = undefined; }, /no heartbeat receipts/],
    [sample => { sample.conditions['cnv-lab-c4'] = undefined; }, /no daemon loss conditions/],
    [sample => { sample.conditions['cnv-lab-h1'].supervisor = undefined; }, /no supervisor records/],
    [sample => { sample.supervisor = undefined; }, /No supervisor evidence/],
    [sample => { sample.supervisor[0].deadline_ns = '300000000000'; }, /extends past the end/],
    [sample => { sample.finalScope = { error: 'timeout' }; }, /final VM scope/],
    [sample => { sample.rounds.length = 10; }, /10 of 20 observation rounds/],
    [sample => { sample.rounds[2].scope = { error: 'timeout' }; }, /Round 2: 1 observation/],
    [sample => { sample.receipts['cnv-lab-c1'] = []; }, /No renewal grant/],
    [sample => { sample.clocks['cnv-lab-h1'] = { error: 'guest suspend' }; }, /clock calibration guest suspend/],
    [sample => { sample.starts['cnv-lab-c1'].profile = { netem: 'delay 1ms' }; }, /unexpected netem profile/],
  ];
  for (const [change, message] of gaps) {
    const sample = base();
    change(sample);
    const outcome = assessSoak(sample);
    assert.equal(outcome.verdict, 'inconclusive', message.source);
    assert.match(outcome.missing.join('\n'), message);
  }

  const suspect = base();
  suspect.conditions['cnv-lab-c1'].core = [{ condition: 'protected_host_suspect', node: node(5), realtime_us: '1766000001000000' }];
  suspect.conditions['cnv-lab-c2'].core = [{ condition: 'protected_host_loss_recorded', node: node(5), realtime_us: '1766000000000000' }];
  const early = assessSoak(suspect);
  assert.equal(early.verdict, 'passed', 'a loss before the impairment and a suspicion do not fail the soak');
  assert.equal(early.suspects.length, 1);
  const untimed = base();
  untimed.conditions['cnv-lab-c2'].core = [{ condition: 'protected_vm_replacement', node: node(5) }];
  assert.equal(assessSoak(untimed).verdict, 'failed');
  const rebooted = base();
  rebooted.rounds[5].guests[1] = { boot_id: boot(9), service_state: 'active' };
  assert.deepEqual(assessSoak(rebooted).disruption, ['Round 5: cnv-lab-c2 boot or daemon changed.']);
});

// Source the guest script with stubbed system tools. Bash functions shadow
// tc, ip, systemd-run, systemctl, journalctl and date.
function guest(t, body, { root = 'fq_codel 0:', ssh = '192.168.5.2 40000 192.168.5.15 22', env = {} } = {}) {
  const directory = mkdtempSync('/tmp/cnv-soak-guest.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  mkdirSync(join(directory, 'proc/sys/kernel/random'), { recursive: true });
  writeFileSync(join(directory, 'proc/uptime'), '1234.56 9.00\n');
  writeFileSync(join(directory, 'proc/sys/kernel/random/boot_id'), `${boot(5)}\n`);
  writeFileSync(join(directory, 'marker'), '');
  writeFileSync(join(directory, 'owner'), JSON.stringify({ build_sha256: 'a'.repeat(64), guest: 'cnv-lab-h1', address: '192.168.104.6' }));
  writeFileSync(join(directory, 'root'), root);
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
        '-j -4 address show scope global')
          echo '[{"ifname":"lima0","addr_info":[{"local":"192.168.104.6","prefixlen":24}]},{"ifname":"eth0","addr_info":[{"local":"192.168.5.15","prefixlen":24}]}]' ;;
        '-j -4 route get '*) echo '[{"dev":"eth0"}]' ;;
        *) return 9 ;;
      esac
    }
    tc() {
      local kind handle
      case "$1 $2" in
        '-j qdisc'|'-s -j')
          read -r kind handle < "$dir/root"
          printf '[{"kind":"%s","handle":"%s","root":true,"packets":40,"drops":1}' "$kind" "$handle"
          if [[ $kind == prio ]]; then printf ',{"kind":"netem","handle":"c5a2:","parent":"c5a1:4","packets":40,"drops":1}'; fi
          printf ']\\n' ;;
        '-batch '*) log "tc batch"; cat "$2" >> "$dir/log"; [[ \${TC_FAIL:-} != 1 ]] && echo 'prio c5a1:' > "$dir/root" ;;
        'qdisc del') log "tc $*"; echo 'fq_codel 0:' > "$dir/root" ;;
        *) return 9 ;;
      esac
    }
    systemd-run() { log "systemd-run $*"; [[ \${TIMER_FAIL:-} != 1 ]]; }
    systemctl() {
      if [[ $1 == show ]]; then cat "$dir/timer" 2>/dev/null || echo not-found; else log "systemctl $*"; fi
    }
    ${body}
  `, 'bash', guestScript, directory, ssh], { encoding: 'utf8', env: { ...process.env, ...env } });
  let log = '';
  try { log = spawnSync('cat', [join(directory, 'log')], { encoding: 'utf8' }).stdout; } catch {}
  return { ...result, log, directory };
}

const peers = '192.168.104.2 198.18.124.1 192.168.104.7 198.18.124.6';
const pin = 'a'.repeat(64);

test('phase1 soak guest registers its timer first and impairs only cluster peers on a default root', t => {
  const started = guest(t, `start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers}
    bash -n "$state/cleanup"; cat "$state/active"; cat "$state/cleanup" | grep -c 'handle=c5a1'`);
  assert.equal(started.status, 0, started.stderr);
  const receipt = JSON.parse(started.stdout.split('\n')[0]);
  assert.equal(receipt.profile.netem, soakProfile.netem);
  assert.deepEqual(receipt.targets, peers.split(' '));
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

  const failed = guest(t, `start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, { env: { TC_FAIL: '1' } });
  assert.notEqual(failed.status, 0);
  assert.match(failed.stderr, /partial change was removed/);
  assert.match(failed.log, new RegExp(`systemctl stop canaveral-lab-soak-${soakId}.timer`));
});

test('phase1 soak guest refuses unowned slots, other root qdiscs, SSH on the link and invalid peers', t => {
  const cases = [
    [`start ${pin} cnv-lab-h2 192.168.104.6 ${soakId} 300 ${peers}`, {}, /not the deployed slot/],
    [`start ${'f'.repeat(64)} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, {}, /not the deployed slot/],
    [`start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, { root: 'netem 8001:' }, /non-default root qdisc/],
    [`start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, { ssh: '192.168.104.1 4000 192.168.104.6 22' }, /SSH is separate/],
    [`start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 192.168.104.6`, {}, /invalid soak peer/],
    [`start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 10.0.0.1`, {}, /invalid soak peer/],
    [`start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 299 ${peers}`, {}, /invalid soak duration/],
    [`mkdir "$state"; start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers}`, {}, /earlier soak is still recorded/],
    [`start ${pin} cnv-lab-h1 192.168.104.9 ${soakId} 300 ${peers}`, {}, /deployed slot|exactly one user-v2 interface/],
    [`rm "$marker"; check ${pin} cnv-lab-h1 192.168.104.6`, {}, /managed, provisioned/],
  ];
  for (const [body, options, message] of cases) {
    const result = guest(t, body, options);
    assert.notEqual(result.status, 0, body);
    assert.match(result.stderr, message, body);
    assert.doesNotMatch(result.log, /systemd-run|tc /, body);
  }
  const checked = guest(t, `check ${pin} cnv-lab-h1 192.168.104.6`);
  assert.equal(checked.status, 0, checked.stderr);
  assert.deepEqual(JSON.parse(checked.stdout).qdiscs, [{ kind: 'fq_codel', handle: '0:', parent: null, root: true }]);
});

test('phase1 soak guest cleanup removes only its own root and heal reports netem counters', t => {
  const healed = guest(t, `start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers} >/dev/null
    echo loaded > "$dir/timer"
    heal 192.168.104.6 ${soakId}; test ! -e "$state"`);
  assert.equal(healed.status, 0, healed.stderr);
  const receipt = JSON.parse(healed.stdout);
  assert.equal(receipt.present, true);
  assert.equal(receipt.netem.packets, 40);
  assert.deepEqual(receipt.qdiscs_after, [{ kind: 'fq_codel', handle: '0:', parent: null, root: true }]);
  assert.match(healed.log, new RegExp(`systemctl stop canaveral-lab-soak-${soakId}.timer`));
  assert.match(healed.log, /tc qdisc del dev lima0 root/);

  // The timer's script ignores another soak's record and someone else's root.
  const other = guest(t, `start ${pin} cnv-lab-h1 192.168.104.6 ${soakId} 300 ${peers} >/dev/null
    export dir; export -f tc log
    bash "$state/cleanup" ${'d'.repeat(32)}; test -e "$state"
    echo 'netem 8001:' > "$dir/root"
    ! bash "$state/cleanup" ${soakId}; test -e "$state"; cat "$dir/root"`);
  assert.equal(other.status, 0, other.stderr);
  assert.doesNotMatch(other.log, /qdisc del/);
  assert.match(other.stdout, /netem 8001:/);
  assert.match(other.stderr, /could not restore the default root qdisc/);

  const repeated = guest(t, `heal 192.168.104.6 ${soakId}`);
  assert.equal(repeated.status, 0, repeated.stderr);
  assert.equal(JSON.parse(repeated.stdout).present, false);
  const orphan = guest(t, `heal 192.168.104.6 ${soakId}`, { root: 'prio c5a1:' });
  assert.notEqual(orphan.status, 0);
  assert.match(orphan.stderr, /has no record/);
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
    conditions cnv-lab-h1 1766000000
    ! (conditions cnv-lab-h1 17660)`, { env: { JOURNAL: journal } });
  assert.equal(result.status, 0, result.stderr);
  const seen = JSON.parse(result.stdout.split('\n')[0]);
  assert.deepEqual(seen.core.map(row => row.condition), ['protected_host_loss_recorded', 'protected_vm_replacement',
    'protected_host_suspect', 'loss_timing_profile_conflict']);
  assert.equal(seen.core[0].realtime_us, '1766000000000001');
  assert.equal(seen.core[1].step, 'Started');
  assert.deepEqual(seen.supervisor, [{ execution: 'e', boot: 'b', deadline_ns: '5', stopped_ns: null }]);
});
