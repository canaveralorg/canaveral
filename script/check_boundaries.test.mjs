import { spawnSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { coreDependencyViolations, daemonAssetViolations, daemonCommandViolations } from './check_boundaries.mjs';

test('core boundaries reject indirect internal crates and daemon HTTP clients', () => {
  const dependency = (name, kind = null, features = []) => ({ name, kind, features });
  const edge = (pkg, kind = null) => ({ pkg, dep_kinds: [{ kind }] });
  const packageInfo = (name, dependencies = []) => ({ id: name, name, dependencies });
  const node = (id, deps = []) => ({ id, deps });
  const metadata = {
    workspace_members: ['canaverald', 'canaveral-cli', 'canaveral-domain', 'canaveral-container',
      'canaveral-new-internal', 'canaveral-mcp', 'future-program'],
    packages: [
      packageInfo('canaverald', [dependency('hyper', null, ['server']), dependency('reqwest', 'dev')]),
      packageInfo('canaveral-cli'), packageInfo('canaveral-domain'), packageInfo('canaveral-container'),
      packageInfo('reqwest'), packageInfo('canaveral-new-internal'), packageInfo('canaveral-mcp'),
      { ...packageInfo('future-program'), metadata: { canaveral: { component: 'client' } } },
    ],
    resolve: { nodes: [
      node('canaverald', [edge('canaveral-container'), edge('reqwest', 'dev')]),
      node('canaveral-cli', [edge('canaveral-domain')]),
      node('canaveral-container', [edge('reqwest')]),
      node('canaveral-domain'), node('reqwest'), node('canaveral-new-internal'),
      node('canaveral-mcp'), node('future-program'),
    ] },
  };
  // Workspace-unified client features and OCI requests are outside the
  // direct daemon dependency check.
  metadata.resolve.nodes.push({ ...node('hyper'), features: ['client', 'server'] });
  metadata.resolve.nodes[0].deps.push(edge('hyper'));
  assert.deepEqual(coreDependencyViolations(metadata), []);
  metadata.packages[0].dependencies.push(dependency('hyper-util', null, ['client-legacy']));
  const transport = ['crates/canaverald/src/acme/transport.rs', 'use hyper_util::client::legacy::Client;'];
  assert.deepEqual(coreDependencyViolations(metadata, [transport]), []);
  assert.deepEqual(coreDependencyViolations(metadata, [transport, ['api.rs', transport[1]]]),
    ['api.rs uses the ACME HTTP client outside its adapter']);
  metadata.packages[0].dependencies.pop();
  metadata.packages[0].dependencies.push(dependency('reqwest'), dependency('hyper-util', null, ['client-legacy']), dependency('tokio-tungstenite'));
  metadata.resolve.nodes[0].deps.push(edge('canaveral-cli', 'build'), edge('canaveral-mcp'), edge('future-program'));
  metadata.resolve.nodes[3].deps.push(edge('canaveral-new-internal'));
  assert.deepEqual(coreDependencyViolations(metadata), [
    'canaveral-cli depends on canaveral-new-internal',
    'canaverald depends on canaveral-cli',
    'canaverald depends on canaveral-mcp',
    'canaverald depends on future-program',
    'canaverald has an HTTP client dependency on hyper-util',
    'canaverald has an HTTP client dependency on reqwest',
    'canaverald has an HTTP client dependency on tokio-tungstenite',
  ]);
});

test('daemon boundary rejects API subcommands', () => {
  assert.deepEqual(daemonCommandViolations('enum Operation {\n    Join(Join),\n}'), []);
  assert.deepEqual(daemonCommandViolations('enum Operation {\n    Node {\n        command: Node,\n    },\n    Volume(Volume),\n}'), [
    'canaverald declares non-local command Node',
    'canaverald declares non-local command Volume',
  ]);
});

test('daemon boundary rejects static asset serving and embedding', () => {
  const pkg = { features: { installer: [] }, dependencies: [] };
  assert.deepEqual(daemonAssetViolations(pkg, [['src/api.rs', 'router.nest("/api/v1", api)']]), []);
  pkg.features['embedded-dashboard'] = [];
  pkg.dependencies.push({ name: 'tower-http', kind: null, features: ['fs'] });
  for (const name of ['axum-embed', 'memory-serve', 'static_files']) {
    pkg.dependencies.push({ name, kind: null });
  }
  const sources = [
    ['src/api.rs', 'router.fallback_service(ServeDir::new(dir))'],
    ['src/dashboard.rs', 'fn load() {}'],
    ['src/ui.rs', 'const PAGE: &str = include_str!("index.html");'],
    ['src/generated.rs', 'static DATA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/packed"));'],
    ['src/generated_text.rs', 'static DATA: &str = include_str!(concat!(env!("OUT_DIR"), "/packed"));'],
    ['src/archive.rs', 'static DATA: &str = include_str!("assets.zip");'],
    ['build.rs', 'let dir = env::var("CANAVERAL_DASHBOARD_DIST");'],
  ];
  assert.deepEqual(daemonAssetViolations(pkg, sources), [
    'canaverald declares a dashboard feature',
    'canaverald depends on tower-http for static assets',
    'canaverald depends on axum-embed for static assets',
    'canaverald depends on memory-serve for static assets',
    'canaverald depends on static_files for static assets',
    'src/api.rs embeds or serves static assets',
    'src/dashboard.rs embeds or serves static assets',
    'src/ui.rs embeds or serves static assets',
    'src/generated.rs embeds or serves static assets',
    'src/generated_text.rs embeds or serves static assets',
    'src/archive.rs embeds or serves static assets',
    'build.rs embeds or serves static assets',
  ]);
});

test('boundary runner reports when cargo is missing', () => {
  const result = spawnSync(process.execPath, [fileURLToPath(new URL('./check_boundaries.mjs', import.meta.url))], { env: { ...process.env, PATH: '' }, encoding: 'utf8' });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /Cargo is required to check the core boundary. Add cargo to PATH/);
  assert.doesNotMatch(result.stderr, /ENOENT/);
});
