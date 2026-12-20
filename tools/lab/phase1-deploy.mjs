// Called only after lab has checked every active and spare slot under the
// lifecycle lock. A topology has N voters on cvl-lab-c1..cN (1 to 4) and the
// two hosts. Each slot keeps one mesh endpoint whatever the topology.
import { performance } from 'node:perf_hooks';
import { createPrivateKey, createPublicKey, randomBytes, randomUUID } from 'node:crypto';
import {
  closeSync, constants, fstatSync, fsyncSync, linkSync, lstatSync, openSync, readFileSync,
  unlinkSync, writeFileSync,
} from 'node:fs';
import { isIP } from 'node:net';
import { dirname, join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { digest, read, transfer } from './phase1-transfer.mjs';
import { parseRecord } from '../release/package.mjs';
import { parseVersion } from '../release/version.mjs';
import { verifiedMedia } from './phase1-inputs.mjs';

const names = ['canaverald', 'canaveral', 'qemu-helper', 'qemu-native'];
const hex = /^[0-9a-f]{64}$/;

function buildRecord(pin, manifestPath) {
  const manifest = read(manifestPath, 65536);
  if (digest(manifest) !== pin) throw new Error('The phase1.json digest differs from the builder pin.');
  const record = parseRecord(manifest);
  const { commit, target, versions, binaries, openapi_sha256 } = record;
  const expected = binaries?.length === 5 ? [...names, 'vm-supervisor'] : names;
  if (typeof commit !== 'string' || !/^[0-9a-f]{40}$/.test(commit) || target !== 'linux-arm64' ||
      typeof versions?.canaverald !== 'string' || versions.canaveral !== versions.canaverald ||
      typeof openapi_sha256 !== 'string' || !hex.test(openapi_sha256) ||
      'test_data' in record || !Array.isArray(binaries) || binaries.length !== expected.length ||
      !binaries.every((file, i) => file?.name === expected[i] && typeof file.sha256 === 'string' &&
        hex.test(file.sha256) && Number.isSafeInteger(file.size) && file.size > 0) ||
      binaries.reduce((sum, file) => sum + file.size, 0) > 256 * 1024 * 1024) {
    throw new Error('Invalid phase 1 build record.');
  }
  parseVersion(versions.canaverald);

  return record;
}

const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const slotEndpoints = {
  'cvl-lab-c1': 1, 'cvl-lab-c2': 2, 'cvl-lab-c3': 3, 'cvl-lab-c4': 4, 'cvl-lab-h1': 5, 'cvl-lab-h2': 6,
};
function slotEndpoint(guest) {
  if (!Object.hasOwn(slotEndpoints, guest)) throw new Error(`Unknown phase 1 slot: ${guest}`);
  return `198.18.124.${slotEndpoints[guest]}`;
}
// Checks that lab passed exactly c1..cN and both hosts, in order, plus only
// spare control slots above N. Returns the active slots and the spares.
function topology(voters, guests) {
  if (!Number.isSafeInteger(voters) || voters < 1 || voters > 4) throw new Error('Voters must be 1 to 4.');
  const active = guests.filter(([, role]) => role !== 'spare');
  const spares = guests.filter(([, role]) => role === 'spare').map(([guest]) => guest);
  const expected = [...Array.from({ length: voters }, (_, i) => [`cvl-lab-c${i + 1}`, 'control']),
    ['cvl-lab-h1', 'host'], ['cvl-lab-h2', 'host']];
  const allowedSpares = Array.from({ length: 4 - voters }, (_, i) => `cvl-lab-c${voters + i + 1}`);
  if (active.length !== expected.length ||
      !active.every(([guest, role], i) => guest === expected[i][0] && role === expected[i][1]) ||
      new Set(spares).size !== spares.length || !spares.every(guest => allowedSpares.includes(guest))) {
    throw new Error(`The checked slots do not match a ${voters}-voter topology.`);
  }
  return { active, spares };
}
function parseVoters(flags) {
  const given = flags.filter(flag => flag.startsWith('--voters='));
  if (given.length > 1 || (given.length && !/^--voters=[1-4]$/.test(given[0]))) {
    throw new Error('Voters must be given once, from 1 to 4.');
  }
  return given.length ? Number(given[0].slice('--voters='.length)) : 4;
}
const raftPort = 7101;
const meshPort = 51820;
function placementMedia(path) {
  const { project, image, kernel, kernel_sha256, busybox, busybox_sha256 } =
    JSON.parse(read(path, 16384));
  if (![project?.organisationId, project?.projectId, image].every(value =>
    typeof value === 'string' && uuid.test(value)) ||
    ![kernel, busybox].every(value => typeof value === 'string') ||
    ![kernel_sha256, busybox_sha256].every(value => typeof value === 'string' && hex.test(value))) {
    throw new Error('Invalid VM media descriptor.');
  }
  const material = verifiedMedia(kernel, kernel_sha256, busybox, busybox_sha256);
  return {
    project, image, kernel: material.kernel.toString('base64'), kernel_sha256,
    initrd: material.initrd.toString('base64'), initrd_sha256: digest(material.initrd),
    marker: material.marker,
  };
}
function sameIds(left, right) {
  if (!Array.isArray(left) || left.length !== right.length) return false;
  const sorted = [...right].sort();
  return [...left].sort().every((id, i) => id === sorted[i]);
}
function endpointOperation(nodeId) {
  // The host and the desired endpoints are fixed by the guest's owner stamp.
  // Reuse the operation ID to read its committed receipt after an interruption.
  const hash = digest(`canaveral/phase1/endpoints/v1:${nodeId}`);
  return `${hash.slice(0, 8)}-${hash.slice(8, 12)}-8${hash.slice(13, 16)}-a${hash.slice(17, 20)}-${hash.slice(20, 32)}`;
}

// The lab's installation recovery key (D124). Its private key stays on this
// Mac, in the lab home; a guest only ever receives the public key. The file
// uses the CLI's key file format, so `canaveral recovery-key` can use it.
const recoveryKeyHeader = '# Canaveral lab installation recovery key. Kept by the lab on this Mac.\n';
const pkcs8Ed25519 = Buffer.from('302e020100300506032b657004220420', 'hex');
export function recoveryKeyPath() {
  const home = process.env.LIMA_HOME;
  if (!home?.startsWith('/')) throw new Error('The lab home is not set.');
  return join(home, 'phase1-recovery-key.txt');
}
function recoveryKeyFrom(seed) {
  const privateKey = createPrivateKey({ key: Buffer.concat([pkcs8Ed25519, seed]), format: 'der', type: 'pkcs8' });
  const raw = Buffer.from(createPublicKey(privateKey).export({ format: 'jwk' }).x, 'base64url');
  return { publicKey: raw.toString('base64url'), fingerprint: `sha256:${digest(raw)}` };
}
// Reads the lab's own key file: opened once without following a symlink, a
// regular single-link file of this user with mode 0600, the lab's header
// and a fingerprint label that matches the private key. Anything else at
// the path is refused and left alone.
function readRecoveryKey(path) {
  let fd;
  try {
    fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch (error) {
    if (error.code === 'ENOENT') return null;
    throw new Error(`Unexpected lab recovery key file: ${path}`);
  }
  try {
    const stat = fstatSync(fd, { bigint: true });
    if (!stat.isFile() || stat.nlink !== 1n || stat.uid !== BigInt(process.getuid()) ||
        (stat.mode & 0o777n) !== 0o600n || stat.size > 4096n) {
      throw new Error(`Unexpected lab recovery key file: ${path}`);
    }
    const text = readFileSync(fd, 'utf8');
    const seed = /^private-key: ([A-Za-z0-9_-]{43})$/m.exec(text)?.[1];
    const key = seed && recoveryKeyFrom(Buffer.from(seed, 'base64url'));
    if (!text.startsWith(recoveryKeyHeader) || !key ||
        /^fingerprint: (.*)$/m.exec(text)?.[1] !== key.fingerprint) {
      throw new Error(`Unexpected lab recovery key file: ${path}`);
    }
    return { ...key, dev: stat.dev, ino: stat.ino };
  } finally {
    closeSync(fd);
  }
}
// Returns the lab key, creating it first if there is none. The key reaches
// the final path complete and synced, and never replaces a file. The scratch
// file holds private key material from its first byte, so it is removed
// whether the write, the sync or the publication fails.
function labRecoveryKey() {
  const path = recoveryKeyPath();
  const existing = readRecoveryKey(path);
  if (existing) return existing;
  const seed = randomBytes(32);
  const { fingerprint } = recoveryKeyFrom(seed);
  const scratch = `${path}.${randomUUID()}.partial`;
  let fd;
  try {
    fd = openSync(scratch, 'wx', 0o600);
    try {
      writeFileSync(fd, `${recoveryKeyHeader}fingerprint: ${fingerprint}\nprivate-key: ${seed.toString('base64url')}\n`);
      fsyncSync(fd);
    } finally {
      closeSync(fd);
    }
    linkSync(scratch, path);
  } finally {
    seed.fill(0);
    // Only a scratch file this call created is removed.
    if (fd !== undefined) unlinkSync(scratch);
  }
  const directory = openSync(dirname(path), 'r');
  try { fsyncSync(directory); } finally { closeSync(directory); }
  return readRecoveryKey(path);
}
// Removes the lab key only after every guest was reset, and only while the
// path is still the lab's own file. The lab home is private to this user.
function removeRecoveryKey() {
  const path = recoveryKeyPath();
  const key = readRecoveryKey(path);
  if (!key) return 'absent';
  const now = lstatSync(path, { bigint: true });
  if (now.dev !== key.dev || now.ino !== key.ino) throw new Error(`Unexpected lab recovery key file: ${path}`);
  unlinkSync(path);
  return 'removed';
}

// A restarted voter can briefly report the previous term, and a replica can
// apply the settled roster a moment after the seed reports it. Both waits are
// bounded so a deploy never hides a lasting difference.
const afterTermWaitMs = 30_000;
const pinSettleWaitMs = 20_000;

async function until(description, check, details, timeoutMs = 120_000) {
  const deadline = performance.now() + timeoutMs;
  do {
    const result = await check();
    if (result) return result;
    await delay(1000);
  } while (performance.now() < deadline);
  throw new Error(details ? `${description} ${details()}` : description);
}

// Asks each spare control slot whether it holds any lab deployment. A spare
// that does may be a voter of this installation, so the command stops
// before changing anything: it never drops a voter or orphans its key.
async function checkSpares(spares, voters) {
  const results = [];
  for (const guest of spares) {
    let vacant;
    try {
      ({ vacant } = await transfer(guest, 'phase1-deploy-guest',
        ['0'.repeat(64), guest, slotEndpoint(guest), 'vacant'], [], 45_000, 4096));
    } catch (error) {
      throw new Error(`${guest}: vacant: ${error.message}`, { cause: error });
    }
    if (typeof vacant !== 'boolean') throw new Error(`${guest}: invalid vacancy receipt`);
    results.push({ guest, vacant });
  }
  const held = results.filter(spare => !spare.vacant).map(spare => spare.guest);
  if (held.length) {
    throw new Error(`${held.join(', ')} ${held.length === 1 ? 'holds' : 'hold'} a lab deployment outside the ` +
      `${voters}-voter topology; deploy or reset with the voter count it was deployed with.`);
  }
  return results;
}

// A plan's lab control settings in the form the guest reports for an
// installed configuration and for a running service.
const labSettings = ({ raftCuts, lossTimingProfile }) =>
  ({ lab_raft_cuts: raftCuts, lab_loss_timing_profile: lossTimingProfile });
const validLabSettings = value => value !== null && typeof value === 'object' &&
  Object.keys(value).length === 2 && typeof value.lab_raft_cuts === 'boolean' &&
  typeof value.lab_loss_timing_profile === 'boolean';
const sameLabSettings = (left, right) => left.lab_raft_cuts === right.lab_raft_cuts &&
  left.lab_loss_timing_profile === right.lab_loss_timing_profile;

async function deploy(pin, manifestPath, previousPin, after,
  { vmMedia, voters, prepareRenewalPins, labRaftCuts, labLossProfile, ...options }, guests) {
  const started = performance.now();
  const { active, spares } = topology(voters, guests);
  if (prepareRenewalPins && !options.ordinaryRenewal) {
    throw new Error('Renewal pin preparation requires ordinary renewal.');
  }
  if (labLossProfile && !(options.labLossTiming && options.ordinaryRenewal && options.protectedHostFailover)) {
    throw new Error('The lab loss timing profile requires lab loss timing, ordinary renewal and protected host failover.');
  }
  // Lab control settings are not bootstrap options: the seed and each control
  // join carry them in their own installed unit and configuration.
  const labControls = { raftCuts: labRaftCuts, lossTimingProfile: labLossProfile };
  const plannedLab = labSettings(labControls);
  const noLab = labSettings({ raftCuts: false, lossTimingProfile: false });
  const { commit, target, versions, binaries, openapi_sha256 } = buildRecord(pin, manifestPath);
  const media = vmMedia && placementMedia(vmMedia);
  if (media && !binaries.some(file => file.name === 'vm-supervisor')) {
    throw new Error('VM placement requires a supervised phase 1 build.');
  }
  const baseline = after ? JSON.parse(read(after, 262144)) : null;
  const previousLeader = baseline?.raft_leader;
  if (after && (baseline?.status !== 'deployed' || !uuid.test(baseline.installation_id) ||
      previousLeader?.status !== 'known' || !uuid.test(previousLeader.nodeId) ||
      !Number.isSafeInteger(previousLeader.term) || previousLeader.term < 1 ||
      !Array.isArray(baseline.guests))) {
    throw new Error('Expected a successful deployment receipt with a known leader and term.');
  }
  const slots = active.map(([guest, role]) => ({
    guest, expected_role: role, endpoint: slotEndpoint(guest),
    raft_port: role === 'control' ? raftPort : null,
  }));
  const [seed, ...members] = slots;
  const { ordinaryRenewal, protectedHostFailover, labLossTiming } = options;
  const controls = slots.slice(0, voters);
  const peerEndpoints = slot => slots.filter(other => other !== slot).map(other => other.endpoint).sort();
  const rpc = async (slot, operation, input, ...args) => {
    try {
      return await transfer(slot.guest, 'phase1-deploy-guest',
        [pin, slot.guest, slot.endpoint, operation, ...(previousPin ? [`--from=${previousPin}`] : []),
          ...(slot.expected_role === 'control' && ordinaryRenewal ? ['--ordinary-renewal'] : []),
          ...(slot === seed && protectedHostFailover ? ['--protected-host-failover'] : []),
          ...(slot === seed && labLossTiming ? ['--lab-loss-timing'] : []),
          ...(slot.expected_role === 'control' && labRaftCuts ? ['--lab-raft-cuts'] : []),
          ...(slot.expected_role === 'control' && labLossProfile ? ['--lab-loss-profile'] : []), ...args],
        input === undefined ? [] : [Buffer.from(JSON.stringify(input))], 45_000, 65536);
    } catch (error) {
      throw new Error(`${slot.guest}: ${operation}: ${error.message}`, { cause: error });
    }
  };
  const inspect = async slot => {
    const receipt = await rpc(slot, 'inspect');
    if (receipt.build_sha256 !== pin || isIP(receipt.address) !== 4 ||
        !receipt.address.startsWith('192.168.104.') || !uuid.test(receipt.boot_id) ||
        (receipt.identity && (!uuid.test(receipt.identity.node_id) ||
          !uuid.test(receipt.identity.installation_id))) ||
        (receipt.mesh_endpoints != null && (!Array.isArray(receipt.mesh_endpoints) ||
          !receipt.mesh_endpoints.every(endpoint => typeof endpoint === 'string'))) ||
        (receipt.lab_settings !== null && !validLabSettings(receipt.lab_settings)) ||
        typeof receipt.lab_guest !== 'boolean') {
      throw new Error(`${slot.guest}: invalid deployment identity or build receipt`);
    }
    return receipt;
  };
  const install = async slot => {
    const previous = slot.local.identity;
    await rpc(slot, 'install');
    slot.local = await inspect(slot);
    if (!slot.local.active || slot.local.replacing_build) {
      throw new Error(slot === seed ? 'The seed service is inactive after repair.' :
        `${slot.guest}: service or build verification failed after install.`);
    }
    if (previous && (slot.local.identity?.installation_id !== previous.installation_id ||
                     slot.local.identity?.node_id !== previous.node_id)) {
      throw new Error(`${slot.guest}: installation identity changed during repair.`);
    }
  };
  for (const slot of slots) slot.local = await inspect(slot);
  if (new Set(slots.map(slot => slot.local.address)).size !== slots.length) {
    throw new Error('Each guest needs a distinct management address.');
  }
  // A provisioned mesh records the topology it was formed with. Refuse a
  // different one before any change: membership would move before the mesh.
  const reshaped = slots.filter(slot => slot.local.mesh_endpoints != null &&
    JSON.stringify([...slot.local.mesh_endpoints].sort()) !== JSON.stringify(peerEndpoints(slot)));
  if (reshaped.length) {
    throw new Error(`${reshaped.map(slot => slot.guest).join(', ')}: deployed with a different topology than ` +
      `${voters} voters; reset with the voter count it was deployed with first.`);
  }
  // The installer fixes the lab control settings of a service, so a deployment
  // that requests others is refused here, before anything changes. A host
  // never carries them, and the settings need the guest's lab marker.
  const labMismatch = slots.filter(({ expected_role, local }) => local.lab_settings !== null &&
    !sameLabSettings(local.lab_settings, expected_role === 'control' ? plannedLab : noLab));
  if (labMismatch.length) {
    throw new Error(`${labMismatch.map(slot => slot.guest).join(', ')}: installed with different lab control ` +
      'settings than this deployment requests; deploy with the settings it was installed with, or reset first.');
  }
  const unmarked = (labRaftCuts || labLossProfile) ? controls.filter(({ local }) => !local.lab_guest) : [];
  if (unmarked.length) {
    throw new Error(`${unmarked.map(slot => slot.guest).join(', ')}: lab control settings require the lab ` +
      'guest marker that the phase1 provisioner installs.');
  }
  await checkSpares(spares, voters);
  const startingCluster = seed.local.identity?.installation_id;
  if (baseline && (startingCluster !== baseline.installation_id ||
      baseline.guests.length !== slots.length ||
      !slots.every(({ guest, local }) => local.identity && baseline.guests.some(
        entry => entry?.guest === guest && entry.node_id === local.identity.node_id)) ||
      (baseline.voters !== undefined && baseline.voters !== voters) ||
      (baseline.lab_controls !== undefined && (baseline.lab_controls?.raftCuts !== labRaftCuts ||
        baseline.lab_controls.lossTimingProfile !== labLossProfile)) ||
      !controls.some(({ local }) => local.identity.node_id === previousLeader.nodeId))) {
    throw new Error('Previous deployment receipt does not match the live installation and slots.');
  }
  if (members.some(({ local }) => local.identity && local.identity.installation_id !== startingCluster)) {
    throw new Error('A guest belongs to a different cluster.');
  }
  const knownIds = slots.flatMap(({ local }) => local.identity ? [local.identity.node_id] : []);
  if (new Set(knownIds).size !== knownIds.length) throw new Error('Guest identities must be distinct.');
  if (slots.some(({ local }) => local.pending)) {
    throw new Error('An interrupted enrolment needs its original offer before deployment can resume.');
  }

  const status = slot => rpc(slot, 'status');
  const verifyOptions = observation => {
    const committed = observation.bootstrapOptions;
    if (committed == null) return false;
    if (Object.entries(options).some(([key, value]) => committed[key] !== value)) {
      throw new Error('Live control bootstrap options differ from the deployment plan.');
    }
    return true;
  };
  const leader = observation => observation?.raftLeader?.status === 'known' &&
    uuid.test(observation.raftLeader.nodeId) && observation.raftLeader.term > 0 && observation.raftLeader;
  // Names only the slot, the term and the leader's slot, never raw status.
  const describeLeader = (slot, seen) => {
    const observed = leader(seen);
    if (!observed) return `${slot.guest}: no known leader`;
    const owner = controls.find(({ local }) => local.identity?.node_id === observed.nodeId);
    return `${slot.guest}: term ${observed.term} led by ${owner?.guest ?? 'a node outside the voter slots'}`;
  };
  if (baseline) {
    // Right after a restart a voter can still report the previous term. Wait
    // a bounded time for every voter to agree on one higher term.
    let terms = [];
    await until(`The live Raft term did not rise above the previous deployment receipt (term ${previousLeader.term}) ` +
      'on every voter.', async () => {
      const observations = await Promise.all(controls.map(status));
      terms = observations.map((observation, i) => describeLeader(controls[i], observation));
      const elected = leader(observations[0]);
      return elected && elected.term > previousLeader.term &&
        controls.some(({ local }) => local.identity.node_id === elected.nodeId) &&
        observations.every(observation => {
          const seen = leader(observation);
          return seen?.nodeId === elected.nodeId && seen.term === elected.term;
        });
    }, () => 'Last observation: ' + terms.join('; '), afterTermWaitMs);
  }
  const cluster = () => rpc(seed, 'roster');
  const controlSet = () => until('Could not confirm a control quorum.', async () => (await cluster()).controlSet);
  const revision = ({ term, index, leader }) => ({ term, index, leader });
  const submit = (id, request) => rpc(seed, 'membership', request, id);
  async function finishMembership({ kind, operationId: id, expectedRevision }) {
    await until(`Could not commit ${kind} with a quorum.`, async () => {
      const { pending: intent } = await controlSet();
      if (intent && intent.operationId !== id) throw new Error('Membership intent changed during deployment.');
      if (intent?.checkpointRequired) {
        const archived = await submit(id, { action: 'archive', position: intent.checkpointRequired });
        if (!archived.position && !archived.retry) throw new Error(`Could not archive ${kind}.`);
        return false;
      }
      const applied = await submit(id, {
        action: 'apply', expectedRevision: intent?.jointRevision ?? expectedRevision,
      });
      if (!applied.position && !applied.retry) throw new Error(`Could not apply ${kind}.`);
      return applied.position;
    });
  }
  async function membership(kind, change, id = randomUUID()) {
    const { current, pending } = await controlSet();
    if (pending) throw new Error('A different membership change is pending.');
    const expectedRevision = revision(current);
    await until(`Could not prepare ${kind}.`, async () => {
      const prepared = await submit(id, { action: 'prepare', expectedRevision, change });
      if (!prepared.position && !prepared.retry) throw new Error(`Could not prepare ${kind}.`);
      return prepared.position;
    });
    await finishMembership({ kind, operationId: id, expectedRevision });
  }

  if (!seed.local.active || seed.local.replacing_build) {
    // Guest inspection has already checked the owner stamp and replicated store.
    await install(seed);
  }
  const installation = seed.local.identity?.installation_id;
  if (!installation) throw new Error('The seed has no replicated installation identity.');
  await until('Could not confirm a control quorum via local status.', async () => {
    const seen = await status(seed);
    return leader(seen) && verifyOptions(seen);
  });
  const recoveryKey = labRecoveryKey();
  const operator = await rpc(seed, 'operator', { publicKey: recoveryKey.publicKey });
  if (operator?.fingerprint !== recoveryKey.fingerprint) {
    throw new Error('The installation recovery key is not the lab key on this Mac; reset the deployment.');
  }
  const controlIds = () => controls.map(({ local }) => local.identity?.node_id);
  // Every voter, learner and enrolled node must belong to an active slot of
  // this topology. Anything else would be dropped or orphaned by the plan.
  const { controlSet: observed, nodes: enrolled } = await until('Could not confirm a control quorum.',
    async () => { const seen = await cluster(); return seen.controlSet && seen; });
  const activeIds = new Set(slots.flatMap(({ local }) => local.identity ? [local.identity.node_id] : []));
  const controlKnown = new Set(controlIds().filter(Boolean));
  const outside = [
    ...[...observed.current.voterSets.flat(), ...(observed.pending?.nodes ?? []),
      ...(observed.progress ?? []).map(peer => peer.nodeId)].filter(id => !controlKnown.has(id)),
    ...(Array.isArray(enrolled) ? enrolled : []).map(node => node.id).filter(id => !activeIds.has(id)),
  ];
  if (outside.length) {
    throw new Error(`The installation has ${new Set(outside).size} control or enrolled node(s) outside the ` +
      `${voters}-voter topology; deploy or reset with the voter count it was deployed with.`);
  }
  let initial = await controlSet();
  const resumedEndpoints = new Set();
  if (initial.pending) {
    const pending = initial.pending;
    const [node] = pending.nodes;
    const allowed = pending.kind === 'transition_voters' ? sameIds(pending.nodes, controlIds()) :
      ['add_learner', 'update_endpoints'].includes(pending.kind) &&
      pending.nodes.length === 1 && node && controlIds().slice(1).includes(node);
    if (!allowed) throw new Error('A different membership change is pending.');
    await finishMembership(pending);
    if (pending.kind === 'update_endpoints') resumedEndpoints.add(node);
    initial = await controlSet();
  }
  // With one voter the seed already equals the target set, but both hosts
  // still have to enrol, so every member is visited in either case.
  const settled = initial.current.voterSets.length === 1 && sameIds(initial.current.voterSets[0], controlIds());
  for (const member of members) {
    if (!member.local.identity) {
      await rpc(member, 'stage');
      const offer = await rpc(seed, 'offer', undefined, member.guest);
      if (typeof offer.joinString !== 'string' || !offer.joinString.startsWith('cnv1.')) {
        throw new Error(`${member.guest}: invalid enrolment offer`);
      }
      await rpc(member, 'join', offer);
      member.local = await inspect(member);
      if (member.local.identity?.installation_id !== installation) {
        throw new Error(`${member.guest}: enrolment did not confirm the installation`);
      }
    }
    const id = member.local.identity.node_id;
    if (!settled && member.expected_role === 'control' && !member.local.replicated) {
      const current = await controlSet();
      if (!current.progress.some(peer => peer.nodeId === id) &&
          !current.current.voterSets.some(set => set.includes(id))) {
        await rpc(seed, 'grant-control', undefined, id);
        await membership('add_learner', await rpc(member, 'request-control'));
      }
    }
    if (!member.local.active || member.local.replacing_build) await install(member);
    if (!settled && member.expected_role === 'control' && !resumedEndpoints.has(id)) {
      const op = endpointOperation(id);
      const expectedRevision = revision((await controlSet()).current);
      const receipt = await until('Could not check the committed control endpoints.', async () => {
        const result = await rpc(seed, 'membership-receipt', { action: 'apply', expectedRevision }, op);
        return (result.position || result.missing) && result;
      });
      if (receipt.missing) await membership('update_endpoints', await rpc(member, 'endpoints'), op);
    }
  }
  if (!settled) {
    const target = controlIds();
    await until('Control learners did not catch up.', async () => {
      const { progress } = await controlSet();
      return controls.slice(1).every(({ local }) =>
        progress.some(peer => peer.nodeId === local.identity.node_id && peer.promotionBlocker === null));
    });
    await membership('transition_voters', { Transition: { voters: target, departing: {} } });
  }

  const roster = await until(`Could not verify the ${voters}-voter roster and ${slots.length} active members.`, async () => {
    const { controlSet: set, nodes } = await cluster();
    if (!set || set.pending || set.current.voterSets.length !== 1 ||
        !sameIds(set.current.voterSets[0], controlIds()) ||
        !sameIds(nodes?.map(node => node.id), slots.map(slot => slot.local.identity?.node_id))) return false;
    return slots.every(slot => {
      const node = nodes.find(node => node.id === slot.local.identity.node_id);
      return node.state === 'active' && node.roles.control === (slot.expected_role === 'control') &&
        sameIds(node.roles.host, slot.expected_role === 'host' ? ['vm'] : []);
    }) && { membership: set.current, nodes };
  });

  const scripts = Object.fromEntries(['provision-linux.sh', 'linux-links.sh'].map(name =>
    [name, readFileSync(new URL(`./mesh/${name}`, import.meta.url)).toString('base64')]));
  for (const slot of slots) {
    await rpc(slot, 'mesh', {
      installation, node: slot.local.identity.node_id,
      peers: slots.filter(other => other !== slot).map(other => `${other.endpoint}=${other.local.address}`),
      scripts,
    });
  }
  // Only print the slot names and failed checks. Status and RPC payloads may
  // include local paths, credentials or other data that must stay in the lab.
  let pending;
  // `extra` names any further check a slot still waits for, or returns null.
  const verifyLive = (extra = () => null) => until(`Could not verify live services, one quorum leader and ${slots.length - 1} mesh paths per guest.`, async () => {
    const observations = await Promise.all(slots.map(status));
    const elected = leader(observations[0]);
    pending = [];
    for (const [i, seen] of observations.entries()) {
      const slot = slots[i];
      const missing = [];
      if (seen.service_state !== 'active') missing.push('active service');
      if (seen.daemonRunning !== true) missing.push('running daemon');
      if (!uuid.test(seen.boot_id)) missing.push('boot ID');
      if (slot.expected_role === 'control') {
        if (!seen.storePresent || !seen.raftRunning) missing.push('running Raft store');
        const observed = leader(seen);
        if (!observed || !controlIds().includes(observed.nodeId)) missing.push('known voter leader');
        else if (elected && (observed.nodeId !== elected.nodeId || observed.term !== elected.term)) {
          missing.push('leader and term matching the seed');
        }
        if (!verifyOptions(seen)) missing.push('committed bootstrap options');
      } else if (seen.storePresent !== false || seen.raftRunning || seen.memberRunning !== true) {
        missing.push('host-only membership');
      }
      if (seen.mesh?.gate !== 'open') missing.push('open mesh gate');
      const peers = Array.isArray(seen.mesh?.peers) ? seen.mesh.peers : [];
      const verified = peers.filter(peer => peer?.directPathVerified === true).map(peer => peer.nodeId);
      const expected = slots.filter(other => other !== slot);
      if (peers.length !== expected.length || !sameIds(verified, expected.map(other => other.local.identity.node_id))) {
        const absent = expected.filter(other => !verified.includes(other.local.identity.node_id));
        missing.push(absent.length ? 'direct paths to ' + absent.map(other => other.guest).join(', ') : 'exact peer set');
      }
      const further = extra(slot, seen);
      if (further) missing.push(further);
      if (missing.length) pending.push(`${slot.guest}: ${missing.join(', ')}`);
    }
    if (pending.length) return false;
    return { elected, observations };
  }, () => 'Last observation: ' + pending.join('; '));
  let live = await verifyLive();
  if (baseline && live.elected.term <= previousLeader.term) {
    throw new Error('The live Raft term did not rise above the previous deployment receipt.');
  }

  // With ordinary renewal, every voter must report the settled roster
  // revision as its renewal pin, with no latched membership refusal, before
  // the receipt claims readiness. A voter pins only when its service starts
  // as a voter of a settled roster: a control that started as a learner
  // reports no pin until its service starts again. Deploy restarts a voter
  // only with --prepare-renewal-pins, one at a time, never the leader.
  async function settleRenewalPins() {
    const expected = revision(roster.membership);
    const at = `term ${expected.term} index ${expected.index}`;
    const sameRevision = value => value?.term === expected.term && value.index === expected.index &&
      value.leader === expected.leader;
    const classify = seen => {
      const pin = seen?.renewalRosterPin;
      // Without a live report the pin reads null too; leader() needs one.
      if (pin == null) return leader(seen) ? 'missing' : 'starting';
      const pinned = pin.revision;
      if (typeof pin.membershipChanged !== 'boolean' || !Number.isSafeInteger(pinned?.term) ||
          !Number.isSafeInteger(pinned.index) || typeof pinned.leader !== 'string' || !uuid.test(pinned.leader)) {
        return 'invalid';
      }
      if (pin.membershipChanged) return 'latched';
      if (sameRevision(pinned)) return 'matching';
      return pinned.index < expected.index ? 'stale' : 'divergent';
    };
    const states = {
      starting: 'no live status report', missing: 'no renewal pin', stale: 'an earlier roster revision',
      divergent: 'a different roster revision', latched: 'a latched membership refusal', invalid: 'an invalid pin report',
    };
    const transient = ({ state }) => state === 'starting' || state === 'stale';
    const unchangedRoster = async () => {
      const { controlSet: set } = await until('Could not confirm a control quorum.', async () => {
        const seen = await cluster();
        return seen.controlSet && seen;
      });
      if (set.pending || set.current.voterSets.length !== 1 || !sameIds(set.current.voterSets[0], controlIds()) ||
          !sameRevision(revision(set.current))) {
        throw new Error('The control membership changed after the roster check, so renewal pins cannot be ' +
          'compared. Rerun deploy once membership settles.');
      }
    };
    const observePins = async done => {
      const deadline = performance.now() + pinSettleWaitMs;
      for (;;) {
        await unchangedRoster();
        const observations = await Promise.all(controls.map(status));
        const pins = controls.map((slot, i) => ({ slot, seen: observations[i], state: classify(observations[i]) }));
        if (done(pins) || performance.now() >= deadline) return pins;
        await delay(1000);
      }
    };
    const refuse = (pins, note) => {
      const blocked = pins.filter(({ state }) => state !== 'matching');
      throw new Error(`Renewal pins do not match the settled roster revision (${at}): ` +
        blocked.map(({ slot, state }) => `${slot.guest}: ${states[state]}`).join('; ') + `. ${note}`);
    };
    const persistent = 'A pin and a latched refusal survive a restart, so deploy restarted nothing. ' +
      'Read canaverald status --local on each named voter, and reset the deployment if its pin cannot match.';
    let pins = await observePins(seen => !seen.some(transient));
    if (pins.some(({ state }) => state !== 'matching' && state !== 'missing')) refuse(pins, persistent);
    const missing = pins.filter(({ state }) => state === 'missing').map(({ slot }) => slot);
    const prepared = [];
    if (missing.length) {
      const names = missing.map(slot => slot.guest).join(', ');
      const leading = missing.find(({ local }) => local.identity.node_id === live.elected.nodeId);
      if (!prepareRenewalPins) {
        const advice = voters - 1 <= voters / 2
          ? 'Restarting a voter would interrupt quorum. Automatic preparation is only available when forming ' +
            'a new voter set. Once no protected work depends on renewal, restart each unpinned service in turn: '
          : 'Rerun the same deploy with --prepare-renewal-pins to restart them one at a ' +
            'time while the other voters keep quorum' +
            (leading ? `, except ${leading.guest}, which leads the control set` : '') +
            ', or restart each yourself once it holds no protected work: ';
        throw new Error(`Renewal pins are missing on ${names} for the settled roster revision (${at}). ` +
          'A voter pins the roster only when its service starts as a voter, and these started as learners. ' +
          'Deploy restarted nothing. ' + advice +
          missing.map(slot => `tools/lab/lab run ${slot.guest} --root -- systemctl restart canaveral-core.service`)
            .join('; ') + '.');
      }
      if (leading) {
        throw new Error(`${leading.guest} has no renewal pin and leads the control set. Deploy restarted nothing: ` +
          'restarting the leader forces an election. Restart it yourself once no protected work depends on it, ' +
          'then rerun deploy.');
      }
      // Two voters lose quorum while either restarts. Accept that only for a
      // voter set this deploy formed, before it ever claimed readiness.
      if (voters - 1 <= voters / 2 && settled) {
        throw new Error(`Restarting ${names} would leave the ${voters}-voter control set without quorum, and that ` +
          'set was settled before this deploy. Deploy restarted nothing. Restart it yourself once no protected ' +
          'work depends on renewal, then rerun deploy.');
      }
      for (const slot of missing) {
        // Every guest passed the service check just before this restart. The
        // guest checks again that the voter has no pin and follows another
        // leader, then restarts only its own service.
        await unchangedRoster();
        const result = await rpc(slot, 'renewal-restart').catch(error => {
          throw new Error(`${slot.guest}: renewal preparation stopped. Confirmed restarts: ` +
            `${prepared.join(', ') || 'none'}. ${error.message}`, { cause: error });
        });
        if (typeof result.restarted !== 'boolean') throw new Error(`${slot.guest}: invalid renewal restart receipt`);
        if (result.restarted) prepared.push(slot.guest);
        // Wait for quorum, every service and mesh path, and this voter's pin.
        await unchangedRoster();
        live = await verifyLive((other, seen) => other === slot && classify(seen) !== 'matching' ?
          `settled renewal pin (now ${states[classify(seen)]})` : null);
      }
      pins = await observePins(seen => !seen.some(transient));
      if (pins.some(({ state }) => state !== 'matching')) {
        refuse(pins, `Deploy restarted ${prepared.join(', ') || 'no voter'} and stopped there. ` +
          'Read canaverald status --local on each named voter before retrying.');
      }
    }
    return {
      revision: expected, prepared,
      voters: pins.map(({ slot, seen }) => ({
        guest: slot.guest, node_id: slot.local.identity.node_id,
        revision: revision(seen.renewalRosterPin.revision), membership_changed: false,
      })),
    };
  }
  const renewalPins = options.ordinaryRenewal ? await settleRenewalPins() : undefined;
  // Read back what each running service actually carries before the receipt
  // claims the lab controls: the plan on every voter, nothing on a host.
  for (const slot of slots) {
    const reported = await rpc(slot, 'lab-controls');
    if (!validLabSettings(reported)) throw new Error(`${slot.guest}: invalid lab control receipt`);
    if (!sameLabSettings(reported, slot.expected_role === 'control' ? plannedLab : noLab)) {
      throw new Error(`${slot.guest}: the running service carries different lab control settings than this ` +
        'deployment requests.');
    }
  }
  const pings = [];
  for (const [i, slot] of slots.entries()) {
    const seen = live.observations[i];
    const addresses = seen.mesh.peers.map(peer => peer.overlayAddress);
    const result = await rpc(slot, 'ping', addresses);
    if (!sameIds(result.reachable, addresses)) throw new Error(`${slot.guest}: incomplete ping receipt`);
    pings.push({ passed: result.reachable.length, expected: addresses.length, reachable: result.reachable });
  }
  if (media) {
    for (const host of slots.filter(slot => slot.expected_role === 'host')) {
      host.placement = await rpc(host, 'vm-placement', media);
      if (host.placement.host?.nodeId !== host.local.identity.node_id ||
          host.placement.image_pins !== 1 || host.placement.roster_loaded !== true) {
        throw new Error(`${host.guest}: supervisor did not load the enrolled VM placement`);
      }
    }
  }
  console.log(JSON.stringify({
    status: 'deployed', commit, target, voters, installation_id: installation,
    versions: { canaverald: versions.canaverald, canaveral: versions.canaveral }, build_sha256: pin,
    openapi_sha256, binaries: binaries.map(({ name, size, sha256 }) => ({ name, size, sha256 })),
    raft_leader: live.elected, roster, bootstrap_options: live.observations[0].bootstrapOptions,
    lab_controls: labControls,
    ...(renewalPins && { renewal_pins: renewalPins }),
    ...(baseline && { leader_change: {
      previous: previousLeader, current: live.elected, changed: previousLeader.nodeId !== live.elected.nodeId,
    } }),
    guests: slots.map(({ guest, expected_role, local, raft_port, endpoint, placement }, i) => ({
      guest, expected_role, node_id: local.identity.node_id, boot_id: live.observations[i].boot_id,
      management_ipv4: local.address, raft_port, service_state: live.observations[i].service_state,
      ...(placement && { placement }),
      mesh: {
        namespace: 'cvl-mesh', host_link: 'cvl-mesh-host', interface: 'cnvwg0', endpoint, port: meshPort,
        read_back: live.observations[i].mesh, ping: pings[i],
      },
    })), elapsed_ms: Math.round(performance.now() - started),
  }));
}

async function reset(voters, checked) {
  const { active, spares: spareSlots } = topology(voters, checked);
  // A spare that still holds a deployment may be a voter that needs the lab
  // key. Reset nothing then, and keep the key.
  let spares;
  try {
    spares = await checkSpares(spareSlots, voters);
  } catch (error) {
    console.error('lab: reset:', error.message);
    console.log(JSON.stringify({ status: 'reset_failed', voters, guests: [], recovery_key: 'kept' }));
    process.exitCode = 1;
    return;
  }
  const guests = [];
  let interrupted = false;
  const cancel = () => { interrupted = true; };
  process.once('SIGTERM', cancel);
  process.once('SIGINT', cancel);
  try {
    for (const [guest] of active) {
      if (interrupted) break;
      try {
        const result = await transfer(guest, 'phase1-deploy-guest',
          ['0'.repeat(64), guest, slotEndpoint(guest), 'reset'], [], 120_000);
        guests.push({ guest, ...result });
      } catch (error) {
        guests.push({ guest, error: error.message });
      }
    }
  } finally {
    process.off('SIGTERM', cancel);
    process.off('SIGINT', cancel);
  }
  let failed = interrupted || guests.some(guest => guest.error);
  // The installation is gone only once every guest was reset: keep its
  // recovery key until then.
  let recovery_key = 'kept';
  if (!failed) {
    try {
      recovery_key = removeRecoveryKey();
    } catch (error) {
      recovery_key = { error: error.message };
      failed = true;
    }
  }
  console.log(JSON.stringify({ status: failed ? 'reset_failed' : 'reset', voters, guests, spares, recovery_key }));
  if (failed) process.exitCode = 1;
}

const [pin, manifest, ...args] = process.argv.slice(2);
try {
  if (pin === 'reset') {
    if (!/^--voters=[1-4]$/.test(manifest)) throw new Error('Voters must be given once, from 1 to 4.');
    await reset(parseVoters([manifest]), args.map(guest => guest.split(':')));
  } else {
    const previous = hex.test(args[0]) ? args.shift() : undefined;
    const afterIndex = args.indexOf('--after');
    const flags = args.slice(0, afterIndex);
    const after = args[afterIndex + 1];
    const checkedGuests = args.slice(afterIndex + 2);
    const options = {
      ordinaryRenewal: flags.includes('--ordinary-renewal'),
      protectedHostFailover: flags.includes('--protected-host-failover'),
      labLossTiming: flags.includes('--lab-loss-timing'),
      labRaftCuts: flags.includes('--lab-raft-cuts'),
      labLossProfile: flags.includes('--lab-loss-profile'),
      prepareRenewalPins: flags.includes('--prepare-renewal-pins'),
      vmMedia: flags.find(flag => flag.startsWith('--vm-media='))?.slice('--vm-media='.length),
      voters: parseVoters(flags),
    };
    await deploy(pin, manifest, previous, after, options, checkedGuests.map(guest => guest.split(':')));
  }
} catch (error) {
  console.error('lab:', pin === 'reset' ? 'reset:' : 'deploy:', error.message);
  process.exitCode = 1;
}
