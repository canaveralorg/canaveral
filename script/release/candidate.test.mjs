import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { TARGETS } from './assets.mjs';
import { BUILDERS, outputLines, planCandidate } from './candidate.mjs';
import { ROOT } from './package.mjs';
import { workspaceVersion } from './version.mjs';

const WORKFLOW = readFileSync(join(ROOT, '.github/workflows/release-candidate.yaml'), 'utf8');

function workspace(t, version) {
  const root = mkdtempSync(join(tmpdir(), 'canaveral-candidate-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  writeFileSync(join(root, 'Cargo.toml'), `[workspace]\nmembers = []\n\n[workspace.package]\nversion = "${version}"\n`);
  return root;
}

test('a candidate plan needs an rc version that the workspace carries', t => {
  const root = workspace(t, '0.10.0-rc.2');
  const plan = planCandidate({ version: '0.10.0-rc.2', root });
  assert.equal(plan.tag, 'v0.10.0-rc.2');
  assert.deepEqual(plan.build.include.map(item => item.target), Object.keys(TARGETS));
  for (const item of plan.build.include) assert.equal(item.triple, TARGETS[item.target].triple);
  // Only the Linux runners trial, because the trial changes the machine.
  assert.deepEqual(plan.trial.include, [{ target: 'linux-x86_64', runner: 'ubuntu-24.04' }, { target: 'linux-arm64', runner: 'ubuntu-24.04-arm' }]);
  assert.throws(() => planCandidate({ version: '0.10.0', root: workspace(t, '0.10.0') }), /not a release candidate/);
  assert.throws(() => planCandidate({ version: '0.10.0-rc.1', root }), /does not match the workspace version 0\.10\.0-rc\.2/);
  assert.throws(() => planCandidate({ version: '0.10.0-rc.2+1', root }), /build metadata/);
  assert.equal(outputLines(plan).split('\n')[0], 'version=0.10.0-rc.2');
  assert.deepEqual(JSON.parse(/^build=(.*)$/m.exec(outputLines(plan))[1]), plan.build);
});

test('the candidate command plans the version of this checkout', t => {
  const version = workspaceVersion(ROOT), output = join(workspace(t, version), 'output');
  const run = () => execFileSync(process.execPath, [join(ROOT, 'script/release/candidate.mjs'), 'plan', '--version', version, '--github-output', output], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  // Between candidates the workspace carries the final version, which no candidate run builds.
  if (!version.includes('-rc.')) return assert.throws(run, /not a release candidate/);
  const printed = run();
  assert.equal(readFileSync(output, 'utf8'), printed);
  assert.match(printed, new RegExp(`^tag=v${version.replaceAll('.', '\\.')}$`, 'm'));
});

test('Linux builds run in Debian 12 and macOS builds keep an ad-hoc signature', () => {
  for (const [target, builder] of Object.entries(BUILDERS)) {
    if (TARGETS[target].os === 'linux') {
      assert.equal(TARGETS[target].glibc, '2.36');
      assert.equal(builder.container, 'debian:12');
    } else {
      assert.equal(builder.container, '');
      assert.equal(builder.signature, 'adhoc');
    }
  }
});

test('the candidate workflow is dispatched, pinned and publishes nothing', () => {
  assert.match(WORKFLOW, /^on:\n {2}workflow_dispatch:\n {4}inputs:\n {6}version:\n/m);
  assert.doesNotMatch(WORKFLOW, /^ {2}(push|pull_request|schedule|workflow_call|release):/m);
  assert.match(WORKFLOW, /^permissions: \{\}$/m);
  assert.match(WORKFLOW, /^concurrency:\n {2}group: release-candidate-\$\{\{ inputs\.version \}\}\n {2}cancel-in-progress: false$/m);
  const uses = [...WORKFLOW.matchAll(/^\s*(?:- )?uses: (.*)$/gm)].map(match => match[1]);
  assert.ok(uses.length > 0);
  for (const value of uses) assert.match(value, /^[\w.-]+\/[\w./-]+@[0-9a-f]{40} # v\d+\.\d+\.\d+$/, value);
  // No step may write to the repository, its releases or a registry.
  assert.doesNotMatch(WORKFLOW, /contents: write|packages: write|gh release|secrets\./);
  assert.match(WORKFLOW, /cargo build --release --locked -p canaverald -p canaveral-cli/);
  for (const command of ['cli.mjs version "\$VERSION" --matches-workspace', 'candidate.mjs plan', 'cli.mjs describe', 'cli.mjs package', 'cli.mjs verify', 'trial.mjs', 'attest-build-provenance']) {
    assert.ok(WORKFLOW.includes(command), command);
  }
  // Attestation is the only job that may mint a token, and it runs after the trial.
  assert.equal(WORKFLOW.match(/id-token: write/g).length, 1);
  assert.match(WORKFLOW, /^ {2}attest:\n {4}needs: \[package, trial\]$/m);
});
