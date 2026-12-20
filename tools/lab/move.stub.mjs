// Test-only preload for limactl.stub. Run real private Unix sockets and
// temporary files. Replace platform probes and all process launches.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import child from 'node:child_process';
import { syncBuiltinESMExports } from 'node:module';
import { once } from 'node:events';
import { createServer, createConnection } from 'node:net';
import { promisify } from 'node:util';
import { setTimeout as sleep } from 'node:timers/promises';
import { join } from 'node:path';

const scenario = process.env.LAB_TEST_MOVE_CASE;
const slots = ['source', 'destination'];
const uuid = n => '00000000-0000-0000-0000-' + String(n).padStart(12, '0');
const test = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::handoff::real_kvm_move_between_supervisors';
const guest = process.cwd().split('/').pop();
const boot = guest.endsWith('h1') ? uuid(4) : guest.endsWith('h2') ? uuid(5) : uuid(10);
Object.defineProperty(process, 'platform', { value: 'linux' });
Object.defineProperty(process, 'arch', { value: 'arm64' });
const read = fs.readFileSync;
const stat = fs.lstatSync;
let samples = 0;
let daemonScans = 0;
let settingsReads = 0;
const source = guest.endsWith('h1');
const destination = guest.endsWith('h2');
const before = source ? 999_999_900n : destination ? 79_600n : 40_000n;
function sampleCentiseconds(index) {
  if (index < 5) return before;
  if (source) return before + 10_400n;
  if (destination && index < 10) return scenario === 'overlap' ? 90_000n : 90_002n;
  return before + 50_000n;
}
fs.readFileSync = (path, ...args) => {
  if (path === '/proc/sys/kernel/random/boot_id') {
    return scenario === 'reboot' && guest.endsWith('h2') && samples >= 5 ? uuid(11) : boot;
  }
  if (path === '/proc/uptime') {
    assert.equal(settingsReads, Math.floor(samples / 5) + 1);
    const sample = String(sampleCentiseconds(samples++));
    return sample.slice(0, -2) + '.' + sample.slice(-2) + ' 0.00\n';
  }
  return read(path, ...args);
};
let monotonicReads = 0;
process.hrtime.bigint = () => sampleCentiseconds(Math.floor(monotonicReads++ / 2)) * 10_000_000n;
fs.lstatSync = (path, ...args) => path === '/etc/canaveral-lab-guest'
  ? { uid: 0, mode: 0o600, isFile: () => true } : stat(path, ...args);
child.execFileSync = (file, args) => {
  if (file === '/usr/bin/ps') {
    assert.deepEqual(args, ['-e', '-o', 'comm=']);
    assert.equal(daemonScans++, samples / 5);
    return scenario === 'chrony' && destination ? 'systemd\nchronyd\n' : 'systemd\n systemd-timesyn\n';
  }
  if (file === '/usr/sbin/adjtimex') {
    assert.deepEqual(args, ['--print']);
    assert.equal(settingsReads++, samples / 5);
    assert.equal(daemonScans, settingsReads);
    const tick = scenario === 'tick' && destination ? 10_001 : 10_000;
    const frequency = destination && scenario === 'fast-clock' ? 32_768_001 :
      destination && scenario === 'slow-clock' ? -32_768_001 : -65_536;
    return '        mode: 0\n   frequency: ' + frequency + '\n        tick: ' + tick + '\n';
  }
  if (file === 'dpkg-query') return '1:8.2';
  if (file === 'sudo') {
    assert.deepEqual(args.slice(0, 3), ['-n', 'systemctl', 'stop']);
    fs.writeFileSync('stop-request', args[3]);
    return '';
  }
  assert.ok(file.endsWith('/vm-supervisor'));
  assert.deepEqual(args, ['--list', '--ignored', '--exact', test]);
  return scenario === 'missing' ? '' : test + ': test\n';
};

async function readThroughClose(socket) {
  let payload = '';
  socket.on('data', chunk => { payload += chunk; });
  await once(socket, 'end');
  return payload;
}

async function simulate(directory, role) {
  const path = slot => directory + '/' + slot + '.sock';
  const echo = Buffer.from([0, 0, 0, 4, 101, 99, 104, 111]);
  const destinationPrefix = Buffer.alloc(4);
  destinationPrefix.writeUInt32BE('destination'.length + 130000);
  if (role === 'control') {
    const connections = slots.map(slot => {
      const server = createServer({ allowHalfOpen: true });
      server.listen(path(slot));
      return once(server, 'connection').then(([socket]) => {
        server.close();
        return socket;
      });
    });
    for (const [i, connection] of connections.entries()) {
      const socket = await connection;
      const data = readThroughClose(socket);
      if (slots[i] === 'destination') {
        socket.write(echo.subarray(0, 2));
        while (!fs.existsSync(join(process.env.LIMA_HOME, 'source-clock-sampled'))) await sleep(5);
        socket.write(Buffer.concat([echo.subarray(2), destinationPrefix.subarray(0, 2)]));
        socket.write(destinationPrefix.subarray(2));
      }
      socket.end(Buffer.concat([Buffer.from(slots[i]), Buffer.alloc(130000, 42)]));
      assert.equal(await data, slots[i] + ' report');
    }
  } else {
    const socket = createConnection({ path: path(role), allowHalfOpen: true });
    const data = await readThroughClose(socket);
    const header = role === 'destination' ? Buffer.concat([echo, destinationPrefix]).toString() : '';
    assert.equal(data, header + role + '*'.repeat(130000));
    // Keep the reporting direction open after receiving EOF.
    await sleep(20);
    socket.end(role + ' report');
  }
}

async function run(file, args) {
  const value = key => args.find(v => v.startsWith(key + '=')).slice(key.length + 1);
  assert.equal(file, 'sudo');
  assert.deepEqual(args.slice(0, 3), ['-n', 'systemd-run', '--quiet']);
  assert.ok(args.includes('NoNewPrivileges=yes') && args.includes('KillMode=control-group'));
  assert.ok(args.includes('RuntimeMaxSec=670s') && value('BindReadOnlyPaths').endsWith('/media'));
  assert.deepEqual(args.slice(-7), ['--ignored', '--exact', test, '--nocapture', '--color', 'never', '--test-threads=1']);
  const role = value('CNV_TEST_MOVE_ROLE');
  const run = value('CNV_TEST_MOVE_RUN');
  const directory = value('CNV_TEST_MOVE_DIRECTORY');
  const media = [...Buffer.from(value('CNV_TEST_MOVE_MEDIA_SHA256'), 'hex')];
  const control = role === 'control';
  assert.equal(control, guest.startsWith('cvl-lab-c'));
  assert.equal(args.includes('SupplementaryGroups=kvm'), !control);
  if (!control) {
    for (const key of ['CNV_QEMU_KERNEL', 'CNV_QEMU_INITRD', 'CNV_QEMU_BASE']) {
      assert.equal(stat(value(key)).mode & 0o777, 0o400);
    }
    assert.equal(guest, role === 'source' ? 'cvl-lab-h1' : 'cvl-lab-h2');
  }
  if (scenario === 'interrupt') {
    fs.writeFileSync(process.env.LAB_TEST_HANG_MARKER, '');
    await sleep(20000);
  }
  await simulate(directory, role);
  const position = index => ({ term: 3, leader: uuid(8), index });
  const record = control ? {
    media, run, workload: uuid(1), source: uuid(2), destination: uuid(3),
    source_boot: uuid(4), destination_boot: uuid(5), source_run: uuid(6), destination_run: uuid(7),
    source_permit: 1, destination_permit: 2, source_grant: position(63),
    after_source_retirement: position(67), after_destination_permit: position(70),
    destination_grant: position(76), after_destination_release: position(80),
  } : {
    session: { run, media, slot: role }, host: uuid(2 + slots.indexOf(role)), boot, workload: uuid(1),
    execution: uuid(6 + slots.indexOf(role)), permit: 1 + slots.indexOf(role),
    first_sent_ns: 0, first_due_ns: 90000000000, marker_ns: 1000000000, renewed_sent_ns: 12000000000,
    renewed_due_ns: 102000000000, complete_by_ns: 104200000000, confirmed_ns: 102999999999,
    native_halt: { running_ns: 91000000000, halt_record_ns: 102000000000, stopped_ns: 102100000000 },
  };
  if (scenario === 'crossed' && role === 'destination') record.execution = uuid(6);
  if (scenario === 'late' && role === 'source') record.native_halt.stopped_ns = 104200000001;
  if (scenario === 'order' && control) record.after_source_retirement = position(71);
  if (scenario === 'media' && control) record.media[0] ^= 1;
  if (scenario === 'failure' && role === 'source') throw new Error('test failed');
  const offset = role === 'source' ? 10000000000000001n :
    scenario === 'overlap' ? 900006000900n : 900030000900n;
  const raw = JSON.stringify(record, (k, v) => k.endsWith('_ns') ? JSON.rawJSON(String(BigInt(v) + offset)) : v);
  fs.writeFileSync(directory + '/' + role + '.json', raw);
  return { stdout: 'test ' + test + ' ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n' };
}
child.execFile = () => { throw new Error('Unexpected spawn'); };
child.execFile[promisify.custom] = (...args) => Object.assign(run(...args), { child: { stdin: { end() {} } } });
syncBuiltinESMExports();
setTimeout(() => { console.error('Test relay timed out'); process.exit(1); }, 10000).unref();
