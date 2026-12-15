import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { commitMessageProblem } from './githooks.mjs';

const ROOT = fileURLToPath(new URL('../..', import.meta.url));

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
  for (const file of ['tools/ci/githooks.mjs', 'tools/ci/check-no-python.mjs', '.githooks/pre-commit', '.githooks/commit-msg']) {
    mkdirSync(dirname(join(dir, file)), { recursive: true });
    copyFileSync(join(ROOT, file), join(dir, file));
  }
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
  return spawnSync(process.execPath, ['tools/ci/githooks.mjs', 'check-diff', ...args], { cwd: dir, encoding: 'utf8' });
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

test('a Rust source is formatted with the toolchain and edition of its own workspace', t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  // Stands in for rustup's rustfmt, which picks the toolchain from the folder.
  const bin = mkdtempSync(join(tmpdir(), 'canaveral-githooks-bin-'));
  t.after(() => rmSync(bin, { recursive: true, force: true }));
  writeFileSync(join(bin, 'rustfmt'), '#!/bin/sh\ncat >/dev/null\necho "// $2 $(cat rust-toolchain.toml)"\n', { mode: 0o755 });
  const hook = (...args) => spawnSync(process.execPath, ['tools/ci/githooks.mjs', ...args], {
    cwd: dir, encoding: 'utf8', env: { ...process.env, PATH: bin + ':' + process.env.PATH },
  });
  const write = (path, content) => {
    mkdirSync(join(dir, path, '..'), { recursive: true });
    writeFileSync(join(dir, path), content);
  };
  write('Cargo.toml', '[workspace]\nexclude = ["src/apps/console"]\n\n[workspace.package]\nedition = "2021"\n');
  write('rust-toolchain.toml', '# core\n');
  write('crates/core/Cargo.toml', '[package]\nname = "core"\nedition.workspace = true\n');
  write('crates/core/src/lib.rs', 'fn core() {}\n');
  write('src/apps/console/Cargo.toml', '[workspace]\n\n[package]\nname = "console"\nedition = "2024"\n');
  write('src/apps/console/rust-toolchain.toml', '# console\n');
  write('src/apps/console/src/deep/mod.rs', 'fn console() {}\n');
  git('add', '.');
  // The staged workspace counts, not an unstaged edit of it.
  write('src/apps/console/rust-toolchain.toml', '# unstaged\n');

  const local = hook('pre-commit');
  assert.equal(local.status, 0, local.stderr);
  assert.equal(git('show', ':crates/core/src/lib.rs').stdout, '// 2021 # core\n');
  assert.equal(git('show', ':src/apps/console/src/deep/mod.rs').stdout, '// 2024 # console\n');
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'feat: add workspaces').status, 0);
  const ci = hook('check-diff', 'HEAD^', 'HEAD');
  assert.equal(ci.status, 0, ci.stderr);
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

const yamlModules = process.env.CANAVERAL_HOOK_TEST_NODE_MODULES ?? join(ROOT, 'tools/ci/node_modules');
test('YAML syntax and actionlint run on the workflow snapshot', {
  skip: (!existsSync(join(yamlModules, 'yaml')) || spawnSync('actionlint', ['-version']).status !== 0) &&
    'install the tools/ci dependencies and actionlint',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  mkdirSync(join(dir, 'tools/ci'), { recursive: true });
  symlinkSync(yamlModules, join(dir, 'tools/ci/node_modules'), 'dir');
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

const toolPath = name => spawnSync('sh', ['-c', `command -v ${name}`], { encoding: 'utf8' }).stdout.trim();
const workflowTools = existsSync(join(yamlModules, 'yaml')) && toolPath('actionlint') && toolPath('shellcheck');

test('actionlint runs ShellCheck on the shell in workflow steps', {
  skip: !workflowTools && 'install the tools/ci dependencies, actionlint and ShellCheck',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  mkdirSync(join(dir, 'tools/ci'), { recursive: true });
  symlinkSync(yamlModules, join(dir, 'tools/ci/node_modules'), 'dir');
  mkdirSync(join(dir, '.github/workflows'), { recursive: true });
  // An unquoted expansion passes actionlint alone; ShellCheck reports SC2086.
  writeFileSync(join(dir, '.github/workflows/test.yaml'),
    'on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo $HOME\n');
  git('add', '.github');
  const rejected = git('commit', '-q', '-m', 'ci: add workflow');
  assert.notEqual(rejected.status, 0);
  assert.match(rejected.stderr, /actionlint:[\s\S]*SC2086/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'ci: add workflow').status, 0);
  assert.match(checkDiff(dir, 'HEAD^', 'HEAD').stderr, /SC2086/);
});

test('a missing ShellCheck warns locally and fails CI when workflows change', {
  skip: !workflowTools && 'install the tools/ci dependencies and actionlint',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  mkdirSync(join(dir, 'tools/ci'), { recursive: true });
  symlinkSync(yamlModules, join(dir, 'tools/ci/node_modules'), 'dir');
  // git, node and actionlint are on this PATH; ShellCheck is not.
  const bin = mkdtempSync(join(tmpdir(), 'canaveral-githooks-bin-'));
  t.after(() => rmSync(bin, { recursive: true, force: true }));
  for (const name of ['git', 'actionlint']) symlinkSync(toolPath(name), join(bin, name));
  symlinkSync(process.execPath, join(bin, 'node'));
  const options = { cwd: dir, encoding: 'utf8', env: { ...process.env, PATH: bin, HOME: bin } };
  const hook = (...args) => spawnSync(process.execPath, ['tools/ci/githooks.mjs', ...args], options);

  writeFileSync(join(dir, 'notes.md'), 'fine\n');
  git('add', 'notes.md');
  const unrelated = hook('pre-commit');
  assert.equal(unrelated.status, 0, unrelated.stderr);
  assert.doesNotMatch(unrelated.stderr, /ShellCheck/);

  mkdirSync(join(dir, '.github/workflows'), { recursive: true });
  writeFileSync(join(dir, '.github/workflows/test.yaml'),
    'on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n');
  git('add', '.github');
  const local = hook('pre-commit');
  assert.equal(local.status, 0, local.stderr);
  assert.match(local.stderr, /skipping ShellCheck/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'ci: add workflow').status, 0);
  const ci = hook('check-diff', 'HEAD^', 'HEAD');
  assert.equal(ci.status, 1);
  assert.match(ci.stderr, /ShellCheck is required/);
});

test('a commit that fails validation leaves the staged Rust blob unformatted', {
  skip: spawnSync('rustfmt', ['--version']).status !== 0 && 'rustfmt is not installed',
}, t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  writeFileSync(join(dir, 'lib.rs'), 'fn  main( ){}\n');
  writeFileSync(join(dir, 'broken.json'), '{broken}\n');
  git('add', 'lib.rs', 'broken.json');
  const rejected = git('commit', '-q', '-m', 'feat: add rust');
  assert.match(rejected.stderr, /broken\.json: invalid JSON/);
  assert.equal(git('show', ':lib.rs').stdout, 'fn  main( ){}\n');

  git('rm', '--cached', 'broken.json');
  const accepted = git('commit', '-q', '-m', 'feat: add rust');
  assert.equal(accepted.status, 0, accepted.stderr);
  assert.equal(git('show', 'HEAD:lib.rs').stdout, 'fn main() {}\n');
});

test('a missing rustfmt blocks local commits and CI for Rust sources only', t => {
  const { dir, git, cleanup } = repository();
  t.after(cleanup);
  // Only git and node are on this PATH, and the empty home has no ~/.cargo/bin.
  const bin = mkdtempSync(join(tmpdir(), 'canaveral-githooks-bin-'));
  t.after(() => rmSync(bin, { recursive: true, force: true }));
  const gitPath = spawnSync('sh', ['-c', 'command -v git'], { encoding: 'utf8' }).stdout.trim();
  symlinkSync(gitPath, join(bin, 'git'));
  symlinkSync(process.execPath, join(bin, 'node'));
  const options = { cwd: dir, encoding: 'utf8', env: { ...process.env, PATH: bin, HOME: bin } };
  const hook = (...args) => spawnSync(process.execPath, ['tools/ci/githooks.mjs', ...args], options);

  writeFileSync(join(dir, 'example.mjs'), 'const  example={a:1}\n');
  git('add', 'example.mjs');
  const script = hook('pre-commit');
  assert.equal(script.status, 0, script.stderr);

  writeFileSync(join(dir, 'lib.rs'), 'fn main() {}\n');
  git('add', 'lib.rs');
  const local = hook('pre-commit');
  assert.equal(local.status, 1, local.stderr);
  assert.match(local.stderr, /rustfmt is required/);
  assert.equal(git('commit', '-q', '--no-verify', '-m', 'chore: bypass hook').status, 0);
  const ci = hook('check-diff', 'HEAD^', 'HEAD');
  assert.equal(ci.status, 1);
  assert.match(ci.stderr, /rustfmt is required/);
});
