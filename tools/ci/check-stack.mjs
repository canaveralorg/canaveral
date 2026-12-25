import { execFileSync, spawnSync } from 'node:child_process';
import { posix, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { packageRoot } from './ci-discovery.mjs';
import { classify, config, diffPaths, globalPath, matches, rustAreas } from './ci-plan.mjs';

const git = (cwd, ...args) => execFileSync('git', args, {
  cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'pipe'],
});
const pathsFrom = output => output.split('\0').filter(Boolean);
const commitAt = (cwd, ref) => git(cwd, 'rev-parse', '--verify', '--end-of-options', ref + '^{commit}').trim();
const treePaths = (cwd, commit) => new Set(pathsFrom(git(cwd, 'ls-tree', '-r', '--name-only', '-z', commit)));
const consoleDir = 'src/apps/console';
const deferred = [
  'Developer-side compiled inventories, hosted builds and merge-queue checks',
  'Native and cross-platform fixtures, Swift suites, Console rendering and daemon integration',
  'Lease model proofs and downstream Rust test matrices',
  'Live labs, hardware acceptance, signing, release and deployment checks',
];

function assertCheckout(cwd, head) {
  if (commitAt(cwd, 'HEAD') !== head) throw new Error('HEAD changed during stack validation');
  if (git(cwd, 'status', '--porcelain=v1', '-z', '--untracked-files=all', '--ignore-submodules=none')) {
    throw new Error('Stack validation requires a clean checkout');
  }
}

function editedPackages(cwd, start, head, paths, files) {
  const before = treePaths(cwd, start);
  const roots = new Set(paths.flatMap(path =>
    [before, files].map(tree => packageRoot(path, manifest => tree.has(manifest))).filter(Boolean)));
  return [...roots].sort().flatMap(root => {
    const manifest = root + 'Cargo.toml';
    if (root === consoleDir + '/' || !files.has(manifest)) return [];
    const source = git(cwd, 'show', head + ':' + manifest);
    // The workspace manifests declare the Cargo package name in [package].
    const section = source.split(/^[\t ]*\[/m).find(text => /^package\][\t ]*(?:#.*)?\r?\n/.test(text));
    const name = /^\s*name\s*=\s*(?:"([\w-]+)"|'([\w-]+)')\s*(?:#.*)?$/m.exec(section ?? '');
    if (!name) throw new Error('Cannot read the package name in ' + manifest);
    return [name[1] ?? name[2]];
  });
}

// These targets run portable fixtures. The remaining targets require native
// setup or can launch a VM when that setup already exists on the workstation.
const portableTests = new Map([
  ['canaveral-vm', ['--features', 'testing', '--lib', '--test', 'contract', '--test', 'apple_driver']],
  ['canaveral-container', ['--lib', '--test', 'runtime_pins']],
  ['canaveral-network', ['--lib']],
  ['canaverald', ['--', '--skip', 'display_qemu_software_smoke', '--skip', 'ssh_openssh_unprivileged_smoke']],
]);
const featureFlags = new Map([
  ['canaveral-api', ['--features', 'server']],
  ['canaveral-image-cache', ['--all-features']],
  ['canaveral-install', ['--all-features']],
  ['canaveral-vm', ['--features', 'testing']],
]);

// Additional suites are a checklist. The stack runner never executes commands
// from the map, which also includes privileged and platform-specific fixtures.
export function additionalSuites(scope) {
  const jobs = { ...config.jobs, ...config.localJobs };
  return Object.keys(jobs).filter(id => scope.full || scope.areas['coverage-checker'] ||
    jobs[id].some(area => scope.areas[area])).sort();
}

function suiteScope(cwd, paths, rust) {
  if (!rust || paths.some(globalPath)) return classify(paths, new Map());
  try {
    const metadata = execFileSync('cargo', ['metadata', '--locked', '--offline', '--all-features', '--format-version', '1'],
      { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], maxBuffer: 64 * 1024 * 1024 });
    return classify(paths, rustAreas(JSON.parse(metadata), cwd));
  } catch {
    return { full: true, reason: 'offline Cargo graph unavailable' };
  }
}

export function planChecks(cwd, start, head) {
  const diff = diffPaths(cwd, start, head, true);
  if (!diff.length) throw new Error('The stack has no changes relative to its base');
  // The net diff includes conflict resolutions. Include earlier edits even
  // when reverted, but don't count unrelated files brought in by merging main.
  const paths = [...new Set([...diff, ...pathsFrom(git(cwd, 'log', '--format=', '--name-only',
    '--no-renames', '--no-merges', '-z', start + '..' + head, '--'))])].sort();
  const files = treePaths(cwd, head);
  const crates = [...new Set(editedPackages(cwd, start, head, paths, files))];
  const has = predicate => paths.some(predicate);
  const under = prefix => has(path => path.startsWith(prefix));
  const area = name => has(path => config.paths[name].some(entry => matches(path, entry)));
  const changedWorkspace = has(path => /^(?:Cargo\.(?:toml|lock)|rust-toolchain(?:\.toml)?|\.cargo\/.*)$/.test(path));
  const ci = under('tools/ci/') || under('.github/workflows/') || under('.github/actions/') ||
    under('.github/actionlint.') || paths.includes('renovate.json');
  const tools = area('tooling') || area('release') || under('tools/build/') || under('tools/release/') ||
    under('.githooks/') || paths.includes('package.json');
  const lab = area('lab') || under('tools/lab/');
  const guestBuilder = under('tools/build/linux-guest-builder/');
  const apiFragment = has(path => /^src\/core\/.+\/api\/[^/]+\.yaml$/.test(path));
  const generated = area('generated') || apiFragment;
  const rust = changedWorkspace || crates.length > 0;
  const manifest = has(path => /(^|\/)Cargo\.(toml|lock)$/.test(path));
  const rootPolicy = paths.includes('deny.toml') ||
    has(path => !path.startsWith(consoleDir + '/') && /(^|\/)Cargo\.(toml|lock)$/.test(path));
  const checks = [];
  const add = (command, args, directory = '.') => checks.push({ command, args, directory });
  const node = (...args) => add(process.execPath, args);
  const cargo = (...args) => add('cargo', args);
  const testFiles = new Set(paths.filter(path => files.has(path) && /^tools\/(?:ci|build|release|lab)\/.*\.test\.mjs$/.test(path)));
  for (const file of files) {
    if (ci && /^tools\/ci\/[^/]+\.test\.mjs$/.test(file) ||
        tools && (/^tools\/(?:build|release)\/[^/]+\.test\.mjs$/.test(file) ||
          /^tools\/ci\/(?:check-(?:boundaries|no-python)|githooks)\.test\.mjs$/.test(file)) ||
        guestBuilder && /^tools\/build\/linux-guest-builder\/[^/]+\.test\.mjs$/.test(file)) {
      testFiles.add(file);
    }
  }
  if (lab) testFiles.add('tools/lab/lab.test.mjs');
  node('tools/ci/githooks.mjs', 'check-diff', start, head);
  if (ci) {
    node('tools/ci/check-no-python.mjs');
    add('shellcheck', ['--version']);
    add('actionlint', ['-shellcheck=shellcheck']);
  }
  if (ci || has(path => /\.md$/i.test(path))) node('tools/ci/check-links.mjs');
  if (testFiles.size) node('--test', '--test-concurrency=4', ...[...testFiles].sort());
  if (ci) node('tools/ci/check-evidence.mjs');
  if (ci || rust || generated || manifest) {
    node('tools/ci/check-coverage.mjs', '--sources');
    node('tools/ci/dependency-graph.mjs', '--check');
  }
  if (ci || rust) node('tools/ci/check-boundaries.mjs');
  if (rootPolicy) cargo('deny', '--locked', '--offline', 'check', 'advisories', 'licenses', 'sources', 'bans');
  if (generated) node('tools/build/generate.mjs', '--check');
  if (changedWorkspace) cargo('fmt', '--all', '--check');
  else if (crates.length) cargo('fmt', ...crates.flatMap(name => ['-p', name]), '--check');
  if (crates.includes('canaverald')) {
    // The HTTP fixtures launch both binaries from the daemon target directory.
    cargo('build', '-p', 'canaveral-agent', '--features', 'unverified-workspace',
      '--bin', 'canaveral-agent-unverified-test', '--locked');
    cargo('build', '-p', 'canaveral-cli', '--locked');
  }
  for (const name of crates) {
    const features = featureFlags.get(name) ?? [];
    cargo('clippy', '-p', name, ...features, '--all-targets', '--locked', '--', '-D', 'warnings');
    cargo('test', '-p', name, '--locked', ...(portableTests.get(name) ?? features));
  }
  if (rust && !crates.includes('canaveral-cli')) {
    cargo('test', '--locked', '-p', 'canaveral-cli', '--test', 'client_binary');
  }
  if (area('console') || area('sdk') || apiFragment || crates.includes('canaveral-sdk')) {
    const consoleCargo = (...args) => add('cargo', args, consoleDir);
    const tests = [...files].filter(path => /^src\/apps\/console\/tests\/[^/]+\.rs$/.test(path))
      .map(path => posix.basename(path, '.rs')).filter(name => name !== 'snapshot');
    consoleCargo('fmt', '--check');
    consoleCargo('clippy', '--all-targets', '--locked', '--', '-D', 'warnings');
    consoleCargo('test', '--locked', '--lib', '--bins', ...tests.map(name => '--test=' + name));
    consoleCargo('deny', '--locked', '--offline', 'check');
  }
  return { paths, checks, suites: additionalSuites(suiteScope(cwd, paths, rust)) };
}

function execute({ command, args, directory }, cwd) {
  return spawnSync(command, args, {
    cwd: resolve(cwd, directory), stdio: 'inherit',
    env: { ...process.env, CARGO_NET_OFFLINE: 'true' },
  });
}

export function main(args, { cwd = process.cwd(), log = console.log, run = execute } = {}) {
  try {
    const planOnly = args[0] === '--plan';
    const [ref = 'origin/main', ...extra] = planOnly ? args.slice(1) : args;
    if (ref.startsWith('-') || extra.length) throw new Error('Usage: node tools/ci/check-stack.mjs [--plan] [base]');
    cwd = git(cwd, 'rev-parse', '--show-toplevel').trimEnd();
    const base = commitAt(cwd, ref), head = commitAt(cwd, 'HEAD');
    log('Base ' + base + ' (' + ref + ')');
    log('HEAD ' + head);
    assertCheckout(cwd, head);
    const start = git(cwd, 'merge-base', base, head).trim();
    if (start !== base) {
      if (!planOnly) throw new Error('Base is not an ancestor of HEAD. Integrate the base before verifying the stack.');
      log('Previewing from merge base ' + start + '. Integrate the base to verify.');
    }
    const { paths, checks, suites } = planChecks(cwd, start, head);
    log('Stack paths ' + paths.length);
    if (suites.length) log('Additional suites to review in tools/ci/local-suites.yaml\n  ' + suites.join(', '));
    log('Deferred coverage\n' + deferred.map(item => '  ' + item).join('\n'));
    for (const check of checks) {
      assertCheckout(cwd, head);
      const { command, args, directory } = check;
      log('[' + directory + '] ' + [command, ...args].map(arg => JSON.stringify(arg)).join(' '));
      if (planOnly) continue;
      const { status, signal, error } = run(check, cwd);
      if (error) throw error;
      if (status !== 0) throw new Error(command + ' failed (' + (signal ?? 'exit ' + status) + ')');
      log('Passed');
    }
    assertCheckout(cwd, head);
    if (commitAt(cwd, ref) !== base) throw new Error('Base changed during stack validation');
    log(planOnly ? 'Result: plan only, no checks ran' : 'Result: all ' + checks.length + ' local checks passed');
    return 0;
  } catch (error) {
    log('Result: failed: ' + (error.stderr?.trim() || error.message));
    return 1;
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
