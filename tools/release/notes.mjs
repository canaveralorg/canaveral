/** Release notes from squash-merged commits, the support statement, and the compatibility gate. */
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { cellTerms, evidencePath, recordLinks, sectionTable, trialTerm } from '../ci/check-evidence.mjs';
import { REPOSITORY, SIGNATURE, SIGNING_ISSUER, SUMS, TARGETS, signingIdentity } from './assets.mjs';
import { checkRelease } from './package.mjs';
import { compareVersions, parseVersion } from './version.mjs';

/** What a release supports, the one list the candidate trials and the notes read. */
export const SUPPORT_FILE = new URL('support.json', import.meta.url);
const EVIDENCE_FILE = new URL(`../../${evidencePath}`, import.meta.url);
const SUPPORT_KEYS = ['scope', 'supported', 'trial_once', 'otherwise'];
/** How the notes name each target. */
const TARGET_NAMES = { 'linux-x86_64': 'Linux x86-64', 'linux-arm64': 'Linux arm64', 'macos-arm64': 'macOS on Apple silicon' };
/** Features whose evidence is fixtures only; the notes call them preview. */
const PREVIEW = 'Clustering, joining machines, Canaveral OS, virtual machines, containers, the mesh and capabilities';

/**
 * Read and check support.json: `supported` targets need a passed trial for
 * every candidate. `trial_once` targets need a recorded installer trial
 * in the evidence matrix to be listed as supported.
 */
export function readSupport(text = readFileSync(SUPPORT_FILE, 'utf8')) {
  const support = JSON.parse(text);
  if (!support || typeof support !== 'object' || JSON.stringify(Object.keys(support)) !== JSON.stringify(SUPPORT_KEYS)) throw new Error(`support.json must have exactly the keys ${SUPPORT_KEYS.join(', ')}.`);
  for (const key of ['scope', 'otherwise']) if (typeof support[key] !== 'string' || !support[key]) throw new Error(`support.json ${key} must be a text.`);
  for (const key of ['supported', 'trial_once']) {
    if (!Array.isArray(support[key])) throw new Error(`support.json ${key} must be a list of targets.`);
    for (const target of support[key]) if (!Object.hasOwn(TARGETS, target)) throw new Error(`support.json names unknown target ${target}; the targets are ${Object.keys(TARGETS).join(', ')}.`);
  }
  if (!support.supported.length) throw new Error('support.json supports no target.');
  const listed = [...support.supported, ...support.trial_once];
  if (new Set(listed).size !== listed.length) throw new Error('support.json lists a target twice.');
  return support;
}

const COMPATIBILITY = 'Compatibility changes';
const SECTIONS = [[COMPATIBILITY, 'compatibility'], ['Features', 'feat'], ['Fixes', 'fix'], ['Other changes', 'other']];
/** A trailer, GitHub's co-author rule or the attribution line ends the prose of a commit. */
const END = /^(?:-{3,}$|[A-Za-z][A-Za-z-]*-[Bb]y: |🤖 )/u;

/** Lines from `start` up to the line `stop` accepts, ignoring headings inside code fences. */
function proseUntil(lines, start, stop) {
  const taken = [];
  let fence = false;
  for (const line of lines.slice(start)) {
    if (/^\s*(?:```|~~~)/.test(line)) fence = !fence;
    else if (!fence && (END.test(line) || stop(line))) break;
    taken.push(line);
  }
  return taken.join('\n').replace(/<!--[\s\S]*?-->/g, '').trim();
}

/** Read one commit message. `compatibility` holds its breaking notes and its wire and export changes. */
export function readCommit(message) {
  const [subject, ...lines] = message.replaceAll('\r\n', '\n').trim().split('\n');
  const match = /^([a-z]+)(?:\(([^)]+)\))?(!)?: (.+)$/u.exec(subject);
  const compatibility = [];
  lines.forEach((line, index) => {
    const footer = /^BREAKING[ -]CHANGE: (.*)$/.exec(line);
    if (footer) compatibility.push((footer[1] + '\n' + proseUntil(lines, index + 1, next => /^(?:#+ |[A-Za-z-]+(?:: | #)|BREAKING CHANGE: )/.test(next))).trim());
    if (/^## Wire and export changes\s*$/i.test(line)) {
      const text = proseUntil(lines, index + 1, next => /^##? |^BREAKING[ -]CHANGE: /.test(next));
      // "None." may be followed by a sentence that says why.
      if (text && !/^none(?:$|\.(?:\s|$))/i.test(text)) compatibility.push(text);
    }
  });
  const type = match?.[3] || compatibility.length ? 'compatibility' : match?.[1];
  return { group: ['compatibility', 'feat', 'fix'].includes(type) ? type : 'other', scope: match?.[2], summary: match?.[4] ?? subject, compatibility };
}

/** Render commit messages, newest first, as Markdown. Each commit appears once. */
export function renderNotes(messages) {
  const commits = messages.map(readCommit);
  return SECTIONS.map(([title, group]) => {
    const items = commits.filter(commit => commit.group === group).map(({ scope, summary, compatibility }) => {
      const details = compatibility.map(text => '\n\n' + text.replace(/^(?=.)/gm, '  '));
      return `- ${scope ? `**${scope}:** ` : ''}${summary}${details.join('')}`;
    });
    if (!items.length) return group === 'compatibility' ? `## ${title}\n\nNone.\n` : '';
    return `## ${title}\n\n${items.join(group === 'compatibility' ? '\n\n' : '\n')}\n`;
  }).filter(Boolean).join('\n');
}

/**
 * The support section uses the installer evidence for `trial_once` targets.
 * A candidate's hosted smoke result alone cannot establish support.
 */
export function renderSupport({ version, candidate, support, evidence = readFileSync(EVIDENCE_FILE, 'utf8') }) {
  const tag = `v${parseVersion(version).version}`;
  const matrix = sectionTable(evidence, 'Matrix');
  const installer = matrix?.rows.find(([family]) => family === '`installer`');
  const lines = Object.keys(TARGETS).filter(target => support.supported.includes(target) || support.trial_once.includes(target)).map(target => {
    let state = 'supported';
    if (support.trial_once.includes(target)) {
      const cell = installer?.[matrix.header.indexOf(target)] ?? '';
      const recordedTrial = cellTerms(cell).terms.some(({ term, detail }) => term === trialTerm && recordLinks(detail).files.length > 0);
      const smokeFailed = candidate?.trials?.[target]?.ok === false;
      state = recordedTrial && !smokeFailed ? 'supported (one trial run)' : 'builds, not trialled';
    }
    return `- ${TARGET_NAMES[target]} (\`${target}\`): ${state}`;
  });
  return [
    '## Support\n',
    `These statuses apply to a ${support.scope} of Canaveral ${version}.\n`,
    lines.join('\n') + '\n',
    `${PREVIEW} are ${support.otherwise}. [Evidence](https://github.com/${REPOSITORY}/blob/${tag}/${evidencePath}) lists what each has been shown to do.\n`,
  ].join('\n');
}

/** How to check a download of `version`: the signature as the release workflow at its tag, then the checksums. */
export function renderVerify(version) {
  return [
    '## Verify this release\n',
    `Check the signature over \`${SUMS}\`, then the files you downloaded, in their directory:\n`,
    '```sh',
    `cosign verify-blob --bundle ${SIGNATURE} \\`,
    `  --certificate-identity ${signingIdentity(version)} \\`,
    `  --certificate-oidc-issuer ${SIGNING_ISSUER} \\`,
    `  ${SUMS}`,
    `sha256sum --check --ignore-missing ${SUMS}        # Linux`,
    `shasum -a 256 --check --ignore-missing ${SUMS}    # macOS`,
    '```',
    '',
  ].join('\n');
}

/** The full notes of release `version`: the commit sections, then support and verification. */
export function renderReleaseNotes({ version, messages, candidate, support = readSupport(), evidence }) {
  return [renderNotes(messages), renderSupport({ version, candidate, support, evidence }), renderVerify(version)].join('\n');
}

/** Read the first-parent commit messages after `from` up to and including `to`. */
export function commitMessages({ root, from, to }) {
  const git = args => execFileSync('git', args, { cwd: root, encoding: 'utf8', maxBuffer: 256 * 1024 ** 2, stdio: ['ignore', 'pipe', 'pipe'] });
  const [start, end] = [from, to].map(revision => git(['rev-parse', '--verify', '--end-of-options', revision + '^{commit}']).trim());
  if (git(['merge-base', start, end]).trim() !== start) throw new Error(`${from} is not an ancestor of ${to}.`);
  const messages = git(['log', '--first-parent', '-z', '--format=%B', `${start}..${end}`]).split('\0').filter(message => message.trim());
  if (!messages.length) throw new Error(`There are no commits after ${from} up to ${to}.`);
  return messages;
}

/** The "State format: schema 1 to 2. Why" statements in the compatibility section. */
function formatStatements(notes) {
  const section = notes.split(/^(?=## )/m).find(part => part.startsWith(`## ${COMPATIBILITY}\n`)) ?? '';
  // One statement runs to the next one, a blank line or the next list item.
  return section.split(/\n\s*\n|\n\s*[-*] |(?=State format: )/).map(part => part.replace(/\s+/g, ' ').trim()).flatMap(part => {
    const match = /State format: (schema|raft|snapshot) (\S+) to (\w+)\. (.+)$/.exec(part);
    // An unfilled "<...>" from the message below explains nothing.
    return match && /^[^<]{20,}/.test(match[4]) ? [{ name: match[1], from: match[2], to: match[3], text: match[4] }] : [];
  });
}

/** From this release on, state is migrated forward (decision 14 of the decision log). */
export const FORWARD_MIGRATION_FROM = '0.10.0-rc.1';
export const MIGRATES = 'The upgrade migrates existing state.';

/**
 * Refuse a release whose state format differs from the previous release
 * unless the notes explain each change. Several pull requests may each
 * describe one step, so the statements may form a chain. From 0.10.0-rc.1 on,
 * each statement of a changed format must also say that the upgrade migrates
 * existing state.
 */
export function checkCompatibility({ previous, next, notes }) {
  checkRelease(previous);
  checkRelease(next);
  if (compareVersions(next.version, previous.version) <= 0) throw new Error(`Release ${next.version} does not follow ${previous.version}.`);
  const before = previous.targets[0].state_format, after = next.targets[0].state_format;
  const statements = formatStatements(notes), missing = [];
  for (const name of Object.keys(after)) {
    const from = String(before[name]), to = String(after[name]), reached = new Set([from]);
    if (from === to) continue;
    // A Set visits members added during iteration.
    for (const value of reached) for (const step of statements) if (step.name === name && step.from === value) reached.add(step.to);
    if (!reached.has(to)) missing.push(`- State format: ${name} ${from} to ${to}. <Say whether the upgrade keeps existing state and whether the previous release can open it afterwards.>`);
  }
  if (missing.length) throw new Error(`The state format changed since ${previous.version} and the notes do not describe it. Add under "## ${COMPATIBILITY}", with the text in <> filled in:\n${missing.join('\n')}`);
  if (compareVersions(previous.version, FORWARD_MIGRATION_FROM) < 0) return;
  const changed = Object.keys(after).filter(name => String(before[name]) !== String(after[name]));
  const unmigrated = statements.filter(step => changed.includes(step.name) && !step.text.includes(MIGRATES));
  if (unmigrated.length) {
    throw new Error(`Canaveral promises forward state migration from ${FORWARD_MIGRATION_FROM}: a release after ${previous.version} must migrate the state it wrote. Each "State format:" statement of a changed format must say "${MIGRATES}"; these do not:\n${unmigrated.map(step => `- State format: ${step.name} ${step.from} to ${step.to}. ${step.text}`).join('\n')}`);
  }
}
