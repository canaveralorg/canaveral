// The task on h1 answers locally. On h2 the guest either serves the
// project address itself or receives bytes from the optional forwarder.
// A separate socket reads the VM's own counters.
import { strict as assert } from 'node:assert';
import { readFileSync, lstatSync } from 'node:fs';
import { createConnection, createServer } from 'node:net';
import { hostname, networkInterfaces } from 'node:os';
import { performance } from 'node:perf_hooks';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const tap = '198.18.250.1';
const guest = '198.18.250.2';
const sample = () => ({
  boot_ms: Math.round(Number(readFileSync('/proc/uptime', 'utf8').split(' ')[0]) * 1000),
  utc_ms: Date.now(),
});
const emit = row => process.stdout.write(JSON.stringify(row) + '\n');

export function retained() {
  let requests = 0n;
  let connections = 0n;
  return createServer(stream => {
    connections++;
    stream.setNoDelay();
    stream.on('error', () => stream.destroy());
    let tail = Buffer.alloc(0);
    stream.on('data', data => {
      tail = Buffer.concat([tail, data]);
      while (tail.length >= 8) {
        const tag = tail.readBigUInt64BE();
        if (tag === 0n) return stream.destroy();
        const at = process.hrtime.bigint();
        const result = Buffer.alloc(56);
        // A zero boot nonce distinguishes the retained responder.
        [tag, 0n, at, ++requests, connections, tag, at].forEach((value, i) => result.writeBigUInt64BE(value, i * 8));
        stream.write(result);
        tail = tail.subarray(8);
      }
    });
  });
}

export function forward() {
  return createServer(stream => {
    const vm = createConnection({ host: guest, port: 8010, localAddress: tap });
    for (const [from, to] of [[stream, vm], [vm, stream]]) {
      from.setNoDelay();
      from.on('error', () => from.destroy());
      from.on('close', () => to.destroy());
      from.pipe(to);
    }
  });
}

// One request at a time per connection. Never join bytes from different
// connections, and never retry a failed tag.
export function request(stream, tag, timeout = 500) {
  return new Promise((resolve, reject) => {
    let frame = Buffer.alloc(0);
    function finish(error) {
      clearTimeout(timer);
      stream.off('close', closed).off('data', receive).off('error', failed);
      if (error) {
        stream.destroy();
        reject(error);
      } else {
        const [echo, nonce, ns, requests, connections, last, at] =
          Array.from({ length: 7 }, (_, i) => frame.readBigUInt64BE(i * 8));
        if (echo !== BigInt(tag) || (tag && (!requests || !connections || echo !== last || at !== ns))) {
          stream.destroy();
          reject(new Error('wrong echo or counters'));
          return;
        }
        resolve({ nonce: nonce.toString(16), ns: ns.toString(), requests: Number(requests),
          connections: Number(connections), last: Number(last), last_ns: at.toString() });
      }
    }
    const closed = () => finish(new Error('closed'));
    const failed = error => finish(new Error(error.code ?? 'socket'));
    const timer = setTimeout(() => finish(new Error('timeout')), timeout);
    function receive(data) {
      frame = Buffer.concat([frame, data]);
      if (frame.length >= 56) finish(frame.length === 56 ? undefined : new Error('bad frame length'));
    }
    if (stream.destroyed) return closed();
    stream.once('close', closed).once('error', failed).on('data', receive);
    const input = Buffer.alloc(8);
    input.writeBigUInt64BE(BigInt(tag));
    stream.write(input);
  });
}

// A load balancer can give both persistent connections to the same backend.
// Choose one of each at startup. After a disconnect, let either one answer
// so the replacement stream still measures which backend received traffic.
export function holdPolicy(lane) {
  let matched = false;
  return result => {
    if (lane === 0 || result.error || !result.nonce) return false;
    if (lane === 1 ? result.nonce === '0' : result.nonce !== '0') matched = true;
    return matched;
  };
}

async function series(role, lane, address, end) {
  const witness = role === 'h2';
  const held = !witness && lane > 0;
  const keep = holdPolicy(lane);
  const base = (role === 'h1' ? 1000000 : 2000000) + lane * 10000;
  let stream;
  let sequence = 0;
  let connection = 0;
  while (performance.now() < end) {
    const next = performance.now() + (held ? 50 : 150);
    const tag = witness ? 0 : base + ++sequence;
    const sent = sample();
    if (!stream || stream.destroyed) {
      stream = createConnection(witness ? { host: guest, port: 8011, localAddress: tap }
        : { host: address, port: 9000 });
      stream.setNoDelay();
      stream.on('error', () => {});
      connection++;
    }
    const result = await request(stream, tag).catch(error => ({ error: error.message }));
    emit({ role, lane, connection, tag, sent, received: sample(), ...result });
    if (!keep(result)) stream.destroy();
    await delay(Math.max(0, next - performance.now()));
  }
  stream?.destroy();
}

async function observe(end) {
  const boot = readFileSync('/proc/sys/kernel/random/boot_id', 'utf8').trim();
  while (performance.now() < end) {
    const before = sample();
    const status = JSON.parse(readFileSync('/var/lib/canaveral-names/runtime/mesh-status.json', 'utf8'));
    const [origin, due] = status.kernelDeadline ?? [];
    if (due) assert.equal(origin, boot);
    emit({ before, after: sample(), gate: status.gate, revision: status.grantRevision ?? null,
      deadline_ns: due ? String(BigInt(due.secs) * 1000000000n + BigInt(due.nanos)) : null });
    await delay(50);
  }
}

async function run([mode, address, ...extra]) {
  const role = hostname().match(/^lima-cvl-lab-(c1|h1|h2)$/)?.[1];
  assert(role && !extra.length);
  const marker = lstatSync('/etc/canaveral-lab-guest');
  assert(marker.isFile() && marker.uid === 0 && (marker.mode & 0o7777) === 0o600 && marker.size === 0);
  const end = performance.now() + 80000;
  if (mode === 'observe') {
    assert(!address && role !== 'c1');
    return observe(end);
  }
  assert(process.getuid() === 65534 && process.geteuid() === 65534);
  if (mode === 'client') {
    assert(role !== 'h2' && /^192\.168\.104\.\d{1,3}$/.test(address));
    return Promise.all([0, 1, 2].map(lane => series(role, lane, address, end)));
  }
  if (mode === 'witness') {
    assert(!address && role === 'h2');
    return series(role, 0, null, end);
  }
  assert(mode === 'backend' && role !== 'c1' && /^10\.\d+\.\d+\.\d+$/.test(address));
  assert(Object.values(networkInterfaces()).flat().some(row => !row.internal && row.address === address));
  const server = role === 'h2' ? forward() : retained();
  server.maxConnections = 32;
  server.listen(8090, address, () => emit({ role, listening: true, ...sample() }));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await run(process.argv.slice(2));
}
