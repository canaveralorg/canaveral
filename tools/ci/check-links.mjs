#!/usr/bin/env node
// Offline check of the tracked documentation. Documentation lives in Linear, so
// the repository holds only the documents that `allowedDocs` names. Every
// relative link in a tracked Markdown file resolves: the
// target is a tracked file or a directory with tracked files, and a "#anchor"
// is a GitHub heading slug (or an explicit anchor) in the target.
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, posix } from 'node:path';
import { fileURLToPath } from 'node:url';

// Blank out fenced code blocks and inline code spans, keeping line numbers.
export function stripCode(text, mask = ' ') {
  const lines = text.split('\n');
  let fence = null;
  const out = lines.map(line => {
    const opening = /^ {0,3}(`{3,}|~{3,})/.exec(line);
    if (fence) {
      if (opening && opening[1][0] === fence[0] && opening[1].length >= fence.length && /^ {0,3}[`~]+\s*$/.test(line)) fence = null;
      return '';
    }
    if (opening) {
      fence = opening[1];
      return '';
    }
    return line.replace(/(?<!`)(`+)(?!`).*?(?<!`)\1(?!`)/g, match => mask.repeat(match.length));
  });
  return out.join('\n');
}

// The GitHub slug of one heading's text, before the -1, -2 duplicate suffix.
export function slug(heading) {
  return heading
    .replace(/<[^>]*>/g, '')
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/[`*~]/g, '')
    .trim()
    .toLowerCase()
    .replace(/[^\p{L}\p{N} _-]/gu, '')
    .replace(/ /g, '-');
}

// Every anchor a Markdown document offers: heading slugs and explicit ids.
export function anchors(text) {
  const found = new Set();
  const counts = new Map();
  const stripped = stripCode(text);
  for (const line of stripped.split('\n')) {
    const heading = /^ {0,3}#{1,6}[ \t]+(.*?)(?:[ \t]+#+)?[ \t]*$/.exec(line);
    if (heading) {
      const base = slug(heading[1]);
      const n = counts.get(base) ?? 0;
      counts.set(base, n + 1);
      found.add(n === 0 ? base : base + '-' + n);
    }
  }
  for (const match of stripped.matchAll(/<a\s[^>]*\b(?:id|name)\s*=\s*["']([^"']+)["']/gi)) found.add(match[1]);
  return found;
}

// An inline link or image whose text, destination and title are on one line. A
// bracket behind an odd number of backslashes is plain text, a link cannot hold
// another link, and NUL stands for code that inlineLinks masks.
const label = /\[(?:\\.|[^\\\][!]|!(?!\[)|!\[(?:\\.|[^\\\]])*\]|\[(?:\\.|[^\\\]])*\](?!\())*\]/.source;
const destination = /(<(?:\\.|[^\\<>\0])*>|(?!<)(?:\\[^\0-\x20\x7f]|[^\0-\x20\x7f()\\]|\((?:\\[^\0-\x20\x7f]|[^\0-\x20\x7f()\\])*\))*)/.source;
const title = /(?:"(?:\\.|[^\\"\0])*"|'(?:\\.|[^\\'\0])*'|\((?:\\.|[^\\()\0])*\))/.source;
const unescaped = /(?<!(?<!\\)(?:\\\\)*\\)/.source;
// Each run of blanks is taken whole, so a malformed link cannot split it in many ways.
const blanks = /[ \t]*(?![ \t])/.source;
const inline = new RegExp(`${unescaped}!?${label}\\(${blanks}${destination}(?:(?=[ \\t])${blanks}${title})?${blanks}\\)`, 'g');
const unwrap = target => target.replace(/^<(.*)>$/, '$1');

// The destinations of the inline links, and `rest`, the text without them and
// without code, so a caller can refuse links written in any other way. Images
// and links with code in the destination or title stay in `rest`.
export function inlineLinks(text) {
  const targets = [];
  const rest = stripCode(text, '\0').split('\n').map(line => line.replace(inline, (link, target) => {
    if (link.startsWith('!')) return link;
    targets.push(unwrap(target));
    return '';
  })).join('\n');
  return { targets: targets.filter(target => target !== ''), rest };
}

// Links as { line, target }: inline links and images, reference definitions
// and HTML href attributes.
export function links(text) {
  const found = [];
  stripCode(text).split('\n').forEach((line, index) => {
    const add = target => found.push({ line: index + 1, target });
    for (const match of line.matchAll(inline)) add(unwrap(match[1]));
    const definition = /^ {0,3}\[[^\]]+\]:\s*(<[^>]*>|\S+)/.exec(line);
    if (definition) add(unwrap(definition[1]));
    for (const match of line.matchAll(/\bhref\s*=\s*["']([^"']*)["']/gi)) add(match[1]);
  });
  return found.filter(link => link.target !== '');
}

// The usual repository files, how to install and use each program, generated
// lists, tables that checks read, and notes on where fixtures came from.
export const allowedDocs = new Set([
  '.github/CODE_OF_CONDUCT.md', '.github/CONTRIBUTING.md', '.github/SECURITY.md', '.github/SUPPORT.md',
  '.github/pull_request_template.md',
  'AGENTS.md', 'CLAUDE.md', 'README.md', 'THIRD_PARTY_NOTICES.md',
  'docs/api-reference.md', 'docs/dependency-graph.md', 'docs/evidence.md', 'docs/ownership.md',
  'src/apps/cli/README.md', 'src/apps/cli/src/mcp/README.md',
  'src/apps/console/README.md', 'src/apps/console/THIRD_PARTY_NOTICES.md',
  'src/apps/daemon/README.md', 'src/apps/daemon/install/README.md',
  'src/core/api/fixtures/README.md',
  'src/core/cluster/mesh/src/macos/fixtures/README.md',
  'src/core/cluster/store/README.md',
  'src/core/cluster/store/src/replication/tests/loss_inventory/legacy-vm/README.md',
  'src/sdk/rust/README.md',
]);

// Tracked documents that belong in Linear instead.
export function unexpectedDocs(tracked, allowed = allowedDocs) {
  return tracked.filter(path => /\.(?:md|mdx|mdown|mdwn|mkd|mkdn|mkdown|livemd|markdown|ronn|scd|rst|adoc|asciidoc)$/i.test(path) && !allowed.has(path))
    .map(path => path + ': write documentation in Linear, not in the repository; see AGENTS.md');
}

const scheme = /^[a-z][a-z\d+.-]*:/i;

// Problems with one link, or null. `tracked` is the set of tracked paths and
// `read` returns the text of a tracked Markdown file.
export function linkProblem(file, target, tracked, read) {
  if (scheme.test(target) || target.startsWith('//')) return null;
  const hash = target.indexOf('#');
  const rawPath = hash === -1 ? target : target.slice(0, hash);
  const fragment = hash === -1 ? '' : target.slice(hash + 1);
  let path;
  try {
    path = decodeURI(rawPath.split('?')[0]);
  } catch {
    return 'malformed escape';
  }
  const resolved = path === '' ? file : path.startsWith('/') ? path.slice(1) : posix.normalize(posix.join(posix.dirname(file), path));
  if (resolved.startsWith('..')) return 'leaves the repository';
  const clean = resolved.replace(/\/$/, '') || '.';
  const isFile = tracked.has(clean);
  const isDirectory = !isFile && (clean === '.' || [...tracked].some(entry => entry.startsWith(clean + '/')));
  if (!isFile && !isDirectory) return 'no such tracked file or directory';
  if (fragment === '') return null;
  if (isDirectory) return 'an anchor on a directory';
  if (clean.endsWith('.md')) {
    let wanted;
    try {
      wanted = decodeURIComponent(fragment);
    } catch {
      wanted = fragment;
    }
    return anchors(read(clean)).has(wanted.toLowerCase()) || anchors(read(clean)).has(wanted) ? null : 'no such heading anchor';
  }
  return /^L\d+(?:C\d+)?(?:-L\d+(?:C\d+)?)?$/.test(fragment) ? null : 'unsupported anchor on a non-Markdown file';
}

export function checkLinks(tracked, read) {
  const set = new Set(tracked);
  const problems = [];
  for (const file of tracked.filter(path => path.endsWith('.md'))) {
    for (const { line, target } of links(read(file))) {
      const reason = linkProblem(file, target, set, read);
      if (reason) problems.push(file + ':' + line + ': ' + target + ': ' + reason);
    }
  }
  return problems;
}

export function trackedFiles(root) {
  return execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8', maxBuffer: 1 << 28 }).split('\0').filter(Boolean);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const root = dirname(dirname(dirname(fileURLToPath(import.meta.url))));
  const tracked = trackedFiles(root);
  const cache = new Map();
  const read = path => {
    if (!cache.has(path)) cache.set(path, readFileSync(root + '/' + path, 'utf8'));
    return cache.get(path);
  };
  const problems = [...unexpectedDocs(tracked), ...checkLinks(tracked, read)];
  for (const problem of problems) console.log(problem);
  if (problems.length > 0) process.exit(1);
}
