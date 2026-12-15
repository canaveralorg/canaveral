#!/usr/bin/env node
/**
 * The state goldens that forward migration is promised against. From 0.10.0
 * every release migrates the state an earlier one wrote, so the goldens are
 * frozen at the 0.10.0-rc.1 tag: a frozen golden is never edited, and a
 * format change adds a new golden and a migration test beside it. See
 * docs/releasing.md.
 *
 *   node tools/release/goldens.mjs check [--against-tag <tag>]
 *   node tools/release/goldens.mjs update
 *   node tools/release/goldens.mjs freeze <tag>
 *
 * `check` also compares the goldens with their bytes at the `frozen_at` tag
 * and at any `--against-tag`, so a change that edits a frozen golden together
 * with its hash in goldens.json still fails once the tag exists.
 *
 * goldens.json lists each golden by a stable name, its path, and the SHA-256
 * of the file or, with `marker`, of the lines between `// golden:begin <name>`
 * and `// golden:end <name>` in that file.
 */
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { versionFromTag } from './version.mjs';

export const ROOT = resolve(fileURLToPath(new URL('../..', import.meta.url)));
export const MANIFEST = 'tools/release/goldens.json';
const NAME = /^[a-z0-9][a-z0-9-]*$/;
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

/** Read and shape-check the manifest. */
export function readManifest(root = ROOT, text = readFileSync(join(root, MANIFEST), 'utf8')) {
  const manifest = JSON.parse(text);
  if (JSON.stringify(Object.keys(manifest ?? {})) !== '["frozen_at","goldens"]') throw new Error(`${MANIFEST} must have exactly frozen_at and goldens.`);
  if (manifest.frozen_at !== null) versionFromTag(manifest.frozen_at);
  if (!Array.isArray(manifest.goldens) || !manifest.goldens.length) throw new Error(`${MANIFEST} lists no goldens.`);
  const names = new Set();
  for (const entry of manifest.goldens) {
    const keys = Object.keys(entry ?? {});
    if (!NAME.test(entry?.name ?? '') || typeof entry.path !== 'string' || !entry.path || !/^[0-9a-f]{64}$/.test(entry.sha256 ?? '') || (entry.marker !== undefined && !NAME.test(entry.marker)) || keys.some(key => !['name', 'path', 'marker', 'sha256'].includes(key))) {
      throw new Error(`${MANIFEST} has a malformed entry: ${JSON.stringify(entry)}.`);
    }
    if (names.has(entry.name)) throw new Error(`${MANIFEST} names ${entry.name} twice.`);
    names.add(entry.name);
  }
  return manifest;
}

export function writeManifest(root, manifest) {
  writeFileSync(join(root, MANIFEST), JSON.stringify(manifest, null, 2) + '\n');
}

/** The lines between the markers of `marker` in `text`, or the reason there are none. */
export function markedText(text, marker) {
  const lines = text.split('\n');
  const find = kind => lines.flatMap((line, index) => line.trim() === `// golden:${kind} ${marker}` ? [index] : []);
  const [begin, end] = [find('begin'), find('end')];
  if (begin.length !== 1 || end.length !== 1 || end[0] <= begin[0]) return { problem: `has no single golden:begin and golden:end ${marker} pair` };
  return { text: lines.slice(begin[0] + 1, end[0]).join('\n') + '\n' };
}

/** The digest of one golden in `bytes`, the content of its file, or the problem. */
function digest(entry, bytes) {
  if (entry.marker === undefined) return { sha256: sha256(bytes) };
  const { text, problem } = markedText(bytes.toString('utf8'), entry.marker);
  return problem ? { problem } : { sha256: sha256(text) };
}

/** Each golden's current digest, or the problem that stops it being read. */
export function currentDigests(root, manifest) {
  return manifest.goldens.map(entry => {
    const path = join(root, entry.path);
    if (!existsSync(path)) return { entry, problem: `Golden ${entry.name}: ${entry.path} is missing. If the file moved, update its path in ${MANIFEST}, never its sha256.` };
    const result = digest(entry, readFileSync(path));
    if (result.problem) return { entry, problem: `Golden ${entry.name}: ${entry.path} ${result.problem}. If the constant moved, move its markers or update the path, never the sha256.` };
    return { entry, sha256: result.sha256 };
  });
}

/** Problems that fail `check`: a missing path or marker, or changed bytes. */
export function checkGoldens(root = ROOT, manifest = readManifest(root)) {
  return currentDigests(root, manifest).flatMap(({ entry, problem, sha256: actual }) => {
    if (problem) return [problem];
    if (actual === entry.sha256) return [];
    return [manifest.frozen_at
      ? `Golden ${entry.name} (${entry.path}) changed, but the goldens are frozen at ${manifest.frozen_at}. A frozen golden is never edited: restore it, and for a format change add a new golden and a migration test next to it.`
      : `Golden ${entry.name} (${entry.path}) changed. Run node tools/release/goldens.mjs update if the change is deliberate.`];
  });
}

/** Rewrite the hashes from the files; refused once frozen. */
export function updateGoldens(root = ROOT) {
  const manifest = readManifest(root);
  if (manifest.frozen_at) throw new Error(`The goldens are frozen at ${manifest.frozen_at}; their hashes are never updated. A format change adds a new golden and a migration test next to it.`);
  const digests = currentDigests(root, manifest);
  const problems = digests.filter(item => item.problem).map(item => item.problem);
  if (problems.length) throw new Error(problems.join('\n'));
  manifest.goldens = digests.map(({ entry, sha256: actual }) => ({ ...entry, sha256: actual }));
  writeManifest(root, manifest);
  return manifest;
}

/** Freeze the goldens at `tag` after a clean check. */
export function freezeGoldens(root = ROOT, tag) {
  versionFromTag(tag ?? '');
  const manifest = readManifest(root);
  if (manifest.frozen_at && manifest.frozen_at !== tag) throw new Error(`The goldens are frozen at ${manifest.frozen_at} already.`);
  const problems = checkGoldens(root, manifest);
  if (problems.length) throw new Error(`The goldens do not match ${MANIFEST}, so they cannot be frozen:\n${problems.join('\n')}`);
  manifest.frozen_at = tag;
  writeManifest(root, manifest);
  return manifest;
}

/**
 * Compare each golden with its bytes at `tag`, found through the manifest
 * at the tag, so a golden that moved since is still compared. A tag that does
 * not exist locally is reported as not yet tagged.
 */
export function compareWithTag(root = ROOT, tag, manifest = readManifest(root)) {
  const git = args => execFileSync('git', ['-C', root, ...args], { stdio: ['ignore', 'pipe', 'ignore'], maxBuffer: 256 * 1024 ** 2 });
  try { git(['rev-parse', '--verify', '--quiet', `refs/tags/${tag}`]); } catch { return { tagged: false, problems: [] }; }
  let tagged;
  // A release from before the product-area move records the same names
  // and historical source paths under script/release.
  let taggedBytes;
  try {
    taggedBytes = git(['cat-file', 'blob', `refs/tags/${tag}:${MANIFEST}`]);
  } catch {
    try {
      taggedBytes = git(['cat-file', 'blob', `refs/tags/${tag}:script/release/goldens.json`]);
    } catch {
      return { tagged: true, problems: [`Tag ${tag} has no ${MANIFEST}.`] };
    }
  }
  tagged = readManifest(root, taggedBytes.toString('utf8'));
  const problems = [];
  for (const then of tagged.goldens) {
    if (!manifest.goldens.some(entry => entry.name === then.name)) problems.push(`Golden ${then.name} is listed at ${tag} but no longer in ${MANIFEST}. A frozen golden is never removed.`);
  }
  for (const entry of manifest.goldens) {
    const then = tagged.goldens.find(item => item.name === entry.name);
    if (!then) continue;
    let bytes;
    try { bytes = git(['cat-file', 'blob', `refs/tags/${tag}:${then.path}`]); } catch { problems.push(`Golden ${entry.name}: ${then.path} is missing at ${tag}.`); continue; }
    const result = digest(then, bytes);
    if (result.problem) problems.push(`Golden ${entry.name}: ${then.path} at ${tag} ${result.problem}.`);
    else if (result.sha256 !== entry.sha256) problems.push(`Golden ${entry.name} differs from its bytes at ${tag}. A frozen golden is never edited.`);
  }
  return { tagged: true, problems };
}

/**
 * `checkGoldens` plus the comparison with each of `tags` and the
 * `frozen_at` tag. The hashes in the manifest alone cannot hold a freeze: a
 * change could edit a golden and its hash together. Returns the problems and
 * the tags that do not exist yet.
 */
export function checkFrozen(root = ROOT, manifest = readManifest(root), tags = []) {
  const problems = checkGoldens(root, manifest);
  const untagged = [];
  for (const tag of new Set([...tags, manifest.frozen_at].filter(Boolean))) {
    const against = compareWithTag(root, tag, manifest);
    if (against.tagged) problems.push(...against.problems);
    else untagged.push(tag);
  }
  return { problems, untagged };
}

const USAGE = 'Usage: node tools/release/goldens.mjs check [--against-tag <tag>] | update | freeze <tag>';

export function main(args, root = ROOT) {
  const [command, ...rest] = args;
  if (command === 'check') {
    if (rest.length && (rest.length !== 2 || rest[0] !== '--against-tag')) throw new Error(USAGE);
    const manifest = readManifest(root);
    const { problems, untagged } = checkFrozen(root, manifest, rest.slice(1));
    const note = untagged.map(tag => ` ${tag} is not yet tagged.`).join('');
    if (problems.length) throw new Error(problems.join('\n'));
    return `${manifest.goldens.length} goldens match ${MANIFEST}${manifest.frozen_at ? `, frozen at ${manifest.frozen_at}` : ', not frozen'}.${note}`;
  }
  if (command === 'update' && !rest.length) return `Updated ${updateGoldens(root).goldens.length} goldens in ${MANIFEST}.`;
  if (command === 'freeze' && rest.length === 1) return `Froze ${freezeGoldens(root, rest[0]).goldens.length} goldens at ${rest[0]}.`;
  throw new Error(USAGE);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    console.log(main(process.argv.slice(2)));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
