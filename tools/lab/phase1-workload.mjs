// Called only by `lab workload` and `lab workload-status`, after lab has
// checked cnv-lab-c1..cN and both hosts under the lifecycle lock. Declares
// or reads the lab's protected Linux VM through the operator session that
// stays on cnv-lab-c1. See tools/lab/cluster.md#declare-the-lab-vm.
//
// Declaring the VM only records its desired state. Nothing here claims that
// it was placed, runs or is ready: workload-status reports what the cluster
// observed.
import { pathToFileURL } from 'node:url';
import { read, transfer } from './phase1-transfer.mjs';
import { vmWorkloadId } from './phase1-workload-id.mjs';

const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const nil = '00000000-0000-0000-0000-000000000000';
const hex = /^[0-9a-f]{64}$/;
const isId = value => typeof value === 'string' && uuid.test(value) && value !== nil;

// Kept equal to desired_spec and initial_budget in phase1-workload-guest.sh.
export const vmResources = Object.freeze(
  { cpuMillicores: 1000, memoryBytes: 402653184, diskBytes: 1048576, gpuMemoryBytes: 0 });
export const initialBudget = Object.freeze(
  { cpuMillicores: 1500, memoryBytes: 1073741824, diskBytes: 1073741824, gpuMemoryBytes: 0 });
const amountKeys = Object.keys(vmResources);
const isAmounts = value => value !== null && typeof value === 'object' &&
  amountKeys.every(key => Number.isSafeInteger(value[key]) && value[key] >= 0);
const sameAmounts = (a, b) => amountKeys.every(key => a?.[key] === b?.[key]);
const covers = (budget, need) => amountKeys.every(key => budget[key] >= need[key]);
const isZero = value => amountKeys.every(key => value[key] === 0);

function ensure(condition, message) {
  if (!condition) throw new Error(message);
}

// MODE RECEIPT DESCRIPTOR VM_UUID PREPARE_HOST GUEST:ROLE...
// lab passes PREPARE_HOST as an empty argument when it was not given.
export function parseArgs(argv) {
  const [mode, receiptPath, descriptorPath, vmId, prepareHost, ...guests] = argv;
  ensure(mode === 'create' || mode === 'status', 'Expected create or status.');
  ensure([receiptPath, descriptorPath].every(path => typeof path === 'string' && path !== ''),
    'Expected a deployment receipt and a VM media descriptor.');
  ensure(isId(vmId), 'Expected a lower-case, non-nil VM UUID.');
  ensure(prepareHost === '' || (mode === 'create' && /^cnv-lab-h[12]$/.test(prepareHost ?? '')),
    'Only workload accepts --prepare-host, with cnv-lab-h1 or cnv-lab-h2.');
  const checked = guests.map(entry => entry.split(':'));
  ensure(checked.every(pair => pair.length === 2) &&
    new Set(checked.map(([guest]) => guest)).size === checked.length, 'Duplicate or invalid checked slot.');
  return { mode, receiptPath, descriptorPath, vmId, prepareHost: prepareHost || undefined, checked };
}

// Validates the receipt of a successful N-voter deployment with VM media
// on both hosts against the slots lab checked, and the descriptor that
// names the pinned project and image. Shared by create and status.
export function workloadPlan(receipt, descriptor, { vmId, prepareHost, checked }) {
  const voters = receipt?.voters;
  ensure(receipt?.status === 'deployed' && hex.test(receipt.build_sha256 ?? '') &&
    /^[0-9a-f]{40}$/.test(receipt.commit ?? '') && isId(receipt.installation_id) &&
    Number.isSafeInteger(voters) && voters >= 1 && voters <= 4,
  'Expected a successful deployment receipt that records 1 to 4 voters.');
  const expected = [...Array.from({ length: voters }, (_, i) => [`cnv-lab-c${i + 1}`, 'control']),
    ['cnv-lab-h1', 'host'], ['cnv-lab-h2', 'host']];
  const guests = receipt.guests;
  ensure(Array.isArray(guests) && guests.length === expected.length &&
    guests.every((slot, i) => slot?.guest === expected[i][0] && slot.expected_role === expected[i][1] &&
      isId(slot.node_id) && isId(slot.boot_id) && /^192\.168\.104\.\d{1,3}$/.test(slot.management_ipv4 ?? '')) &&
    new Set(guests.map(slot => slot.node_id)).size === guests.length &&
    new Set(guests.map(slot => slot.management_ipv4)).size === guests.length,
  `Expected a ${voters}-voter deployment receipt for cnv-lab-c1..c${voters} and both hosts.`);
  ensure(checked.length === expected.length &&
    checked.every(([guest, role], i) => guest === expected[i][0] && role === expected[i][1]),
  `The checked slots do not match the receipt's ${voters}-voter topology.`);
  ensure(guests.slice(voters).every(slot => slot.placement?.roster_loaded === true &&
    slot.placement.image_pins === 1 && slot.placement.host?.nodeId === slot.node_id),
  'Deploy with --vm-media so both hosts pin the VM image.');
  const project = descriptor?.project;
  ensure([project?.organisationId, project?.projectId, descriptor?.image].every(isId),
    'The VM media descriptor needs project.organisationId, project.projectId and image UUIDs.');
  const { organisationId, projectId } = project;
  const hosts = guests.slice(voters);
  return {
    pin: receipt.build_sha256, voters, installation: receipt.installation_id, seed: guests[0],
    guests, hosts, organisationId, projectId, imageId: descriptor.image, vmId,
    workloadId: vmWorkloadId(organisationId, projectId, vmId),
    protectedHostFailover: receipt.bootstrap_options?.protectedHostFailover === true,
    prepare: prepareHost && hosts.find(slot => slot.guest === prepareHost),
  };
}

// The live roster must hold exactly the receipt's nodes with their roles;
// removed nodes are ignored. Returns each host with its health.
export function checkRoster(plan, nodes) {
  ensure(Array.isArray(nodes) && nodes.every(node => isId(node?.id) && typeof node.state === 'string' &&
    typeof node.roles?.control === 'boolean' && Array.isArray(node.roles.host) && isAmounts(node.permanent)),
  'c1 returned an invalid node list.');
  const byId = new Map(nodes.map(node => [node.id, node]));
  ensure(byId.size === nodes.length, 'c1 returned a duplicate node.');
  for (const slot of plan.guests) {
    const node = byId.get(slot.node_id);
    const host = slot.expected_role === 'host';
    ensure(node && node.state !== 'removed' && node.roles.control === !host &&
      node.roles.host.length === (host ? 1 : 0) && (!host || node.roles.host[0] === 'vm'),
    `${slot.guest}: the live node or its roles differ from the deployment receipt.`);
  }
  const known = new Set(plan.guests.map(slot => slot.node_id));
  ensure(nodes.every(node => known.has(node.id) || node.state === 'removed'),
    'The live roster holds a node outside the deployment receipt.');
  return plan.hosts.map(slot => {
    const node = byId.get(slot.node_id);
    return {
      guest: slot.guest, nodeId: node.id, state: node.state, roles: node.roles,
      draining: node.draining === true, fenced: node.fenced === true,
      healthy: node.state === 'active' && node.draining === false && node.fenced === false,
      permanentBudget: node.permanent,
    };
  });
}

// Before anything is written: the chosen host must be healthy and hold a
// zero or the same initial budget, and some healthy host must then have a
// permanent budget the VM fits.
export function checkCreate(plan, hosts) {
  const prepared = plan.prepare && hosts.find(host => host.nodeId === plan.prepare.node_id);
  if (prepared) {
    ensure(prepared.healthy, `${prepared.guest} is not an active, undrained and unfenced VM host.`);
    ensure(isZero(prepared.permanentBudget) || sameAmounts(prepared.permanentBudget, initialBudget),
      `${prepared.guest} already has a different permanent budget; lab does not replace it.`);
  }
  ensure(hosts.some(host => host.healthy &&
    covers(host === prepared ? initialBudget : host.permanentBudget, vmResources)),
  'No healthy VM host has a permanent budget for the VM. Pass --prepare-host=cnv-lab-h1 to set the initial one.');
  return prepared;
}

function guestCall(plan, operation, ...args) {
  return transfer(plan.seed.guest, 'phase1-workload-guest',
    [plan.pin, plan.seed.guest, '198.18.124.1', plan.seed.management_ipv4, plan.installation,
      plan.seed.node_id, operation, ...args], [], 60_000, 262144);
}

const identity = plan => ({
  build_sha256: plan.pin, voters: plan.voters, protectedHostFailover: plan.protectedHostFailover,
  organisationId: plan.organisationId, projectId: plan.projectId, imageId: plan.imageId,
  vmId: plan.vmId, workloadId: plan.workloadId,
});

export async function run(argv) {
  const args = parseArgs(argv);
  const receipt = JSON.parse(read(args.receiptPath, 262144));
  const descriptor = JSON.parse(read(args.descriptorPath, 16384));
  const plan = workloadPlan(receipt, descriptor, args);
  if (args.mode === 'create') {
    const { nodes } = await guestCall(plan, 'inventory');
    const prepared = checkCreate(plan, checkRoster(plan, nodes));
    const result = await guestCall(plan, 'create', plan.organisationId, plan.projectId, plan.imageId,
      plan.vmId, prepared ? prepared.nodeId : 'none');
    ensure(['none', 'set', 'kept'].includes(result?.host) && (result.host === 'none') === !prepared &&
      ['created', 'exists'].includes(result.organisation) && ['created', 'exists'].includes(result.project) &&
      ['created', 'exists'].includes(result.vm?.status), 'c1 returned an invalid workload receipt.');
    const { host, organisation, project, vm } = result;
    return {
      status: 'declared', ...identity(plan),
      ...(prepared && { budget: { guest: prepared.guest, nodeId: prepared.nodeId, permanent: initialBudget, result: host } }),
      organisation, project, vm,
    };
  }
  const state = await guestCall(plan, 'status', plan.organisationId, plan.projectId, plan.vmId, plan.imageId);
  const hosts = checkRoster(plan, state?.nodes);
  ensure(Array.isArray(state.usage), 'c1 returned invalid node usage.');
  for (const host of hosts) {
    const usage = state.usage.find(row => row?.nodeId === host.nodeId);
    ensure(usage && ['configured', 'reserved', 'free'].every(key => isAmounts(usage.permanent?.[key])),
      `${host.guest}: c1 returned invalid node usage.`);
    host.usage = { ledgerRevision: usage.ledgerRevision, permanent: usage.permanent };
  }
  return {
    status: 'observed', ...identity(plan), hosts,
    organisation: state.organisation, project: state.project, vm: state.vm,
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const mode = process.argv[2] === 'status' ? 'workload-status' : 'workload';
  run(process.argv.slice(2)).then(result => console.log(JSON.stringify(result)), error => {
    console.error(`lab ${mode}:`, error.message);
    process.exitCode = 1;
  });
}
