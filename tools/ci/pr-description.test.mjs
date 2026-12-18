import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { descriptionProblems } from './pr-description.mjs';

const script = fileURLToPath(new URL('./pr-description.mjs', import.meta.url));
const template = readFileSync(new URL('../../.github/pull_request_template.md', import.meta.url), 'utf8');
const filled = [
  '## What\n\nValidate pull request descriptions.',
  '## Wire and export changes\n\nNone.',
  '## Checks\n\nThe Node tests passed.',
  '## Not verified\n\nHosted CI.',
].join('\n\n');

function problemHeadings(body) {
  return descriptionProblems(body, template).map(problem => /"## ([^"]+)"/u.exec(problem)[1]);
}

test('filled descriptions allow CRLF, extra sections and case-insensitive headings', () => {
  assert.deepEqual(descriptionProblems(filled, template), []);
  assert.deepEqual(descriptionProblems(filled.replaceAll('\n', '\r\n'), template), []);
  const extra = filled.replace('## Checks', '## Extra\n\nOptional context\n\n## cHeCkS  ');
  assert.deepEqual(descriptionProblems('## Background\n\nOptional\n\n' + extra, template), []);
  assert.deepEqual(descriptionProblems(filled + '\n\n## Follow-up', template), []);
});

test('missing and comment-only sections fail independently', () => {
  assert.deepEqual(problemHeadings(filled.replace('## Checks\n\n', '## Extras\n\n')), ['Checks']);
  assert.deepEqual(problemHeadings(filled.replace('The Node tests passed.', '<!-- Replace this\nwith checks. -->')), ['Checks']);
});

test('fenced headings and unterminated comments do not fill a section', () => {
  for (const fence of ['```', '~~~~']) {
    const fenced = filled.replace('## Checks\n\nThe Node tests passed.', fence + 'text\n## Checks\n\nThe Node tests passed.\n' + fence);
    assert.deepEqual(problemHeadings(fenced), ['Checks']);
    assert.deepEqual(problemHeadings(fence + '\n' + filled + '\n' + fence), ['What', 'Wire and export changes', 'Checks', 'Not verified']);
  }
  assert.deepEqual(descriptionProblems(filled.replace('The Node tests passed.', '```sh\nnode --test\n```'), template), []);
  assert.deepEqual(problemHeadings(filled.replace('The Node tests passed.', '<!-- never closed\nThe Node tests passed.')), ['Checks', 'Not verified']);
});

test('empty bodies report every section and the template default fills only wire changes', () => {
  for (const body of [null, '', ' \r\n']) {
    assert.deepEqual(problemHeadings(body), ['What', 'Wire and export changes', 'Checks', 'Not verified']);
  }
  assert.deepEqual(problemHeadings(template), ['What', 'Checks', 'Not verified']);
  assert.equal(descriptionProblems(filled, template + '\n## New requirement\n').length, 1);
});

test('only the Renovate author is exempt', () => {
  assert.deepEqual(descriptionProblems(null, template, 'renovate[bot]'), []);
  assert.equal(descriptionProblems(null, template, 'renovate').length, 4);
});

test('the CLI reports validation and usage exit codes for files, stdin and events', t => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-pr-description-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const file = join(directory, 'body.md');
  const event = join(directory, 'event.json');
  const env = { ...process.env, GITHUB_EVENT_PATH: '', GITHUB_ACTIONS: '' };
  const cli = (args, options = {}) => spawnSync(process.execPath, [script, ...args], { encoding: 'utf8', env, ...options });

  writeFileSync(file, filled);
  assert.equal(cli([file]).status, 0);
  assert.equal(cli(['-'], { input: filled }).status, 0);
  writeFileSync(file, template);
  const invalid = cli([file]);
  assert.equal(invalid.status, 1);
  assert.match(invalid.stderr, /## Checks/u);
  assert.equal(cli([]).status, 2);
  assert.equal(cli([event]).status, 2);

  const actionsEnv = { ...env, GITHUB_EVENT_PATH: event, GITHUB_ACTIONS: 'true' };
  const writeEvent = login => writeFileSync(event, JSON.stringify({ pull_request: { body: null, user: { login } } }));
  writeEvent('contributor');
  const annotated = cli([], { env: actionsEnv });
  assert.equal(annotated.status, 1);
  assert.equal(annotated.stdout.match(/^::error::/gmu)?.length, 4);
  writeEvent('renovate[bot]');
  assert.equal(cli([], { env: actionsEnv }).status, 0);
});
