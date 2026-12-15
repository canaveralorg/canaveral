/** The versions and tags a release may carry, and their order. */
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const NUMBER = '(0|[1-9]\\d*)';
const VERSION = new RegExp(`^${NUMBER}\\.${NUMBER}\\.${NUMBER}(?:-rc\\.([1-9]\\d*))?$`);

/** Parse `X.Y.Z` or `X.Y.Z-rc.N`. Everything else is refused with the reason. */
export function parseVersion(version) {
  // The installer compares releases without build metadata, so two builds that
  // differ only there count as one version with conflicting binaries.
  if (String(version).includes('+')) throw new Error(`Version ${version} has build metadata. The installer ignores it when it compares releases; use a new version instead.`);
  const match = VERSION.exec(version);
  if (!match) throw new Error(`Version ${version} is not X.Y.Z or X.Y.Z-rc.N.`);
  const [major, minor, patch, rc] = match.slice(1).map(part => part === undefined ? undefined : Number(part));
  if (![major, minor, patch, rc ?? 1].every(Number.isSafeInteger)) throw new Error(`Version ${version} has a number that is too large.`);
  return { version, major, minor, patch, rc };
}

/** Return the version a `vX.Y.Z` or `vX.Y.Z-rc.N` tag names. */
export function versionFromTag(tag) {
  if (!String(tag).startsWith('v')) throw new Error(`Tag ${tag} does not start with v.`);
  return parseVersion(tag.slice(1)).version;
}

/**
 * Negative, zero or positive as `left` precedes, equals or follows `right`.
 * This is `semver::Version::cmp_precedence`, which `canaveral-install` uses to
 * refuse downgrades, limited to the versions `parseVersion` accepts.
 */
export function compareVersions(left, right) {
  const a = parseVersion(left), b = parseVersion(right);
  for (const part of ['major', 'minor', 'patch']) if (a[part] !== b[part]) return Math.sign(a[part] - b[part]);
  if (a.rc === b.rc) return 0;
  // A candidate precedes its final release.
  return Math.sign((a.rc ?? Infinity) - (b.rc ?? Infinity));
}

/** The lines of one TOML table, `[name]`, up to the next table header. */
function tableLines(text, name) {
  const lines = text.split('\n');
  const start = lines.findIndex(line => line.trim() === `[${name}]`);
  if (start === -1) return [];
  const end = lines.findIndex((line, index) => index > start && /^\s*\[/.test(line));
  return lines.slice(start + 1, end === -1 ? lines.length : end).map(line => line.replace(/\s+#.*$/, ''));
}

/**
 * The one release version of the root workspace: `[workspace.package].version`
 * in `Cargo.toml`. Every member must inherit it with `version.workspace = true`,
 * so no crate can report another version. The Console is its own workspace and
 * is not part of a release.
 */
export function workspaceVersion(root) {
  const manifest = readFileSync(join(root, 'Cargo.toml'), 'utf8');
  const declared = tableLines(manifest, 'workspace.package')
    .map(line => /^\s*version\s*=\s*"([^"]*)"\s*$/.exec(line)).find(Boolean);
  if (!declared) throw new Error('Cargo.toml declares no [workspace.package] version.');
  const version = parseVersion(declared[1]).version;
  const workspace = tableLines(manifest, 'workspace').join('\n');
  const members = /\bmembers\s*=\s*\[([^\]]*)\]/.exec(workspace);
  if (!members) throw new Error('Cargo.toml lists no workspace members.');
  const inheriting = /^\s*version\s*(?:\.\s*workspace\s*=\s*true|=\s*\{\s*workspace\s*=\s*true\s*\})\s*$/;
  const wrong = [...members[1].matchAll(/"([^"]+)"/g)].map(match => match[1]).filter(member => {
    const lines = tableLines(readFileSync(join(root, member, 'Cargo.toml'), 'utf8'), 'package');
    return !lines.some(line => inheriting.test(line));
  });
  if (wrong.length) throw new Error(`These workspace members do not inherit the workspace version; give them version.workspace = true: ${wrong.sort().join(', ')}.`);
  return version;
}

/** Refuse a release version other than the workspace version. */
export function checkWorkspaceVersion(version, root) {
  const workspace = workspaceVersion(root);
  if (parseVersion(version).version !== workspace) {
    throw new Error(`Version ${version} does not match the workspace version ${workspace} in Cargo.toml.`);
  }
  return workspace;
}
