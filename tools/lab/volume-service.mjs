#!/usr/bin/env node
// Opt-in integration gate. Compute lives on C. Only the private config
// filesystem crosses the storage network, never the owner's media or state.
import { readFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { hostnqnFor, labRunner, sha256, VolumeError } from './remote-volume.mjs';
import { main as replicate } from './replicated-volume.mjs';

const serviceClaim = 'A single disposable Jellyfin workload uses NVMe/TCP from a DRBD primary on another guest. ' +
  'The service keeps playing with the secondary isolated. Switching the export to the other disk is an ordered, ' +
  'offline operation after confirmed destruction and unmount. No automatic failover, live migration, NAS or production data.';
const slots = { a: 'target', b: 'first', c: 'second' };
const load = name => readFileSync(new URL(name, import.meta.url), 'utf8');
function required(ok, why) {
  if (!ok) throw new VolumeError('failed', why);
}
export function serviceScripts() {
  const attachment = load('./volume-export.sh');
  const compute = load('./volume-service-guest.sh')
    .replace('# DIRECTORY_REPLICA', () => load('./directory-replica.sh'))
    .replace('# VOLUME_EXPORT', () => attachment);
  return { attachment, compute };
}

function deriveUuid(runId, owner, label) {
  const h = sha256('canaveral-lab-volume-export:v1:' + runId + ':' + owner + ':' + label).slice(0, 32);
  const variant = ((parseInt(h[16], 16) & 3) | 8).toString(16);
  return [h.slice(0, 8), h.slice(8, 12), '8' + h.slice(13, 16), variant + h.slice(17, 20), h.slice(20)].join('-');
}

export function namesFor(runId, owner) {
  const hostUuid = deriveUuid(runId, owner, 'host');
  return {
    nqn: 'nqn.2026-12.studio.seventwo.canaveral:lab-volume-export:' + runId + '-' + owner,
    hostUuid,
    hostnqn: hostnqnFor(hostUuid),
    nsUuid: deriveUuid(runId, owner, 'namespace'),
  };
}

const attachmentResults = {
  export: 'exported', 'check-export': 'exported', attach: 'attached', 'check-attach': 'attached',
  detach: 'detached', withdraw: 'withdrawn',
};

// A cleanup reply of "absent" can be safe to repeat but cannot demonstrate
// an ordered handover. Demand positive receipts for the live run.
export function checkAttachment(f, state, mounted = false) {
  const { owner, run, verb, drbd } = f;
  const names = namesFor(run, owner);
  const address = owner === 'a' ? '10.77.0.1' : '10.77.0.2';
  const guest = ['attach', 'check-attach', 'detach'].includes(verb) ? 'c' : owner;
  required(['a', 'b'].includes(owner) && f.slot === guest && f.ok === true &&
    Object.hasOwn(attachmentResults, verb) && f.result === attachmentResults[verb] &&
    f.transport === 'tcp' && f.traddr === address && f.trsvcid === 4420 &&
    f.subsystem_nqn === names.nqn && f.host_nqn === names.hostnqn && f.namespace_uuid === names.nsUuid,
  'foreign or incomplete attachment reply');
  if (verb === 'detach') {
    required(state.controller && f.controller === state.controller && f.device === state.device, 'different controller detached');
    state.controller = state.device = undefined;
    return;
  }
  required(drbd?.resource === 'cvl-' + run, 'foreign DRBD resource');
  if (verb === 'withdraw') {
    required(!state.controller && f.listener === null && drbd.role === 'Primary' && drbd.open === false,
      'export still present');
    return;
  }
  const bytes = f.size_bytes;
  required(Number.isSafeInteger(bytes) && bytes > 3000000000 && bytes < 3221225472 &&
    (state.bytes === undefined || state.bytes === bytes), 'different volume geometry');
  state.bytes = bytes;
  if (guest !== 'c') {
    required(f.device === '/dev/drbd71' && f.device_numbers === '147:71' && f.namespace_id === 1 &&
      f.namespace_enabled === true && f.allow_any_host === false && Array.isArray(f.allowed_hosts) &&
      f.allowed_hosts.length === 1 && f.allowed_hosts[0] === names.hostnqn && f.controller_limit === 1 &&
      f.listener === address + ':4420' && Array.isArray(f.connected_peers) && f.connected_peers.length === 0 &&
      drbd.minor === 71 && drbd.role === 'Primary' && drbd.disk === 'UpToDate' && drbd.quorum === true && drbd.open === true,
    'export did not exclusively hold the current primary');
    return;
  }
  required(/^nvme\d+$/.test(f.controller) && /^nvme\d+n\d+$/.test(f.device) &&
    Number.isSafeInteger(f.sectors) && Number.isSafeInteger(f.blocks) && Number.isSafeInteger(f.logical_block_bytes) &&
    Number.isSafeInteger(f.tcp_connections) && Number.isSafeInteger(f.mounts) &&
    f.controller_id === 1 && f.controller_state === 'live' && f.src_addr === '10.77.0.3' &&
    f.sectors * 512 === bytes && f.blocks * f.logical_block_bytes === bytes && f.tcp_connections > 0 &&
    (mounted ? verb === 'check-attach' && f.mounts > 0 : f.mounts === 0) && f.users === 0 && drbd.role === 'Secondary' && drbd.disk === 'Diskless' &&
    drbd.owner_role === 'Primary' && drbd.owner_disk === 'UpToDate' && drbd.size_bytes === bytes,
  'unverified or busy namespace');
  if (verb === 'attach') {
    required(!state.controller, 'overlapping attachment');
    state.controller = f.controller;
    state.device = f.device;
  } else {
    required(state.controller === f.controller && state.device === f.device, 'changed namespace');
  }
}

export function client({ run, env, evidence, boots, signal, invoke }) {
  const attachmentState = {};
  if (!invoke) {
    const lab = fileURLToPath(new URL('./lab', import.meta.url));
    const { attachment, compute } = serviceScripts();
    invoke = { attachment: labRunner({ lab, script: attachment, run, env }), compute: labRunner({ lab, script: compute, run, env }) };
  }
  return async (kind, slot, verb, owner, expected) => {
    const timeoutS = { start: 780, probe: 240, stop: 150, stage: 180, mount: 300 }[verb] ?? 150;
    const label = slot + ' ' + verb + ' on ' + owner;
    if (signal.aborted) throw new VolumeError('interrupted', label);
    evidence.event('step', { source: kind, slot, verb, owner });
    const output = await invoke[kind]({ role: slots[slot], verb, args: [owner], timeoutS, signal });
    if (output.aborted) throw new VolumeError('interrupted', label);
    if (output.timedOut) throw new VolumeError('inconclusive', label + ' timed out');
    if (output.code !== 0) {
      // A child can also print application output. Keep only the guest guard's fixed diagnostic.
      const reason = /^service guest refused: ([a-z0-9 -]{1,72})$/m.exec(output.stderr ?? '')?.[1];
      throw new VolumeError('failed', label + ' refused' + (reason ? ' (' + reason + ')' : ''));
    }
    let facts;
    try { facts = JSON.parse(output.stdout); }
    catch { throw new VolumeError('inconclusive', label + ' missing facts'); }
    required(facts?.run === run && facts.slot === slot && facts.verb === verb && facts.owner === owner, label + ' mismatched reply');
    const current = boots[slot];
    required(current && facts.boot === current.boot && typeof facts.uptime === 'string' && /^\d+\.\d{2}$/.test(facts.uptime) &&
      Number.isFinite(Number(facts.uptime)) && Number(facts.uptime) >= current.time, label + ' wrong guest or time');
    if (kind === 'compute' && verb === 'stage') {
      required(typeof facts.replica_sha256 === 'string' && /^[a-f0-9]{64}$/.test(facts.replica_sha256) &&
        facts.media_sha256 === sha256(load('./media-playback.mjs')), label + ' unverified replica or playback script');
    }
    if (kind === 'compute') required(facts.result === expected, label + ' wrong result');
    else checkAttachment(facts, attachmentState, expected === 'mounted');
    current.time = Number(facts.uptime);
    evidence.event('checked', { slot, verb, owner, outcome: facts.result, boot: facts.boot, uptime: facts.uptime,
      device: facts.device, size_bytes: facts.size_bytes, mounts: facts.mounts,
      replica_sha256: facts.replica_sha256, media_sha256: facts.media_sha256 });
    return facts;
  };
}

export function serviceFor(options) {
  const run = client(options);
  return ({ call, expect, settle, observe }) => exercise({ call, expect, settle, observe, run });
}

export async function exercise({ call, expect, settle, observe, run }) {
  const compute = (owner, verb, expected) => run('compute', 'c', verb, owner, expected);
  await compute('a', 'stage', 'staged');
  for (const owner of ['a', 'b']) {
    const replica = owner === 'a' ? 'b' : 'a';
    const target = verb => run('attachment', owner, verb, owner);
    const initiator = (verb, expected) => run('attachment', 'c', verb, owner, expected);
    await expect(owner, 'primary', 'primary');
    await settle(owner + '-promoted', { primary: owner, held: null });
    await target('export');
    await target('check-export');
    await initiator('attach');
    await initiator('check-attach');
    await compute(owner, 'mount', 'mounted');
    await initiator('check-attach', 'mounted');
    await compute(owner, 'start', 'healthy');
    await settle(owner + '-serving', { primary: owner, held: owner });
    await expect(replica, 'cut-secondary', 'isolated');
    await settle(owner + '-degraded', { primary: owner, held: owner, isolated: replica });
    await compute(owner, 'probe', 'played');
    await settle(owner + '-played', { primary: owner, held: owner, isolated: replica });
    await expect(replica, 'heal', 'healed');
    await settle(owner + '-rejoined', { primary: owner, held: owner });
    await compute(owner, 'verify', 'healthy');
    await compute(owner, 'stop', 'unmounted');
    await initiator('check-attach', 'unmounted');
    await initiator('detach');
    await target('withdraw');
    await settle(owner + '-withdrawn', { primary: owner, held: null });
    await expect(owner, 'secondary', 'secondary');
    await settle(owner + '-offline', {});
  }
  for (const slot of ['c', 'b', 'a']) await expect(slot, 'down', 'down');
  const a = await call('a', 'cold');
  const b = await call('b', 'cold');
  required(/^[\da-f]{64}$/.test(a) && a === b, 'cold filesystem mismatch');
  observe('equal-clean-filesystems');
  await compute('b', 'retire', 'clean');
}
export function main(argv, env = process.env) {
  return replicate(argv, env, { serviceFor, serviceClaim });
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href)
  process.exitCode = await main(process.argv.slice(2));
