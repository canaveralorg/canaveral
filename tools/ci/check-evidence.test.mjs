import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { blockerReport, blockersFail, cellTerms, checkEvidence, coverageCapabilities, evaluate, pinnedProblem, recordLinks } from './check-evidence.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));

const page = ({ daemon = '`hosted CI job` (`core/foundation`)', mandatory = '', extraFamily = '' } = {}) => `# Evidence matrix

## Vocabulary

| Term | Meaning |
| --- | --- |
| \`hosted CI job\` | A job. |
| \`fixture only\` | Fixtures. |
| \`trial record\` | A record. |
| \`not claimed\` | Nothing. |
| \`builds, not trialled\` | Built. |
| \`preview: fixture evidence only\` | A preview. |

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
| \`mesh\` | \`hosted CI job\` (\`core/mesh-control\`) | \`not claimed\` | \`not claimed\` (Linux only); \`fixture only\` (a [run](../records/run.md#a) at \`abcdef1\`) |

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
const trial = '`trial record` ([record](../records/run.md#a), `0123abcd`: three machines joined)';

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
  assert.deepEqual(checkEvidence(page(), extra, { exists }), ['Coverage capability feature:orphan matches no family in docs/evidence.md']);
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
    'Family mesh owns core/mesh-control, which is not a build or local suite',
    'Build or local suite core/sdk has no owning family',
  ]);
});

test('(c) a trial record needs a tracked record file and a revision', () => {
  assert.deepEqual(checkEvidence(page({ daemon: '`trial record` (three machines, `0123abcd`)' }), map, { exists }), [
    'Trial record daemon on linux-arm64 links no record file',
  ]);
  assert.deepEqual(checkEvidence(page({ daemon: '`trial record` ([record](../records/gone.md), `0123abcd`)' }), map, { exists }), [
    'Trial record daemon on linux-arm64 links ../records/gone.md, which is not a tracked file',
  ]);
  for (const revision of ['`0123ab`', '`not-hex1`', '0123abcd']) {
    assert.deepEqual(checkEvidence(page({ daemon: `\`trial record\` ([record](../records/run.md), ${revision})` }), map, { exists }), [
      'Trial record daemon on linux-arm64 gives no revision of 7 to 40 hexadecimal digits',
    ], revision);
  }
});

test('(c) a record outside the tree is a pinned file of this repository or a Linear issue', () => {
  const cell = url => page({ daemon: `\`trial record\` ([record](${url}), \`0123abcd\`)` });
  const file = 'https://github.com/canaveralorg/canaveral/blob/';
  const pinned = 'a'.repeat(40) + '/docs/run.md#result';
  for (const url of [file + pinned, 'https://github.com/seventwo-studio/canaveral/blob/' + pinned, 'https://linear.app/seventwo/issue/CVRL-1',
    'https://linear.app/seventwo/issue/CVRL-12/try-the-installer#comment-0123abcd']) {
    assert.deepEqual(checkEvidence(cell(url), map, { exists }), [], url);
  }
  for (const url of [file + 'main/docs/run.md', file + 'abcdef1/docs/run.md', 'https://github.com/someone/canaveral/blob/' + pinned,
    'https://github.com/canaveralorg/canaveral-os/blob/' + pinned, 'https://example.org/run.md', 'https://linear.app/seventwo/document/run-0123456789ab',
    'https://linear.app/seventwo/issue/CVRL-1#comment-a', 'https://linear.app/seventwo/issue/CVRL-1#comment-0123abcddead',
    `https://example.org/?from=${file}${'a'.repeat(40)}/docs/run.md`, `//example.org/${'a'.repeat(40)}/run.md`]) {
    assert.deepEqual(checkEvidence(cell(url), map, { exists }), ['Trial record daemon on linux-arm64 links no record file'], url);
  }
});

test('(c) a pinned file must exist, with its heading, in the history of the checkout', () => {
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim();
  const commit = git('rev-parse', 'HEAD');
  assert.equal(pinnedProblem({ commit, path: 'README.md', anchor: 'install' }), null);
  assert.equal(pinnedProblem({ commit, path: 'README.md' }), null);
  assert.equal(pinnedProblem({ commit, path: 'README.md', anchor: 'no-such-heading' }), 'has no such heading at that commit');
  assert.equal(pinnedProblem({ commit, path: 'docs/no-such-file.md' }), 'does not exist at that commit');
  assert.equal(pinnedProblem({ commit, path: 'docs' }), 'is not a file at that commit');
  assert.equal(pinnedProblem({ commit: 'a'.repeat(40), path: 'README.md' }), 'is pinned at a commit that is not in the history of this checkout');
  // Every pinned link of the page is checked, whatever its term.
  for (const owner of ['canaveralorg', 'seventwo-studio']) {
    const url = `https://github.com/${owner}/canaveral/blob/${'a'.repeat(40)}/docs/run.md`;
    for (const link of [`[run](${url})`, `[run](${url} "A titled run")`, `[run](${url} (A titled run))`, `[run](<${url}>)`]) {
      assert.deepEqual(checkEvidence(page({ daemon: `\`fixture only\` (${link})` }), map, { exists, pinned: pinnedProblem }), [
        `${url} is pinned at a commit that is not in the history of this checkout`,
      ], link);
    }
  }
});

test('(e) a Linear record alone never meets a mandatory proof', () => {
  const mandatory = '| `daemon` | `linux-arm64` | The same |\n';
  const linear = '[record](https://linear.app/seventwo/issue/CVRL-1)';
  const blockers = daemon => evaluate(page({ daemon, mandatory }), map, { exists }, '0.10.0').blockers;
  assert.deepEqual(blockers(`\`trial record\` (${linear}, \`0123abcd\`)`), [
    "Mandatory proof for daemon on linux-arm64 has only a Linear record, which no check can read: also link the trial's result file",
  ]);
  assert.deepEqual(blockers(`\`trial record\` (${linear}, [result](../records/run.md), \`0123abcd\`)`), []);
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

test('installer VM trials require the matching platform and a recorded guest reboot', () => {
  const check = (index, fields) => {
    const cells = Array(3).fill('`not claimed`');
    cells[index] = '`trial record` ([record](../records/run.md), `0123abcd`, ' + fields + ')';
    const markdown = page().replaceAll('`daemon`', '`installer`')
      .replace(/^\| `installer` \| `hosted CI job` .*$/m, '| `installer` | ' + cells.join(' | ') + ' |');
    return checkEvidence(markdown, map, { exists });
  };
  for (const index of [0, 1, 2]) assert.deepEqual(check(index, '`physical`'), []);
  for (const [index, vm] of ['`linux-x86_64-vm`', '`linux-arm64-vm`', '`macos-vm`'].entries()) {
    const guest = vm + ', `boot-before=100`, `boot-after=200`';
    assert.deepEqual(check(index, guest), []);
    for (const other of [0, 1, 2]) {
      if (other !== index) assert.match(check(other, guest)[0], /does not match/);
    }
    assert.match(check(index, guest.replace(vm, '`other-vm`'))[0], /does not match/);
    for (const fields of ['unknown', guest + ', `physical`', guest + ', ' + vm, '`macos-vm`, `linux-arm64-vm`']) {
      assert.match(check(index, fields)[0], /requires one installer environment/);
    }
    for (const fields of [vm, guest.replace('200', '100'), guest.replace('200', '99'),
      guest.replace('200', 'bad'), guest + ', `boot-after=300`', guest + ', `boot-before=50`']) {
      assert.match(check(index, fields)[0], /requires increasing guest boot times/);
    }
  }
});

test('the checked-in evidence matrix matches the coverage map', () => {
  const tracked = new Set(execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean));
  const read = path => readFileSync(root + path, 'utf8');
  const coverage = parse(read('tools/ci/coverage.yaml'));
  assert.ok(coverageCapabilities(coverage).length > 100);
  const core = parse(read('.github/workflows/core.yaml'));
  const local = parse(read('tools/ci/local-suites.yaml'));
  const jobs = [...new Set([...Object.keys(local), ...Object.keys(core.jobs).map(id => 'core/' + id)])];
  const blockers = [];
  assert.deepEqual(checkEvidence(read('docs/evidence.md'), coverage, { exists: path => tracked.has(path), pinned: pinnedProblem, jobs, blockers }), []);
  // Unmet mandatory proofs are release blockers, never pull request failures.
  for (const blocker of blockers) assert.match(blocker, /^Mandatory proof for installer on (linux-x86_64|macos-arm64) has no `trial record`/);
});

const singleNode = '| `daemon` | `linux-x86_64` | A single-node install |\n| `daemon` | `linux-arm64` | The same | `builds, not trialled` |\n';

test('(e) by default an unmet mandatory proof is reported and passes', () => {
  const result = evaluate(page({ mandatory: singleNode }), map, { exists });
  assert.deepEqual(result.issues, []);
  assert.deepEqual(result.blockers, [
    'Mandatory proof for daemon on linux-x86_64 has no `trial record`',
    'Mandatory proof for daemon on linux-arm64 has no `trial record` or `builds, not trialled`',
  ]);
  assert.equal(result.fails, false);
  assert.match(blockerReport(result.blockers), /^## Release blockers\n[\s\S]*- Mandatory proof for daemon on linux-x86_64 has no `trial record`\n/);
  assert.match(blockerReport([]), /No release blockers/);
});

test('(e) --release refuses a final version with blockers and reports for a candidate', () => {
  const final = evaluate(page({ mandatory: singleNode }), map, { exists }, '0.10.0');
  assert.equal(final.fails, true);
  assert.match(blockerReport(final.blockers, '0.10.0'), /refuse final release 0\.10\.0[\s\S]*daemon on linux-x86_64/);
  const candidate = evaluate(page({ mandatory: singleNode }), map, { exists }, '0.10.0-rc.1');
  assert.equal(candidate.fails, false);
  assert.equal(candidate.blockers.length, 2);
  assert.match(blockerReport(candidate.blockers, '0.10.0-rc.1'), /are reported for candidate 0\.10\.0-rc\.1/);
  // Met proofs leave nothing to block.
  assert.equal(evaluate(page({ mandatory: '| `daemon` | `linux-arm64` | x |\n', daemon: trial }), map, { exists }, '0.10.0').fails, false);
  assert.equal(blockersFail(undefined), false);
  assert.equal(blockersFail('1.2.3-rc.4'), false);
  assert.equal(blockersFail('1.2.3'), true);
  for (const version of ['v0.10.0', '0.10', '0.10.0-beta.1', '0.10.0+1']) assert.throws(() => blockersFail(version), /is not X\.Y\.Z or X\.Y\.Z-rc\.N/);
});

test('(e) builds, not trialled meets only the row that names it', () => {
  const built = '`builds, not trialled` (the candidate workflow)';
  assert.deepEqual(evaluate(page({ mandatory: singleNode.split('\n')[1] + '\n', daemon: built }), map, { exists }, '0.10.0'), { issues: [], blockers: [], fails: false });
  // Without the alternative in its row, the same cell does not meet a proof.
  assert.deepEqual(evaluate(page({ mandatory: '| `daemon` | `linux-arm64` | x |\n', daemon: built }), map, { exists }).blockers, ['Mandatory proof for daemon on linux-arm64 has no `trial record`']);
  // An alternative must be a vocabulary term that is evidence.
  assert.deepEqual(evaluate(page({ mandatory: '| `daemon` | `linux-arm64` | x | `works` |\n| `daemon` | `linux-x86_64` | x | `fixture only` |\n', daemon: trial }), map, { exists }).issues, [
    'Mandatory proof for daemon on linux-arm64 accepts `works`, which is not in the vocabulary',
    'Mandatory proof for daemon on linux-x86_64 may not accept `fixture only`',
  ]);
});

test('(d) an unknown cell word still fails, whatever the mode', () => {
  const result = evaluate(page({ mandatory: singleNode, daemon: '`supported (one trial run)`' }), map, { exists }, '0.10.0-rc.1');
  assert.deepEqual(result.issues, ['Matrix cell daemon on linux-arm64 uses `supported (one trial run)`, which is not in the vocabulary']);
  assert.equal(result.fails, true);
});

test('the command reports blockers to the job summary and fails only a final release', t => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-evidence-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const summary = join(directory, 'summary.md');
  const run = (...args) => execFileSync(process.execPath, [join(root, 'tools/ci/check-evidence.mjs'), ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, GITHUB_STEP_SUMMARY: summary } });
  const report = run();
  assert.match(report, /Release blockers|No release blockers/);
  assert.equal(readFileSync(summary, 'utf8'), report.slice(0, report.indexOf('docs/evidence.md matches')));
  assert.match(run('--release', '0.10.0-rc.1'), /matches tools\/ci\/coverage\.yaml/);
  assert.throws(() => run('--release', 'v0.10.0'), /is not X\.Y\.Z or X\.Y\.Z-rc\.N/);
  assert.throws(() => run('--final'), /Usage/);
  if (/Release blockers/.test(report)) assert.throws(() => run('--release', '0.10.0'), error => /refuse final release 0\.10\.0/.test(error.stdout) && error.status === 1);
  else assert.match(run('--release', '0.10.0'), /No release blockers/);
});

test('a link in a form the check cannot follow is refused and is no record', () => {
  const url = `https://github.com/canaveralorg/canaveral/blob/${'a'.repeat(40)}/docs/gone.md`;
  for (const link of [`<a href="${url}">run</a>`, 'href="../README.md"', url, `<${url}>`, '[run][record]', '\\[run](../README.md (A run))', '\\\\\\[run](../README.md)', '[run\\](../README.md)', '<!-- [run](../README.md) -->',
    '[run](../README.md `noise`)', '[run](`noise`../README.md)', '[run](../README.md "a `noise`")', '[run](<../README.md)', '![run](../README.md)', '\\``[a](``[run](../README.md)) "t"', '[<!--](../README.md)-->', '`` `[run](../README.md)`', '[a [b](x.md) c](../README.md)',
    `[run](${url} "a" "b")`]) {
    const issues = checkEvidence(page({ daemon: `\`fixture only\` (${link})` }), map, { exists, pinned: () => null });
    assert.equal(issues.filter(issue => issue.startsWith('Write links as [text](address)')).length, 1, link);
    assert.deepEqual(recordLinks(link), { files: [], linear: [] }, link);
  }
  // These are links, but to another address than the file they resemble.
  for (const link of ['[run](../README.md>)', '[x](\\)[run](../README.md))', '[run](../README.md\u00a0"title")']) assert.ok(!recordLinks(link).files.includes('../README.md'), link);
  for (const link of ['[run](<../README.md>)', '[`run` 1](../README.md)', '[run [1]](../README.md "title")']) assert.deepEqual(recordLinks(link).files, ['../README.md'], link);
  assert.equal(checkEvidence(page() + `\n[record]: ${url}\n`, map, { exists, pinned: () => null }).length, 1);
  assert.equal(checkEvidence(page() + `\n[run](${url}\n"title")\n`, map, { exists, pinned: () => null }).length, 1);
});
