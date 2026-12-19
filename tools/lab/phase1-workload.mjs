// Called directly by lab users to create phase 1 workload resources.
// Usage: node phase1-workload.mjs PIN DEPLOY_RECEIPT DESCRIPTOR VM_UUID
import { readFileSync } from 'node:fs';
import { read, transfer } from './phase1-transfer.mjs';

const hex64 = /^[0-9a-f]{64}$/;
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const names = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].map(s => 'cnv-lab-' + s);

function call(pin, operation, ...args) {
  return transfer('cnv-lab-c1', 'phase1-workload-guest',
    [pin, 'cnv-lab-c1', '198.18.124.1', operation, ...args],
    [], 30_000, 65536);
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

  const nodes = await call(pin, 'list-vm-nodes');
  if (!Array.isArray(nodes?.nodes) || nodes.nodes.length === 0) {
    throw new Error('No VM host nodes are available in the cluster.');
  }

  const org = await call(pin, 'create-org', organisationId);
  const project = await call(pin, 'create-project', organisationId, projectId);
  const vm = await call(pin, 'create-vm', organisationId, projectId, imageId, vmId);

  console.log(JSON.stringify({
    status: 'workload_ready',
    build_sha256: pin,
    organisationId, projectId, imageId, vmId,
    org, project, vm,
    vmNodes: nodes.nodes,
  }));
} catch (error) {
  console.error('lab: workload:', error.message);
  process.exitCode = 1;
}
