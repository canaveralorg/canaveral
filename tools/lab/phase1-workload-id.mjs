// Match permanent_assignment in src/core/cluster/placement/src/permit.rs.
// A VM resource and its replica-zero reservation have different identities.
// The latter is what the heartbeat and supervisor evidence call a workload.
import { createHash } from 'node:crypto';

const canonical = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const nil = '00000000-0000-0000-0000-000000000000';

export function vmWorkloadId(organisationId, projectId, vmId) {
  if (![organisationId, projectId, vmId].every(id =>
    typeof id === 'string' && canonical.test(id) && id !== nil)) {
    throw new Error('Expected non-nil, lower-case organisation, project and VM UUIDs.');
  }
  const project = { organisationId, projectId };
  const collection = { kind: 'permanent', project, resourceKind: 'vm' };
  const slot = ['permanent-replica-v1', { collection, id: vmId }, 0];
  const bytes = createHash('sha256').update(JSON.stringify(slot)).digest();
  bytes[6] = 0x80 | (bytes[6] & 0x0f);
  bytes[8] = 0x80 | (bytes[8] & 0x3f);
  const hex = bytes.subarray(0, 16).toString('hex');
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-');
}
