// The Mac relays only private management traffic. Each guest owns one
// supervised command. No role may start until all three verify the inputs.
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { digest } from './phase1-transfer.mjs';
import { supervisedBuild, verifiedMedia } from './phase1-inputs.mjs';
import { moveEvidence } from './move-evidence.mjs';
import { phase1ClockCapture, phase1MoveOrdering } from './phase1-evidence.mjs';
import { destinationPermitBoundary } from './phase1-evidence-permit.mjs';

const roles = ['control', 'source', 'destination'];
const owners = roles.slice(1);
const cmdline = 'console=ttyAMA0 rdinit=/init panic=-1';

function insist(test, reason) {
  if (!test) throw new Error('Invalid move ' + reason);
}

function receiptFor(config, receipt) {
  const { role, run, pin, commit, media } = config;
  insist(receipt.run === run && receipt.role === role && receipt.pin === pin &&
    receipt.commit === commit && receipt.media === media &&
    typeof receipt.boot === 'string' && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(receipt.boot) &&
    !/^0+$/.test(receipt.boot.replaceAll('-', '')) &&
    Number.isSafeInteger(receipt.uid) && receipt.uid > 0 &&
    [receipt.kernel, receipt.qemu].every(v => typeof v === 'string' && /^[\w.+:~-]{1,128}$/.test(v)) &&
    Number.isSafeInteger(receipt.started) && receipt.started > 0 &&
    Number.isSafeInteger(receipt.finished) && receipt.finished >= receipt.started &&
    typeof receipt.record === 'string' && receipt.record.length <= 16384, role + ' receipt');
  return receipt;
}

async function launch(config, guests, kernel, initrd, save) {
  const source = ['phase1-evidence-guest', 'move-channel', 'move-guest'].map(name =>
    readFileSync(new URL('./' + name + '.mjs', import.meta.url), 'utf8')).join('\n');
  const peers = new Map();
  const receipts = {};
  const calibrations = Object.fromEntries(roles.map(role => [role, {}]));
  const destinationPermitForwarded = destinationPermitBoundary();
  const all = phase => roles.every(role => peers.get(role).phase === phase);
  const transmit = (peer, frame) => peer.child.stdin.write(JSON.stringify(frame) + '\n');
  const command = (role, name) => {
    const peer = peers.get(role);
    peer.phase = name;
    transmit(peer, { command: name });
  };
  const clockRequest = peer => peer.capture.clock.request(() => transmit(peer, { command: 'clock' }));
  function calibrate(peer, stage) {
    if (stage !== 'permit') peer.phase = stage;
    peer.capture = { stage };
    transmit(peer, { command: 'clock-settings' });
  }
  function route(peer, frame) {
    const { role, phase } = peer;
    const { state, slot, data } = frame;
    if (state === 'verified' && phase === 'verify') {
      peer.boot = frame.boot;
      peer.phase = 'verified';
      if (all('verified')) {
        insist(new Set(roles.map(r => peers.get(r).boot)).size === roles.length, 'duplicate guest boot');
        for (const [r, worker] of peers) {
          worker.phase = 'prepare';
          if (r === 'control') {
            worker.child.stdin.write('1');
          } else {
            worker.child.stdin.write(kernel);
            worker.child.stdin.write(initrd);
          }
        }
      }
    } else if (state === 'ready' && phase === 'prepare') {
      peer.phase = 'ready';
      if (all('ready')) roles.forEach(r => command(r, 'check'));
    } else if (state === 'checked' && phase === 'check') {
      peer.phase = 'checked';
      if (all('checked')) for (const worker of peers.values()) calibrate(worker, 'before');
    } else if (state === 'clock-settings' && peer.capture && !peer.capture.clock) {
      peer.capture.clock = phase1ClockCapture(peer.boot, frame.discipline);
      clockRequest(peer);
    } else if (state === 'clock' && peer.capture?.clock) {
      const { stage, clock } = peer.capture;
      const sample = clock.receive(frame.sample);
      if (!sample) {
        clockRequest(peer);
      } else {
        calibrations[role][stage] = sample;
        peer.capture = undefined;
        if (stage === 'before') {
          peer.phase = 'calibrated';
          if (all('calibrated')) command('control', 'start');
        } else if (stage === 'after') {
          peer.phase = 'done';
          peer.child.stdin.end();
        } else if (peer.phase === 'awaiting-permit-clock') {
          calibrate(peer, 'after');
        }
      }
    } else if (state === 'bound' && role === 'control' && phase === 'start') {
      insist(owners.every(r => peers.get(r).phase === 'calibrated'), 'coordinator startup');
      owners.forEach(r => command(r, 'start'));
    } else if (state === 'done' && phase === 'start') {
      const expected = role === 'control' ? owners : [role];
      insist(expected.every(s => peer.ends.has(s)), 'incomplete relay');
      receipts[role] = receiptFor({ ...config, role }, frame.receipt);
      insist(receipts[role].boot === peer.boot, 'changed guest boot');
      save(role + '.json', receipts[role].record);
      if (peer.capture) peer.phase = 'awaiting-permit-clock';
      else calibrate(peer, 'after');
    } else {
      insist(!state && ['check', 'start'].includes(phase) && owners.includes(slot) &&
        (role === 'control' || role === slot) && (data === null || typeof data === 'string'), 'relay frame');
      const target = peers.get(role === 'control' ? slot : 'control');
      insist(target.phase === phase, 'relay phase');
      const key = phase === 'check' ? 'check-' + slot : slot;
      insist(!peer.ends.has(key), 'data after EOF');
      if (data === null) peer.ends.add(key);
      transmit(target, { slot, data });
      if (role === 'control' && phase === 'start' && slot === 'destination' &&
        !target.capture && !calibrations.destination.permit && destinationPermitForwarded(data)) {
        calibrate(target, 'permit');
      }
    }
  }

  let failure;
  let kill;
  function cancel(reason) {
    if (failure) return;
    failure = reason;
    // An input EOF lets each remote process stop its own unit and retain
    // diagnostics. Reap only our local process groups if transport stalls.
    for (const { child } of peers.values()) child.stdin.destroy();
    kill = setTimeout(() => {
      for (const { child, closed } of peers.values()) {
        if (closed || !child.pid) continue;
        try { process.kill(-child.pid, 'SIGKILL'); }
        catch (error) { if (error.code !== 'ESRCH') console.error(error.message); }
      }
    }, 15000);
  }
  const interrupt = () => cancel(new Error('Interrupted move'));
  process.on('SIGINT', interrupt);
  process.on('SIGTERM', interrupt);
  const timer = setTimeout(() => cancel(new Error('Move timed out')), 830000);
  const exits = [];
  try {
    for (const role of roles) {
      const child = spawn('limactl', [
        '--tty=false', 'shell', '--start=false', '--reconnect=false', '--workdir', '/opt/canaveral-lab',
        guests[role], '/usr/bin/node', '--input-type=module', '-e', source, JSON.stringify({ ...config, role }),
      ], { env: { ...process.env, SSH: 'ssh' }, stdio: ['pipe', 'pipe', 'inherit'], detached: true });
      const peer = { role, child, phase: 'verify', ends: new Set() };
      peers.set(role, peer);
      let length = 0;
      let buffer = '';
      child.on('error', cancel);
      child.stdin.on('error', cancel);
      child.stdout.on('error', cancel);
      child.stdout.setEncoding('utf8').on('data', chunk => {
        if (failure) return;
        try {
          length += chunk.length;
          insist(length <= 4 * 1024 * 1024, 'channel size');
          buffer += chunk;
          let end;
          while ((end = buffer.indexOf('\n')) >= 0) {
            route(peer, JSON.parse(buffer.slice(0, end)));
            buffer = buffer.slice(end + 1);
          }
        } catch (error) { cancel(error); }
      });
      exits.push(new Promise(resolve => child.once('close', status => {
        peer.closed = true;
        if (peer.phase === 'verify') cancel(new Error(guests[role] + ' failed preflight. Check /usr/bin/node and the staged move test.'));
        else if (status !== 0 || peer.phase !== 'done' || buffer) cancel(new Error(role + ' did not complete'));
        resolve();
      })));
    }
  } catch (error) { cancel(error); }
  await Promise.all(exits);
  clearTimeout(timer);
  clearTimeout(kill);
  process.off('SIGINT', interrupt);
  process.off('SIGTERM', interrupt);
  if (failure) throw failure;
  return { receipts, calibrations };
}

async function move(control, pin, image, kernelPin, busybox, toolsPin, manifest, directory) {
  const guests = { control, source: 'cvl-lab-h1', destination: 'cvl-lab-h2' };
  const build = supervisedBuild(manifest, pin);
  const { kernel, initrd, marker } = verifiedMedia(image, kernelPin, busybox, toolsPin);
  const base = digest(Buffer.alloc(1024 * 1024));
  const initrdPin = digest(initrd);
  const parts = [base, kernelPin, initrdPin, digest('aarch64'), digest(cmdline), digest(marker)];
  const media = digest(Buffer.concat([Buffer.from('canaveral-vm-move-v1\0'), ...parts.map(p => Buffer.from(p, 'hex'))]));
  const run = randomUUID();
  const config = {
    ...build, pin, run, media, cmdline, marker, kernel_length: kernel.length, initrd_length: initrd.length,
    kernel_sha256: kernelPin, initrd_sha256: initrdPin, base_sha256: base, busybox_sha256: toolsPin,
  };
  mkdirSync(directory, { mode: 0o700 });
  const save = (name, data) => writeFileSync(join(directory, name), data, { mode: 0o600, flag: 'wx', flush: true });
  const start = { ...config, guests, host_sent: new Date().toISOString() };
  save('inputs.json', JSON.stringify(start) + '\n');
  const { receipts: reports, calibrations } = await launch(config, guests, kernel, initrd, save);
  const evidence = moveEvidence({ run, media, receipts: Object.fromEntries(roles.map(r => [r, reports[r].record])) });
  insist(new Set(roles.map(r => reports[r].boot)).size === roles.length &&
    owners.every(r => evidence[r].boot === reports[r].boot), 'guest boot identities');
  evidence.cross_guest_ordering = phase1MoveOrdering(calibrations, evidence);
  const workers = {};
  for (const role of roles) {
    const { boot, uid, kernel, qemu, started, finished } = reports[role];
    workers[role] = { guest: guests[role], boot, uid, kernel, qemu, started, finished };
  }
  const result = { ...start, host_received: new Date().toISOString(), workers, evidence };
  save('move.json', JSON.stringify(result) + '\n');
  const ordering = evidence.cross_guest_ordering.status;
  if (ordering !== 'pass') throw new Error('cross-guest ordering ' + ordering + '. See move.json.');
  console.log(JSON.stringify(result));
}

try {
  await move(...process.argv.slice(2));
} catch (error) {
  console.error('lab: move-probe failed:', error.message);
  process.exitCode = 1;
}
