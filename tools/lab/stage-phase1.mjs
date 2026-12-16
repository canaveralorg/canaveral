// Called by lab stage under its lifecycle lock, after checking the guest.
// Keep the verified bytes in memory. Never reopen paths for the transfer.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { pipeline } from 'node:stream/promises';
import { createHash } from 'node:crypto';
import { closeSync, constants, fstatSync, openSync, readFileSync, readSync } from 'node:fs';
import { join } from 'node:path';
import { checkExecutable, checkPlatformFloor, parseRecord, parseStateFormat } from '../release/package.mjs';
import { parseVersion } from '../release/version.mjs';

const names = ['canaverald', 'canaveral', 'qemu-helper', 'qemu-native'];
const target = 'linux-arm64';
const digest = bytes => createHash('sha256').update(bytes).digest('hex');

function read(path, limit) {
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile() || !stat.size || stat.size > limit) throw new Error('Expected a bounded, regular build file.');
    const bytes = Buffer.alloc(stat.size);
    for (let at = 0; at < bytes.length;) {
      const n = readSync(fd, bytes, at, bytes.length - at);
      if (!n) throw new Error('Build file truncated during read.');
      at += n;
    }
    return bytes;
  } finally {
    closeSync(fd);
  }
}

async function stage(guest, directory, commit, pin) {
  const manifest = read(join(directory, 'phase1.json'), 65536);
  if (digest(manifest) !== pin) throw new Error('The phase1.json digest differs from the builder pin.');
  const record = parseRecord(manifest);
  if (record.commit !== commit || record.target !== target || 'test_data' in record ||
      !Array.isArray(record.binaries) || record.binaries.length !== names.length ||
      !/^[0-9a-f]{64}$/.test(record.openapi_sha256)) throw new Error('Wrong phase 1 build record.');
  const version = record.versions.canaverald;
  if (typeof version !== 'string' || record.versions.canaveral !== version) throw new Error('Mixed build versions.');
  parseVersion(version);
  const { schema, raft, snapshot } = record.state_format;
  parseStateFormat(`schema=${schema} raft=${raft} snapshot=${snapshot}\n`);

  let remaining = 256 * 1024 * 1024;
  const binaries = names.map((name, i) => {
    const file = record.binaries[i];
    if (file.name !== name) throw new Error(`Expected ${name} in the phase 1 inventory.`);
    const bytes = read(join(directory, name), remaining);
    remaining -= bytes.length;
    if (file.size !== bytes.length || file.sha256 !== digest(bytes)) throw new Error(`${name} differs from the build record.`);
    checkExecutable(bytes, target);
    checkPlatformFloor(name, bytes, target);
    return bytes;
  });

  // No archive, environment forwarding or guest-visible host paths. The
  // receiver reads the exact byte counts from stdin and verifies them again.
  const receiver = readFileSync(new URL('./stage-guest.sh', import.meta.url), 'utf8');
  const files = [manifest, ...binaries];
  const child = spawn('limactl', [
    '--tty=false', 'shell', '--start=false', '--reconnect=false', '--workdir', '/opt/canaveral-lab',
    guest, '/bin/bash', '-c', receiver, 'stage-guest', commit, pin, ...files.map(f => String(f.length)),
  ], {
    // Lima accepts a custom SSH alias. Always use its normal transport.
    env: { ...process.env, SSH: 'ssh' }, stdio: ['pipe', 'pipe', 'inherit'], detached: true,
  });
  // Own only this transfer's process group, including any SSH child.
  let interrupted = false;
  function cancel() {
    interrupted = true;
    if (child.pid && child.exitCode === null && child.signalCode === null) {
      try { process.kill(-child.pid, 'SIGKILL'); }
      catch (error) { if (error.code !== 'ESRCH') throw error; }
    }
  }
  process.once('SIGTERM', cancel);
  process.once('SIGINT', cancel);
  const timer = setTimeout(cancel, 180_000);
  let output = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', chunk => {
    if (output.length + chunk.length > 4096) cancel();
    else output += chunk;
  });
  try {
    const [exit, sent] = await Promise.allSettled([once(child, 'close'), pipeline(files, child.stdin)]);
    if (interrupted || exit.status !== 'fulfilled' || exit.value[0] !== 0 || sent.status !== 'fulfilled') {
      throw new Error('Guest transfer or verification failed.');
    }
  } finally {
    clearTimeout(timer);
    process.off('SIGTERM', cancel);
    process.off('SIGINT', cancel);
  }
  const reply = JSON.parse(output);
  if (reply.commit !== commit || reply.build_sha256 !== pin || reply.version !== version || reply.target !== target) {
    throw new Error('Guest did not confirm the requested runtime.');
  }
  console.log(JSON.stringify({ guest, commit, build_sha256: pin, version, target, directory: `/opt/canaveral-lab/runtimes/${pin}` }));
}

try {
  await stage(...process.argv.slice(2));
} catch (error) {
  console.error('lab: stage failed:', error.message);
  process.exitCode = 1;
}
