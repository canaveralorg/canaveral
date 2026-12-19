// Called directly by lab users to read phase 1 workload resource state.
// Usage: node phase1-workload-status.mjs PIN DEPLOY_RECEIPT DESCRIPTOR VM_UUID
import { readFileSync } from 'node:fs';
import { read, transfer } from './phase1-transfer.mjs';

const hex64 = /^[0-9a-f]{64}$/;
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(s => 'cnv-lab-' + s);

function call(pin, operation, ...args) {
  return transfer('cnv-lab-c1', 'phase1-workload-guest',
    [pin, 'cnv-lab-c1', '198.18.124.1', operation, ...args],
    [], 20_000, 65536);
}

const [pin, receiptPath, descriptorPath, vmId] = process.argv.slice(2);

try {
  if (!hex64.test(pin)) throw new Error('PIN must be a 64-character hex string.');
  if (!uuid.test(vmId)) throw new Error('VM UUID is invalid.');

  const receipt = JSON.parse(read(receiptPath, 262144));
  if (receipt.status !== 'deployed' || !hex64.test(receipt.build_sha256) ||
      !Array.isArray(receipt.guests) || receipt.guests.length !== names.length ||
      !receipt.guests.every((s, i) => s.guest === names[i])) {
    throw new Error('Expected a six-guest deployment receipt.');
  }
  if (receipt.build_sha256 !== pin) throw new Error('PIN does not match the deployment receipt.');

  const raw = JSON.parse(readFileSync(descriptorPath, 'utf8'));
  const { project: { organisationId, projectId } = {}, image: imageId } = raw ?? {};
  if (![organisationId, projectId, imageId].every(v => typeof v === 'string' && uuid.test(v))) {
    throw new Error(
      'Descriptor must contain project.organisationId, project.projectId and image UUIDs.');
  }

  const [org, project, vm, nodes] = await Promise.all([
    call(pin, 'show-org', organisationId),
    call(pin, 'show-project', organisationId, projectId),
    call(pin, 'show-vm', organisationId, projectId, vmId),
    call(pin, 'list-vm-nodes'),
  ]);

  const nodeUsage = await Promise.all(
    (nodes?.nodes ?? []).map(node => call(pin, 'node-usage', node.id))
  );

  console.log(JSON.stringify({
    status: 'workload_status',
    build_sha256: pin,
    organisationId, projectId, imageId, vmId,
    org, project, vm,
    vmNodes: nodes?.nodes ?? [],
    nodeUsage,
  }));
} catch (error) {
  console.error('lab: workload-status:', error.message);
  process.exitCode = 1;
}
