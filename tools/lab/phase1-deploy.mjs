// Called only after lab has checked all six guests under the lifecycle lock.
import { performance } from 'node:perf_hooks';
import { digest, read, transfer } from './phase1-transfer.mjs';
import { parseRecord } from '../release/package.mjs';
import { parseVersion } from '../release/version.mjs';

const names = ['canaverald', 'canaveral', 'qemu-helper', 'qemu-native'];
const hex = /^[0-9a-f]{64}$/;

async function preflight(pin, manifestPath, guests) {
  const started = performance.now();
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

  const verified = [];
  for (const [guest, role] of guests) {
    const before = performance.now();
    try {
      const receipt = await transfer(guest, 'phase1-deploy-guest', [pin], [], 30_000);
      if (receipt.build_sha256 !== pin) throw new Error('guest did not confirm the requested runtime');
    } catch (error) {
      throw new Error(`${guest}: ${error.message}`, { cause: error });
    }
    verified.push({
      guest, expected_role: role,
      elapsed_ms: Math.round(performance.now() - before),
    });
  }

  console.log(JSON.stringify({
    status: 'blocked', phase: 'preflight', commit, target,
    versions: { canaverald: versions.canaverald, canaveral: versions.canaveral }, build_sha256: pin,
    openapi_sha256, binaries: binaries.map(({ name, size, sha256 }) => ({ name, size, sha256 })),
    guests: verified, elapsed_ms: Math.round(performance.now() - started),
  }));
}

const [pin, manifest, ...checkedGuests] = process.argv.slice(2);
try {
  await preflight(pin, manifest, checkedGuests.map(guest => guest.split(':')));
  console.error('lab: deploy: service installation and current-leader verification are blocked. See tools/lab/cluster.md.');
  process.exitCode = 3;
} catch (error) {
  console.error('lab: deploy:', error.message);
  process.exitCode = 1;
}
