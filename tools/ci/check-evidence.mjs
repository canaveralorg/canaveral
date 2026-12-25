#!/usr/bin/env node
// Checks docs/evidence.md against the coverage map: every capability has
// a family, every family has a capability, every cell uses the vocabulary, a
// trial record links its record and revision, and every mandatory proof is met
// by a trial record or the alternative its row names.
//
// Rules (a) to (d) fail every run. An unmet mandatory proof, rule (e), is a
// release blocker: it is reported and passes, except with --release <version>
// for a final version (no -rc.N), which it refuses. Candidates only report,
// because they are what produce trial evidence.
import { execFileSync } from 'node:child_process';
import { appendFileSync, readFileSync } from 'node:fs';
import { posix } from 'node:path';
import { fileURLToPath } from 'node:url';
import { anchors, inlineLinks, stripCode } from './check-links.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
export const evidencePath = 'docs/evidence.md';
export const coveragePath = 'tools/ci/coverage.yaml';
export const platforms = ['linux-x86_64', 'linux-arm64', 'macos-arm64'];
export const trialTerm = 'trial record';
// A record outside the tree is a file in this repository's history, pinned to a
// full commit under either name of the transferred repository, or a Linear
// issue or one of its comments. An issue alone never meets a mandatory proof
// because this check cannot read Linear.
const pinnedUrl = /^https:\/\/github\.com\/(?:canaveralorg|seventwo-studio)\/canaveral\/blob\/([\da-f]{40})\/([^)\s#]+)(?:#([^)\s]+))?$/;
const linearUrl = /^https:\/\/linear\.app\/seventwo\/issue\/CVRL-[1-9]\d*(?:\/[\w-]+)?(?:#comment-[\da-f]{8})?$/;

// The inline link destinations of a text, each matched whole.
const destinations = text => inlineLinks(text).targets;

// The first line that holds HTML, a backtick that is escaped or has no pair, or
// a link of any form but [text](address): a reference, an image, a bare address,
// an escaped bracket, or one split over lines or by code. The page may not use
// those, because this check could read them differently than Markdown does.
const html = /(?<!\]\()<[a-z\/!?]/i;
const otherLink = /\]\(|\]\[|^ {0,3}\[[^\]]+\]:|:\/\/|\bwww\.|\bhref\b|`/i;
const unreadLink = text => text.split('\n').find(line => line.includes('\\`'))
  ?? stripCode(text).split('\n').find(line => html.test(line))
  ?? inlineLinks(text).rest.split('\n').find(line => otherLink.test(line));

// The records a trial record's detail links: `files` are tracked or pinned and
// this check can find them, `linear` are issues it cannot read. A detail with
// a link this check cannot follow has none.
export function recordLinks(detail) {
  const links = unreadLink(detail) === undefined ? destinations(detail) : [];
  return {
    files: links.filter(link => pinnedUrl.test(link) || !/^(?:[a-z][a-z\d+.-]*:|\/\/|#)/i.test(link)),
    linear: links.filter(link => linearUrl.test(link)),
  };
}

// What is wrong with a file pinned at `commit`, or null: the commit must be in
// the history of HEAD, hold the file and, with an anchor, that heading.
export function pinnedProblem({ commit, path, anchor }, cwd = root) {
  const git = (...args) => execFileSync('git', args, { cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'ignore'] });
  try {
    git('merge-base', '--is-ancestor', commit, 'HEAD');
  } catch {
    return 'is pinned at a commit that is not in the history of this checkout';
  }
  let text;
  try {
    if (git('cat-file', '-t', `${commit}:${path}`).trim() !== 'blob') return 'is not a file at that commit';
    text = git('cat-file', 'blob', `${commit}:${path}`);
  } catch {
    return 'does not exist at that commit';
  }
  return anchor && !anchors(text).has(anchor) ? 'has no such heading at that commit' : null;
}

// The rows of the first table under a `## heading`, as arrays of trimmed cells.
export function sectionTable(markdown, heading) {
  const lines = markdown.split('\n');
  const start = lines.findIndex(line => line.trim() === `## ${heading}`);
  if (start < 0) return undefined;
  const rows = [];
  let header;
  for (const line of lines.slice(start + 1)) {
    if (/^## /.test(line)) break;
    if (!line.startsWith('|')) {
      if (header) break;
      continue;
    }
    const cells = splitRow(line);
    if (!header) header = cells;
    else if (!cells.every(cell => /^:?-+:?$/.test(cell))) rows.push(cells);
  }
  return header && { header, rows };
}

// Splits a Markdown table row on pipes outside code spans.
function splitRow(line) {
  const cells = [];
  let cell = '', code = false;
  for (const char of line.trim().replace(/^\||\|$/g, '')) {
    if (char === '`') code = !code;
    if (char === '|' && !code) {
      cells.push(cell.trim());
      cell = '';
    } else cell += char;
  }
  cells.push(cell.trim());
  return cells;
}

const codes = text => [...text.matchAll(/`([^`]+)`/g)].map(match => match[1]);

// D107 and D108 apply only to the named installer platforms.
const installerVMs = new Map([
  ['linux-x86_64', 'linux-x86_64-vm'],
  ['linux-arm64', 'linux-arm64-vm'],
  ['macos-arm64', 'macos-vm'],
]);

function installerEnvironment(fields, platform) {
  const environments = fields.filter(field => field === 'physical' || field.endsWith('-vm'));
  if (environments.length !== 1) return 'requires one installer environment';
  if (environments[0] === 'physical') return;
  if (environments[0] !== installerVMs.get(platform)) return 'does not match the installer VM platform';
  const boot = key => {
    const values = fields.filter(field => field.startsWith(key + '='));
    if (values.length !== 1) return;
    const seconds = values[0].slice(key.length + 1);
    if (/^[1-9]\d{0,9}$/.test(seconds)) return Number(seconds);
  };
  if (!(boot('boot-before') < boot('boot-after'))) return 'requires increasing guest boot times';
}

// A cell is `term` (detail), optionally followed by `; ` and another term.
// Code spans inside a detail are not terms.
export function cellTerms(cell) {
  const terms = [], stray = [];
  let index = 0;
  const skip = () => { while (cell[index] === ' ') index++; };
  while (index < cell.length) {
    skip();
    if (cell[index] !== '`') {
      stray.push(cell.slice(index).trim());
      break;
    }
    const end = cell.indexOf('`', index + 1);
    if (end < 0) {
      stray.push(cell.slice(index));
      break;
    }
    const term = { term: cell.slice(index + 1, end), detail: '' };
    terms.push(term);
    index = end + 1;
    skip();
    if (cell[index] === '(') {
      let depth = 0, close = index;
      for (; close < cell.length; close++) {
        if (cell[close] === '(') depth++;
        else if (cell[close] === ')' && --depth === 0) break;
      }
      if (depth !== 0) {
        stray.push('unbalanced parentheses');
        break;
      }
      term.detail = cell.slice(index + 1, close);
      index = close + 1;
      skip();
    }
    if (index >= cell.length) break;
    if (cell[index] !== ';') {
      stray.push(cell.slice(index).trim());
      break;
    }
    index++;
  }
  return { terms, stray };
}

// The capabilities of the coverage map with the first job of their check.
export function coverageCapabilities(map) {
  const found = [];
  for (const group of map.coverage ?? []) {
    for (const capability of group.capabilities ?? []) found.push({ capability, job: group.checks?.[0]?.job });
  }
  for (const key of ['unhosted', 'uncovered']) {
    for (const entry of map[key] ?? []) found.push({ capability: entry.capability, job: undefined, kind: key });
  }
  return found;
}

// `jobs`, when given, lists the build and suite identifiers: each must have one owning family.
// Unmet mandatory proofs go to `blockers` when it is given, else to the issues.
export function checkEvidence(markdown, map, { exists = () => true, pinned = () => null, jobs, blockers } = {}) {
  const issues = [];
  const vocabulary = sectionTable(markdown, 'Vocabulary');
  const families = sectionTable(markdown, 'Families');
  const matrix = sectionTable(markdown, 'Matrix');
  const unclaimed = sectionTable(markdown, 'Not claimed on purpose');
  const mandatory = sectionTable(markdown, 'Mandatory proof');
  for (const [name, table] of Object.entries({ Vocabulary: vocabulary, Families: families, Matrix: matrix, 'Mandatory proof': mandatory })) {
    if (!table) issues.push(`${evidencePath} has no ${name} table`);
  }
  if (issues.length) return issues;
  const unread = unreadLink(markdown);
  if (unread !== undefined) issues.push(`Write links as [text](address) on one line, without HTML; this check cannot read: ${unread.trim()}`);
  for (const [url, commit, path, anchor] of destinations(markdown).map(link => pinnedUrl.exec(link)).filter(Boolean)) {
    const problem = pinned({ commit, path, anchor });
    if (problem) issues.push(`${url} ${problem}`);
  }

  const terms = new Set(vocabulary.rows.map(([term]) => codes(term)[0]).filter(Boolean));
  if (!terms.has(trialTerm)) issues.push(`The vocabulary has no \`${trialTerm}\` term`);

  // Families: name, prefixes and owned jobs.
  const family = new Map();
  const prefixes = [];
  const owners = new Map();
  for (const [id, , prefixCell = '', jobsCell = ''] of families.rows) {
    const name = codes(id)[0];
    if (!name) {
      issues.push(`A Families row has no family ID: ${id}`);
      continue;
    }
    if (family.has(name)) issues.push(`Family ${name} is listed twice`);
    family.set(name, new Set());
    for (const prefix of codes(prefixCell)) prefixes.push([prefix, name]);
    for (const job of codes(jobsCell)) {
      if (owners.has(job)) issues.push(`Job ${job} is owned by both ${owners.get(job)} and ${name}`);
      owners.set(job, name);
    }
  }
  if (jobs) {
    for (const job of owners.keys()) if (!jobs.includes(job)) issues.push(`Family ${owners.get(job)} owns ${job}, which is not a build or local suite`);
    for (const job of jobs) if (!owners.has(job)) issues.push(`Build or local suite ${job} has no owning family`);
  }
  prefixes.sort((a, b) => b[0].length - a[0].length);
  const listed = new Map();
  for (const [id, capabilityCell = ''] of unclaimed?.rows ?? []) {
    for (const capability of codes(capabilityCell)) listed.set(capability, codes(id)[0]);
  }

  // (a) every capability matches a family; (b) every family has a capability.
  for (const { capability, job } of coverageCapabilities(map)) {
    const owner = prefixes.find(([prefix]) => capability.startsWith(prefix))?.[1]
      ?? (job && owners.get(job)) ?? listed.get(capability);
    if (!owner) issues.push(`Coverage capability ${capability} matches no family in ${evidencePath}`);
    else family.get(owner)?.add(capability);
  }
  for (const [name, capabilities] of family) {
    if (!capabilities.size) issues.push(`Family ${name} matches no coverage capability`);
  }

  // The matrix has one row per family and one column per platform.
  const columns = matrix.header.slice(1);
  if (JSON.stringify(columns) !== JSON.stringify(platforms)) {
    issues.push(`The matrix columns must be ${platforms.join(', ')}`);
  }
  const cells = new Map();
  // Cells whose trial record is a file this check can find.
  const recorded = new Set();
  for (const [id, ...row] of matrix.rows) {
    const name = codes(id)[0];
    if (!family.has(name)) issues.push(`Matrix row ${id} names no family`);
    if (cells.has(name)) issues.push(`Matrix row ${name} is listed twice`);
    cells.set(name, row);
    row.forEach((cell, index) => {
      const where = `${name} on ${columns[index]}`;
      const parsed = cellTerms(cell);
      if (!parsed.terms.length) issues.push(`Matrix cell ${where} has no term`);
      for (const text of parsed.stray) issues.push(`Matrix cell ${where} has text outside a term: ${text}`);
      // (d) only vocabulary terms.
      for (const { term, detail } of parsed.terms) {
        if (!terms.has(term)) issues.push(`Matrix cell ${where} uses \`${term}\`, which is not in the vocabulary`);
        if (term !== trialTerm) continue;
        // (c) a trial record links its record and gives its revision.
        const { files, linear } = recordLinks(detail);
        if (!files.length && !linear.length) issues.push(`Trial record ${where} links no record file`);
        if (files.length) recorded.add(where);
        for (const link of files) {
          if (pinnedUrl.test(link)) continue;
          const file = link.split('#')[0];
          const path = posix.normalize(posix.join(posix.dirname(evidencePath), file));
          if (!exists(path)) issues.push(`Trial record ${where} links ${file}, which is not a tracked file`);
        }
        const fields = codes(detail);
        if (name === 'installer') {
          const issue = installerEnvironment(fields, columns[index]);
          if (issue) issues.push(`Trial record ${where} ${issue}`);
        }
        if (!fields.some(code => /^[\da-f]{7,40}$/.test(code))) {
          issues.push(`Trial record ${where} gives no revision of 7 to 40 hexadecimal digits`);
        }
      }
    });
  }
  for (const name of family.keys()) if (!cells.has(name)) issues.push(`Family ${name} has no matrix row`);

  // (e) every mandatory proof is a trial record on its platform, or the
  // alternative term its row names.
  const unmet = blockers ?? issues;
  for (const [id, platform = '', proof = '', alternative = ''] of mandatory.rows) {
    const name = codes(id)[0] ?? id;
    const column = codes(platform)[0] ?? platform;
    if (!family.has(name)) {
      issues.push(`Mandatory proof names the unknown family ${name}`);
      continue;
    }
    const index = columns.indexOf(column);
    if (index < 0) {
      issues.push(`Mandatory proof for ${name} names the unknown platform ${column}`);
      continue;
    }
    if (!proof.trim()) issues.push(`Mandatory proof for ${name} on ${column} does not say what is required`);
    const accepted = [trialTerm];
    for (const term of codes(alternative)) {
      if (!terms.has(term)) issues.push(`Mandatory proof for ${name} on ${column} accepts \`${term}\`, which is not in the vocabulary`);
      else if (term === 'not claimed' || term === 'fixture only') issues.push(`Mandatory proof for ${name} on ${column} may not accept \`${term}\``);
      else accepted.push(term);
    }
    const cell = cells.get(name)?.[index] ?? '';
    const met = cellTerms(cell).terms.map(({ term }) => term).filter(term => accepted.includes(term));
    if (met.length && met.every(term => term === trialTerm) && !recorded.has(`${name} on ${column}`)) {
      unmet.push(`Mandatory proof for ${name} on ${column} has only a Linear record, which no check can read: also link the trial's result file`);
    } else if (!met.length) {
      unmet.push(`Mandatory proof for ${name} on ${column} has no ${accepted.map(term => `\`${term}\``).join(' or ')}`);
    }
  }
  return issues;
}

const VERSION = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-rc\.[1-9]\d*)?$/;

// Whether release blockers fail a run: only for a final version.
export function blockersFail(release) {
  if (release === undefined) return false;
  const match = VERSION.exec(release);
  if (!match) throw new Error(`--release ${release} is not X.Y.Z or X.Y.Z-rc.N`);
  return match[4] === undefined;
}

export function blockerReport(blockers, release) {
  if (!blockers.length) return `No release blockers: every mandatory proof in ${evidencePath} is met.\n`;
  const what = release === undefined ? '' : blockersFail(release) ? ` refuse final release ${release}` : ` are reported for candidate ${release}`;
  return `## Release blockers\n\nThese mandatory proofs in ${evidencePath} are not met${what ? ' and' + what : ''}. A final release is refused until each has its proof.\n\n${blockers.map(line => `- ${line}`).join('\n')}\n`;
}

// One run: the issues, the release blockers and whether the run fails.
export function evaluate(markdown, map, options = {}, release) {
  const blockers = [];
  const issues = checkEvidence(markdown, map, { ...options, blockers });
  return { issues, blockers, fails: issues.length > 0 || (blockersFail(release) && blockers.length > 0) };
}

function main(parse) {
  const args = process.argv.slice(2);
  if (args.length && (args.length !== 2 || args[0] !== '--release')) {
    console.error('Usage: node tools/ci/check-evidence.mjs [--release <version>]');
    process.exit(2);
  }
  const release = args[1];
  let fails;
  try {
    fails = blockersFail(release);
  } catch (error) {
    console.error(error.message);
    process.exit(2);
  }
  const tracked = new Set(execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean));
  const read = path => readFileSync(root + path, 'utf8');
  const core = parse(read('.github/workflows/core.yaml'));
  const local = parse(read('tools/ci/local-suites.yaml'));
  const jobs = [...new Set([...Object.keys(local), ...Object.keys(core.jobs).map(id => 'core/' + id)])];
  const { issues, blockers } = evaluate(read(evidencePath), parse(read(coveragePath)), { exists: path => tracked.has(path), pinned: pinnedProblem, jobs }, release);
  for (const issue of issues) console.error(issue);
  const report = blockerReport(blockers, release);
  process.stdout.write(report);
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
  if (issues.length || (fails && blockers.length)) process.exit(1);
  console.log(`${evidencePath} matches ${coveragePath}`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  // The release notes reuse the Markdown readers without the CI dependencies.
  const { parse } = await import('yaml');
  main(parse);
}
