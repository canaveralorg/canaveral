// Called by lab stage under its lifecycle lock, after checking the guest.
// Keep the verified bytes in memory. Never reopen paths for the transfer.
import { digest, read, transfer } from './phase1-transfer.mjs';
import { join } from 'node:path';
import { checkExecutable, checkPlatformFloor, parseRecord, parseStateFormat } from '../release/package.mjs';
import { parseVersion } from '../release/version.mjs';

const baseNames = ['canaverald', 'canaveral', 'qemu-helper', 'qemu-native'];
const target = 'linux-arm64';

async function stage(guest, directory, commit, pin) {
  const manifest = read(join(directory, 'phase1.json'), 65536);
  if (digest(manifest) !== pin) throw new Error('The phase1.json digest differs from the builder pin.');
  const record = parseRecord(manifest);
  const names = record.binaries?.length === 5 ? [...baseNames, 'vm-supervisor'] : baseNames;
  if (record.commit !== commit || record.target !== target || 'test_data' in record ||
      !Array.isArray(record.binaries) || record.binaries.length !== names.length ||
      !/^[0-9a-f]{64}$/.test(record.openapi_sha256)) throw new Error('Wrong phase 1 build record.');
  const version = record.versions.canaverald;
  if (typeof version !== 'string' || record.versions.canaveral !== version) throw new Error('Mixed build versions.');
  parseVersion(version);
  const { schema, raft, snapshot } = record.state_format;
  parseStateFormat(`schema=${schema} raft=${raft} snapshot=${snapshot}\n`);

  let remaining = 256 * 1024 * 1024;
  const binaries = names.map((name, i) => {
    const file = record.binaries[i];
    if (file.name !== name) throw new Error(`Expected ${name} in the phase 1 inventory.`);
    const bytes = read(join(directory, name), remaining);
    remaining -= bytes.length;
    if (file.size !== bytes.length || file.sha256 !== digest(bytes)) throw new Error(`${name} differs from the build record.`);
    checkExecutable(bytes, target);
    checkPlatformFloor(name, bytes, target);
    return bytes;
  });

  // No archive, environment forwarding or guest-visible host paths. The
  // receiver reads the exact byte counts from stdin and verifies them again.
  const reply = await transfer(guest, 'stage-guest', [commit, pin], [manifest, ...binaries]);
  if (reply.commit !== commit || reply.build_sha256 !== pin || reply.version !== version || reply.target !== target) {
    throw new Error('Guest did not confirm the requested runtime.');
  }
  console.log(JSON.stringify({ guest, commit, build_sha256: pin, version, target, directory: `/opt/canaveral-lab/runtimes/${pin}` }));
}

try {
  await stage(...process.argv.slice(2));
} catch (error) {
  console.error('lab: stage failed:', error.message);
  process.exitCode = 1;
}
