import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createConnection, createServer } from 'node:net';
import test from 'node:test';
import { holdPolicy, request, retained } from './streams.mjs';

test('ingress clients hold one stream per backend before accepting either on reconnect', () => {
  const fresh = holdPolicy(0);
  const local = holdPolicy(1);
  const remote = holdPolicy(2);
  const retainedReply = { nonce: '0' };
  const guestReply = { nonce: '7b' };
  const timeout = { error: 'timeout' };
  assert.equal(fresh(retainedReply), false);
  assert.equal(fresh(guestReply), false);
  assert.equal(local(guestReply), false);
  assert.equal(remote(timeout), false);
  assert.equal(remote({}), false);
  assert.equal(remote(retainedReply), false);
  assert.equal(local(retainedReply), true);
  assert.equal(remote(guestReply), true);
  assert.equal(remote(timeout), false);
  assert.equal(remote(retainedReply), true);
  assert.equal(local(timeout), false);
  assert.equal(local(guestReply), true);
});

async function fixture(t, server) {
  const sockets = new Set();
  server.on('connection', socket => sockets.add(socket));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => {
    for (const socket of sockets) socket.destroy();
    server.close();
  });
  return () => {
    const stream = createConnection(server.address().port, '127.0.0.1');
    sockets.add(stream);
    return stream;
  };
}

test('ingress stream tags separate retained requests from new connections', async t => {
  const open = await fixture(t, retained());
  const stream = open();
  const first = await request(stream, 11);
  const second = await request(stream, 12);
  const third = await request(open(), 13);
  assert.deepEqual([first, second, third].map(row => [row.last, row.nonce, row.connections, row.requests]),
    [[11, '0', 1, 1], [12, '0', 1, 2], [13, '0', 2, 3]]);
  assert(BigInt(third.ns) > BigInt(first.ns));
  await assert.rejects(request(stream, 0), /closed/);
});

test('ingress stream probes reject incomplete or mismatched replies and retain the guest witness', async t => {
  const open = await fixture(t, createServer(socket => {
    socket.once('data', data => {
      const request = data.readBigUInt64BE();
      const frame = Buffer.alloc(56);
      [0n, 123n, 1000000000000n, 50n, 4n, 27n, 999999999999n]
        .forEach((value, i) => frame.writeBigUInt64BE(value, i * 8));
      if (request === 2n) return socket.end(frame.subarray(0, 40));
      if (request === 3n) return;
      socket.write(frame.subarray(0, 9));
      socket.end(frame.subarray(9));
    });
  }));
  const witness = await request(open(), 0);
  assert.deepEqual(witness, {nonce: '7b', ns: '1000000000000', requests: 50, connections: 4, last: 27,
    last_ns: '999999999999'});
  const mismatched = open();
  await assert.rejects(request(mismatched, 1), /wrong echo/);
  assert(mismatched.destroyed);
  await assert.rejects(request(open(), 2), /closed/);
  await assert.rejects(request(open(), 3, 100), /timeout/);
});
