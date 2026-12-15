import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { begin, crateGraph, end, graphPath, render, replaceGenerated } from './dependency-graph.mjs';

const root = '/repo';
const pkg = (name, dir, source = null) => ({ id: `${name}-id`, name, manifest_path: `${root}/${dir}/Cargo.toml`, source });
const dep = (name, ...kinds) => ({ pkg: `${name}-id`, dep_kinds: kinds.map(kind => ({ kind, target: null })) });

const main = {
  workspace: '.',
  metadata: {
    workspace_members: ['daemon-id', 'domain-id', 'sdk-id'],
    packages: [pkg('daemon', 'crates/daemon'), pkg('domain', 'crates/domain'), pkg('sdk', 'sdk/rust'), pkg('serde', 'registry/serde', 'registry+https://example.test')],
    resolve: { nodes: [
      { id: 'daemon-id', deps: [dep('domain', null, 'dev'), dep('serde', null)] },
      { id: 'domain-id', deps: [] },
      { id: 'sdk-id', deps: [dep('domain', 'dev'), dep('sdk', 'dev')] },
      { id: 'serde-id', deps: [] },
    ] },
  },
};
const console = {
  workspace: 'apps/console',
  metadata: {
    workspace_members: ['console-id'],
    packages: [pkg('console', 'apps/console'), pkg('sdk', 'sdk/rust')],
    resolve: { nodes: [{ id: 'console-id', deps: [dep('sdk', null)] }, { id: 'sdk-id', deps: [] }] },
  },
};

test('the graph lists own crates once, with normal and development-only edges', () => {
  const graph = crateGraph([main, console], root);
  assert.deepEqual(graph.crates, [
    { name: 'console', path: 'apps/console', workspace: 'apps/console' },
    { name: 'daemon', path: 'crates/daemon', workspace: '.' },
    { name: 'domain', path: 'crates/domain', workspace: '.' },
    // A crate that two workspaces read belongs to the one that has it as a member.
    { name: 'sdk', path: 'sdk/rust', workspace: '.' },
  ]);
  // Registry packages and self-references are left out; a normal kind wins over dev.
  assert.deepEqual(graph.edges, [
    { from: 'apps/console', to: 'sdk/rust', dev: false },
    { from: 'crates/daemon', to: 'crates/domain', dev: false },
    { from: 'sdk/rust', to: 'crates/domain', dev: true },
  ]);
  // The order of the workspaces does not change membership.
  assert.deepEqual(crateGraph([console, main], root).crates.find(crate => crate.name === 'sdk').workspace, '.');
});

test('the rendered section has a Mermaid graph and a table between the markers', () => {
  const text = render(crateGraph([main, console], root));
  assert.ok(text.startsWith(begin) && text.endsWith(end));
  assert.match(text, /```mermaid\nflowchart LR\n {2}subgraph ws_root\["root workspace"\]/);
  assert.match(text, / {2}subgraph ws_apps_console\["apps\/console"\]\n {4}console\["console"\]\n {2}end/);
  assert.match(text, /\n {2}console --> sdk\n {2}daemon --> domain\n {2}sdk -.-> domain\n```/);
  assert.match(text, /\| `domain` \| `crates\/domain\/` \| root \| {2}\| `daemon`, `sdk \(dev\)` \|/);
  assert.match(text, /\| `console` \| `apps\/console\/` \| `apps\/console\/` \| `sdk` \| {2}\|/);
});

test('only the generated section is replaced, and the markers are required', () => {
  const page = `# Title\n\nProse.\n\n${begin}\nold\n${end}\n\nAfter.\n`;
  assert.equal(replaceGenerated(page, `${begin}\nnew\n${end}`), `# Title\n\nProse.\n\n${begin}\nnew\n${end}\n\nAfter.\n`);
  assert.throws(() => replaceGenerated('# Title\n', 'x'), /generated-section markers/);
});

test('the checked-in page has exactly one generated section', () => {
  const page = readFileSync(fileURLToPath(new URL(`../../${graphPath}`, import.meta.url)), 'utf8');
  assert.equal(page.split(begin).length, 2);
  assert.equal(page.split(end).length, 2);
});
