#!/usr/bin/env node
// Local Git hooks, installed once per clone with `npm run hooks`.
// The staged and CI checks share the same file selection and validation.
import { execFileSync, spawnSync } from 'node:child_process';
import { accessSync, closeSync, constants, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { homedir, tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

// The rules that seventwo-studio/.github's pr-message action applies to every
// commit in a pull request (its policy.mjs). A message must pass both.
export const RULES = [
  /^(?:Merge [^\r\n]+|[a-z]+(?:\([^)\r\n]+\))?!?: [^\r\n]{1,72}|Revert "[^"\r\n]{1,72}")(?:\r?\n|$)/u,
  /^(?:[a-z]+(?:\([^)\r\n]+\))?!?: [^\r\n]{1,72}|Revert "[^"\r\n]{1,72}")(?:\r?\n\r?\n[\s\S]+)?\r?\n?$/u,
];
export const MAX_STAGED_BYTES = 5 * 1024 * 1024;

/** Why a commit message would fail the PR message policy, or undefined when it passes. */
export function commitMessageProblem(message) {
  if (!message.isWellFormed() || Buffer.byteLength(message, 'utf8') > 65536) return 'the message must be well-formed text within 64 KiB.';
  if (RULES.every(rule => rule.test(message))) return undefined;
  const [subject = '', second] = message.split(/\r?\n/u);
  if (/^Merge /u.test(subject)) return 'merge commits need a conventional message too: git merge -m "chore: merge main into <branch>" (or edit the message when you conclude the merge).';
  if (/^(?:fixup|squash|amend)! /u.test(subject)) return 'fixup! and squash! commits are pushed as they are here (no rebasing); write a conventional subject instead.';
  const match = /^([a-z]+(?:\([^)\r\n]+\))?!?: )(.*)$/u.exec(subject);
  if (!match) return 'the subject must read "type: summary" or "type(scope): summary" with a lowercase type, for example "fix: reject expired leases".';
  if (!match[2].trim()) return 'add a summary after the type and colon.';
  const length = [...match[2]].length;
  if (length > 72) return `the summary has ${length} characters; keep it to 72.`;
  if (second !== undefined && second !== '') return 'leave a blank line between the subject and the body.';
  return 'the message does not match the conventional commit rules.';
}

const MAX_BUFFER = 32 * 1024 * 1024;
const gitEnv = { ...process.env, GIT_OPTIONAL_LOCKS: '0' };
const BOUNDARY_CHECKER = 'script/check_boundaries.mjs';
const BOUNDARY_ALLOWLIST = 'script/boundary-allowlist.json';
const RUST_CONFIG = ['rust-toolchain.toml', 'rust-toolchain', 'rustfmt.toml', '.rustfmt.toml'];
const ACTION_CONFIG = ['.github/actionlint.yaml', '.github/actionlint.yml'];
const WORKFLOW = /^\.github\/workflows\/[^/]+\.ya?ml$/u;
const DASHBOARD_FORMAT = /^dashboard\/(?:src\/.*\.(?:[cm]?[jt]sx?|css|scss|json|html|md|ya?ml)|(?:e2e\/)?[^/]+\.js|[^/]+\.json|index\.html)$/u;

function git(root, args, options = {}) {
  return execFileSync('git', args, { cwd: root, env: gitEnv, encoding: 'utf8', maxBuffer: MAX_BUFFER, ...options });
}

function findTool(name) {
  const dirs = [...(process.env.PATH ?? '').split(delimiter), join(homedir(), '.cargo', 'bin')];
  for (const dir of dirs.filter(Boolean)) {
    const path = resolve(dir, name);
    try {
      accessSync(path, constants.X_OK);
      return path;
    } catch (error) {
      if (!['ENOENT', 'ENOTDIR', 'EACCES'].includes(error.code)) throw error;
    }
  }
}

function nulList(output) {
  return output.split('\0').slice(0, -1);
}

function changedFiles(root, diff) {
  const entries = nulList(git(root, ['diff', ...diff, '--raw', '--no-abbrev', '--no-renames', '-z', '--']));
  const files = [];
  for (let i = 0; i < entries.length; i += 2) {
    const [, mode, , id] = entries[i].split(' ');
    files.push({ mode, id, path: entries[i + 1] });
  }
  return files;
}

export function stagedFiles(root) {
  return changedFiles(root, ['--cached']).filter(file => /^(?:100[0-7]{3}|120000)$/u.test(file.mode));
}

function blob(root, id) {
  return git(root, ['cat-file', 'blob', id], { encoding: null });
}

function snapshotFiles(root, head, paths) {
  const args = head ? ['ls-tree', '-r', '-z', head] : ['ls-files', '--stage', '-z'];
  return nulList(git(root, [...args, '--', ...paths])).flatMap(entry => {
    const tab = entry.indexOf('\t');
    const [mode, second, third] = entry.slice(0, tab).split(' ');
    if (!/^100/u.test(mode) || (!head && third !== '0')) return [];
    return [{ id: head ? third : second, path: entry.slice(tab + 1) }];
  });
}

function materialize(root, directory, files) {
  if (!files.length) return;
  const output = git(root, ['cat-file', '--batch'], {
    input: Buffer.from(files.map(file => file.id + '\n').join('')),
    encoding: null,
  });
  let offset = 0;
  for (const file of files) {
    const newline = output.indexOf(10, offset);
    const [id, type, size] = output.toString('ascii', offset, newline).split(' ');
    if (id !== file.id || type !== 'blob' || !/^\d+$/u.test(size)) throw new Error('Cannot read Git blob for ' + file.path);
    offset = newline + 1;
    const destination = join(directory, file.path);
    mkdirSync(dirname(destination), { recursive: true });
    writeFileSync(destination, output.subarray(offset, offset + Number(size)));
    offset += Number(size) + 1;
  }
}

function eolProblems(root, diff, env, merge) {
  const result = spawnSync('git', ['diff', ...diff, '--no-ext-diff', '--check', '--'], {
    cwd: root, env, encoding: 'utf8', maxBuffer: MAX_BUFFER,
  });
  if (result.error) throw result.error;
  if (result.status === 0) return [];
  if (result.status !== 2 && result.status !== 3) throw new Error(result.stderr.trim() || 'git diff --check failed');
  const reports = result.stdout.split('\n').filter(line => /^.+:\d+: /u.test(line));
  const entries = merge ? reports.filter(line => line.endsWith(': leftover conflict marker')) : reports;
  return entries.length ? [(merge ? 'conflict markers' : 'whitespace errors or conflict markers') + ':\n' + entries.join('\n')] : [];
}

function run(command, args, directory, input) {
  const result = spawnSync(command, args, {
    cwd: directory, input, encoding: 'utf8', maxBuffer: MAX_BUFFER, timeout: 15_000,
  });
  if (result.error) throw result.error;
  return result;
}

function dependency(path) {
  const require = createRequire(path);
  try {
    return require.resolve('yaml');
  } catch (error) {
    if (error.code !== 'MODULE_NOT_FOUND') throw error;
  }
}

function formatsFor(file) {
  if (file.path.endsWith('.rs')) return 'rustfmt';
  if (DASHBOARD_FORMAT.test(file.path)) return 'prettier';
}

// Git itself may supply an alternate index, for example during git commit -a.
// Take its lock before checking that the validated index is still current.
function publishIndex(index, original, candidate) {
  const lock = index + '.lock';
  const descriptor = openSync(lock, 'wx');
  let published = false;
  try {
    try {
      if (!readFileSync(index).equals(original)) throw new Error('The Git index changed during validation. Retry the commit.');
      writeFileSync(descriptor, readFileSync(candidate));
    } finally {
      closeSync(descriptor);
    }
    renameSync(lock, index);
    published = true;
  } finally {
    if (!published) rmSync(lock, { force: true });
  }
}

async function changeProblems(root, { diff, head, warn }) {
  const merge = !head && existsSync(resolve(root, git(root, ['rev-parse', '--git-path', 'MERGE_HEAD']).trimEnd()));
  const env = head ? { ...gitEnv, GIT_ATTR_SOURCE: head } : gitEnv;
  // Avoid formatting incoming merge changes. The resulting revision is checked in CI.
  if (merge) return eolProblems(root, diff, env, true);
  const index = !head && resolve(root, git(root, ['rev-parse', '--git-path', 'index']).trimEnd());
  const original = index && existsSync(index) && readFileSync(index);
  const changed = changedFiles(root, diff);
  if (!changed.length) return eolProblems(root, diff, env, false);

  const directory = mkdtempSync(join(tmpdir(), 'canaveral-staged-'));
  try {
    const problems = [];
    const missing = (name, install) => {
      const problem = name + ' is required for these files. ' + install;
      if (head || name === 'Prettier' || name === 'rustfmt') problems.push(problem);
      else warn('pre-commit: skipping ' + name + '. ' + install);
    };

    const files = changed.filter(file => file.mode !== '000000' && file.mode !== '160000');
    const sizes = files.length ? git(root, ['cat-file', '--batch-check=%(objectsize)'], {
      input: files.map(file => file.id + '\n').join(''),
    }).trimEnd().split('\n').map(Number) : [];
    const text = files.filter((file, i) => {
      if (!Number.isFinite(sizes[i])) throw new Error('Cannot read Git object for ' + file.path);
      if (sizes[i] > MAX_STAGED_BYTES) {
        problems.push(file.path + ' is ' + (sizes[i] / 1048576).toFixed(1) + ' MiB; build output, disk images and other large artifacts do not belong in Git.');
        return false;
      }
      return file.mode !== '120000';
    });

    const formatterKinds = new Set(text.map(formatsFor));
    const rustfmt = formatterKinds.has('rustfmt') ? findTool('rustfmt') : undefined;
    const prettierPath = join(root, 'dashboard/node_modules/prettier/bin/prettier.cjs');
    const prettier = formatterKinds.has('prettier') && existsSync(prettierPath) ? prettierPath : undefined;
    if (formatterKinds.has('rustfmt') && !rustfmt) missing('rustfmt', 'Install Rust with the repository toolchain and rustfmt component.');
    if (formatterKinds.has('prettier') && !prettier) missing('Prettier', 'Run npm --prefix dashboard ci.');
    if (rustfmt) materialize(root, directory, snapshotFiles(root, head, RUST_CONFIG));

    const updates = new Map();
    const contents = new Map();
    for (const file of text) {
      const bytes = blob(root, file.id);
      if (bytes.includes(0) && !formatsFor(file) && !/\.(?:json|ya?ml|toml)$/iu.test(file.path)) continue;
      const source = bytes.toString('utf8');
      contents.set(file.path, source);
      const format = formatsFor(file);
      const command = format === 'rustfmt' ? rustfmt : prettier && format === 'prettier' && process.execPath;
      if (!command) continue;
      const args = format === 'rustfmt'
        ? ['--edition', '2021', '--color', 'never', '--config', 'skip_children=true']
        // The dashboard format script currently uses Prettier's defaults.
        : [prettier, '--no-config', '--no-editorconfig', '--stdin-filepath', file.path];
      const result = run(command, args, directory, source);
      if (result.status !== 0) problems.push(file.path + ' could not be formatted with ' + format + ':\n' + result.stderr.trim());
      else if (result.stdout !== source) {
        if (head) problems.push(file.path + ' is not ' + format + '-formatted.');
        else {
          contents.set(file.path, result.stdout);
          updates.set(file.path, result.stdout);
        }
      }
    }

    let candidate;
    let checkEnv = env;
    if (updates.size) {
      candidate = join(directory, 'index');
      writeFileSync(candidate, original);
      checkEnv = { ...env, GIT_INDEX_FILE: candidate };
      const entries = [];
      for (const file of text.filter(file => updates.has(file.path))) {
        const id = git(root, ['hash-object', '-w', '--stdin'], { input: updates.get(file.path) }).trim();
        entries.push(file.mode + ' ' + id + '\t' + file.path + '\0');
      }
      git(root, ['-c', 'core.splitIndex=false', 'update-index', '-z', '--index-info'], { env: checkEnv, input: entries.join('') });
    }

    problems.push(...eolProblems(root, diff, checkEnv, false));
    const scanner = join(root, 'script/check_no_python.mjs');
    const violations = existsSync(scanner) ? (await import(pathToFileURL(scanner).href)).violations : () => [];
    const yaml = text.some(file => /\.ya?ml$/iu.test(file.path)) &&
      dependency(join(root, 'script/core/package.json'));
    const yq = text.some(file => /\.toml$/iu.test(file.path)) && findTool('yq');
    if (!yaml && text.some(file => /\.ya?ml$/iu.test(file.path))) missing('YAML parser', 'Run npm --prefix script/core ci.');
    if (!yq && text.some(file => /\.toml$/iu.test(file.path))) missing('TOML parser', 'Install Mike Farah yq v4.');
    const parseYaml = yaml && createRequire(import.meta.url)(yaml).parseAllDocuments;
    for (const file of text) {
      const source = contents.get(file.path) ?? '';
      for (const reason of violations(file.path, source)) problems.push(file.path + ': ' + reason + ' (see npm run check:no-python)');
      if (/\.json$/iu.test(file.path)) {
        try {
          JSON.parse(source);
        } catch {
          problems.push(file.path + ': invalid JSON.');
        }
      }
      if (parseYaml && /\.ya?ml$/iu.test(file.path) && parseYaml(source).some(doc => doc.errors.length)) {
        problems.push(file.path + ': invalid YAML.');
      }
      if (yq && /\.toml$/iu.test(file.path) && run(yq, ['-p=toml', '.', '-'], directory, source).status !== 0) {
        problems.push(file.path + ': TOML parser rejected the file.');
      }
    }

    const workflows = text.filter(file => WORKFLOW.test(file.path));
    const actionlint = workflows.length && findTool('actionlint');
    if (workflows.length && !actionlint) missing('actionlint', 'Install the actionlint version used by CI.');
    if (actionlint) {
      // actionlint uses project metadata to resolve local actions and reusable workflows.
      mkdirSync(join(directory, '.git'));
      const workflowPaths = new Set(workflows.map(file => file.path));
      const metadata = snapshotFiles(root, head, []).filter(({ path }) =>
        !workflowPaths.has(path) && (WORKFLOW.test(path) || ACTION_CONFIG.includes(path) || /(?:^|\/)action\.ya?ml$/u.test(path)));
      materialize(root, directory, metadata);
      for (const file of workflows) {
        const destination = join(directory, file.path);
        mkdirSync(dirname(destination), { recursive: true });
        writeFileSync(destination, contents.get(file.path) ?? '');
      }
      const result = run(actionlint, ['-shellcheck=', '-pyflakes=', ...workflows.map(file => file.path)], directory);
      if (result.status !== 0) problems.push('actionlint:\n' + (result.stdout + result.stderr).trim());
    }

    const checker = join(root, BOUNDARY_CHECKER);
    if (existsSync(checker) && changed.some(({ path }) => path.startsWith('coordination/src/') || path === BOUNDARY_ALLOWLIST || path === BOUNDARY_CHECKER)) {
      const boundaryFiles = snapshotFiles(root, head, ['coordination/src', BOUNDARY_ALLOWLIST]);
      materialize(root, directory, boundaryFiles.filter(({ path }) => /\.tsx?$/u.test(path) || path === BOUNDARY_ALLOWLIST));
      const { crossings, check } = await import(pathToFileURL(checker).href);
      const chains = new Map();
      const found = crossings(join(directory, 'coordination/src'), chains);
      const { added, stale } = check(found, JSON.parse(readFileSync(join(directory, BOUNDARY_ALLOWLIST), 'utf8')));
      for (const edge of added) problems.push('New boundary crossing: ' + edge + ' (via ' + chains.get(edge).join(' > ') + ')');
      for (const edge of stale) problems.push('Resolved boundary crossing still allowlisted: ' + edge);
    }

    if (!problems.length && candidate) {
      publishIndex(index, original, candidate);
      for (const path of updates.keys()) warn('pre-commit: formatted the Git index for ' + path + '. Working-tree bytes were preserved.');
    }
    return problems;
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

export function preCommitProblems(root, { warn = console.error } = {}) {
  return changeProblems(root, { diff: ['--cached'], warn });
}
export async function main(hook, args, { root = git(process.cwd(), ['rev-parse', '--show-toplevel']).trim(), log = console.error } = {}) {
  if (hook === 'commit-msg') {
    const problem = commitMessageProblem(readFileSync(resolve(root, args[0]), 'utf8'));
    if (problem) log(`commit-msg: ${problem}\nThe PR message policy checks every commit in a pull request against the same rules.`);
    return problem ? 1 : 0;
  }
  if (hook === 'pre-commit') {
    const problems = await preCommitProblems(root, { warn: log });
    for (const problem of problems) log(`pre-commit: ${problem}`);
    if (problems.length) log('pre-commit: fix these and commit again rather than bypassing the hook.');
    return problems.length ? 1 : 0;
  }
  if (hook === 'check-diff' && args.length === 2) {
    const [base, head] = args.map(ref =>
      git(root, ['rev-parse', '--verify', '--end-of-options', ref + '^{tree}']).trim());
    const problems = await changeProblems(root, { diff: [base, head], head, warn: log });
    for (const problem of problems) log('check-diff: ' + problem);
    if (!problems.length) log('check-diff: passed');
    return problems.length ? 1 : 0;
  }
  throw new Error('Usage: node script/githooks.mjs commit-msg <message-file> | pre-commit | check-diff <base> <head>');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv[2], process.argv.slice(3)).then(code => { process.exitCode = code; }, error => { console.error(error.message); process.exitCode = 1; });
}
