import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { cellTerms, checkEvidence, coverageCapabilities } from './check-evidence.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));

const page = ({ daemon = '`hosted CI job` (`core/foundation`)', mandatory = '', extraFamily = '' } = {}) => `# Evidence matrix

## Vocabulary

| Term | Meaning |
| --- | --- |
| \`hosted CI job\` | A job. |
| \`fixture only\` | Fixtures. |
| \`trial record\` | A record. |
| \`not claimed\` | Nothing. |

## Families

| Family | Name | Coverage ID prefixes | Owned jobs |
| --- | --- | --- | --- |
| \`daemon\` | Daemon | \`daemon:\`, \`feature:daemon-\` | \`core/foundation\` |
| \`mesh\` | Mesh | \`feature:mesh-\` | \`core/mesh-control\` |
${extraFamily}
## Matrix

| Family | linux-x86_64 | linux-arm64 | macos-arm64 |
| --- | --- | --- | --- |
| \`daemon\` | \`hosted CI job\` (\`core/foundation\`) | ${daemon} | \`hosted CI job\` (\`core/foundation\`) |
| \`mesh\` | \`hosted CI job\` (\`core/mesh-control\`) | \`not claimed\` | \`not claimed\` (Linux only); \`fixture only\` (a [run](../../records/run.md#a) at \`abcdef1\`) |

## Not claimed on purpose

| Family | Capabilities |
| --- | --- |
| \`mesh\` | \`mesh-physical-nat\` |

## Mandatory proof

| Family | Platform | Required proof |
| --- | --- | --- |
${mandatory}`;

const map = {
  coverage: [
    { capabilities: ['daemon:status', 'error:shared'], checks: [{ job: 'core/foundation', tests: ['a'] }] },
    { capabilities: ['feature:mesh-paths'], checks: [{ job: 'core/mesh-control', tests: ['b'] }] },
  ],
  unhosted: [{ capability: 'mesh-physical-nat', reason: 'hardware' }],
};
const exists = path => path === 'records/run.md';
const trial = '`trial record` ([record](../../records/run.md#a), `0123abcd`: three machines joined)';

test('cells split into vocabulary terms and their details', () => {
  assert.deepEqual(cellTerms('`hosted CI job` (`core/a`, see [x](y.md#(z))); `fixture only`'), {
    terms: [{ term: 'hosted CI job', detail: '`core/a`, see [x](y.md#(z))' }, { term: 'fixture only', detail: '' }],
    stray: [],
  });
  assert.deepEqual(cellTerms('supported on Linux').stray, ['supported on Linux']);
  assert.deepEqual(cellTerms('`not claimed` (open').stray, ['unbalanced parentheses']);
  assert.deepEqual(cellTerms('`not claimed` (x) and more').stray, ['and more']);
});

test('a consistent page and map pass', () => {
  assert.deepEqual(checkEvidence(page(), map, { exists, jobs: ['core/foundation', 'core/mesh-control'] }), []);
  assert.deepEqual(checkEvidence(page({ daemon: trial }), map, { exists }), []);
});

test('(a) a capability without a family and (b) a family without a capability fail', () => {
  const extra = { ...map, coverage: [...map.coverage, { capabilities: ['feature:orphan'], checks: [{ job: 'core/elsewhere' }] }] };
  assert.deepEqual(checkEvidence(page(), extra, { exists }), ['Coverage capability feature:orphan matches no family in docs/core/evidence.md']);
  // A capability without a prefix takes the family of its first job.
  const shared = { ...map, coverage: [...map.coverage, { capabilities: ['limit:x'], checks: [{ job: 'core/mesh-control' }] }] };
  assert.deepEqual(checkEvidence(page(), shared, { exists }), []);
  const unused = page({ extraFamily: '| `console` | Console | `feature:console-` | `core/console` |\n' });
  assert.deepEqual(checkEvidence(unused, map, { exists }), [
    'Family console matches no coverage capability',
    'Family console has no matrix row',
  ]);
});

test('hosted jobs need exactly one owning family', () => {
  assert.deepEqual(checkEvidence(page(), map, { exists, jobs: ['core/foundation', 'core/sdk'] }), [
    'Family mesh owns core/mesh-control, which is not a hosted job',
    'Hosted job core/sdk has no owning family',
  ]);
});

test('(c) a trial record needs a tracked record file and a revision', () => {
  assert.deepEqual(checkEvidence(page({ daemon: '`trial record` (three machines, `0123abcd`)' }), map, { exists }), [
    'Trial record daemon on linux-arm64 links no record file',
  ]);
  assert.deepEqual(checkEvidence(page({ daemon: '`trial record` ([record](../../records/gone.md), `0123abcd`)' }), map, { exists }), [
    'Trial record daemon on linux-arm64 links ../../records/gone.md, which is not a tracked file',
  ]);
  for (const revision of ['`0123ab`', '`not-hex1`', '0123abcd']) {
    assert.deepEqual(checkEvidence(page({ daemon: `\`trial record\` ([record](../../records/run.md), ${revision})` }), map, { exists }), [
      'Trial record daemon on linux-arm64 gives no revision of 7 to 40 hexadecimal digits',
    ], revision);
  }
});

test('(d) a cell uses only vocabulary terms', () => {
  assert.deepEqual(checkEvidence(page({ daemon: '`supported` (on real hardware)' }), map, { exists }), [
    'Matrix cell daemon on linux-arm64 uses `supported`, which is not in the vocabulary',
  ]);
  assert.deepEqual(checkEvidence(page({ daemon: 'works fine' }), map, { exists }), [
    'Matrix cell daemon on linux-arm64 has no term',
    'Matrix cell daemon on linux-arm64 has text outside a term: works fine',
  ]);
});

test('(e) a mandatory proof needs a trial record in its cell', () => {
  const row = '| `daemon` | `linux-arm64` | A three-machine join on real hardware |\n';
  assert.deepEqual(checkEvidence(page({ mandatory: row }), map, { exists }), [
    'Mandatory proof for daemon on linux-arm64 has no `trial record`',
  ]);
  // A fixture or a single-machine rehearsal never meets it.
  assert.equal(checkEvidence(page({ mandatory: row, daemon: '`fixture only` (rehearsal at `0123abcd`)' }), map, { exists }).length, 1);
  assert.deepEqual(checkEvidence(page({ mandatory: row, daemon: trial }), map, { exists }), []);
  assert.deepEqual(checkEvidence(page({ mandatory: '| `daemon` | `windows` | x |\n| `nobody` | `linux-arm64` | x |\n' }), map, { exists }), [
    'Mandatory proof for daemon names the unknown platform windows',
    'Mandatory proof names the unknown family nobody',
  ]);
});

test('the checked-in evidence matrix matches the coverage map', () => {
  const tracked = new Set(execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean));
  const read = path => readFileSync(root + path, 'utf8');
  const coverage = parse(read('script/core/coverage.yaml'));
  assert.ok(coverageCapabilities(coverage).length > 100);
  const jobs = ['validate', ...Object.keys(parse(read('.github/workflows/core.yaml')).jobs).map(id => 'core/' + id)];
  assert.deepEqual(checkEvidence(read('docs/core/evidence.md'), coverage, { exists: path => tracked.has(path), jobs }), []);
});
