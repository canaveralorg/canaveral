/** Release notes from squash-merged commits, and the compatibility gate. */
import { execFileSync } from 'node:child_process';
import { checkRelease } from './package.mjs';
import { compareVersions } from './version.mjs';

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
    return match && /^[^<]{20,}/.test(match[4]) ? [{ name: match[1], from: match[2], to: match[3] }] : [];
  });
}

/**
 * Refuse a release whose state format differs from the previous release
 * unless the notes explain each change. Several pull requests may each
 * describe one step, so the statements may form a chain.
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
}
