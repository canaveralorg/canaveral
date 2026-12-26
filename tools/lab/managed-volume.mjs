#!/usr/bin/env node
// Generate specs and compare logs for one managed volume on an installed lab node.
// This tool never sends requests or reboots a node.
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const scope = '--organisation ORG_ID --project PROJECT_ID';
export const usage = `Usage: node tools/lab/managed-volume.mjs
  volume NODE_ID
  seed VOLUME_ID IMAGE_ID ARCHITECTURE RUN
  restart|revision VOLUME_ID IMAGE_ID ARCHITECTURE RUN SEED_LOGS
  check RUN SEED_LOGS RESTART_LOGS REVISION_LOGS REBOOT_LOGS
IMAGE_ID names an imported BusyBox image. RUN is 16 hex digits, new for each volume.

Save the volume and seed output in separate files. Use the same project throughout.
  cvl volume ${scope} create VOLUME_ID --spec VOLUME_SPEC
  cvl permanent ${scope} service create SERVICE_ID --spec SEED_SPEC

Use the seed logs to generate the restart and revision specs. Apply them in order,
using the current service version for each edit. Wait for the restart stage to
exit once after 30 seconds and read the value again before applying the revision.
  cvl permanent ${scope} service edit SERVICE_ID --version VERSION --spec SPEC

Save separate JSON logs after the seed, restart, revision and lab node reboot.
  cvl --output json permanent ${scope} service logs SERVICE_ID
Run check with those four files. Confirm the copy and lifecycle on the host separately.`;

const payload = readFileSync(new URL('./managed-volume.sh', import.meta.url), 'utf8');
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const stages = ['seed', 'restart', 'revision', 'reboot'];

function need(ok, why) {
  if (!ok) throw new Error(why);
}
function id(value, name) {
  need(uuid.test(value), `${name} is not a lower case UUID`);
  return value;
}
function runId(value) {
  need(/^[0-9a-f]{16}$/.test(value), 'RUN is not 16 lower case hex digits');
  return value;
}

export function volumeSpec(node) {
  return { sizeBytes: 16 * 1024 * 1024, placement: { kind: 'local', nodeId: id(node, 'NODE_ID') } };
}

export function serviceSpec(stage, volume, image, architecture, run, value) {
  need(['aarch64', 'x86_64'].includes(architecture), 'ARCHITECTURE is aarch64 or x86_64');
  const args = ['-c', payload, 'managed-volume', stage, runId(run)];
  if (stage !== 'seed') args.push(id(value, 'value'));
  const container = {
    name: 'probe',
    image: { id: id(image, 'IMAGE_ID') },
    command: ['/bin/sh'],
    args,
    resources: { cpuMillicores: 100, memoryBytes: 32 * 1024 * 1024, diskBytes: 8 * 1024 * 1024, gpuMemoryBytes: 0 },
    ports: [],
    // The seed must not run again by itself. The later stages must.
    restartPolicy: stage === 'seed' ? 'never' : 'always',
    volumes: [{ id: id(volume, 'VOLUME_ID'), destination: '/data' }],
    secrets: [],
  };
  return {
    schemaVersion: 1,
    name: 'managed-volume-probe',
    workload: { kind: 'service', config: { architecture, replicas: 1, containers: [container] } },
  };
}

// The probe lines of one saved log read. A host escapes a newline as \u{a}.
function lines(capture, run, name) {
  const [slot, ...others] = Array.isArray(capture) ? capture : [];
  const [member, ...rest] = slot?.members ?? [];
  need(slot?.replica === 0 && slot.state === 'running' && member?.member === 'probe' &&
    !others.length && !rest.length, `${name}: no output of one running probe`);
  const text = member.stdout.text.split('\\u{a}');
  if (member.stdout.truncated) text.shift();
  const found = text.filter(Boolean).map(line => {
    try { return JSON.parse(line); }
    catch { throw new Error(`${name}: unreadable line`); }
  });
  need(found.length, `${name}: nothing printed`);
  const stage = name === 'reboot' ? 'revision' : name;
  for (const line of found) {
    need(line?.probe === 'managed-volume' && line.run === run && line.stage === stage,
      `${name}: line of another run or stage`);
    need(line.status !== 'refused', `${name}: refused, ${line.reason}`);
    need([line.value, line.boot, line.instance].every(field => uuid.test(field)) &&
      /^7:\d+$/.test(line.device), `${name}: incomplete line`);
  }
  return found;
}

function seeded(capture, run) {
  const found = lines(capture, run, 'seed');
  need(found.length === 1 && found[0].status === 'seeded', 'seed: not exactly one first write');
  return found[0];
}

export function check(run, captures) {
  runId(run);
  const first = seeded(captures.seed, run);
  const [restart, revision, reboot] = stages.slice(1).map(name => {
    const found = lines(captures[name], run, name);
    need(found.every(line => line.value === first.value), `${name}: not the value the seed wrote`);
    need(found.at(-1).status === 'read', `${name}: no reread`);
    return found.at(-1);
  });
  need(uuid.test(restart.previous) && restart.previous !== restart.instance &&
    restart.previousBoot === restart.boot, 'restart: no earlier instance on the same boot');
  need(reboot.boot !== revision.boot, 'reboot: the node did not boot again');
  need(new Set([first, restart, revision, reboot].map(line => line.instance)).size === stages.length,
    'the same instance answered two stages');
  return {
    run,
    payload: 'consistent',
    acceptance: 'not-assessed',
    value: first.value,
    boots: { beforeReboot: revision.boot, afterReboot: reboot.boot },
    devices: Object.fromEntries([first, restart, revision, reboot].map((line, at) => [stages[at], line.device])),
    stillRequired: [
      'the placed node and one unchanged volume copy ID at every stage, from the control plane',
      'host evidence at every stage that the loop device above is backed by that copy, whose ext4 UUID is the copy ID',
      'the service generation of each stage and the node record of the container restart and reboot',
    ],
  };
}

export function main([command, ...args]) {
  const load = file => JSON.parse(readFileSync(file, 'utf8'));
  if (command === 'volume' && args.length === 1) return volumeSpec(args[0]);
  if (command === 'seed' && args.length === 4) return serviceSpec('seed', ...args);
  if (['restart', 'revision'].includes(command) && args.length === 5) {
    const [volume, image, architecture, run, logs] = args;
    return serviceSpec(command, volume, image, architecture, run, seeded(load(logs), runId(run)).value);
  }
  if (command === 'check' && args.length === 5) {
    const [run, ...files] = args;
    return check(run, Object.fromEntries(stages.map((name, at) => [name, load(files[at])])));
  }
  throw new Error(usage);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const args = process.argv.slice(2);
    if (args.length === 1 && args[0] === '--help') console.log(usage);
    else console.log(JSON.stringify(main(args), null, 2));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
