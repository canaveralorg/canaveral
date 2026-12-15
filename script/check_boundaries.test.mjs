import { spawnSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import {
  consoleViolations, coreDependencyViolations, daemonAssetViolations, daemonCommandViolations,
  sdkViolations,
} from './check_boundaries.mjs';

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

test('clients reach the API only through the SDK', () => {
  const dependency = (name, kind = null, features = []) => ({ name, kind, features });
  const packageInfo = (name, dependencies = []) => ({ id: name, name, dependencies });
  const client = { metadata: { canaveral: { component: 'client' } } };
  const cli = packageInfo('canaveral-cli', [dependency('canaveral-domain'), dependency('canaveral-sdk')]);
  const sdk = { ...packageInfo('canaveral-sdk', [
    dependency('reqwest'), dependency('tokio-tungstenite'),
    dependency('canaveral-domain', 'dev'), dependency('canaveral-sdk', 'dev'),
  ]), ...client };
  const program = { ...packageInfo('future-program', [dependency('canaveral-sdk')]), ...client };
  const packages = [cli, sdk, program, packageInfo('canaveral-domain'), packageInfo('reqwest'),
    packageInfo('canaveral-container', [dependency('reqwest')])];
  const metadata = { packages, workspace_members: packages.map(pkg => pkg.id).filter(id => id !== 'reqwest') };
  const transport = 'use reqwest::Client;\nuse tokio_tungstenite::WebSocketStream;';
  const sources = [
    ['sdk/rust/src/transport/http.rs', transport],
    ['sdk/rust/src/client.rs', '// reqwest stays in the transport.\nuse crate::transport::Transport;'],
  ];
  assert.deepEqual(sdkViolations(metadata, sources), []);

  // A test that builds its own requests counts too.
  cli.dependencies.push(dependency('reqwest', 'dev'), dependency('hyper-util', null, ['client-legacy']));
  program.dependencies.push(dependency('tokio-tungstenite'));
  sdk.dependencies.push(dependency('canaveral-domain'));
  sources.push(['sdk/rust/src/watch.rs', transport]);
  assert.deepEqual(sdkViolations(metadata, sources), [
    'canaveral-cli depends on hyper-util instead of reaching the API through canaveral-sdk',
    'canaveral-cli depends on reqwest instead of reaching the API through canaveral-sdk',
    'canaveral-sdk depends on canaveral-domain',
    'future-program depends on tokio-tungstenite instead of reaching the API through canaveral-sdk',
    'sdk/rust/src/watch.rs uses an HTTP or WebSocket library outside sdk/rust/src/transport/http.rs',
  ]);
  metadata.workspace_members = ['canaveral-cli'];
  assert.throws(() => sdkViolations(metadata, sources), /Missing core package canaveral-sdk/);
});

test('no client opens a connection or names an unlisted HTTP library', () => {
  const dependency = (name, kind = null, features = []) => ({ name, kind, features });
  const packageInfo = (name, dependencies = []) => ({ id: name, name, dependencies });
  const client = { metadata: { canaveral: { component: 'client' } } };
  const cli = packageInfo('canaveral-cli', [dependency('canaveral-sdk')]);
  const sdk = { ...packageInfo('canaveral-sdk'), ...client };
  const packages = [cli, sdk];
  const metadata = { packages, workspace_members: packages.map(pkg => pkg.id) };
  const tests = '#[cfg(test)]\nmod tests {\n    use tokio::net::TcpListener;\n    fn f() { let _ = std::net::TcpStream::connect("x"); }\n}\n';
  const allowed = [
    ['apps/cli/src/cli.rs', `enum Failure { ControlLeader(std::net::SocketAddr) }\n${tests}`],
  ];
  const sdkSources = [['sdk/rust/src/lib.rs', 'mod transport;\npub use error::TransportError;']];
  assert.deepEqual(sdkViolations(metadata, sdkSources, allowed), []);

  cli.dependencies.push(dependency('ureq'), dependency('reqwest-middleware'), dependency('hyper', null, ['server']));
  const clientSources = [
    ...allowed,
    ['apps/cli/src/raw.rs', 'use std::net::{SocketAddr, TcpStream};'],
    ['apps/cli/src/tokio.rs', 'let socket = tokio::net::TcpStream::connect(address).await?;'],
    ['apps/cli/src/library.rs', 'let client = ureq::agent();'],
  ];
  const exposed = [
    ['sdk/rust/src/lib.rs', 'pub mod transport;'],
    ['sdk/rust/src/client.rs', 'pub use reqwest::Client as HttpClient;'],
    ['sdk/rust/src/stream.rs', 'use std::net::UdpSocket;'],
  ];
  assert.deepEqual(sdkViolations(metadata, exposed, clientSources), [
    'apps/cli/src/library.rs opens a connection instead of reaching the API through canaveral-sdk',
    'apps/cli/src/raw.rs opens a connection instead of reaching the API through canaveral-sdk',
    'apps/cli/src/tokio.rs opens a connection instead of reaching the API through canaveral-sdk',
    'canaveral-cli depends on hyper instead of reaching the API through canaveral-sdk',
    'canaveral-cli depends on reqwest-middleware instead of reaching the API through canaveral-sdk',
    'canaveral-cli depends on ureq instead of reaching the API through canaveral-sdk',
    'sdk/rust/src/client.rs exposes the transport or its library',
    'sdk/rust/src/client.rs uses an HTTP or WebSocket library outside sdk/rust/src/transport/http.rs',
    'sdk/rust/src/lib.rs exposes the transport or its library',
    'sdk/rust/src/stream.rs uses an HTTP or WebSocket library outside sdk/rust/src/transport/http.rs',
  ]);
});

test('the Console reaches the API only through the SDK', () => {
  const manifest = [
    '[workspace]', '', '[package]', 'name = "canaveral-console"', '',
    '[dependencies]', 'gpui-kit = "~1.0"', '', '[dev-dependencies]', 'image = "0.25"',
  ].join('\n');
  const model = ['apps/console/src/model.rs', 'pub struct Model;\n#[cfg(test)]\nmod tests { use std::net::TcpListener; }'];
  assert.deepEqual(consoleViolations(manifest, [model]), []);

  const named = [
    manifest,
    '[dependencies.tungstenite]', 'version = "0.29"',
    "[target.'cfg(unix)'.dependencies]", 'http = { package = "reqwest", version = "0.12" }',
    '[build-dependencies]', 'hyper-util = "0.1"',
  ].join('\n');
  assert.deepEqual(consoleViolations(named, [
    model,
    ['apps/console/src/shell.rs', 'let address: std::net::SocketAddr = text.parse()?;'],
    ['apps/console/src/kit/fetch.rs', 'reqwest::get(url)'],
  ]), [
    'apps/console depends on hyper-util',
    'apps/console depends on reqwest',
    'apps/console depends on tungstenite',
    'apps/console/src/kit/fetch.rs opens a connection instead of reaching the API through canaveral-sdk',
    'apps/console/src/shell.rs opens a connection instead of reaching the API through canaveral-sdk',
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
  ]);
});

test('boundary runner reports when cargo is missing', () => {
  const result = spawnSync(process.execPath, [fileURLToPath(new URL('./check_boundaries.mjs', import.meta.url))], { env: { ...process.env, PATH: '' }, encoding: 'utf8' });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /Cargo is required to check the core boundary. Add cargo to PATH/);
  assert.doesNotMatch(result.stderr, /ENOENT/);
});
