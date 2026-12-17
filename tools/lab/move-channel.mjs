// Streamed to each guest alongside move-guest.mjs. Carry explicit half-closes
// over Lima so a supervisor can report a halt long after its grants end.
import { createConnection, createServer } from 'node:net';
import { once } from 'node:events';
import { setTimeout as sleep } from 'node:timers/promises';

function send(message) {
  process.stdout.write(JSON.stringify(message) + '\n');
}

async function listen(path) {
  const server = createServer({ allowHalfOpen: true });
  server.listen(path);
  await once(server, 'listening');
  const accepted = once(server, 'connection').then(([socket]) => {
    server.close();
    return socket;
  });
  return { accepted };
}

async function connect(path) {
  for (let tries = 0; ; tries++) {
    const socket = createConnection({ path, allowHalfOpen: true });
    try {
      await once(socket, 'connect');
      return socket;
    } catch (error) {
      socket.destroy();
      if (tries >= 600 || !['ENOENT', 'ECONNREFUSED'].includes(error.code)) throw error;
      await sleep(50);
    }
  }
}

// Before starting the test, pass a challenge and a FIN over the very same
// three management connections. The reply must travel back after the FIN.
async function challenge(socket, control, label) {
  const request = 'check ' + label;
  const reply = 'checked ' + label;
  if (control) socket.end(request);
  let bytes = '';
  socket.on('data', chunk => {
    bytes += chunk;
    if (bytes.length > 128) socket.destroy(new Error('Oversized check'));
  });
  await once(socket, 'end');
  if (bytes !== (control ? reply : request)) throw new Error('Wrong half-close check');
  if (!control) socket.end(reply);
}

export async function moveChannel({ role, run }, directory, launch, input) {
  const control = role === 'control';
  const slots = control ? ['source', 'destination'] : [role];
  const links = new Map();
  const checks = new Map();
  let localPeer;
  const path = slot => directory + '/' + slot + '.sock';
  function attach(slot, socket) {
    const link = { socket, ended: false, closed: once(socket, 'close') };
    links.set(slot, link);
    socket.on('data', bytes => send({ slot, data: bytes.toString('base64') }));
    socket.on('end', () => send({ slot, data: null }));
  }
  for (const slot of slots) {
    const testPath = directory + '/' + slot + '.check';
    const { accepted } = await listen(testPath);
    const client = await connect(testPath);
    attach(slot, await accepted);
    checks.set(slot, client);
  }
  let phase = 'ready';
  send({ state: phase });
  // Fail promptly on management loss even while waiting for a test socket.
  process.stdin.once('end', () => {
    if (phase !== 'done') {
      console.error('Move management connection closed early on ' + role);
      process.exit(1);
    }
  });
  let length = 0;
  let buffer = '';
  for await (const chunk of input) {
    length += chunk.length;
    if (length > 4 * 1024 * 1024) throw new Error('Oversized move channel');
    buffer += chunk.toString('utf8');
    let newline;
    while ((newline = buffer.indexOf('\n')) >= 0) {
      const frame = JSON.parse(buffer.slice(0, newline));
      buffer = buffer.slice(newline + 1);
      if (['clock-settings', 'clock'].includes(frame.command) && ['checked', 'running', 'done'].includes(phase)) {
        if (frame.command === 'clock-settings') send({ state: 'clock-settings', discipline: phase1ClockDiscipline() });
        else send({ state: 'clock', sample: phase1ClockSample() });
      } else if (frame.command === 'check' && phase === 'ready') {
        phase = 'checking';
        Promise.all(slots.map(async slot => {
          await challenge(checks.get(slot), control, run + '/' + slot);
          await links.get(slot).closed;
          links.delete(slot);
          if (!control) {
            localPeer = (await listen(path(slot))).accepted;
          }
        })).then(() => {
          phase = 'checked';
          send({ state: phase });
        });
      } else if (frame.command === 'start' && phase === 'checked') {
        phase = 'running';
        const execution = launch();
        // A failed launch cannot provide a socket. Observe it immediately.
        const started = Promise.race([
          control ? Promise.all(slots.map(async slot => attach(slot, await connect(path(slot)))))
            : localPeer.then(socket => attach(role, socket)),
          execution.then(() => { throw new Error('Test exited before connecting'); }),
        ]);
        await started;
        if (control) {
          send({ state: 'bound' });
        }
        // Do not publish the receipt until every local stream has drained.
        execution.then(async receipt => {
          if (links.size !== slots.length) throw new Error('Missing local peer');
          await Promise.all([...links.values()].map(l => l.closed));
          phase = 'done';
          send({ state: phase, receipt });
        });
      } else {
        const link = links.get(frame.slot);
        if (!link || link.ended || !['checking', 'running'].includes(phase)) throw new Error('Unexpected relay data');
        if (frame.data === null) {
          link.ended = true;
          link.socket.end();
        } else {
          const data = Buffer.from(frame.data, 'base64');
          if (!data.length || data.toString('base64') !== frame.data) throw new Error('Invalid relay data');
          if (!link.socket.write(data)) await once(link.socket, 'drain');
        }
      }
    }
  }
  if (phase !== 'done' || buffer) throw new Error('Move management connection closed early');
}
