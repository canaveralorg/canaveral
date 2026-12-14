import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { commitMessageProblem } from './githooks.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

test('commit messages follow the PR message policy', () => {
  for (const message of ['fix: valid', 'feat(api)!: change behavior\n\nExplain the change.\n', 'fix: valid\r\n\r\nBody\r\n', 'Revert "old change"', `fix: ${'🚀'.repeat(72)}`, 'chore: merge main into feat/x\n']) {
    assert.equal(commitMessageProblem(message), undefined, message);
  }
  const cases = {
    "Merge branch 'main' into feat/x\n": /merge commits/,
    'fixup! fix: valid\n': /fixup/,
    'Fix: capitalised type\n': /lowercase type/,
    'fix:missing space\n': /lowercase type/,
    'fix: \n': /add a summary/,
    [`fix: ${'x'.repeat(73)}\n`]: /73 characters/,
    'fix: valid\nbody without separator\n': /blank line/,
  };
  for (const [message, reason] of Object.entries(cases)) assert.match(commitMessageProblem(message) ?? '', reason, message);
});

function repository() {
  const dir = mkdtempSync(join(tmpdir(), 'canaveral-githooks-'));
  mkdirSync(join(dir, 'script'));
  mkdirSync(join(dir, '.githooks'));
  for (const file of ['script/githooks.mjs', 'script/check_no_python.mjs', '.githooks/pre-commit', '.githooks/commit-msg']) copyFileSync(join(ROOT, file), join(dir, file));
  for (const hook of ['pre-commit', 'commit-msg']) chmodSync(join(dir, '.githooks', hook), 0o755);
  const git = (...args) => spawnSync('git', ['-c', 'core.hooksPath=.githooks', '-c', 'user.name=Test', '-c', 'user.email=test@example.com', '-c', 'commit.gpgsign=false', ...args], { cwd: dir, encoding: 'utf8' });
  git('init', '-q', '-b', 'main');
  git('add', '.');
  assert.equal(git('commit', '-q', '-m', 'chore: start').status, 0);
  return { dir, git, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
}

test('the installed hooks reject what the PR checks would reject', t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  const commit = (file, content, message = 'feat: add a file') => {
    writeFileSync(join(dir, file), content);
    git('add', file);
    const result = git('commit', '-q', '-m', message);
    if (result.status !== 0) git('reset', '-q', 'HEAD', '--', file);
    return result;
  };

  let result = commit('notes.md', 'fine\n', 'Add notes');
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /commit-msg: the subject must read/);
  assert.equal(commit('notes.md', 'fine\n').status, 0);

  result = commit('trailing.md', 'trailing space \n');
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /whitespace errors/);

  result = commit('tool.py', 'print(1)\n');
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /forbidden source extension/);

  result = commit('disk.img', Buffer.alloc(5 * 1024 * 1024 + 1, 1));
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /5\.0 MiB/);

  // Merging main into a branch: the default message fails the policy, a conventional one passes.
  git('switch', '-q', '-c', 'feat/x');
  assert.equal(commit('branch.md', 'branch\n').status, 0);
  git('switch', '-q', 'main');
  assert.equal(commit('main.md', 'main\n').status, 0);
  git('switch', '-q', 'feat/x');
  result = git('merge', '--no-ff', '--no-edit', 'main');
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /merge commits need a conventional message/);
  git('merge', '--abort');
  assert.equal(git('merge', '--no-ff', '-m', 'chore: merge main into feat/x', 'main').status, 0);

  // A conflicted merge is checked for leftover markers only, not for the other side's whitespace.
  writeFileSync(join(dir, 'shared.md'), 'base\n');
  git('add', 'shared.md');
  assert.equal(git('commit', '-q', '-m', 'docs: add shared').status, 0);
  git('switch', '-q', 'main');
  writeFileSync(join(dir, 'shared.md'), 'from main \n');
  git('add', 'shared.md');
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'docs: change shared on main').status, 0);
  git('switch', '-q', 'feat/x');
  writeFileSync(join(dir, 'shared.md'), 'from branch\n');
  git('add', 'shared.md');
  assert.equal(git('commit', '-q', '-m', 'docs: change shared on the branch').status, 0);
  assert.notEqual(git('merge', '-m', 'chore: merge main into feat/x', 'main').status, 0);
  git('add', 'shared.md');
  result = git('commit', '-q', '--no-edit');
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /pre-commit: conflict markers/);
  writeFileSync(join(dir, 'shared.md'), 'from main \nfrom branch\n');
  git('add', 'shared.md');
  result = git('commit', '-q', '--no-edit');
  assert.equal(result.status, 0, result.stderr);
});

function checkDiff(dir, ...args) {
  return spawnSync(process.execPath, ['script/githooks.mjs', 'check-diff', ...args], { cwd: dir, encoding: 'utf8' });
}

test('the installed hook formats the staged Rust blob and preserves unstaged edits', {
  skip: spawnSync('rustfmt', ['--version']).status !== 0 && 'rustfmt is not installed',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  const path = join(dir, 'lib.rs');
  writeFileSync(path, 'fn  main( ){}\n');
  git('add', 'lib.rs');
  const working = 'fn  main( ){}\n// An unstaged edit\n';
  writeFileSync(path, working);
  const result = git('commit', '-q', '-m', 'feat: add rust');
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stderr, /formatted the Git index/);
  assert.equal(git('show', 'HEAD:lib.rs').stdout, 'fn main() {}\n');
  assert.equal(readFileSync(path, 'utf8'), working);
  assert.equal(checkDiff(dir, 'HEAD^', 'HEAD').status, 0);

  git('add', 'lib.rs');
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'feat: commit unformatted rust').status, 0);
  const invalid = checkDiff(dir, 'HEAD^', 'HEAD');
  assert.equal(invalid.status, 1);
  assert.match(invalid.stderr, /lib\.rs is not rustfmt-formatted/);
  assert.equal(git('status', '--porcelain').stdout, '');
});

test('config syntax uses staged and commit blobs and a rename checks its destination', t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  const filename = 'config with spaces.json';
  const path = join(dir, filename);
  writeFileSync(path, '{"valid":true}\n');
  git('add', '--', filename);
  writeFileSync(path, '{invalid}\n');
  const good = git('commit', '-q', '-m', 'feat: add config');
  assert.equal(good.status, 0, good.stderr);
  assert.equal(checkDiff(dir, 'HEAD^', 'HEAD').status, 0);

  writeFileSync(join(dir, 'draft'), '{broken}\n');
  git('add', 'draft');
  assert.equal(git('commit', '-q', '-m', 'chore: add draft').status, 0);
  assert.equal(git('mv', 'draft', 'draft.json').status, 0);
  const rejected = git('commit', '-q', '-m', 'feat: rename config');
  assert.match(rejected.stderr, /draft\.json: invalid JSON/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'feat: rename config').status, 0);
  writeFileSync(join(dir, 'draft.json'), '{}\n');
  git('add', 'draft.json');
  const state = git('status', '--porcelain').stdout;
  const result = checkDiff(dir, 'HEAD^', 'HEAD');
  assert.equal(result.status, 1);
  assert.match(result.stderr, /draft\.json: invalid JSON/);
  assert.equal(git('status', '--porcelain').stdout, state);
  assert.equal(git('show', ':draft.json').stdout, '{}\n');
  assert.equal(checkDiff(dir, 'HEAD', 'HEAD^').status, 0);
  assert.equal(checkDiff(dir, '--missing', 'HEAD').status, 1);
});

test('CI reports whitespace errors and conflict markers in the proposed commits', t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  writeFileSync(join(dir, 'notes'), 'trailing space \n<<<<<<< HEAD\n');
  git('add', 'notes');
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'chore: add notes').status, 0);
  const result = checkDiff(dir, 'HEAD^', 'HEAD');
  assert.equal(result.status, 1);
  assert.match(result.stderr, /trailing whitespace/);
  assert.match(result.stderr, /leftover conflict marker/);
});

test('TOML parse failures block local and CI checks', {
  skip: spawnSync('yq', ['--version']).status !== 0 && 'Mike Farah yq is not installed',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  writeFileSync(join(dir, 'settings.toml'), 'items = [\n');
  git('add', 'settings.toml');
  assert.match(git('commit', '-q', '-m', 'chore: add settings').stderr, /TOML parser rejected/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'chore: add settings').status, 0);
  assert.match(checkDiff(dir, 'HEAD^', 'HEAD').stderr, /TOML parser rejected/);
});

const yamlModules = process.env.CANAVERAL_HOOK_TEST_NODE_MODULES ?? join(ROOT, 'script/core/node_modules');
test('YAML syntax and actionlint run on the workflow snapshot', {
  skip: (!existsSync(join(yamlModules, 'yaml')) || spawnSync('actionlint', ['-version']).status !== 0) &&
    'install the script/core dependencies and actionlint',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  mkdirSync(join(dir, 'script/core'));
  symlinkSync(yamlModules, join(dir, 'script/core/node_modules'), 'dir');
  mkdirSync(join(dir, '.github/workflows'), { recursive: true });
  const path = join(dir, '.github/workflows/test.yaml');
  writeFileSync(path, 'jobs: [\n');
  git('add', '.github');
  assert.match(git('commit', '-q', '-m', 'ci: add workflow').stderr, /invalid YAML/);

  writeFileSync(path, 'on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n');
  git('add', '.github');
  writeFileSync(path, 'invalid: workflow\n');
  const result = git('commit', '-q', '-m', 'ci: add workflow');
  assert.equal(result.status, 0, result.stderr);
  assert.equal(checkDiff(dir, 'HEAD^', 'HEAD').status, 0);

  git('add', '.github');
  assert.match(git('commit', '-q', '-m', 'ci: break workflow').stderr, /actionlint:/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'ci: break workflow').status, 0);
  assert.match(checkDiff(dir, 'HEAD^', 'HEAD').stderr, /actionlint:/);
});

const prettierModules = process.env.CANAVERAL_HOOK_TEST_NODE_MODULES ?? join(ROOT, 'dashboard/node_modules');
test('dashboard Prettier formats before validation and publishes only passing changes', {
  skip: !existsSync(join(prettierModules, 'prettier/bin/prettier.cjs')) && 'install the dashboard dependencies',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  mkdirSync(join(dir, 'dashboard/src'), { recursive: true });
  symlinkSync(prettierModules, join(dir, 'dashboard/node_modules'), 'dir');
  const file = 'dashboard/src/example.ts';
  writeFileSync(join(dir, file), 'const  example={a:1}\n');
  writeFileSync(join(dir, 'broken.json'), '{broken}\n');
  git('add', file, 'broken.json');
  const rejected = git('commit', '-q', '-m', 'chore: add dashboard example');
  assert.match(rejected.stderr, /broken\.json: invalid JSON/);
  assert.equal(git('show', ':' + file).stdout, 'const  example={a:1}\n');

  git('rm', '--cached', 'broken.json');
  const accepted = git('commit', '-q', '-m', 'chore: add dashboard example');
  assert.equal(accepted.status, 0, accepted.stderr);
  assert.equal(git('show', 'HEAD:' + file).stdout, 'const example = { a: 1 };\n');
  assert.equal(readFileSync(join(dir, file), 'utf8'), 'const  example={a:1}\n');
  assert.equal(checkDiff(dir, 'HEAD^', 'HEAD').status, 0);
});

test('a missing formatter blocks local commits and CI for applicable paths', t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  mkdirSync(join(dir, 'dashboard/src'), { recursive: true });
  writeFileSync(join(dir, 'dashboard/src/example.ts'), 'export const example = 1;\n');
  git('add', 'dashboard');
  const local = git('commit', '-q', '-m', 'chore: add dashboard example');
  assert.equal(local.status, 1, local.stderr);
  assert.match(local.stderr, /Prettier is required/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'chore: bypass hook').status, 0);
  const ci = checkDiff(dir, 'HEAD^', 'HEAD');
  assert.equal(ci.status, 1);
  assert.match(ci.stderr, /Prettier is required/);
});

test('component lint follows the checked snapshot instead of unstaged imports', t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  copyFileSync(join(ROOT, 'script/check_boundaries.mjs'), join(dir, 'script/check_boundaries.mjs'));
  writeFileSync(join(dir, 'script/boundary-allowlist.json'), '[]\n');
  mkdirSync(join(dir, 'coordination/src/host'), { recursive: true });
  mkdirSync(join(dir, 'coordination/src/control'), { recursive: true });
  writeFileSync(join(dir, 'coordination/src/control/service.ts'), 'export const value = 42;\n');
  const path = join(dir, 'coordination/src/host/service.ts');
  writeFileSync(path, 'export const value = 0;\n');
  git('add', 'coordination', 'script');
  writeFileSync(path, 'import { value } from "../control/service.js";\n');
  const good = git('commit', '-q', '-m', 'feat: add component services');
  assert.equal(good.status, 0, good.stderr);
  assert.equal(checkDiff(dir, 'HEAD^', 'HEAD').status, 0);
  git('add', 'coordination');
  assert.match(git('commit', '-q', '-m', 'feat: cross a component boundary').stderr, /New boundary crossing/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'feat: cross a component boundary').status, 0);
  writeFileSync(path, 'export const value = 0;\n');
  assert.match(checkDiff(dir, 'HEAD^', 'HEAD').stderr, /New boundary crossing/);
});
