/** CycloneDX bill of materials for one release archive. */
import { createHash } from 'node:crypto';

/**
 * Describe the binaries, every package linked into them and the Rust standard
 * library. `std` is `{ version, notices: { name, sha256 } }`: the toolchain
 * version and the notices file the archive carries for it. The document has
 * no timestamp, and its serial number comes from its content, so the same
 * inputs give the same bytes.
 */
export function createSbom({ name, version, binaries, closure, std }) {
  const roots = new Map(Object.entries(closure.roots).map(([binary, key]) => [key, binary]));
  const standard = `rust-std@${std.version}`;
  const reference = key => {
    if (key === standard) return key;
    if (roots.has(key)) return roots.get(key);
    return closure.packages.get(key).registry ? `pkg:cargo/${key}` : key;
  };
  const components = [], dependencies = [{ ref: name, dependsOn: [...roots.values()].sort() }];
  for (const [key, item] of closure.packages) {
    const binary = roots.get(key);
    components.push({
      type: binary ? 'application' : 'library',
      'bom-ref': reference(key),
      name: binary ?? item.name,
      version: binary ? version : item.version,
      ...(binary ? { hashes: [{ alg: 'SHA-256', content: binaries.find(file => file.name === binary).sha256 }] } : {}),
      // The registry package's checksum, as pinned by Cargo.lock.
      ...(item.registry ? { hashes: [{ alg: 'SHA-256', content: item.sha256 }] } : {}),
      ...(item.license ? { licenses: [{ expression: item.license }] } : {}),
      ...(item.registry ? { purl: `pkg:cargo/${key}` } : {}),
    });
    dependencies.push({ ref: reference(key), dependsOn: [...item.dependencies, ...(binary ? [standard] : [])].map(reference).sort() });
  }
  // Every binary links the standard library. Its licences are those of the
  // library and the packages it vendors, collected in the notices file.
  components.push({
    type: 'library',
    'bom-ref': standard,
    name: 'rust-std',
    version: std.version,
    licenses: [{ license: { name: `Rust standard library notices in ${std.notices.name}` } }],
    properties: [{ name: 'canaveral:notices:sha256', value: std.notices.sha256 }],
  });
  dependencies.push({ ref: standard, dependsOn: [] });
  const content = {
    metadata: { component: { type: 'application', 'bom-ref': name, name: 'canaveral', version, licenses: [{ expression: 'MIT' }] } },
    components,
    dependencies,
  };
  const digest = createHash('sha256').update(JSON.stringify(content)).digest();
  digest[6] = digest[6] & 0x0f | 0x80;
  digest[8] = digest[8] & 0x3f | 0x80;
  const serialNumber = 'urn:uuid:' + digest.toString('hex', 0, 16).replace(/^(.{8})(.{4})(.{4})(.{4})/, '$1-$2-$3-$4-');
  return Buffer.from(JSON.stringify({ bomFormat: 'CycloneDX', specVersion: '1.6', serialNumber, version: 1, ...content }, null, 2) + '\n');
}
