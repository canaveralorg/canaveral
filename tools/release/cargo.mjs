/** The packages Cargo links into each shipped binary, per target. */
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { PACKAGES, TARGETS } from './assets.mjs';

export const REGISTRY = 'registry+https://github.com/rust-lang/crates.io-index';

/** Parse `cargo tree --prefix depth -f ' {p}'` into package keys and their direct dependencies. */
export function parseTree(text) {
  const edges = new Map(), path = [];
  for (const line of text.split('\n').filter(Boolean)) {
    const match = /^(\d+) (\S+) v(\S+)/.exec(line);
    if (!match) throw new Error(`Unexpected cargo tree line: ${line}`);
    const depth = Number(match[1]), key = `${match[2]}@${match[3]}`;
    if (!edges.has(key)) edges.set(key, new Set());
    if (depth > 0) edges.get(path[depth - 1]).add(key);
    path.length = depth;
    path.push(key);
  }
  return edges;
}

/** Map `name@version` to the SHA-256 that Cargo.lock records for the registry package. */
export function lockChecksums(lock) {
  const checksums = new Map();
  for (const block of lock.split('[[package]]').slice(1)) {
    const field = name => new RegExp(`^${name} = "(.*)"$`, 'm').exec(block)?.[1];
    if (field('checksum')) checksums.set(`${field('name')}@${field('version')}`, field('checksum'));
  }
  return checksums;
}

/**
 * Combine package facts from `cargo metadata` with the trees of the shipped
 * binaries. Metadata resolves features for the whole workspace and so names
 * packages neither binary links. `cargo tree -p` resolves them as a build of
 * that one package does.
 */
export function combine(metadata, trees, checksums) {
  const known = new Map(metadata.packages.map(item => [`${item.name}@${item.version}`, item]));
  const packages = new Map(), roots = {};
  for (const [binary, edges] of Object.entries(trees)) {
    roots[binary] = [...edges.keys()][0];
    for (const [key, needs] of edges) {
      const item = known.get(key);
      if (!item) throw new Error(`cargo metadata does not describe ${key}.`);
      if (item.source !== null && item.source !== REGISTRY) throw new Error(`${key} does not come from crates.io. Teach the SBOM about its source first.`);
      if (item.source !== null && !checksums.has(key)) throw new Error(`Cargo.lock has no checksum for ${key}.`);
      const entry = packages.get(key) ?? {
        name: item.name, version: item.version, license: item.license?.replaceAll('/', ' OR ') ?? null, repository: item.repository ?? null,
        registry: item.source !== null, sha256: checksums.get(key), directory: dirname(item.manifest_path), licenseFile: item.license_file ?? null,
        dependencies: new Set(),
      };
      for (const need of needs) entry.dependencies.add(need);
      packages.set(key, entry);
    }
  }
  return { roots, packages: new Map([...packages].sort(([a], [b]) => a < b ? -1 : 1)) };
}

/** Ask Cargo for one target's closure. Build scripts and procedural macros run at build time and are left out. */
export function dependencyClosure(root, target) {
  const { triple } = TARGETS[target];
  const cargo = args => execFileSync('cargo', args, { cwd: root, encoding: 'utf8', maxBuffer: 256 * 1024 ** 2, stdio: ['ignore', 'pipe', 'inherit'] });
  const metadata = JSON.parse(cargo(['metadata', '--format-version', '1', '--locked', '--filter-platform', triple]));
  const trees = Object.fromEntries(Object.entries(PACKAGES).map(([binary, name]) =>
    [binary, parseTree(cargo(['tree', '--locked', '-p', name, '--target', triple, '-e', 'normal,no-proc-macro', '--prefix', 'depth', '-f', ' {p}']))]));
  return combine(metadata, trees, lockChecksums(readFileSync(join(root, 'Cargo.lock'), 'utf8')));
}
