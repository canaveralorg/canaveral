// Called only after lab has checked all six guests under the lifecycle lock.
import { performance } from 'node:perf_hooks';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { isIP } from 'node:net';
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

async function until(description, check) {
  const deadline = performance.now() + 120_000;
  do {
    const result = await check();
    if (result) return result;
    await delay(1000);
  } while (performance.now() < deadline);
  throw new Error(description);
}

async function deploy(pin, manifestPath, previousPin, after, { vmMedia, ...options }, guests) {
  const started = performance.now();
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
  const slots = guests.map(([guest, role], i) => ({
    guest, expected_role: role, endpoint: `198.18.124.${i + 1}`,
    raft_port: role === 'control' ? raftPort : null,
  }));
  const [seed, ...members] = slots;
  const { ordinaryRenewal, protectedHostFailover, labLossTiming } = options;
  const controls = slots.slice(0, 4);
  const rpc = async (slot, operation, input, ...args) => {
    try {
      return await transfer(slot.guest, 'phase1-deploy-guest',
        [pin, slot.guest, slot.endpoint, operation, ...(previousPin ? [`--from=${previousPin}`] : []),
          ...(slot.expected_role === 'control' && ordinaryRenewal ? ['--ordinary-renewal'] : []),
          ...(slot === seed && protectedHostFailover ? ['--protected-host-failover'] : []),
          ...(slot === seed && labLossTiming ? ['--lab-loss-timing'] : []), ...args],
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
          !uuid.test(receipt.identity.installation_id)))) {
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
    throw new Error('Deployment needs six distinct management addresses.');
  }
  const startingCluster = seed.local.identity?.installation_id;
  if (baseline && (startingCluster !== baseline.installation_id ||
      baseline.guests.length !== slots.length ||
      !slots.every(({ guest, local }) => local.identity && baseline.guests.some(
        entry => entry?.guest === guest && entry.node_id === local.identity.node_id)) ||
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
  if (baseline) {
    const observations = await Promise.all(controls.map(status));
    const elected = leader(observations[0]);
    if (!elected || elected.term <= previousLeader.term ||
        !controls.some(({ local }) => local.identity.node_id === elected.nodeId) ||
        !observations.every(observation => {
          const seen = leader(observation);
          return seen?.nodeId === elected.nodeId && seen.term === elected.term;
        })) {
      throw new Error('The live Raft term did not rise above the previous deployment receipt on all four voters.');
    }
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
  await rpc(seed, 'operator');
  const controlIds = () => controls.map(({ local }) => local.identity?.node_id);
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
  const settled = initial.current.voterSets.length === 1 && sameIds(initial.current.voterSets[0], controlIds());
  if (!settled) {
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
      if (member.expected_role === 'control' && !member.local.replicated) {
        const current = await controlSet();
        if (!current.progress.some(peer => peer.nodeId === id) &&
            !current.current.voterSets.some(set => set.includes(id))) {
          await rpc(seed, 'grant-control', undefined, id);
          await membership('add_learner', await rpc(member, 'request-control'));
        }
      }
      if (!member.local.active || member.local.replacing_build) await install(member);
      if (member.expected_role === 'control' && !resumedEndpoints.has(id)) {
        const op = endpointOperation(id);
        const expectedRevision = revision((await controlSet()).current);
        const receipt = await until('Could not check the committed control endpoints.', async () => {
          const result = await rpc(seed, 'membership-receipt', { action: 'apply', expectedRevision }, op);
          return (result.position || result.missing) && result;
        });
        if (receipt.missing) await membership('update_endpoints', await rpc(member, 'endpoints'), op);
      }
    }
    const voters = controlIds();
    await until('Control learners did not catch up.', async () => {
      const { progress } = await controlSet();
      return controls.slice(1).every(({ local }) =>
        progress.some(peer => peer.nodeId === local.identity.node_id && peer.promotionBlocker === null));
    });
    await membership('transition_voters', { Transition: { voters, departing: {} } });
  } else {
    for (const member of members.filter(slot => slot.local.replacing_build)) {
      await install(member);
    }
  }

  const roster = await until('Could not verify the four-voter roster and six active members.', async () => {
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
  const live = await until('Could not verify live services, one quorum leader and five mesh paths per guest.', async () => {
    const observations = await Promise.all(slots.map(status));
    const elected = leader(observations[0]);
    if (!elected || !controlIds().includes(elected.nodeId)) return false;
    if (!observations.every((seen, i) => {
      const slot = slots[i];
      const controlled = slot.expected_role === 'control';
      const observedLeader = leader(seen);
      return seen.service_state === 'active' && seen.daemonRunning === true && uuid.test(seen.boot_id) &&
        (controlled
          ? seen.storePresent && seen.raftRunning && observedLeader?.nodeId === elected.nodeId &&
            observedLeader.term === elected.term
          : seen.storePresent === false && !seen.raftRunning && seen.memberRunning === true) &&
        seen.mesh?.gate === 'open' && seen.mesh.peers?.length === 5 && sameIds(
          seen.mesh.peers?.filter(peer => peer.directPathVerified).map(peer => peer.nodeId),
          slots.filter(other => other !== slot).map(other => other.local.identity.node_id));
    })) return false;
    if (!observations.slice(0, controls.length).map(verifyOptions).every(Boolean)) return false;
    return { elected, observations };
  });
  if (baseline && live.elected.term <= previousLeader.term) {
    throw new Error('The live Raft term did not rise above the previous deployment receipt.');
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
    status: 'deployed', commit, target, installation_id: installation,
    versions: { canaverald: versions.canaverald, canaveral: versions.canaveral }, build_sha256: pin,
    openapi_sha256, binaries: binaries.map(({ name, size, sha256 }) => ({ name, size, sha256 })),
    raft_leader: live.elected, roster, bootstrap_options: live.observations[0].bootstrapOptions,
    ...(baseline && { leader_change: {
      previous: previousLeader, current: live.elected, changed: previousLeader.nodeId !== live.elected.nodeId,
    } }),
    guests: slots.map(({ guest, expected_role, local, raft_port, endpoint, placement }, i) => ({
      guest, expected_role, node_id: local.identity.node_id, boot_id: live.observations[i].boot_id,
      management_ipv4: local.address, raft_port, service_state: live.observations[i].service_state,
      ...(placement && { placement }),
      mesh: {
        namespace: 'cnv-mesh', host_link: 'cnv-mesh-host', interface: 'cnvwg0', endpoint, port: meshPort,
        read_back: live.observations[i].mesh, ping: pings[i],
      },
    })), elapsed_ms: Math.round(performance.now() - started),
  }));
}

async function reset(slots) {
  const guests = [];
  let interrupted = false;
  const cancel = () => { interrupted = true; };
  process.once('SIGTERM', cancel);
  process.once('SIGINT', cancel);
  try {
    for (const [index, guest] of slots.entries()) {
      if (interrupted) break;
      try {
        const result = await transfer(guest, 'phase1-deploy-guest',
          ['0'.repeat(64), guest, `198.18.124.${index + 1}`, 'reset'], [], 120_000);
        guests.push({ guest, ...result });
      } catch (error) {
        guests.push({ guest, error: error.message });
      }
    }
  } finally {
    process.off('SIGTERM', cancel);
    process.off('SIGINT', cancel);
  }
  const failed = interrupted || guests.some(guest => guest.error);
  console.log(JSON.stringify({ status: failed ? 'reset_failed' : 'reset', guests }));
  if (failed) process.exitCode = 1;
}

const [pin, manifest, ...args] = process.argv.slice(2);
try {
  if (pin === 'reset') {
    await reset([manifest, ...args]);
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
      vmMedia: flags.find(flag => flag.startsWith('--vm-media='))?.slice('--vm-media='.length),
    };
    await deploy(pin, manifest, previous, after, options, checkedGuests.map(guest => guest.split(':')));
  }
} catch (error) {
  console.error('lab:', pin === 'reset' ? 'reset:' : 'deploy:', error.message);
  process.exitCode = 1;
}
