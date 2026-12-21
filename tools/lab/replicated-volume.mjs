#!/usr/bin/env node
// Exercise a *real* DRBD resource on two disposable disks and a diskless
// voter. Keep the old descriptor open until both attempts have failed.
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createEvidence, exitCodes, labRunner, parseArgs, sha256, trialSource, VolumeError } from './remote-volume.mjs';

const roles = { a: 'target', b: 'first', c: 'second' };
const slots = Object.keys(roles);
const node = slot => slots.indexOf(slot);
const claim = 'Synchronous DRBD 9 protocol C on a private link with a diskless third vote. ' +
  'The former primary retained its open descriptor across loss of quorum. ' +
  'Measured on three disposable guests sharing one Mac. No installed daemon, production failover or timing qualification.';
export const blockDigest = (run, name) => sha256((run + '/' + name).repeat(256).slice(0, 4096));
function need(ok, message, kind = 'failed') {
  if (!ok) throw new VolumeError(kind, message);
}

export function record(line, slot, verb, run, boots) {
  const match = /^([a-f0-9]{16}) ([abc]) ([a-z0-9-]+) ([\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}) (\d+\.\d{2}) (\S.*)\n$/.exec(line);
  need(match && match[1] === run && match[2] === slot && match[3] === verb, 'unbound guest result', 'inconclusive');
  const [, , , , boot, seconds, value] = match;
  const previous = boots[slot];
  const time = Number(seconds);
  need(Number.isFinite(time) && time >= 0 && !/^0[-0]+$/.test(boot), 'missing guest clock', 'inconclusive');
  need(!previous || (previous.boot === boot && previous.time <= time), 'guest restarted or clock regressed', 'inconclusive');
  need(slots.every(other => other === slot || boots[other]?.boot !== boot), 'duplicated guest', 'inconclusive');
  boots[slot] = { boot, time };
  if (verb !== 'status') return value;
  let data;
  try { data = JSON.parse(value); } catch { throw new VolumeError('inconclusive', 'bad kernel status'); }
  need(data?.name === 'cvl-' + run && data['node-id'] === node(slot) && data.devices?.length === 1 &&
    data.devices[0].minor === 71 && data.devices[0].volume === 0 && data.connections?.length === 2,
  'unexpected DRBD resource');
  const peers = {};
  for (const connection of data.connections) {
    const peer = slots[connection['peer-node-id']];
    const disk = connection.peer_devices?.[0];
    const path = connection.paths?.[0];
    const endpoint = (p, s) => p?.address === '10.77.0.' + (node(s) + 1) && p.port === 7789 && p.family === 'ipv4';
    need(peer && peer !== slot && !peers[peer] && connection.peer_devices.length === 1 &&
      disk.volume === 0 && connection.paths.length === 1 && endpoint(path.this_host, slot) &&
      endpoint(path.remote_host, peer), 'wrong DRBD peer or path');
    peers[peer] = { connection: connection['connection-state'], established: path.established, role: connection['peer-role'],
      disk: disk['peer-disk-state'], sync: disk['replication-state'], dirty: disk['out-of-sync'] };
  }
  const local = data.devices[0];
  return { role: data.role, disk: local['disk-state'], quorum: local.quorum, open: local.open, peers };
}

// A role alone cannot show whether a primary can write. During the cut
// both kernels call themselves Primary, but only B should have quorum.
export function converged(views, { primary, partition = false, blank = false,
  isolated = partition ? 'a' : undefined, held = (partition || primary === 'a') ? 'a' : null }) {
  const role = s => s === primary || (s === 'a' && partition) ? 'Primary' : 'Secondary';
  const disk = s => s === 'c' ? 'Diskless' : blank ? 'Inconsistent' : 'UpToDate';
  return slots.every(s => {
    const v = views[s];
    if (v?.role !== role(s) || v.disk !== disk(s) || v.quorum !== (s !== isolated) ||
        v.open !== (s === held)) return false;
    return slots.every(p => {
      if (p === s) return true;
      const link = v.peers[p];
      if (s === isolated || p === isolated) {
        return ['Unconnected', 'Connecting'].includes(link.connection) && link.established === false &&
          link.role === 'Unknown' && link.disk === 'DUnknown';
      }
      return link.connection === 'Connected' && link.established === true && link.sync === 'Established' &&
        link.role === role(p) && link.disk === disk(p) && (blank || link.dirty === 0);
    });
  });
}

export async function prove({ run, call, observe, maxSamples = 100, pause = delay, service }) {
  const expect = async (slot, verb, value) => {
    need(await call(slot, verb) === value, slot + ' unexpected ' + verb);
  };
  const full = async (verb, value) => {
    for (const slot of slots) await expect(slot, verb, value);
  };
  const settle = async (name, state) => {
    for (let i = 0; i < maxSamples; i++) {
      const views = {};
      for (const slot of slots) views[slot] = await call(slot, 'status');
      if (converged(views, state)) {
        observe(name, views);
        return;
      }
      if (i + 1 < maxSamples) await pause(500);
    }
    throw new VolumeError('inconclusive', 'no converged view at ' + name);
  };
  const first = blockDigest(run, 'first');
  const second = blockDigest(run, 'second');
  const copies = async (a, b) => {
    await expect('a', 'raw', a);
    await expect('b', 'raw', b);
  };
  await full('preflight', 'ready');
  await full('prepare', 'prepared');
  await full('up', 'up');
  await settle('blank', { blank: true });
  await expect('a', 'seed', 'seeded');
  await settle('in-sync', {});
  if (service) {
    await service({ expect, call, settle, observe });
    return;
  }
  await expect('a', 'primary', 'primary');
  await expect('a', 'hold', first);
  await settle('flushed', { primary: 'a' });
  await copies(first, first);
  await expect('a', 'isolate', 'isolated');
  await settle('old-primary-lost-quorum', { partition: true });
  await expect('a', 'reject-1', 'pwrite:EIO');
  await copies(first, first);
  await expect('b', 'primary', 'primary');
  await settle('new-primary-has-quorum', { partition: true, primary: 'b' });
  await expect('b', 'read', first);
  await expect('b', 'replace', second);
  await expect('a', 'reject-2', 'pwrite:EIO');
  // If the rejected write touched even the isolated copy, a later
  // resynchronisation could mask it. Compare both before reconnecting.
  await copies(first, second);
  await expect('b', 'read', second);
  await settle('new-write-confirmed', { partition: true, primary: 'b' });
  await expect('a', 'release', 'released');
  await expect('a', 'secondary', 'secondary');
  await expect('a', 'heal', 'healed');
  await settle('resynchronised', { primary: 'b' });
  await copies(second, second);
  await expect('b', 'secondary', 'secondary');
  for (const slot of ['c', 'b', 'a']) await expect(slot, 'down', 'down');
  await copies(second, second);
}

export async function main(argv, env = process.env, { runnerFor, maxSamples, pause, serviceFor, serviceClaim } = {}) {
  let options;
  let evidence;
  let source;
  try {
    options = parseArgs(argv, env);
    source = trialSource(options, runnerFor);
    evidence = createEvidence(options.evidenceDir);
  } catch {
    console.error('Expected an explicit disposable cluster, a clean revision for live runs and a fresh evidence directory.');
    return exitCodes.refused;
  }
  const run = options.cleanupRun ?? randomBytes(8).toString('hex');
  const mode = options.cleanupRun ? 'cleanup' : serviceFor ? 'service' : 'partition';
  const scope = options.cleanupRun ? null : serviceFor ? serviceClaim : claim;
  const started = new Date().toISOString();
  const checkpoints = [];
  const metadata = { run, mode, started, source, claim: scope };
  evidence.write('run.json', metadata);
  console.error('replicated-volume run ' + run + ' (resume cleanup with --cleanup=' + run + ')');
  const script = readFileSync(new URL('./replicated-volume-guest.sh', import.meta.url), 'utf8')
    .replace('/* VOLUME_WRITER */', () => readFileSync(new URL('./volume-write.c', import.meta.url), 'utf8'));
  const invoke = runnerFor?.(run) ?? labRunner({ lab: fileURLToPath(new URL('./lab', import.meta.url)), script, run, env });
  const control = new AbortController();
  const abort = () => control.abort();
  for (const name of ['SIGINT', 'SIGTERM']) process.on(name, abort);
  const boots = {};
  const touched = new Set(options.cleanupRun ? slots : []);
  const call = async (slot, verb) => {
    const signal = verb === 'cleanup' ? undefined : control.signal;
    if (signal?.aborted) throw new VolumeError('interrupted', 'interrupted');
    if (verb === 'prepare') touched.add(slot);
    const timeoutS = serviceFor ? ({ prepare: 300, cold: 600 }[verb] ?? 90) : 90;
    const result = await invoke({ role: roles[slot], verb, args: serviceFor ? ['service'] : [], timeoutS, signal });
    if (result.code !== 0 || result.aborted || result.timedOut) {
      evidence.event('error', { slot, verb, exit: result.code, stderr: result.stderr });
      throw new VolumeError(result.aborted ? 'interrupted' : result.timedOut ? 'inconclusive' :
        verb === 'preflight' ? 'refused' : 'failed', slot + ' failed ' + verb);
    }
    const value = record(result.stdout, slot, verb, run, boots);
    evidence.event('observation', { slot, verb, ...boots[slot], value });
    return value;
  };
  const observe = name => {
    checkpoints.push(name);
    evidence.event('checkpoint', { name });
  };
  let status = 'passed';
  let message;
  const residues = [];
  let readyForCleanup = !serviceFor;
  try {
    const service = serviceFor?.({ run, env, evidence, boots, signal: control.signal });
    if (!options.cleanupRun) await prove({ run, call, observe, maxSamples, pause, service });
    // Stop before removing either replica when any service or export is
    // still present. An interrupted handoff needs operator inspection.
    if (serviceFor) {
      for (const slot of slots) need(await call(slot, 'pre-clean') === 'idle', slot + ' still in use');
      readyForCleanup = true;
    }
  } catch (error) {
    status = error instanceof VolumeError ? error.kind : 'failed';
    message = error.message;
  } finally {
    for (const slot of ['a', 'b', 'c']) {
      if (!touched.has(slot)) continue;
      if (!readyForCleanup) { residues.push(slot); continue; }
      try {
        need(await call(slot, 'cleanup') === 'clean', 'guest still busy');
      } catch {
        residues.push(slot);
        if (serviceFor) readyForCleanup = false;
      }
    }
    for (const name of ['SIGINT', 'SIGTERM']) process.off(name, abort);
  }
  if (control.signal.aborted) status = 'interrupted';
  if (status !== 'interrupted' && residues.length) status = 'failed';
  if (status === 'passed' && options.cleanupRun) status = 'cleaned';
  const cleanup = { clean: residues.length === 0, residues };
  evidence.write('result.json', { ...metadata, finished: new Date().toISOString(),
    status, message, checkpoints, cleanup });
  console.error('replicated-volume ' + status + (message ? ' (' + message + ')' : ''));
  if (!cleanup.clean) console.error('Inspect leftover resources on slots ' + residues.join(', '));
  return exitCodes[status];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href)
  process.exitCode = await main(process.argv.slice(2));
