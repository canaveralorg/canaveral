import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { pipeline } from 'node:stream/promises';
import { createHash } from 'node:crypto';
import { closeSync, constants, fstatSync, openSync, readFileSync, readSync } from 'node:fs';

export const digest = bytes => createHash('sha256').update(bytes).digest('hex');

export function read(path, limit) {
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

// One listener per signal serves every in-flight transfer, however many a
// sampling round starts. It goes when the last one finishes.
const inFlight = new Set();
function cancelInFlight() {
  for (const cancel of inFlight) cancel();
}
function own(cancel) {
  inFlight.add(cancel);
  for (const signal of ['SIGTERM', 'SIGINT']) {
    // once: a repeated signal keeps its default action. A later transfer
    // registers the listener again.
    if (!process.listeners(signal).includes(cancelInFlight)) process.once(signal, cancelInFlight);
  }
  return () => {
    inFlight.delete(cancel);
    if (inFlight.size) return;
    process.off('SIGTERM', cancelInFlight);
    process.off('SIGINT', cancelInFlight);
  };
}

// Keep the verified bytes in memory until the guest has received them.
export async function transfer(guest, receiverName, args, files, timeoutMs = 180_000, outputLimit = 4096) {
  const receiver = readFileSync(new URL(`./${receiverName}.sh`, import.meta.url), 'utf8');
  // Deploy reads a single JSON request to EOF. Binary receivers need framing.
  const lengths = receiverName === 'phase1-deploy-guest' ? [] : files.map(file => String(file.length));
  const child = spawn('limactl', [
    '--tty=false', 'shell', '--start=false', '--reconnect=false', '--workdir', '/opt/canaveral-lab',
    guest, '/bin/bash', '-c', receiver, receiverName, ...args, ...lengths,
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
  const release = own(cancel);
  const timer = setTimeout(cancel, timeoutMs);
  let output = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', chunk => {
    if (output.length + chunk.length > outputLimit) cancel();
    else output += chunk;
  });
  try {
    const [exit, sent] = await Promise.allSettled([once(child, 'close'), pipeline(files, child.stdin)]);
    if (interrupted || exit.status !== 'fulfilled' || exit.value[0] !== 0 || sent.status !== 'fulfilled') {
      throw new Error('Guest transfer or verification failed.');
    }
  } finally {
    clearTimeout(timer);
    release();
  }
  try { return JSON.parse(output); }
  catch { throw new Error('Guest returned an invalid receipt.'); }
}
