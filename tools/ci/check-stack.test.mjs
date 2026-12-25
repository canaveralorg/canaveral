import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { main, planChecks } from './check-stack.mjs';

function repository(t, files = {}) {
  const cwd = mkdtempSync(join(tmpdir(), 'canaveral-stack-'));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', [
    '-c', 'core.hooksPath=' + join(cwd, 'no-hooks'),
    '-c', 'commit.gpgsign=false', '-c', 'user.name=Test', '-c', 'user.email=test@example.com',
    ...args,
  ], { cwd, encoding: 'utf8' }).trim();
  const write = (path, contents) => {
    const file = join(cwd, path);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, contents);
  };
  const commit = (changes = {}) => {
    for (const [path, contents] of Object.entries(changes)) write(path, contents);
    git('add', '--all');
    git('commit', '-qm', 'test: change stack fixture', '--allow-empty');
    return git('rev-parse', 'HEAD');
  };
  git('init', '-q', '-b', 'main');
  const base = commit({ 'README.md': '# Fixture\n', ...files });
  git('update-ref', 'refs/remotes/origin/main', base);
  return { cwd, git, write, commit, base };
}

function runStack(cwd, args = [], run = () => ({ status: 0 })) {
  const output = [];
  const status = main(args, { cwd, run, log: line => output.push(line) });
  return { status, output: output.join('\n') };
}

test('plans checks once for the full multi-commit stack', t => {
  const { cwd, base, commit } = repository(t, {
    'tools/lab/lab': 'old',
    'tools/lab/lab.test.mjs': '',
    'tools/ci/ci-plan.test.mjs': '',
  });
  commit({ 'tools/lab/lab': 'changed', 'tools/ci/ci-plan.mjs': 'first' });
  const head = commit({ 'tools/lab/lab': 'old', 'tools/ci/ci-plan.mjs': 'second', 'README.md': 'changed' });
  const { checks, paths } = planChecks(cwd, base, head);
  assert.deepEqual(paths, ['README.md', 'tools/ci/ci-plan.mjs', 'tools/lab/lab']);
  assert.deepEqual(checks[0].args, ['tools/ci/githooks.mjs', 'check-diff', base, head]);
  const tests = checks.filter(check => check.args[0] === '--test');
  assert.equal(tests.length, 1);
  assert.deepEqual(tests[0].args.slice(2), ['tools/ci/ci-plan.test.mjs', 'tools/lab/lab.test.mjs']);
  const result = runStack(cwd, ['--plan'], () => assert.fail('plan ran a check'));
  assert.equal(result.status, 0);
  assert.match(result.output, new RegExp('Base ' + base + ' \\(origin/main\\)'));
  assert.match(result.output, new RegExp('HEAD ' + head));
  assert.match(result.output, /Result: plan only, no checks ran/);
  assert.match(result.output, /tools\/ci\/local-suites\.yaml/);
  assert.match(result.output, /core\/lab-linux/);
});

test('rejects dirty and empty stacks and requires an integrated base for verification', t => {
  const { cwd, base, git, write, commit } = repository(t);
  const unexpected = () => assert.fail('refused stack ran a check');
  commit();
  assert.match(runStack(cwd, [], unexpected).output, /failed: The stack has no changes/);
  write('scratch.txt', 'untracked');
  assert.match(runStack(cwd, ['--plan'], unexpected).output, /failed: .*clean checkout/);
  git('add', 'scratch.txt');
  assert.match(runStack(cwd, [], unexpected).output, /failed: .*clean checkout/);
  commit();
  git('switch', '-qc', 'new-base', base);
  const advanced = commit({ 'README.md': 'new base' });
  git('update-ref', 'refs/remotes/origin/main', advanced);
  git('switch', '-q', 'main');
  const rejected = runStack(cwd, [], unexpected);
  assert.equal(rejected.status, 1);
  assert.match(rejected.output, /Base is not an ancestor of HEAD/);
  const preview = runStack(cwd, ['--plan'], unexpected);
  assert.equal(preview.status, 0);
  assert.match(preview.output, new RegExp('Previewing from merge base ' + base));
  git('merge', '-qm', 'chore: integrate main', advanced);
  const integrated = planChecks(cwd, advanced, git('rev-parse', 'HEAD'));
  assert.deepEqual(integrated.paths, ['scratch.txt']);
});

test('reports command failure and refuses stale validation when HEAD changes', t => {
  const { cwd, base, commit, git } = repository(t);
  const head = commit({ 'README.md': 'changed' });
  const steps = [];
  const failing = runStack(cwd, [base], check => {
    steps.push(check.args);
    return { status: 7 };
  });
  assert.equal(failing.status, 1);
  assert.match(failing.output, /failed \(exit 7\)/);
  assert.doesNotMatch(failing.output, /Passed/);
  assert.deepEqual(steps, [['tools/ci/githooks.mjs', 'check-diff', base, head]]);
  const changedBase = runStack(cwd, [], () => {
    git('update-ref', 'refs/remotes/origin/main', head);
    return { status: 0 };
  });
  assert.equal(changedBase.status, 1);
  assert.match(changedBase.output, /Base changed during stack validation/);
  const stale = runStack(cwd, [base], () => {
    commit();
    return { status: 0 };
  });
  assert.equal(stale.status, 1);
  assert.match(stale.output, /HEAD changed during stack validation/);
  const passed = runStack(cwd, [base]);
  assert.equal(passed.status, 0);
  assert.match(passed.output, /Result: all 2 local checks passed/);
});

test('checks crate features, source coverage, dependency graphs and policies', t => {
  const image = 'src/core/compute/images';
  const install = 'src/apps/daemon/install';
  const { cwd, base, commit, git } = repository(t, {
    [image + '/Cargo.toml']: '[package]\nname = "canaveral-image-cache"\n',
    [install + '/Cargo.toml']: '[package]\nname = "canaveral-install"\n',
    'src/apps/console/Cargo.toml': '[package]\nname = "canaveral-console"\n',
  });
  const { checks } = planChecks(cwd, base, commit({
    [image + '/src/lib.rs']: '// image', [install + '/src/lib.rs']: '// installer',
  }));
  for (const name of ['canaveral-image-cache', 'canaveral-install']) {
    for (const cmd of ['clippy', 'test']) {
      assert.ok(checks.some(({ args }) => args[0] === cmd && args.includes(name) && args.includes('--all-features')));
    }
  }
  const covers = (list, tool) => list.filter(check => check.args[0] === 'tools/ci/' + tool + '.mjs').length;
  assert.equal(covers(checks, 'check-coverage'), 1);
  assert.equal(covers(checks, 'dependency-graph'), 1);
  const policyRuns = list => list.filter(check => check.args[0] === 'deny');
  assert.deepEqual(policyRuns(checks), []);
  for (const path of ['deny.toml', 'Cargo.toml', 'Cargo.lock', 'src/apps/console/Cargo.toml', 'src/core/api/openapi.yaml']) {
    const previous = git('rev-parse', 'HEAD');
    const plan = planChecks(cwd, previous, commit({ [path]: '# changed' }));
    const api = path.endsWith('.yaml');
    if (path !== 'deny.toml') assert.equal(covers(plan.checks, 'dependency-graph'), 1, path);
    if (api) assert.equal(covers(plan.checks, 'check-coverage'), 1, path);
    const consolePolicy = api || path.includes('console');
    const policies = consolePolicy ? [] : ['advisories', 'licenses', 'sources', 'bans'];
    assert.deepEqual(policyRuns(plan.checks), [{
      command: 'cargo',
      args: ['deny', '--locked', '--offline', 'check', ...policies],
      directory: consolePolicy ? 'src/apps/console' : '.',
    }], path);
  }
});

test('selects portable crate, CLI, Node, generated and Console checks', t => {
  const vm = 'src/core/compute/backends/vm';
  const console = 'src/apps/console';
  const nodeFile = 'tools/ci/name with spaces ;.test.mjs';
  const manifest = name => '[package]\nname = "' + name + '"\n[dependencies]\n';
  const { cwd, base, commit } = repository(t, {
    [vm + '/Cargo.toml']: manifest('canaveral-vm'),
    [console + '/Cargo.toml']: manifest('canaveral-console'),
    [console + '/tests/routes.rs']: '',
    [console + '/tests/snapshot.rs']: '',
    'src/apps/cli/Cargo.toml': manifest('canaveral-cli'),
    'src/apps/daemon/Cargo.toml': manifest('canaverald'),
    'tools/lab/lab.test.mjs': '',
    'tools/build/linux-guest-builder/verified-mirror.test.mjs': '',
  });
  const head = commit({
    [vm + '/src/lib.rs']: '// change',
    'src/apps/cli/src/main.rs': '// change',
    'src/apps/daemon/src/main.rs': '// change',
    'src/core/compute/new-owner/api/extra.yaml': 'openapi: extra',
    '.github/workflows/validate.yaml': 'name: fixture',
    'tools/build/linux-guest-builder/build-rust.sh': 'echo build',
    'tools/lab/example.sh': 'echo lab',
    [nodeFile]: '',
  });
  const { checks } = planChecks(cwd, base, head);
  const cargo = checks.filter(check => check.command === 'cargo');
  assert.ok(cargo.some(check => check.directory === '.' && check.args.includes('fmt') &&
    check.args.includes('canaveral-vm') && check.args.includes('canaveral-cli')));
  const vmTests = cargo.find(check => check.args[0] === 'test' && check.args.includes('canaveral-vm'));
  assert.deepEqual(vmTests.args.slice(4), ['--features', 'testing', '--lib', '--test', 'contract', '--test', 'apple_driver']);
  assert.equal(cargo.filter(check => check.args[0] === 'test' && check.args.includes('canaveral-cli')).length, 1);
  const daemon = cargo.findIndex(check => check.args[0] === 'test' && check.args.includes('canaverald'));
  assert.ok(daemon > 0);
  for (const binary of ['canaveral-agent-unverified-test', 'canaveral-cli']) {
    assert.ok(cargo.slice(0, daemon).some(check => check.args[0] === 'build' && check.args.includes(binary)));
  }
  assert.ok(cargo.some(check => check.directory === console && check.args.includes('--test=routes')));
  assert.ok(cargo.every(check => !check.args.includes('--test=snapshot')));
  assert.ok(checks.some(check => check.args.includes('tools/build/generate.mjs') && check.args.includes('--check')));
  assert.ok(checks.some(check => check.args.includes('tools/ci/check-coverage.mjs') && check.args.includes('--sources')));
  assert.ok(checks.some(check => check.command === 'actionlint'));
  const js = checks.find(check => check.args[0] === '--test').args;
  assert.ok(js.includes('tools/build/linux-guest-builder/verified-mirror.test.mjs'));
  assert.ok(js.includes('tools/lab/lab.test.mjs'));
  assert.equal(js.filter(arg => arg === nodeFile).length, 1);
  assert.ok(checks.every(check => !['bash', 'sh', 'limactl', 'sudo'].includes(check.command)));
});
