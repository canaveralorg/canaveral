import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { allowedDocs, anchors, checkLinks, links, slug, stripCode, trackedFiles, unexpectedDocs } from './check-links.mjs';

const check = files => checkLinks(Object.keys(files), path => files[path]);

test('slugs follow the GitHub rules', () => {
  assert.equal(slug('Hello, World!'), 'hello-world');
  assert.equal(slug('The `cargo` cache & you'), 'the-cargo-cache--you');
  assert.equal(slug('Snake_case and-dash'), 'snake_case-and-dash');
  assert.equal(slug('A [link](x.md) here'), 'a-link-here');
});

test('repeated headings get numbered suffixes and explicit anchors count', () => {
  const found = anchors('# Same\n\n## Same\n\n### Same\n\n<a id="custom"></a> <a name=\'old\'></a>\n');
  assert.deepEqual([...found].sort(), ['custom', 'old', 'same', 'same-1', 'same-2']);
});

test('code fences and inline code hide headings and links', () => {
  const text = '```md\n# Not a heading\n[x](missing.md)\n```\n`[y](missing.md)` and [z](real.md)\n';
  assert.deepEqual(links(text), [{ line: 5, target: 'real.md' }]);
  assert.equal(anchors(text).size, 0);
  assert.equal(stripCode(text).split('\n').length, text.split('\n').length);
});

test('escaped brackets are text, and an escaped backslash is not an escape', () => {
  const text = String.raw`\[a](a.md) \\[b](b.md) \![c](c.md) [d\](d.md) [e\]e](e.md)`;
  assert.deepEqual(links(text).map(link => link.target), ['b.md', 'c.md', 'e.md']);
});

test('a destination ends where Markdown ends it', () => {
  const text = '[a](<a.md)\n[b](b.md>) [![i](i.png)](c.md) [d](d.md (title)) [e [f](f.md)](e.md)';
  assert.deepEqual(links(text).map(link => link.target), ['b.md>', 'c.md', 'd.md', 'f.md']);
});

test('a malformed link does not take cubic time', () => {
  // Cubic matching took about 25 seconds for this line, quadratic 40 milliseconds.
  const started = performance.now();
  assert.deepEqual(links('[a'.repeat(3000) + ']](' + ' '.repeat(3000) + '!'), []);
  assert.ok(performance.now() - started < 5000);
});

test('inline links, images, reference definitions and href attributes are collected', () => {
  const text = '[a](a.md "title") ![i](img.png)\n[ref]: b.md\n<a href="c.md">c</a>\n[p](<d e.md>) [q](f(1).md)\n';
  assert.deepEqual(links(text).map(link => link.target), ['a.md', 'img.png', 'b.md', 'c.md', 'd e.md', 'f(1).md']);
});

test('relative targets must resolve to a tracked file or a directory with tracked files', () => {
  const files = {
    'README.md': '[ok](docs/a.md) [dir](docs/) [dir2](docs) [bad](docs/none.md) [web](https://example.com/x) [mail](mailto:a@b.c)',
    'docs/a.md': '[up](../README.md) [escape](../../x.md)',
  };
  assert.deepEqual(check(files), [
    'README.md:1: docs/none.md: no such tracked file or directory',
    'docs/a.md:1: ../../x.md: leaves the repository',
  ]);
});

test('heading anchors are checked in the target document', () => {
  const files = {
    'a.md': '[ok](b.md#the-title) [self](#local) [bad](b.md#nope) [badself](#missing)\n\n## Local\n',
    'b.md': '# The Title\n',
  };
  assert.deepEqual(check(files), [
    'a.md:1: b.md#nope: no such heading anchor',
    'a.md:1: #missing: no such heading anchor',
  ]);
});

test('line anchors are accepted on files that exist, and rejected elsewhere', () => {
  const files = {
    'a.md': '[x](src/lib.rs#L10) [y](src/lib.rs#L10-L20) [z](src/lib.rs#frag) [w](src/gone.rs#L1) [d](src#L1)',
    'src/lib.rs': '',
  };
  assert.deepEqual(check(files), [
    'a.md:1: src/lib.rs#frag: unsupported anchor on a non-Markdown file',
    'a.md:1: src/gone.rs#L1: no such tracked file or directory',
    'a.md:1: src#L1: an anchor on a directory',
  ]);
});

test('a document outside the allowed list is refused, whatever its folder or format', () => {
  assert.deepEqual(unexpectedDocs(['README.md', 'docs/evidence.md', 'src/lib.rs', 'docs/design.md', 'src/core/guide.mdx', 'src/core/README.md', 'a.mkdn', 'a.asciidoc']), [
    'docs/design.md: write documentation in Linear, not in the repository; see AGENTS.md',
    'src/core/guide.mdx: write documentation in Linear, not in the repository; see AGENTS.md',
    'src/core/README.md: write documentation in Linear, not in the repository; see AGENTS.md',
    'a.mkdn: write documentation in Linear, not in the repository; see AGENTS.md',
    'a.asciidoc: write documentation in Linear, not in the repository; see AGENTS.md',
  ]);
});

test('every allowed document exists', () => {
  const tracked = new Set(trackedFiles(fileURLToPath(new URL('../..', import.meta.url))));
  assert.deepEqual([...allowedDocs].filter(path => !tracked.has(path)), []);
});

test('the repository holds only allowed documents and every relative link resolves', () => {
  const script = fileURLToPath(new URL('./check-links.mjs', import.meta.url));
  const run = spawnSync(process.execPath, [script], { encoding: 'utf8' });
  assert.equal(run.stdout, '');
  assert.equal(run.status, 0, run.stderr);
});
