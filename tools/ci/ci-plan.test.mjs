import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { changedCoverageJobs, changedLockPackages, changedMembers, packageKey, workflowJobs } from './ci-inputs.mjs';
import { jobCommands } from './check-coverage.mjs';
import { activeEvent, classify, commandScopeIssues, condition, config, declaredInputJobs, diffPaths, lexShell, lockAreas, pathDependencies, pullRequestPlan, planJobs, planReady, processCalls, rustAreas } from './ci-plan.mjs';

const cwd = '/repo';
const packageAt = (name, source = null) => ({ id: name, name, version: '1', source, manifest_path: `/repo/crates/${name}/Cargo.toml` });

test('Cargo selection follows transitive, target-specific and development dependencies', () => {
  const packages = ['daemon', 'transport', 'test-helper', 'unrelated'].map(name => packageAt(name));
  const graph = {
    packages,
    workspace_members: packages.map(pkg => pkg.id),
    resolve: { nodes: [
      { id: 'daemon', dependencies: ['transport'] },
      { id: 'transport', dependencies: ['test-helper'] },
      { id: 'test-helper', dependencies: [] },
      { id: 'unrelated', dependencies: [] },
    ] },
  };
  const select = { core: { packages: ['daemon'] } };
  const depends = () => rustAreas(graph, cwd, select);
  assert.deepEqual([...depends().get('crates/test-helper/')], ['core']);
  assert.deepEqual([...depends().get('crates/unrelated/')], []);
  graph.resolve.nodes[2].dependencies.push('unrelated');
  assert.deepEqual([...depends().get('crates/unrelated/')], ['core']);
});

const cargo = new Map([
  ['src/core/domain/', new Set(['foundation', 'installer'])],
  ['src/core/compute/backends/mobile/native/', new Set(['mobile-native'])],
]);
for (const [label, paths, enabled, full, inputs] of [
  ['docs', ['docs/testing.md', 'src/core/domain/README.md'], [], false],
  ['new nested API fragment', ['src/core/domain/api/added.yaml'], ['foundation', 'installer', 'generated', 'sdk'], false],
  ['test-read docs', ['src/core/cluster/mesh/guide.md'], ['lab'], false, new Map([['src/core/cluster/mesh/guide.md', ['tools/lab/lab.test.mjs']]])],
  ['core dependency', ['src/core/domain/src/lib.rs'], ['foundation', 'installer'], false],
  ['native helper', ['src/core/compute/backends/mobile/native/src/lib.rs'], ['mobile-native'], false],
  ['release tooling', ['tools/release/package.mjs'], ['release'], false],
  ['Renovate configuration selects the tooling checks only', ['renovate.json'], ['tooling'], false],
  ['guest agent build and trial', ['tools/build/linux-agent/build.sh', 'tools/build/linux-agent/build-static.sh', 'tools/build/linux-guest-builder/build-rust.sh', 'tools/lab/image-trial/guest.sh'], ['linux-agent', 'tooling'], false],
  ['Console source, lockfile and toolchain', ['src/apps/console/src/main.rs', 'src/apps/console/Cargo.lock', 'src/apps/console/rust-toolchain.toml'], ['console'], false],
  ['unknown program', ['apps/who-knows/src/main.rs'], [], true],
  ['unknown input', ['new-input'], [], true],
  ['unknown crate', ['crates/who-knows/src/lib.rs'], [], true],
  ['toolchain', ['rust-toolchain.toml'], [], true],
  ['planner changes run the full suite', ['tools/ci/ci-plan.mjs'], [], true],
  ['planner helper changes run the full suite', ['tools/ci/ci-inputs.mjs'], [], true],
  ['gate source changes run the full suite', ['tools/ci/ci-gate.mjs'], [], true],
  ['gate tests run the full suite', ['tools/ci/ci-gate.test.mjs'], [], true],
  ['shared parser dependencies run the full suite', ['tools/ci/package-lock.json'], [], true],
  ['unknown core tools run the full suite', ['tools/ci/check-coverage-extra.mjs'], [], true],
  ['validate workflow', ['.github/workflows/validate.yaml'], [], true],
  ['main verification workflow is CI policy', ['.github/workflows/main.yaml'], [], true],
  ['core workflow changes run the full suite', ['.github/workflows/core.yaml'], [], true],
  ['cache action changes run the full suite', ['.github/actions/cargo-cache/action.yaml'], [], true],
  ['area map changes run the full suite', ['tools/ci/ci-areas.json'], [], true],
  ['input discovery changes run the full suite', ['tools/ci/ci-discovery.mjs'], [], true],
  ['new core scripts run the full suite', ['tools/ci/another.mjs'], [], true],
  ['code owners run the full suite', ['.github/CODEOWNERS'], [], true],
  ['coverage checker changes run the full suite', ['tools/ci/check-coverage.mjs'], [], true],
  ['member manifests select the workspace graph jobs', ['src/core/domain/Cargo.toml'], ['foundation', 'installer', 'tooling'], false],
  ['full event or failed comparison', null, [], true],
]) test(label, () => {
  const result = classify(paths, cargo, inputs);
  assert.equal(result.full, full);
  const selected = Object.keys(result.areas).filter(area => result.areas[area]);
  assert.deepEqual(selected.sort(), (full ? Object.keys(result.areas) : enabled).sort());
});

test('checker helpers and tests select inventory jobs and no product-only jobs', () => {
  const validate = { jobs: {
    validate: { steps: [{ run: 'node --test tools/ci/check-coverage.test.mjs' },
      { run: "node tools/ci/check-coverage.mjs\necho checked" }] },
    'workflow-lint': {},
  } };
  const core = { jobs: {
    foundation: { steps: [{ run: 'node ./tools/ci/check-coverage.mjs --job core/foundation' }] },
    'storage-local': { steps: [{ run: 'echo node tools/ci/check-coverage.mjs' }] },
    'vm-firecracker': { steps: [{ run: 'bash tools/ci/build-firecracker-fixture.sh' }] },
  } };
  for (const file of ['check-coverage.test.mjs', 'vm.coverage.mjs', 'linux-mesh.coverage.mjs']) {
    const scope = classify(['tools/ci/' + file], cargo);
    assert.equal(scope.full, false, file);
    const plan = planJobs(scope, validate, core);
    assert.deepEqual(plan.jobs, ['validate', 'core/foundation'], file);
    assert.deepEqual(plan.core, { foundation: true, 'storage-local': false, 'vm-firecracker': false }, file);
    assert.equal(plan.validate['workflow-lint'], true, file);
  }
  const combined = planJobs(classify(['tools/ci/vm.coverage.mjs', 'tools/ci/build-firecracker-fixture.sh'], cargo), validate, core);
  assert.equal(combined.core['vm-firecracker'], true);
});

test('lease models and lab harness select their own core jobs when present', () => {
  const validate = { jobs: { validate: {} } };
  const core = { jobs: {
    'lease-proofs': {}, 'lease-loss-composition': {}, 'lease-joint-composition': {}, 'lease-joint-signing': {}, 'lease-projection': {}, 'lease-mutations': {},
    'lease-witnesses': {}, 'lab-linux': {}, 'lab-macos': {}, foundation: {},
  } };
  for (const [path, enabled] of [
    ['src/core/cluster/models/lease/proof.cfg', ['lease-proofs', 'lease-loss-composition', 'lease-joint-composition', 'lease-joint-signing', 'lease-projection', 'lease-mutations', 'lease-witnesses']],
    ['tools/lab/apple', ['lab-linux', 'lab-macos']],
    ['tools/lab/README.md', ['lab-linux', 'lab-macos']],
  ]) {
    const scope = classify([path], cargo);
    assert.equal(scope.full, false, path);
    const plan = planJobs(scope, validate, core);
    assert.deepEqual(Object.keys(plan.core).filter(id => plan.core[id]), enabled, path);
  }
});

test('the soak script is scoped to its own workflow', () => {
  const validate = { jobs: { validate: {} } };
  const core = { jobs: { foundation: {} } };
  const scope = classify(['tools/ci/repeat-tests.sh'], cargo);
  assert.equal(scope.full, false);
  assert.equal(scope.areas.soak, true);
  assert.deepEqual(planJobs(scope, validate, core).core, { foundation: false });
});

test('platform-specific harnesses select their consuming jobs and enter their input proofs', () => {
  const validate = { jobs: {} };
  const core = { jobs: Object.fromEntries(Object.keys(config.jobs).filter(id => id.startsWith('core/'))
    .map(id => [id.slice(5), {}])) };
  const selected = paths => Object.entries(planJobs(classify(paths, new Map()), validate, core).core)
    .filter(([, run]) => run).map(([id]) => id).sort();
  for (const [path, jobs] of [
    ['tools/lab/mesh/test-linux.sh', ['linux-mesh-wire']],
    ['tools/lab/mesh/linux-links.sh', ['linux-mesh-wire']],
    ['tools/lab/mesh/test-macos.sh', ['macos-mesh-wire']],
    ['tools/ci/build-firecracker-fixture.sh', ['vm-firecracker']],
    ['tools/ci/run-firecracker-fixture.sh', ['vm-firecracker']],
    ['tools/ci/container-fixture.sh', ['container-native', 'host-executor-native']],
    ['src/core/compute/backends/container/runtime-pins.json', ['container-native', 'host-executor-native']],
    ['tools/build/macos-image/build-guest-app.sh', ['apple-helper', 'swift-package', 'tools']],
    ['tools/build/linux-guest-builder/install.mjs', ['tools']],
  ]) {
    assert.deepEqual(selected([path]), jobs, path);
    const inputs = declaredInputJobs(validate, core, new Map(), new Map());
    assert.deepEqual(inputs(path).filter(id => id.startsWith('core/')).sort(), jobs.map(id => 'core/' + id), path);
  }
});

test('the core wrapper uses the pull request plan on ready and draft runs', () => {
  assert.equal(condition('core'), `(${activeEvent}) && (github.event_name != 'pull_request' || fromJSON(needs.detect.outputs.plan).validate['core'] == true)`);
});

test('draft and ready plans use the complete tested diff', t => {
  const repo = mkdtempSync(join(tmpdir(), 'canaveral-plan-test-'));
  t.after(() => rmSync(repo, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', ['-c', 'user.name=CI', '-c', 'user.email=ci@example.test',
    '-c', 'commit.gpgsign=false', ...args], { cwd: repo, encoding: 'utf8' }).trim();
  git('init', '-q');
  const writeTree = (path, value) => {
    mkdirSync(dirname(join(repo, path)), { recursive: true });
    writeFileSync(join(repo, path), value);
    git('add', '--', path);
    return git('write-tree');
  };
  writeTree('.github/workflows/validate.yaml', 'jobs: {}');
  writeTree('docs/events.md', '# Events');
  writeTree('tools/ci/ci-plan.test.mjs', "const cases = ['docs/testing.md', 'README.md'];");
  writeTree('tools/ci/check-boundaries.test.mjs', "readFileSync(new URL('../../docs/ownership.md', import.meta.url));");
  writeTree('docs/ownership.md', '# Ownership');
  writeTree('tools/ci/ci-areas.json', '["src/core/storage/README.md"]');
  writeTree('src/core/storage/README.md', '# Storage');
  writeTree('crates/canaverald/Cargo.toml', '[package]');
  writeTree('crates/canaverald/src/lib.rs', 'const GUIDE: &str = include_str!("../usage.md");');
  writeTree('crates/canaverald/usage.md', '# Usage');
  const base = git('commit-tree', writeTree('tools/lab/document.mjs', "export const document = 'docs/events.md';"), '-m', 'base');
  const docs = writeTree('docs/testing.md', '# Testing');
  const docsHead = git('commit-tree', docs, '-p', base, '-m', 'docs');
  const tools = writeTree('tools/build/linux-guest-builder/config', 'builder input');
  const first = git('commit-tree', tools, '-p', docsHead, '-m', 'first push');
  const next = git('commit-tree', writeTree('tools/lab/provision.sh', 'lab input'), '-p', first, '-m', 'second push');
  const validate = { jobs: { validate: {}, 'workflow-lint': {}, core: {} } };
  const core = { jobs: Object.fromEntries(['foundation', 'lab-linux', 'tools'].map(id => [id, { if: condition('core/' + id) }])) };
  const packages = [...new Set(Object.values(config.cargo).flatMap(selector => selector.packages ?? []))]
    .map(name => ({ ...packageAt(name), manifest_path: join(repo, 'crates', name, 'Cargo.toml'), targets: [] }));
  const newGraph = { directory: repo, metadata: { packages, workspace_members: packages.map(pkg => pkg.id),
    resolve: { nodes: packages.map(pkg => ({ id: pkg.id, dependencies: [] })) } } };
  const ready = (tree, head) => {
    git('update-ref', 'HEAD', tree);
    const repository = { full_name: 'owner/repo' };
    const event = { action: 'synchronize', pull_request: { base: { repo: repository }, head: { sha: head, repo: repository } } };
    return planReady(repo, event, validate, core, { sha: tree, newGraph });
  };
  const merge = (head, tree = git('rev-parse', head + '^{tree}')) => git('commit-tree', tree, '-p', base, '-p', head, '-m', 'test merge');
  const running = plan => Object.keys(plan.core).filter(id => plan.core[id]).sort();
  {
    const plan = ready(merge(docsHead), docsHead);
    assert.equal(plan.full, false, plan.reason);
    assert.deepEqual(running(plan), []);
    assert.deepEqual(plan.validate, { validate: true, 'workflow-lint': true, core: false });
  }
  const current = merge(next);
  const impact = ready(current, next);
  assert.deepEqual(running(impact), ['lab-linux', 'tools']);
  for (const draft of [true, false]) {
    const plan = pullRequestPlan(impact, current, draft);
    assert.deepEqual(plan.smoke, [], 'no crate changed');
  }
  const unknownHead = git('commit-tree', writeTree('unknown.input', 'unknown'), '-p', next, '-m', 'unknown');
  {
    const plan = ready(merge(unknownHead), unknownHead);
    assert.equal(plan.full, true);
    assert.deepEqual(running(plan), ['foundation', 'lab-linux', 'tools']);
  }
  git('read-tree', base);
  const readDoc = git('commit-tree', writeTree('docs/events.md', '# Updated events'), '-p', base, '-m', 'consumer input');
  {
    const plan = ready(merge(readDoc), readDoc);
    assert.equal(plan.full, false, plan.reason);
    assert.deepEqual(running(plan), ['lab-linux']);
  }
  git('read-tree', base);
  const guide = git('commit-tree', writeTree('src/core/storage/README.md', '# Updated storage'), '-p', base, '-m', 'guide');
  assert.deepEqual(running(ready(merge(guide), guide)), []);
  git('read-tree', base);
  const ownership = git('commit-tree', writeTree('docs/ownership.md', '# Updated owners'), '-p', base, '-m', 'owners');
  assert.deepEqual(running(ready(merge(ownership), ownership)), ['tools']);
  git('read-tree', base);
  const embedded = git('commit-tree', writeTree('crates/canaverald/usage.md', '# Updated usage'), '-p', base, '-m', 'embedded');
  const embeddedPlan = ready(merge(embedded), embedded);
  assert.equal(embeddedPlan.full, false, embeddedPlan.reason);
  assert.deepEqual(Object.keys(embeddedPlan.areas).filter(area => embeddedPlan.areas[area]), ['foundation']);
});

test('invalid ref input cannot become a Git option', () => {
  assert.throws(() => diffPaths(cwd, '--output=other', 'a'.repeat(40)), /commit IDs/);
});

test('an unscoped job in a merging core branch always runs', () => {
  const validate = { jobs: { detect: {}, validate: {}, core: {}, 'ci-required': {} } };
  const core = { jobs: { foundation: {}, follower: {} } };
  const plan = planJobs(classify(['docs/testing.md'], cargo), validate, core);
  assert.deepEqual(plan.core, { foundation: false, follower: true });
  assert.equal(plan.validate.core, true);
  assert.equal(plan.validate.validate, true);
});

test('Cargo.lock updates reach Rust roots and leave other job families alone', () => {
  const entry = (name, version) => `[[package]]\nname = "${name}"\nversion = "${version}"\n`;
  const changed = changedLockPackages(entry('old', '1') + entry('dep', '1'), entry('dep', '2') + entry('added', '1'));
  assert.deepEqual([...changed].sort(), [packageKey('added', '1'), packageKey('dep', '1'), packageKey('dep', '2'), packageKey('old', '1')]);
  const graph = (name) => ({
    packages: ['canaveral-mobile-native', 'canaverald', name].map(name => packageAt(name)),
    workspace_members: ['canaveral-mobile-native', 'canaverald'],
    resolve: { nodes: [
      { id: 'canaveral-mobile-native', dependencies: [name] },
      { id: 'canaverald', dependencies: [name] },
      { id: name, dependencies: [] },
    ] },
  });
  assert.deepEqual([...lockAreas(new Set([packageKey('old', '1')]), graph('added'), graph('old'))].sort(), ['foundation', 'mobile-native']);
});

test('membership-only edits are distinct from Cargo profile edits', () => {
  const before = '[workspace]\nmembers = ["crates/one"]\n[profile.dev]\ndebug = true\n';
  const after = before.replace('"crates/one"', '"crates/one", "crates/two"');
  assert.deepEqual([...changedMembers(before, after)], ['crates/two']);
  assert.equal(changedMembers(before, after.replace('true', 'false')), null);
});

test('coverage data selects jobs from changed capability rows', () => {
  const row = (capability, job, name) => ({ capabilities: [capability], checks: [{ job, tests: [name] }] });
  const a = row('feature:a', 'core/foundation', 'first'), b = row('feature:b', 'validate', 'same');
  const data = rows => JSON.stringify({ coverage: rows });
  const shared = { job: 'core/probe', tests: ['shared'] };
  a.checks.push(shared);
  const updated = row('feature:a', 'core/vm', 'new');
  updated.checks.push(shared);
  assert.deepEqual([...changedCoverageJobs(data([a, b]), data([b, updated]))], ['core/foundation', 'core/vm']);
});

test('a workflow reading a changed input maps to its caller jobs', () => {
  const validate = { jobs: { caller: { uses: './.github/workflows/shard.yaml' }, validate: {} } };
  const core = { jobs: { foundation: {}, future: {} } };
  assert.deepEqual(workflowJobs('.github/workflows/shard.yaml', validate, core), ['caller']);
  assert.deepEqual(workflowJobs('.github/workflows/core.yaml', validate, core), ['core/foundation', 'core/future']);
});

test('a job running a workspace-wide or globbed command must have an area that covers what it reads', () => {
  const scopes = {
    paths: { mesh: [], foundation: [], mobile: [], tooling: ['tools/ci/githooks.mjs'], docs: ['docs/'] },
    cargo: {
      mesh: { packages: ['canaveral-mesh'] },
      foundation: { packages: ['canaveral-domain'] },
      mobile: { packages: ['canaveral-mobile-native'], prefixes: ['canaveral-mobile'] },
    },
    workspaceGraph: ['foundation'],
    jobs: { mesh: ['mesh'], foundation: ['foundation'], mobile: ['mobile'], tools: ['tooling'] },
  };
  const check = (commands, options = {}) => commandScopeIssues(commands, { scopes, ...options });
  // No area reads every crate, so a scoped job cannot run over the workspace.
  assert.deepEqual(check({ mesh: ['rustup show\ncargo fmt --all --check'] }),
    ['Job mesh runs workspace-wide `cargo fmt` but no area covers every workspace member it reads']);
  assert.deepEqual(check({ validate: ['cargo fmt --all --check'] }, { always: ['validate'] }), []);
  assert.equal(check({ mesh: ['cargo test --workspace --exclude canaveral-store --locked'] }).length, 1);
  assert.equal(check({ mesh: ['CARGO_TERM_COLOR=always cargo build --locked'] }).length, 1, 'no package list reads the workspace');
  // A package glob is read by its prefix.
  assert.deepEqual(check({ mobile: ["cargo test -p 'canaveral-mobile*' --locked"] }), []);
  assert.equal(check({ mesh: ["cargo test -p 'canaveral-mobile*' --locked"] }).length, 1);
  assert.deepEqual(check({ mesh: ['cargo test -p canaveral-mesh && cargo test -p canaveral-store'] }),
    ['Job mesh runs `cargo test` on canaveral-store outside its areas']);
  assert.deepEqual(check({ mesh: ['cargo deny --locked check'] }),
    ['Job mesh runs cargo deny over the workspace graph but has no area in workspaceGraph']);
  assert.deepEqual(check({ foundation: ['cargo deny --locked check advisories licenses'] }), []);
  assert.deepEqual(check({ mesh: ['cargo metadata --locked --format-version 1'] }),
    ['Job mesh runs cargo metadata over the workspace graph but has no area in workspaceGraph']);
  assert.deepEqual(check({ foundation: ['cargo metadata --locked --format-version 1'] }), []);
  // Globbed test runners, including root npm scripts, read every file they
  // match. Files are classified with the repository's area map; an
  // unclassified file selects the full suite and needs no area.
  const tracked = ['tools/ci/githooks.test.mjs', 'script/unclassified.test.mjs', 'script/nested/x.test.mjs'];
  const scripts = { 'test:tools': 'node --test tools/ci/githooks*.test.mjs' };
  assert.deepEqual(check({ tools: ['npm run test:tools'] }, { tracked, scripts }), []);
  assert.deepEqual(check({ mesh: ['npm run test:tools'] }, { tracked, scripts }),
    ['Job mesh runs tools/ci/githooks.test.mjs through tools/ci/githooks*.test.mjs but no area of the job contains it (through package.json)']);
  assert.deepEqual(check({ mesh: ['npm --prefix tools/example run test:tools'] }, { tracked, scripts }), []);
});

test('Cargo in a workspace that the root one excludes needs an area that lists its directory', () => {
  const tracked = ['Cargo.lock', 'apps/desktop/Cargo.lock', 'apps/desktop/Cargo.toml', 'apps/tool/Cargo.toml'];
  const scopes = {
    paths: { desktop: ['apps/desktop/'], tool: ['apps/tool/'], mesh: [] },
    cargo: { mesh: { packages: ['canaveral-mesh'] } },
    jobs: { desktop: ['desktop'], tool: ['tool'], mesh: ['mesh'] },
  };
  const check = commands => commandScopeIssues(commands, { scopes, tracked });
  const outside = id => [`Job ${id} runs \`cargo test\` in the separate workspace apps/desktop/ but no area of the job lists it`];
  // Cargo reads the whole workspace there, so no package list is needed.
  assert.deepEqual(check({ desktop: ['cd apps/desktop\ncargo test --locked\ncargo fmt --all --check'] }), []);
  assert.deepEqual(check({ desktop: ['cargo test --manifest-path apps/desktop/Cargo.toml --locked'] }), []);
  assert.deepEqual(check({ mesh: ['cd apps/desktop/src\ncargo test --locked'] }), outside('mesh'));
  // A package named like a covered one is still another workspace's package.
  assert.deepEqual(check({ mesh: ['cargo test --manifest-path=apps/desktop/Cargo.toml -p canaveral-mesh'] }), outside('mesh'));
  // Without a lockfile of its own, a directory belongs to the root workspace.
  assert.equal(check({ tool: ['cd apps/tool\ncargo test --locked'] }).length, 1);
});

test('a separate workspace needs areas that cover the path dependencies its manifest names', () => {
  const tracked = ['Cargo.lock', 'apps/desktop/Cargo.lock', 'apps/desktop/Cargo.toml', 'src/sdk/rust/Cargo.toml', 'src/core/domain/Cargo.toml'];
  const manifest = [
    '[package]', 'name = "desktop"', '', '[[bin]]', 'path = "src/main.rs"', '',
    '[dependencies]', 'canaveral-sdk = { path = "../../src/sdk/rust", features = ["testing"] }', 'serde = "1"',
    '# skipped = { path = "../../nowhere" }', '',
    '[target.\'cfg(unix)\'.dependencies]', 'domain = { package = "canaveral-domain", path = "../../src/core/domain" }', '',
    '[dev-dependencies.local]', 'path = "crates/local"',
  ].join('\n');
  const scopes = {
    paths: { desktop: ['apps/desktop/'], sdk: ['src/sdk/rust/'], foundation: [] },
    cargo: { sdk: { packages: ['canaveral-sdk'] }, foundation: { packages: ['canaveral-domain'] } },
    jobs: { full: ['desktop', 'sdk', 'foundation'], sdk: ['desktop', 'sdk'], alone: ['desktop'] },
  };
  const check = commands => commandScopeIssues(commands, { scopes, tracked, read: path => path === 'apps/desktop/Cargo.toml' ? manifest : '' });
  const missing = (id, directory, name) => `Job ${id} runs \`cargo test\` in the separate workspace apps/desktop/, which reads the path dependency ${directory}/ (${name}) outside its areas`;
  // A path dependency counts when an area lists its directory or selects its package.
  assert.deepEqual(check({ full: ['cd apps/desktop\ncargo test --locked'] }), []);
  // A renamed dependency is matched by its package name; a path inside the workspace needs nothing more.
  assert.deepEqual(check({ sdk: ['cargo test --manifest-path apps/desktop/Cargo.toml'] }), [missing('sdk', 'src/core/domain', 'canaveral-domain')]);
  assert.deepEqual(check({ alone: ['cd apps/desktop\ncargo test'] }), [
    missing('alone', 'src/sdk/rust', 'canaveral-sdk'), missing('alone', 'src/core/domain', 'canaveral-domain'),
  ]);
});

test('pathDependencies reads dependency and patch tables only', () => {
  const text = [
    '[workspace.dependencies]', 'a = { version = "1", path = "../a" }',
    '[patch.crates-io]', 'b = { path = "../b" }',
    '[lib]', 'path = "src/lib.rs"',
    '[build-dependencies]', 'c = { path = "../c", package = "real-c" } # trailing comment',
    '[features]', 'default = []',
  ].join('\n');
  assert.deepEqual(pathDependencies(text), [
    { name: 'a', path: '../a' }, { name: 'b', path: '../b' }, { name: 'real-c', path: '../c' },
  ]);
});

test('the scope check follows the scripts a job runs into the Cargo commands they start', () => {
  const scopes = {
    paths: { mesh: [], guard: [], tooling: [] },
    cargo: { mesh: { packages: ['canaveral-mesh'] }, guard: { packages: ['canaveral-domain'] } },
    jobs: { legacy: ['tooling'], guarded: ['tooling', 'guard'], mesh: ['mesh'] },
  };
  const sources = {
    'fixtures/verify.mjs': "import { spawnSync } from 'node:child_process';\nspawnSync('cargo',['test','-p','canaveral-domain','--test','contract_lint'],{});",
    'fixtures/dynamic.mjs': "spawn('cargo', command(args), { stdio: 'inherit' });",
    'fixtures/shell-string.mjs': "execSync('cargo test -p canaveral-domain --locked');",
    'fixtures/template.mjs': 'execSync(`cargo test -p ${name}`);',
    'fixtures/asserts.test.mjs': "assert.equal(program, 'cargo');",
    'script/mesh.sh': '#!/bin/sh\n# cargo test -p canaveral-store is only a comment\nartifacts=$(cargo test -p canaveral-mesh --no-run)\nbash script/inner.sh\n',
    'script/inner.sh': 'cargo build -p canaveral-domain\n',
    'pkg/package.json': JSON.stringify({ scripts: { build: 'node ../fixtures/verify.mjs', test: 'node ../fixtures/verify.mjs --quick' } }),
    'tools/ci/check-coverage.mjs': "invoke('cargo', [...command.split(' ')]);",
  };
  const tracked = Object.keys(sources);
  const check = (commands, options = {}) => commandScopeIssues(commands, { scopes, tracked, read: path => sources[path], ...options });
  const outside = via => `Job legacy runs \`cargo test\` on canaveral-domain outside its areas (through ${via})`;
  // The reported case: a Node script that tests one crate from a job without that crate's area.
  assert.deepEqual(check({ legacy: ['node fixtures/verify.mjs'] }), [outside('fixtures/verify.mjs')]);
  assert.deepEqual(check({ guarded: ['node fixtures/verify.mjs'] }), []);
  assert.deepEqual(check({ legacy: ['node fixtures/verify.mjs'] }, { read: undefined }), [], 'without sources nothing is followed');
  assert.deepEqual(check({ legacy: ['node fixtures/shell-string.mjs'] }), [outside('fixtures/shell-string.mjs')]);
  for (const file of ['fixtures/dynamic.mjs', 'fixtures/template.mjs']) {
    assert.deepEqual(check({ legacy: ['node ' + file] }), [`Job legacy starts Cargo with arguments the scope check cannot read (through ${file})`]);
  }
  // Only a call with Cargo as its program counts, not a test asserting the name.
  assert.deepEqual(check({ legacy: ['node --test fixtures/*.test.mjs'] }), []);
  // Shell scripts are read line by line, including command substitutions and the scripts they run.
  assert.deepEqual(check({ mesh: ['bash script/mesh.sh'] }),
    ['Job mesh runs `cargo build` on canaveral-domain outside its areas (through script/inner.sh)']);
  assert.deepEqual(check({ mesh: ['./script/inner.sh'] }),
    ['Job mesh runs `cargo build` on canaveral-domain outside its areas (through script/inner.sh)']);
  // Scripts resolve against the step's working directory, and package scripts expand there.
  assert.deepEqual(check({ legacy: ['cd pkg\nnode ../fixtures/verify.mjs'] }), [outside('fixtures/verify.mjs')]);
  for (const run of ['npm --prefix pkg run build', 'npm run build --prefix pkg', 'cd pkg\nnpm run build', 'cd pkg\nnpm test -- --x']) {
    assert.deepEqual(check({ legacy: [run] }), [outside('fixtures/verify.mjs')], run);
  }
  // A directory the check cannot resolve fails closed.
  assert.deepEqual(check({ legacy: ['cd "$(dirname "$0")"\nnode ../fixtures/verify.mjs'] }),
    ['Job legacy runs ../fixtures/verify.mjs from a working directory the scope check cannot resolve']);
  assert.deepEqual(check({ legacy: ['cd "$(dirname "$0")"\nnode ../fixtures/verify.mjs'] }, { always: ['legacy'] }), []);
  // Nested shell code keeps the unresolved directory instead of restarting at the root.
  for (const run of ['cd "$(dirname "$0")"\nbash -c "node fixtures/verify.mjs"', 'cd "$(dirname "$0")"\nbash <<EOF\nnode fixtures/verify.mjs\nEOF']) {
    assert.deepEqual(check({ legacy: [run] }),
      ['Job legacy runs fixtures/verify.mjs from a working directory the scope check cannot resolve'], run);
  }
  // The coverage checker's Cargo commands are proven to be steps of the same job instead.
  assert.deepEqual(check({ mesh: ['node tools/ci/check-coverage.mjs --job mesh'] }), []);
});

test('the scope check reports what it cannot read unless a checked declaration covers it', () => {
  const scopes = {
    paths: { guard: [], tooling: [], mesh: [] },
    cargo: { mesh: { packages: ['canaveral-mesh'] }, guard: { packages: ['canaveral-domain'] } },
    jobs: { legacy: ['tooling'], guarded: ['tooling', 'guard'] },
  };
  const sources = {
    'fixtures/guard.mjs': "import { spawnSync } from 'node:child_process';\nspawnSync('cargo', ['test', '-p', 'canaveral-domain']);",
    'fixtures/indirect.mjs': "import { spawnSync } from 'node:child_process';\nconst tool = 'cargo';\nspawnSync(tool, args);",
    'fixtures/passed.mjs': "import { spawnSync } from 'node:child_process';\nexport const run = (execute = spawnSync) => execute(program, args);",
    'fixtures/namespace.mjs': "import * as cp from 'node:child_process';\ncp.execFileSync(process.execPath, ['fixtures/guard.mjs']);",
    'fixtures/required.cjs': "const { execFile: run } = require('child_process');\nrun('bash', ['-c', 'cargo check -p canaveral-domain']);",
    'fixtures/promisified.mjs': "import { execFile } from 'node:child_process';\nimport { promisify } from 'node:util';\nconst exec = promisify(execFile);\nawait exec(name, []);",
    'fixtures/beside.mjs': "import { spawnSync } from 'node:child_process';\nimport { fileURLToPath } from 'node:url';\nspawnSync(process.execPath, [fileURLToPath(new URL('./guard.mjs', import.meta.url)), input]);\nspawnSync('/usr/bin/codesign', options);",
    'fixtures/both.mjs': "import { spawnSync } from 'node:child_process';\nspawnSync(tool, []);\nspawnSync('cargo', ['test', '-p', 'canaveral-mesh']);",
  };
  const tracked = Object.keys(sources);
  const check = (commands, options = {}) => commandScopeIssues(commands, { scopes, tracked, read: path => sources[path], ...options });
  const outside = via => `Job legacy runs \`cargo test\` on canaveral-domain outside its areas (through ${via})`;
  // The reported cases: an opaque target, and a program held in a variable.
  assert.deepEqual(check({ legacy: ['script=fixtures/guard.mjs\nnode "$script"'] }),
    ['Job legacy runs "$script", which the scope check cannot resolve to a tracked file']);
  assert.deepEqual(check({ legacy: ['node fixtures/indirect.mjs'] }),
    ['Job legacy starts a program the scope check cannot read (through fixtures/indirect.mjs)']);
  assert.deepEqual(check({ legacy: ['node fixtures/passed.mjs'] }),
    ['Job legacy uses spawnSync other than in a direct call, which the scope check cannot read (through fixtures/passed.mjs)']);
  assert.deepEqual(check({ legacy: ['node generated/guard.mjs'] }), ['Job legacy runs generated/guard.mjs, which is not a tracked file']);
  assert.deepEqual(check({ legacy: ['$RUNNER sh -c true'] }), ['Job legacy runs $RUNNER, a program the scope check cannot read']);
  assert.deepEqual(check({ legacy: ['eval "$command"'] }), ['Job legacy runs eval, a program the scope check cannot read']);
  assert.deepEqual(check({ legacy: ['cargo test -p "$crate"'] }), ['Job legacy starts Cargo with arguments the scope check cannot read']);
  // Literal forms are read: namespaces, require, absolute and file-relative paths.
  assert.deepEqual(check({ legacy: ['node fixtures/namespace.mjs'] }), [outside('fixtures/guard.mjs')]);
  assert.deepEqual(check({ legacy: ['node fixtures/required.cjs'] }),
    ['Job legacy runs `cargo check` on canaveral-domain outside its areas (through fixtures/required.cjs)']);
  assert.deepEqual(check({ legacy: ['node fixtures/promisified.mjs'] }),
    ['Job legacy starts a program the scope check cannot read (through fixtures/promisified.mjs)']);
  assert.deepEqual(check({ legacy: ['cd fixtures\nnode beside.mjs'] }), [outside('fixtures/guard.mjs')]);
  assert.deepEqual(check({ guarded: ['node fixtures/guard.mjs', 'node -e "require(\'child_process\').execSync(\'true\')"'] }),
    ['Job guarded uses a form of loading child_process, which the scope check cannot read']);
  // A declaration covers the file's unread forms, never its literal ones.
  const declare = (areas, reason = 'Starts a tool chosen at run time.') => ({ ...scopes, opaqueScripts: { 'fixtures/both.mjs': { areas, reason } } });
  assert.deepEqual(check({ guarded: ['node fixtures/both.mjs'] }, { scopes: declare(['tooling']) }),
    ['Job guarded runs `cargo test` on canaveral-mesh outside its areas (through fixtures/both.mjs)']);
  assert.deepEqual(check({ legacy: ['node fixtures/both.mjs'] }, { scopes: declare(['guard']) }), [
    'Job legacy runs fixtures/both.mjs, declared to reach guard, outside its areas',
    'Job legacy runs `cargo test` on canaveral-mesh outside its areas (through fixtures/both.mjs)',
  ]);
  const mesh = { ...scopes, jobs: { mesh: ['mesh'] } };
  assert.deepEqual(check({ mesh: ['node fixtures/both.mjs'] }, { scopes: { ...declare(['mesh']), jobs: mesh.jobs } }), []);
  assert.deepEqual(check({ mesh: ['node fixtures/both.mjs'] }, { scopes: mesh }),
    ['Job mesh starts a program the scope check cannot read (through fixtures/both.mjs)']);
  // Declarations are validated: a tracked file, known areas, a reason, and a use.
  const invalid = { ...scopes, jobs: mesh.jobs, opaqueScripts: {
    'fixtures/both.mjs': { areas: ['mesh'], reason: 'Starts a tool chosen at run time.' },
    'fixtures/missing.mjs': { areas: ['unknown'], reason: ' ' },
    'fixtures/guard.mjs': { areas: ['mesh'], reason: 'Nothing here is opaque.' },
  } };
  assert.deepEqual(check({ mesh: ['node fixtures/both.mjs', 'node fixtures/guard.mjs'] }, { scopes: invalid }).sort(), [
    'Declared opaque script fixtures/guard.mjs covers nothing the scope check cannot read',
    'Declared opaque script fixtures/missing.mjs covers nothing the scope check cannot read',
    'Declared opaque script fixtures/missing.mjs is not a tracked file',
    'Declared opaque script fixtures/missing.mjs must reach a nonempty list of known areas',
    'Declared opaque script fixtures/missing.mjs needs a reason',
    'Job mesh runs `cargo test` on canaveral-domain outside its areas (through fixtures/guard.mjs)',
  ]);
});

test('a step\'s working directory reaches the npm scripts and shell scripts it runs', () => {
  const scopes = { paths: { guard: [], tooling: [] }, cargo: { guard: { packages: ['canaveral-domain'] } }, jobs: { legacy: ['tooling'] } };
  const sources = {
    'pkg/package.json': JSON.stringify({ scripts: { prebuild: 'bash ../script/outer.sh', build: 'tsc', test: 'node ../fixtures/guard.mjs' } }),
    'fixtures/guard.mjs': "import { spawnSync } from 'node:child_process';\nspawnSync('cargo', ['test', '-p', 'canaveral-domain']);",
    'script/outer.sh': 'node ../fixtures/guard.mjs\ncd ..\nbash script/inner.sh\n',
    'script/inner.sh': 'cargo build -p canaveral-domain\n',
    'package.json': JSON.stringify({ scripts: { prepare: 'node fixtures/guard.mjs' } }),
  };
  const tracked = Object.keys(sources);
  const commands = (run, directory = 'pkg') => jobCommands({ jobs: { legacy: { steps: [{ 'working-directory': directory, run }] } } }, { jobs: {} }, {});
  const check = run => commandScopeIssues(commands(run), { scopes, tracked, read: path => sources[path], scripts: JSON.parse(sources['package.json']).scripts });
  const guard = via => `Job legacy runs \`cargo test\` on canaveral-domain outside its areas (through ${via})`;
  const inner = 'Job legacy runs `cargo build` on canaveral-domain outside its areas (through script/inner.sh)';
  // npm runs the package in the step's directory, with its pre and post scripts.
  assert.deepEqual(check('npm test'), [guard('fixtures/guard.mjs')]);
  assert.deepEqual(check('npm run build'), [guard('fixtures/guard.mjs'), inner]);
  // A followed shell script keeps the caller's directory and honours its own cd.
  assert.deepEqual(check('bash ../script/outer.sh'), [guard('fixtures/guard.mjs'), inner]);
  // The same script from another directory is read again there.
  assert.deepEqual(commandScopeIssues({ legacy: ['bash script/outer.sh', 'cd pkg\nbash ../script/outer.sh'] }, { scopes, tracked, read: path => sources[path] }), [
    'Job legacy runs ../fixtures/guard.mjs, outside the repository (through script/outer.sh)',
    'Job legacy runs script/inner.sh, outside the repository (through script/outer.sh)',
    guard('fixtures/guard.mjs'),
    inner,
  ]);
  // Installing runs lifecycle scripts unless they are disabled.
  assert.deepEqual(check('npm --prefix .. ci'), [guard('fixtures/guard.mjs')]);
  assert.deepEqual(check('npm --prefix .. ci --ignore-scripts'), []);
});

test('the shell lexer separates commands from quoting, patterns and here-documents', () => {
  const commands = text => {
    const found = [];
    const walk = tokens => {
      let words = [];
      for (const token of [...tokens, { type: 'op', value: ';' }]) {
        if (token.type === 'word') { words.push(token.value); token.subs.forEach(walk); }
        else if (token.type === 'op') { if (words.length) found.push(words.join(' ')); words = []; }
        else if (token.type === 'heredoc') words.push('<<' + token.doc.delimiter);
        else token.subs?.forEach(walk);
      }
    };
    walk(lexShell(text));
    return found;
  };
  assert.deepEqual(commands('a "b; c" \'d|e\' && f $(g "h)") 2>&1 >/dev/null | i'), ['a b; c d|e', 'g h)', 'f ', 'i']);
  assert.deepEqual(commands('[[ $x =~ ^(a|b)$ ]] || cargo test -p "$(echo x)"'), ['[[', 'echo x', 'cargo test -p ']);
  assert.deepEqual(commands('a\fb\vc'), ['a b c']);
  // CRLF line endings, as a Windows checkout writes them, keep continuations.
  assert.deepEqual(commands('curl -o x \\\r\n  "https://host/$asset"\r\nnext'), ['curl -o x https://host/', 'next']);
  assert.deepEqual(commands('node <<\'JS\'\nrequire("child_process");\nJS\nnext'), ['node <<JS', 'next']);
  const shell = (text, scopes = { paths: { t: [] }, cargo: {}, jobs: { j: ['t'] } }) => commandScopeIssues({ j: [text] }, { scopes, tracked: [], read: () => '' });
  // Case patterns, function headers, arithmetic and lookups run nothing.
  assert.deepEqual(shell('case "$1" in\n  --x|"$y") z ;;\n  *) w ;;\nesac\nf() { :; }\n(( n++ ))\ncommand -v "$tool"'), []);
  // A here-document fed to Node is read as its code.
  assert.deepEqual(shell("node <<'JS'\nrequire('child_process').execSync('cargo test');\nJS"),
    ['Job j uses a form of loading child_process, which the scope check cannot read',
      'Job j runs workspace-wide `cargo test` but no area covers every workspace member it reads']);
  assert.deepEqual(shell('node <<JS\nconsole.log("$HOME")\nJS'), ['Job j runs Node code the scope check cannot read']);
  assert.deepEqual(shell('if cargo test; then :; fi'), ['Job j runs workspace-wide `cargo test` but no area covers every workspace member it reads']);
});

test('child_process calls are found by binding, not by name', () => {
  const names = text => processCalls(text).calls.map(call => call.name);
  assert.deepEqual(names("const m = /x/.exec(s); obj.spawn('git'); const o = { exec: 1 };"), []);
  assert.deepEqual(names("import { spawn as start, type ChildProcess } from 'node:child_process';\nstart('a', []);"), ['spawn']);
  assert.equal(processCalls("import * as cp from 'child_process'; cp.spawn('cargo', ['x']);").calls.length, 1);
  assert.deepEqual(processCalls("export { spawn } from 'node:child_process';").unreadable, ['a re-export of child_process']);
  assert.deepEqual(processCalls("const cp = await import('node:child_process'); run(cp);").unreadable, ['child_process as cp']);
  assert.deepEqual(processCalls("// spawn('cargo', ['test'])\nconst s = 'cargo build';").strings.map(token => token.value), ['cargo build']);
});
