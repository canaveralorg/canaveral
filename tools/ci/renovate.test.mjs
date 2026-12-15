import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const config = JSON.parse(readFileSync(new URL('../../renovate.json', import.meta.url), 'utf8'));
const rules = config.packageRules ?? [];
const disabled = rules.filter(rule => rule.enabled === false);

test('renovate never automerges', () => {
  assert.equal(config.automerge, false);
  assert.equal(config.platformAutomerge, false);
  assert.equal(config.vulnerabilityAlerts?.automerge, false);
  assert.ok(rules.every(rule => rule.automerge !== true));
});

test('the last rule turns automerge off for every package', () => {
  // A top-level setting does not override the organisation preset's rules.
  assert.deepEqual(rules.at(-1), { matchPackageNames: ['*'], automerge: false });
});

test('cargo updates change only the lockfiles', () => {
  assert.ok(rules.some(rule => rule.matchManagers?.join() === 'cargo' && rule.rangeStrategy === 'update-lockfile'));
});

test('action updates keep their pins and arrive as one group', () => {
  assert.ok(rules.some(rule => rule.matchManagers?.join() === 'github-actions' && rule.pinDigests === true && rule.groupName === 'GitHub Actions'));
});

test('hand-managed dependencies and paths are disabled', () => {
  const has = predicate => disabled.some(predicate);
  assert.ok(has(rule => rule.matchPackageNames?.includes('actions/cache')), 'actions/cache is pinned in tests');
  assert.ok(has(rule => rule.matchPackageNames?.includes('seventwo-studio/.github')), 'the organisation workflow follows @main');
  assert.ok(has(rule => rule.matchDepTypes?.includes('github-runner')), 'runner labels');
  assert.ok(has(rule => rule.matchManagers?.includes('github-actions') && rule.matchDepNames?.includes('node')), 'the setup-node node-version input');
  assert.ok(has(rule => rule.matchFileNames?.includes('tools/build/browser-image/**')), 'browser versions follow browsers.lock');
});

test('the browser image path is a package rule, so the default ignored paths survive', () => {
  assert.equal(config.ignorePaths, undefined);
});

test('only the chosen managers are enabled', () => {
  assert.deepEqual(config.enabledManagers, ['github-actions', 'npm', 'cargo']);
});
