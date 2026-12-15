#!/usr/bin/env node
// Writes the graph of the repository's own crates into
// docs/core/dependency-graph.md from `cargo metadata`, for the root workspace
// and for each separate workspace. With --check it fails when the page differs.
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
export const graphPath = 'docs/core/dependency-graph.md';
// Each Cargo workspace of the repository, by the directory of its manifest.
export const workspaces = ['.', 'apps/console'];
export const begin = '<!-- BEGIN GENERATED: dependency-graph. Run node script/core/dependency-graph.mjs -->';
export const end = '<!-- END GENERATED: dependency-graph -->';

export function metadata(workspace, cwd = root) {
  const manifest = ['--manifest-path', workspace === '.' ? 'Cargo.toml' : `${workspace}/Cargo.toml`];
  return JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--format-version', '1', ...manifest], {
    cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'inherit'],
  }));
}

// The repository's own packages and the edges between them, merged across
// workspaces. A package that two workspaces read appears once, under the
// first workspace that has it as a member, or the first that reads it.
export function crateGraph(graphs, repositoryRoot = root) {
  const crates = new Map();
  const edges = new Map();
  const path = pkg => relative(repositoryRoot, dirname(pkg.manifest_path)).replaceAll('\\', '/') || '.';
  const ordered = [...graphs.map(graph => [graph, true]), ...graphs.map(graph => [graph, false])];
  for (const [{ workspace, metadata }, membersOnly] of ordered) {
    const members = new Set(metadata.workspace_members);
    for (const pkg of metadata.packages) {
      if (pkg.source !== null || crates.has(path(pkg)) || membersOnly !== members.has(pkg.id)) continue;
      crates.set(path(pkg), { name: pkg.name, path: path(pkg), workspace });
    }
  }
  for (const { metadata } of graphs) {
    const local = new Map(metadata.packages.filter(pkg => pkg.source === null).map(pkg => [pkg.id, path(pkg)]));
    for (const node of metadata.resolve?.nodes ?? []) {
      const from = local.get(node.id);
      if (!from) continue;
      for (const dep of node.deps ?? []) {
        const to = local.get(dep.pkg);
        if (!to || to === from) continue;
        const kinds = new Set((dep.dep_kinds ?? [{ kind: null }]).map(({ kind }) => kind ?? 'normal'));
        const key = `${from}\0${to}`;
        const known = edges.get(key) ?? { from, to, kinds: new Set() };
        for (const kind of kinds) known.kinds.add(kind);
        edges.set(key, known);
      }
    }
  }
  const byPath = (a, b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0;
  return {
    crates: [...crates.values()].sort(byPath),
    edges: [...edges.values()].map(({ from, to, kinds }) => ({ from, to, dev: !kinds.has('normal') && !kinds.has('build') }))
      .sort((a, b) => a.from === b.from ? (a.to < b.to ? -1 : 1) : a.from < b.from ? -1 : 1),
  };
}

export function render({ crates, edges }) {
  const id = path => crates.find(crate => crate.path === path).name.replace(/[^\w]/g, '_');
  const name = path => crates.find(crate => crate.path === path).name;
  const lines = [begin, '', '```mermaid', 'flowchart LR'];
  // The root workspace first, then the others by directory.
  const groups = [...new Set(crates.map(crate => crate.workspace))].sort((a, b) => a === '.' ? -1 : b === '.' ? 1 : a < b ? -1 : 1);
  for (const workspace of groups) {
    lines.push(`  subgraph ws_${workspace === '.' ? 'root' : workspace.replace(/[^\w]/g, '_')}["${workspace === '.' ? 'root workspace' : workspace}"]`);
    for (const crate of crates.filter(crate => crate.workspace === workspace)) lines.push(`    ${id(crate.path)}["${crate.name}"]`);
    lines.push('  end');
  }
  for (const edge of edges) lines.push(`  ${id(edge.from)} ${edge.dev ? '-.->' : '-->'} ${id(edge.to)}`);
  lines.push('```', '', '| Crate | Directory | Workspace | Depends on | Used by |', '| --- | --- | --- | --- | --- |');
  const list = items => items.length ? items.map(item => `\`${item}\``).join(', ') : '';
  for (const crate of crates) {
    const out = edges.filter(edge => edge.from === crate.path).map(edge => name(edge.to) + (edge.dev ? ' (dev)' : ''));
    const into = edges.filter(edge => edge.to === crate.path).map(edge => name(edge.from) + (edge.dev ? ' (dev)' : ''));
    lines.push(`| \`${crate.name}\` | \`${crate.path}/\` | ${crate.workspace === '.' ? 'root' : `\`${crate.workspace}/\``} | ${list(out)} | ${list(into)} |`);
  }
  lines.push('', end);
  return lines.join('\n');
}

export function replaceGenerated(page, generated) {
  const start = page.indexOf(begin), stop = page.indexOf(end);
  if (start < 0 || stop < start) throw new Error(`${graphPath} needs the generated-section markers`);
  return page.slice(0, start) + generated + page.slice(stop + end.length);
}

function main() {
  const check = process.argv.includes('--check');
  const graph = crateGraph(workspaces.map(workspace => ({ workspace, metadata: metadata(workspace) })));
  const page = readFileSync(root + graphPath, 'utf8');
  const next = replaceGenerated(page, render(graph));
  if (check) {
    if (next !== page) {
      console.error(`${graphPath} does not match the Cargo graph. Run node script/core/dependency-graph.mjs and commit the result.`);
      process.exit(1);
    }
    console.log(`${graphPath} matches the Cargo graph`);
  } else if (next !== page) {
    writeFileSync(root + graphPath, next);
    console.log(`Updated ${graphPath}`);
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) main();
