// Appended to move-channel.mjs and run by the lab user on the three Linux
// guests. Only the exact ignored test is started by the transient unit.
import { execFile, execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstatSync, mkdtempSync, mkdirSync, readFileSync, rmSync, rmdirSync, writeFileSync } from 'node:fs';
import { promisify } from 'node:util';
import { release } from 'node:os';

const config = JSON.parse(process.argv[1]);
const { run, role, pin, commit, media, marker, cmdline } = config;
const uid = process.getuid();
const control = role === 'control';
const lab = '/opt/canaveral-lab';
const runtime = lab + '/runtimes/' + pin;
const test = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::handoff::real_kvm_move_between_supervisors';
const unit = 'canaveral-lab-move-' + run + '.service';
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const options = { timeout: 10000, encoding: 'utf8' };

function check(condition, reason) {
  if (!condition) throw new Error('Move guest refused ' + reason);
}

function verifyRuntime() {
  check(process.cwd() === lab && process.platform === 'linux' && process.arch === 'arm64' && uid > 0, 'worker');
  check(['source', 'destination', 'control'].includes(role) && /^[a-f0-9-]{36}$/.test(run) &&
    /^[a-f0-9]{64}$/.test(pin) && /^[a-f0-9]{64}$/.test(media), 'identity');
  const stamp = lstatSync('/etc/canaveral-lab-guest');
  check(stamp.isFile() && stamp.uid === 0 && (stamp.mode & 0o7777) === 0o600, 'guest marker');
  for (const dir of [lab + '/runtimes', runtime]) {
    const stat = lstatSync(dir);
    check(stat.uid === uid && stat.isDirectory() && (stat.mode & 0o7777) === 0o700, 'runtime directory');
  }
  for (const [file, hash] of [['phase1.json', pin], ['vm-supervisor', config.supervisor_sha256],
    ['qemu-helper', config.helper_sha256]]) {
    const path = runtime + '/' + file;
    const stat = lstatSync(path);
    check(stat.isFile() && stat.uid === uid && stat.size <= 256 * 1024 * 1024, file);
    const bytes = readFileSync(path);
    check(sha(bytes) === hash, file);
    if (file === 'phase1.json') check(JSON.parse(bytes).commit === commit, 'source revision');
  }
  const listing = execFileSync(runtime + '/vm-supervisor', ['--list', '--ignored', '--exact', test], options);
  check(listing.split('\n').includes(test + ': test'), 'missing ignored test');
}

async function prepare(input, dir) {
  if (control) {
    const { value, done } = await input.next();
    check(!done && value.toString() === '1', 'preflight barrier');
    return;
  }
  for (const [name, size, hash, limit] of [
    ['Image', config.kernel_length, config.kernel_sha256, 134217728],
    ['initrd', config.initrd_length, config.initrd_sha256, 17825792],
  ]) {
    check(Number.isSafeInteger(size) && size > 0 && size <= limit, name + ' length');
    const bytes = Buffer.alloc(size);
    for (let offset = 0; offset < size;) {
      const { value, done } = await input.next();
      check(!done, 'truncated transfer');
      const count = value.copy(bytes, offset);
      offset += count;
      if (count < value.length) process.stdin.unshift(value.subarray(count));
    }
    check(sha(bytes) === hash, name + ' digest');
    writeFileSync(dir + '/' + name, bytes, { mode: 0o400, flag: 'wx' });
  }
  const base = Buffer.alloc(1024 * 1024);
  check(sha(base) === config.base_sha256, 'raw base');
  writeFileSync(dir + '/base.raw', base, { mode: 0o400, flag: 'wx' });
}

process.umask(0o077);
verifyRuntime();
const boot = readFileSync('/proc/sys/kernel/random/boot_id', 'utf8').trim();
const qemu = execFileSync('dpkg-query', ['-W', '-f=$' + '{Version}', 'qemu-system-arm'], options);
const root = mkdtempSync(lab + '/.move-');
const tmp = root + '/tmp';
const files = root + '/media';
const ipc = root + '/ipc';
let pending = false;
let launcher;
let complete = false;
process.on('exit', () => {
  if (pending) {
    // The SSH channel may close while systemd-run is still registering
    // the unit. Do not remove any inputs while its state is ambiguous.
    const stopBy = performance.now() + 2000;
    for (;;) {
      try {
        execFileSync('sudo', ['-n', 'systemctl', 'stop', unit], { ...options, stdio: 'ignore' });
        break;
      } catch {
        if (launcher?.exitCode != null) {
          try {
            const state = execFileSync('sudo', ['-n', 'systemctl', 'show', '-p', 'LoadState', '--value', unit], options);
            if (state.trim() === 'not-found') break;
          } catch { /* Retain state below. */ }
        }
        if (performance.now() >= stopBy) {
          console.error('Inspect unit ' + unit + ' and ' + root + ' before retrying');
          return;
        }
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 150);
      }
    }
  }
  rmSync(files, { recursive: true, force: true });
  if (complete || !launcher) rmSync(ipc, { recursive: true, force: true });
  try {
    rmdirSync(tmp);
    rmdirSync(root);
  } catch {
    console.error('Retained private move state at ' + root);
  }
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(signal, () => process.exit(1));
process.on('unhandledRejection', error => {
  console.error('Move failed on ' + role + ': ' + (error.stderr || error.message).slice(-1800));
  process.exit(1);
});
setTimeout(() => { console.error('Guest move deadline exceeded'); process.exit(1); }, 810000).unref();
for (const dir of [tmp, files, ipc]) mkdirSync(dir, { mode: 0o700 });

async function launch() {
  const started = Date.now();
  const args = ['-n', 'systemd-run', '--quiet', '--collect', '--wait', '--pipe', '--unit=' + unit,
    '--uid=' + uid, '--gid=' + process.getgid(), '-p', 'NoNewPrivileges=yes',
    '-p', 'BindPaths=' + tmp + ':/tmp', '-p', 'BindReadOnlyPaths=' + runtime + ' ' + files,
    '-p', 'KillMode=control-group', '-p', 'RuntimeMaxSec=670s', '-p', 'TimeoutStopSec=5s',
    ...control ? [] : ['-p', 'SupplementaryGroups=kvm'],
    '/usr/bin/flock', '--nonblock', '--no-fork', lab + '/runtimes', '/usr/bin/env', '-i', 'PATH=/usr/bin:/bin',
    'CNV_TEST_MOVE_RUN=' + run, 'CNV_TEST_MOVE_DIRECTORY=' + ipc, 'CNV_TEST_MOVE_ROLE=' + role,
    'CNV_TEST_MOVE_MEDIA_SHA256=' + media,
    ...control ? [] : [
      'CNV_QEMU_SYSTEM=/usr/bin/qemu-system-aarch64', 'CNV_QEMU_IMG=/usr/bin/qemu-img',
      'CNV_QEMU_HELPER=' + runtime + '/qemu-helper', 'CNV_QEMU_BASE=' + files + '/base.raw',
      'CNV_QEMU_BASE_SHA256=' + config.base_sha256, 'CNV_QEMU_KERNEL=' + files + '/Image',
      'CNV_QEMU_INITRD=' + files + '/initrd', 'CNV_QEMU_SERIAL_MARKER=' + marker,
      'CNV_QEMU_CMDLINE=' + cmdline,
    ],
    runtime + '/vm-supervisor', '--ignored', '--exact', test, '--nocapture', '--color', 'never', '--test-threads=1'];
  pending = true;
  const command = promisify(execFile)('sudo', args, { timeout: 685000, maxBuffer: 256 * 1024 });
  launcher = command.child;
  launcher.stdin.end();
  let stdout;
  try {
    ({ stdout } = await command);
  } catch (error) {
    throw new Error('Transient unit failed on ' + role + ': ' + (error.stderr || error.message).slice(-1800));
  }
  pending = false;
  check(stdout.split('\n').includes('test ' + test + ' ... ok') &&
    stdout.match(/^test result:/gm)?.length === 1 &&
    /^test result: ok\. 1 passed; 0 failed; 0 ignored;/m.test(stdout), 'test result');
  const path = ipc + '/' + role + '.json';
  const stat = lstatSync(path);
  check(stat.uid === uid && stat.isFile() && stat.size > 0 && stat.size <= 16384, 'receipt');
  return { run, role, commit, pin, media, boot, uid, qemu, kernel: release(), started, finished: Date.now(),
    record: readFileSync(path, 'utf8') };
}

const input = process.stdin[Symbol.asyncIterator]();
send({ state: 'verified', boot });
await prepare(input, files);
await moveChannel(config, ipc, launch, input);
complete = true;
