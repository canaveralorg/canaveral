import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import {
  consolePackage, consoleViolations, coreDependencyViolations, daemonAssetViolations,
  daemonCommandViolations, declaredModules, formatRegistry, kinds, moduleMapViolations, moduleReport,
  networkPeerViolations, parseModuleEntry, persistenceAccessViolations, recordAccessViolations, recordFamilyNames,
  recordFamilyViolations, registryViolations, rustPaths,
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
      node('canaveral-cli', [edge('canaveral-domain', 'dev')]),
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

test('the CLI links no workspace crate but the SDK outside its tests', () => {
  const edge = (pkg, ...kinds) => ({ pkg, dep_kinds: (kinds.length ? kinds : [null]).map(kind => ({ kind })) });
  const packageInfo = name => ({ id: name, name, dependencies: [] });
  const node = (id, deps = []) => ({ id, deps });
  const names = ['canaverald', 'canaveral-cli', 'canaveral-sdk', 'canaveral-domain', 'canaveral-store'];
  const metadata = cli => ({
    workspace_members: names,
    packages: names.map(packageInfo),
    resolve: { nodes: [
      node('canaverald'), node('canaveral-cli', cli), node('canaveral-sdk', [edge('canaveral-domain', 'dev')]),
      node('canaveral-domain'), node('canaveral-store', [edge('canaveral-domain')]),
    ] },
  });
  // A test may check a copy against the domain's original.
  assert.deepEqual(coreDependencyViolations(metadata([
    edge('canaveral-sdk'), edge('canaveral-domain', 'dev'),
  ])), []);
  // A build may not link it, also when a test links it as well.
  for (const cli of [
    [edge('canaveral-sdk'), edge('canaveral-domain')],
    [edge('canaveral-sdk'), edge('canaveral-domain', null, 'dev')],
    [edge('canaveral-sdk'), edge('canaveral-domain', 'dev'), edge('canaveral-store')],
  ]) {
    assert.ok(coreDependencyViolations(metadata(cli)).includes('canaveral-cli depends on canaveral-domain'),
      JSON.stringify(cli));
  }
  // Only the domain, and nothing behind it but the SDK.
  assert.deepEqual(coreDependencyViolations(metadata([edge('canaveral-store', 'dev')])),
    ['canaveral-cli depends on canaveral-store']);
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

const registryMetadata = (manifests, extra = []) => {
  const packages = Object.entries(manifests).map(([directory, dependencies]) => ({
    id: directory,
    name: directory.split('/').pop(),
    manifest_path: `/w/${directory}/Cargo.toml`,
    dependencies: dependencies.map(target => ({ name: target.split('/').pop(), kind: null, path: `/w/${target}` })),
  }));
  return { workspace_root: '/w', workspace_members: packages.map(pkg => pkg.id).concat(extra), packages };
};
const registryKinds = {
  client: ['library', 'sdk'], contract: ['contract'], daemon: ['contract', 'library', 'persistence'],
  library: ['contract', 'library', 'persistence'], persistence: ['contract', 'library'],
  sdk: ['library'], tool: ['contract', 'library'],
};

test('the registry rejects unregistered and stale components and unknown kinds', () => {
  const metadata = registryMetadata({
    'crates/canaverald': ['crates/canaveral-store', 'crates/canaveral-domain'],
    'crates/canaveral-store': ['crates/canaveral-domain'],
    'crates/canaveral-domain': [],
    'crates/canaveral-new': [],
  });
  const registry = {
    components: {
      'apps/console': 'client', 'crates/canaveral-domain': 'library', 'crates/canaveral-gone': 'library',
      'crates/canaveral-store': 'persistence', 'crates/canaverald': 'daemon', 'sdk/rust': 'gadget',
    },
    kinds: registryKinds,
  };
  assert.deepEqual(registryViolations(metadata, null, registry), [
    'crates/canaveral-new is not a registered component',
    'apps/console is registered but has no manifest',
    'crates/canaveral-gone is registered but has no manifest',
    'sdk/rust is registered but has no manifest',
    'sdk/rust has the unknown kind gadget',
  ]);
  const console = consolePackage('/w/apps/console/Cargo.toml', [
    '[package]', 'name = "canaveral-console"', '[dependencies]',
    'canaveral-sdk = { path = "../../sdk/rust", features = ["stored-credentials"] }',
    'gpui = { git = "https://example.invalid/gpui" }', '[dev-dependencies]',
    'canaveral-sdk = { path = "../../sdk/rust" }',
  ].join('\n'));
  assert.deepEqual(console.dependencies.map(dependency => dependency.path), ['/w/sdk/rust', '/w/sdk/rust']);
  metadata.packages.push({ ...registryMetadata({ 'sdk/rust': [] }).packages[0] });
  metadata.workspace_members.push('sdk/rust');
  registry.components['crates/canaveral-new'] = 'library';
  delete registry.components['crates/canaveral-gone'];
  registry.components['sdk/rust'] = 'sdk';
  assert.deepEqual(registryViolations(metadata, console, registry), []);
});

test('the registry rejects an edge its kind does not allow and keeps contracts leaf-only', () => {
  const registry = {
    components: {
      'apps/cli': 'client', 'crates/canaveral-api': 'contract', 'crates/canaveral-api-gen': 'tool',
      'crates/canaveral-domain': 'library', 'crates/canaveral-store': 'persistence',
      'crates/canaveral-wire': 'contract', 'crates/canaverald': 'daemon', 'sdk/rust': 'sdk',
    },
    kinds: registryKinds,
  };
  const today = {
    'apps/cli': ['crates/canaveral-domain', 'sdk/rust'],
    'crates/canaveral-api': ['crates/canaveral-wire'],
    'crates/canaveral-api-gen': [],
    'crates/canaveral-domain': ['crates/canaveral-api'],
    'crates/canaveral-store': ['crates/canaveral-domain'],
    'crates/canaveral-wire': [],
    'crates/canaverald': ['crates/canaveral-store', 'crates/canaveral-domain', 'crates/canaveral-api'],
    'sdk/rust': ['crates/canaveral-domain'],
  };
  assert.deepEqual(registryViolations(registryMetadata(today), null, registry), []);
  const crossing = {
    ...today,
    'apps/cli': ['crates/canaveral-store', 'sdk/rust', 'crates/canaverald'],
    'crates/canaveral-api': ['crates/canaveral-domain', 'crates/canaveral-wire'],
    'crates/canaveral-domain': [],
    'sdk/rust': ['crates/canaveral-api'],
    'crates/canaveral-store': ['crates/canaveral-domain', 'crates/canaveral-api-gen'],
  };
  assert.deepEqual(registryViolations(registryMetadata(crossing), null, registry), [
    'apps/cli (client) depends on crates/canaveral-store (persistence)',
    'apps/cli (client) depends on crates/canaverald (daemon)',
    'crates/canaveral-api (contract) depends on crates/canaveral-domain (library)',
    'crates/canaveral-store (persistence) depends on crates/canaveral-api-gen (tool)',
    'sdk/rust (sdk) depends on crates/canaveral-api (contract)',
  ]);
});

test('the registry rejects component cycles', () => {
  const registry = {
    components: { 'crates/a': 'library', 'crates/b': 'library', 'crates/c': 'library', 'crates/d': 'library' },
    kinds: registryKinds,
  };
  // A crate's development dependency on itself is not a cycle.
  const acyclic = { 'crates/a': ['crates/a', 'crates/b'], 'crates/b': ['crates/c'], 'crates/c': [], 'crates/d': ['crates/c'] };
  assert.deepEqual(registryViolations(registryMetadata(acyclic), null, registry), []);
  const cyclic = { 'crates/a': ['crates/b'], 'crates/b': ['crates/c'], 'crates/c': ['crates/a'], 'crates/d': ['crates/c'] };
  assert.deepEqual(registryViolations(registryMetadata(cyclic), null, registry), [
    'components form a cycle: crates/a -> crates/b -> crates/c -> crates/a',
  ]);
});

test('the committed registry is sorted, one entry per line, with known kinds', () => {
  const text = readFileSync(new URL('./boundaries.json', import.meta.url), 'utf8');
  const registry = JSON.parse(text);
  assert.equal(text, formatRegistry(registry));
  assert.deepEqual(Object.keys(registry.kinds).sort(), [...kinds].sort());
  for (const [kind, allowed] of Object.entries(registry.kinds)) {
    for (const target of allowed) assert.ok(kinds.includes(target), `${kind} allows the unknown kind ${target}`);
  }
  assert.deepEqual(registry.kinds.contract, ['contract']);
  for (const kind of Object.values(registry.components)) assert.ok(kinds.includes(kind), kind);
  assert.equal(formatRegistry({ b: { y: ['b', 'a'], x: 'k' }, a: {} }), '{\n  "a": {},\n  "b": {\n    "x": "k",\n    "y": ["a", "b"]\n  }\n}\n');
});

test('Rust paths are read with their groups, renames and aliases, without comments and strings', () => {
  const source = [
    'use canaveral_domain::{',
    '    persistence::{self, Record as Row},',
    '    Actor, apply::{Plan, Reader},',
    '    // canaveral_domain::Transaction in a comment',
    '};',
    '/* canaveral_domain::RecordKey /* nested */ canaveral_domain::scan_changes */',
    'const TEXT: &str = "canaveral_domain::read_view";',
    'const RAW: &str = r#"canaveral_domain::Record"#;',
    "fn f<'a>(c: char) -> bool { c == '\"' }",
    'fn g() { let _ = canaveral_domain :: Command::Create; canaveral_domain::testing::{a, b}; }',
    'use canaveral_domain as domain;',
    'fn h() { domain::Transaction::begin(); my_canaveral_domain::Record; }',
    'use canaveral_domain::*;',
  ].join('\n');
  assert.deepEqual(rustPaths(source, 'canaveral-domain'), [
    'persistence', 'persistence::Record', 'Actor', 'apply::Plan', 'apply::Reader',
    'Command::Create', 'testing::a', 'testing::b', '*', 'Transaction::begin',
  ]);
  assert.deepEqual(rustPaths('use canaveral_sdk::{self as sdk}; fn f() { sdk::Client::new(); }', 'canaveral_sdk'),
    ['Client::new']);
});

test('only the domain and the persistence component name the raw record layout', () => {
  const registry = {
    components: { 'crates/canaveral-domain': 'library', 'crates/canaveral-store': 'persistence', 'crates/canaverald': 'daemon' },
    recordAccessExceptions: { 'crates/canaverald/src/old.rs': 'CVRL-92' },
  };
  const sources = [
    ['crates/canaveral-domain/src/owner.rs', 'pub fn apply() {} use crate::Record;'],
    ['crates/canaveral-store/src/lib.rs', 'use canaveral_domain::{Record, RecordKey, Transaction};'],
    ['crates/canaverald/src/facade.rs', 'use canaveral_domain::persistence::{Reader, Record, RecordKey};'],
    ['crates/canaverald/src/other.rs', 'use canaveral_domain::{Actor, Command};\nfn f(x: &dyn Reader) {}'],
    ['crates/canaverald/src/old.rs', 'use canaveral_domain::Record;'],
    ['crates/canaverald/src/raw.rs', 'use canaveral_domain::{\n    Actor, Transaction,\n};\nfn f() { canaveral_domain::apply(); canaveral_domain::read_view(); }'],
    ['apps/cli/src/command.rs', 'fn f() { canaveral_domain::scan_changes(); canaveral_domain::RecordKey::Subject; }'],
  ];
  assert.deepEqual(recordAccessViolations(sources, registry), [
    'apps/cli/src/command.rs names canaveral_domain::{RecordKey, scan_changes} outside canaveral_domain::persistence',
    'crates/canaverald/src/raw.rs names canaveral_domain::{Transaction, apply, read_view} outside canaveral_domain::persistence',
  ]);
  // The exception list only shrinks: one whose file no longer offends fails.
  sources[4][1] = 'use canaveral_domain::persistence::Record;';
  registry.recordAccessExceptions['crates/canaverald/src/gone.rs'] = 'later';
  assert.deepEqual(recordAccessViolations(sources.slice(0, 5), registry), [
    'crates/canaverald/src/gone.rs has an exception without an issue ID',
    'crates/canaverald/src/gone.rs is a stale record access exception (later)',
    'crates/canaverald/src/old.rs is a stale record access exception (CVRL-92)',
  ]);
});

test('only the domain and the store name canaveral_domain::persistence outside tests', () => {
  const registry = {
    components: { 'crates/canaveral-domain': 'library', 'crates/canaveral-store': 'persistence', 'crates/canaverald': 'daemon' },
    persistenceAccessExceptions: { 'crates/canaverald/src/port.rs': 'CVRL-92 S5-S8' },
  };
  const sources = [
    ['crates/canaveral-domain/src/lib.rs', 'pub mod persistence;'],
    ['crates/canaveral-store/src/lib.rs', 'use canaveral_domain::persistence::{Reader, Record};'],
    ['crates/canaverald/src/port.rs', 'use canaveral_domain::persistence::Transaction;'],
    ['crates/canaverald/src/grouped.rs', 'use canaveral_domain::{\n    persistence::{self, Reader},\n    Actor,\n};'],
    ['crates/canaverald/src/inline.rs', 'fn f(r: &dyn canaveral_domain::persistence::Reader) {}'],
    ['crates/canaverald/src/clean.rs', 'use canaveral_domain::Actor; // canaveral_domain::persistence::Reader'],
    ['crates/canaverald/src/unit.rs', 'fn f() {}\n#[cfg(test)]\nmod tests { use canaveral_domain::persistence::Record; }'],
    ['crates/canaverald/src/node/renewal_tests.rs', 'use canaveral_domain::persistence::Reader;'],
    ['crates/canaverald/tests/http.rs', 'use canaveral_domain::persistence::Record;'],
  ];
  assert.deepEqual(persistenceAccessViolations(sources, registry), [
    'crates/canaverald/src/grouped.rs names canaveral_domain::persistence outside the domain and the store',
    'crates/canaverald/src/inline.rs names canaveral_domain::persistence outside the domain and the store',
  ]);
  // The exception list only shrinks: one whose file no longer offends fails,
  // and every exception names its issue.
  sources[2][1] = 'use canaveral_domain::Actor;';
  registry.persistenceAccessExceptions['crates/canaverald/src/inline.rs'] = 'later';
  assert.deepEqual(persistenceAccessViolations(sources, registry), [
    'crates/canaverald/src/grouped.rs names canaveral_domain::persistence outside the domain and the store',
    'crates/canaverald/src/inline.rs has an exception without an issue ID',
    'crates/canaverald/src/port.rs is a stale persistence access exception (CVRL-92 S5-S8)',
  ]);
});

test('a module entry names its owners, and its issue when unsplit or an alias', () => {
  assert.deepEqual(parseModuleEntry('identity'), { owners: ['identity'], status: 'mapped' });
  assert.deepEqual(parseModuleEntry('network converted'), { owners: ['network'], status: 'converted' });
  assert.deepEqual(parseModuleEntry('unsplit compute container CVRL-103'),
    { owners: ['compute', 'container'], status: 'unsplit', issue: 'CVRL-103' });
  assert.deepEqual(parseModuleEntry('alias cluster CVRL-95'), { owners: ['cluster'], status: 'alias', issue: 'CVRL-95' });
  for (const value of ['', 'billing', 'identity done', 'identity converted twice', 'unsplit compute CVRL-1',
    'unsplit compute container', 'alias cluster', 'alias cluster network CVRL-95', ['identity']]) {
    assert.equal(typeof parseModuleEntry(value), 'string', JSON.stringify(value));
  }
});

test('declared modules skip tests, comments and nested modules, and list use aliases', () => {
  assert.deepEqual(declaredModules([
    'mod apply;', '#[cfg(doctest)]', 'mod fixtures;', 'pub mod network;', 'pub(crate) mod store {', '    mod inner;', '}',
    '// mod commented;', 'const S: &str = "mod quoted;";', 'mod cluster_tests;', '#[cfg(test)]', 'mod tests {}',
    'use container::placement as remote_service;', 'pub use rfb::{Frame as Image};', 'use a::b;',
  ].join('\n')), {
    modules: ['apply', 'fixtures', 'network', 'store'],
    aliases: ['remote_service'],
  });
});

const moduleFiles = () => new Map([
  ['crates/canaveral-domain/src/lib.rs', 'mod apply;\nmod cluster;\nmod identity;\nmod lease { pub(crate) use crate::cluster::protected::*; }'],
  ['crates/canaveral-domain/src/apply.rs', 'mod storage;\nmod network;\nuse network as old_network;'],
  ['crates/canaveral-domain/src/apply/storage.rs', 'use crate::apply::network::Handler;'],
  ['crates/canaveral-domain/src/apply/network.rs', 'mod hostname;\npub use hostname::Handler;'],
  ['crates/canaveral-domain/src/apply/network/hostname.rs', 'pub struct Handler;'],
  ['crates/canaveral-domain/src/cluster/mod.rs', 'pub(crate) mod protected;\npub use protected::Permit;\nuse crate::identity::Actor;'],
  ['crates/canaveral-domain/src/cluster/protected.rs', 'pub struct Permit;'],
  ['crates/canaveral-domain/src/identity.rs', 'mod policy;\npub use policy::Actor;\n#[cfg(test)]\nmod tests { use crate::cluster::protected::Permit; }'],
  ['crates/canaveral-domain/src/identity/policy.rs', 'pub struct Actor;'],
  ['crates/canaveral-domain/src/identity/policy_tests.rs', 'use crate::cluster::protected::Permit;'],
  ['crates/canaverald/src/lib.rs', 'mod api;'],
  ['crates/canaverald/src/api.rs', ''],
  ['crates/canaverald/src/main.rs', 'mod local_cli;\nmod tests {}'],
  ['crates/canaverald/src/local_cli.rs', ''],
]);
const moduleMap = () => ({
  'canaveral-domain::apply': 'foundation',
  'canaveral-domain::apply::network': 'network converted',
  'canaveral-domain::apply::old_network': 'alias network CVRL-99',
  'canaveral-domain::apply::storage': 'storage converted',
  'canaveral-domain::cluster': 'cluster converted',
  'canaveral-domain::identity': 'identity converted',
  'canaveral-domain::lease': 'alias cluster CVRL-95',
  'canaverald::api': 'unsplit foundation network CVRL-105',
  'canaverald-bin::local_cli': 'lifecycle',
});

test('every module below a crate root or an expanded module has one owner', () => {
  assert.deepEqual(moduleMapViolations(moduleFiles(), moduleMap()), []);
  const files = moduleFiles();
  files.set('crates/canaveral-domain/src/lib.rs', 'mod apply;\nmod cluster;\nmod identity;\nmod ingress;');
  files.set('crates/canaveral-domain/src/apply.rs', 'mod storage;\nmod network;\nmod ephemeral;');
  const map = { ...moduleMap(), 'canaveral-domain::gone': 'network', 'canaverald::api': 'unsplit network CVRL-105',
    'canaverald::api::input': 'foundation', 'canaveral-domain': 'foundation', 'billing::x': 'storage' };
  assert.deepEqual(moduleMapViolations(files, map), [
    'billing::x is not below a mapped crate root (canaveral-domain, canaverald, canaverald-bin)',
    'canaveral-domain is not below a mapped crate root (canaveral-domain, canaverald, canaverald-bin)',
    'canaveral-domain::apply::ephemeral is not mapped to an owner',
    'canaveral-domain::apply::old_network is mapped but no longer declared',
    'canaveral-domain::gone is mapped but no longer declared',
    'canaveral-domain::ingress is not mapped to an owner',
    'canaveral-domain::lease is mapped but no longer declared',
    'canaverald::api has a malformed module entry "unsplit network CVRL-105": unsplit needs two or more known owners',
    'canaverald::api::input is mapped but no longer declared',
  ]);
});

test('a converted module reaches its peers only through their published roots', () => {
  const files = moduleFiles();
  files.set('crates/canaveral-domain/src/apply/storage.rs', 'use crate::{apply::network::hostname::Handler, cluster::Permit};');
  files.set('crates/canaveral-domain/src/identity/policy.rs', 'pub struct Actor;\nfn f() { crate::cluster::protected::check(); }');
  assert.deepEqual(moduleMapViolations(files, moduleMap()), [
    'crates/canaveral-domain/src/apply/storage.rs in converted canaveral-domain::apply::storage reaches crate::apply::network::hostname instead of the root of canaveral-domain::apply::network',
    'crates/canaveral-domain/src/identity/policy.rs in converted canaveral-domain::identity reaches crate::cluster::protected instead of the root of canaveral-domain::cluster',
  ]);
  // A module that is only mapped is not held to the rule yet.
  const map = moduleMap();
  map['canaveral-domain::identity'] = 'identity';
  map['canaveral-domain::apply::storage'] = 'storage';
  assert.deepEqual(moduleMapViolations(files, map), []);
});

test('the module report lists every module with its status and owners', () => {
  const report = moduleReport({ 'canaverald::api': 'unsplit foundation network CVRL-105', 'canaveral-domain::cluster': 'cluster converted' });
  assert.equal(report, [
    'Module                     Status              Owner',
    'canaveral-domain::cluster  converted           cluster',
    'canaverald::api            unsplit (CVRL-105)  foundation, network',
    '',
    '2 modules: cluster 1, foundation 1, network 1',
  ].join('\n'));
});

test('Network files stay out of Container and Cluster internals', () => {
  const domain = 'crates/canaveral-domain/src/';
  const files = () => new Map([
    [`${domain}apply/network/ingress/projection.rs`, 'use crate::apply::network::ports;\nfn f() { ports::ready(); }'],
    [`${domain}apply/network/ports.rs`, 'fn g() { current_node(); let _ = RecordKey::OrganisationGrant(a, b); }'],
    [`${domain}apply/project_endpoints.rs`, 'fn h() {}'],
    [`${domain}apply/endpoint_projection.rs`, 'use crate::network::EndpointCandidate;\nfn k() { readiness::ready_set(); }'],
    [`${domain}apply/container/readiness.rs`, 'pub fn ready() {}'],
  ]);
  assert.deepEqual(networkPeerViolations(files()), []);
  // A Network file that imports Container readiness, even through the
  // permanent alias, fails.
  const seeded = files();
  seeded.set(`${domain}apply/network/ingress/projection.rs`,
    'use crate::apply::container::readiness::ready_set;');
  seeded.set(`${domain}network/mesh.rs`, 'use crate::apply::permanent::service::ready;');
  seeded.set(`${domain}apply/project_network.rs`, 'fn f() { remote_service::eligible(); mutation::cluster::x(); }');
  assert.deepEqual(networkPeerViolations(seeded), [
    `${domain}apply/network/ingress/projection.rs is Network and names container::readiness`,
    `${domain}apply/project_network.rs is Network and names remote_service::`,
    `${domain}network/mesh.rs is Network and names permanent::service`,
  ]);
  // Identity keys and Cluster helpers belong to ports.rs alone.
  const keys = files();
  keys.set(`${domain}apply/network/ingress.rs`, 'fn f() { node_ledger(); }');
  keys.set(`${domain}apply/network/hostname.rs`, 'fn f() { reader.get(&RecordKey::ProjectGrant(p, id)); }');
  assert.deepEqual(networkPeerViolations(keys), [
    `${domain}apply/network/hostname.rs reads the Identity key RecordKey::ProjectGrant outside ${domain}apply/network/ports.rs`,
    `${domain}apply/network/ingress.rs calls the Cluster helper node_ledger outside ${domain}apply/network/ports.rs`,
  ]);
  // Only the endpoint composition combines readiness with Network.
  const combined = files();
  combined.set(`${domain}apply/permanent.rs`, 'use crate::network::EndpointCandidate;\nfn f() { readiness::ready(); }');
  assert.deepEqual(networkPeerViolations(combined), [
    `${domain}apply/permanent.rs combines Container readiness with Network outside ${domain}apply/endpoint_projection.rs`,
  ]);
  // Test code is held to nothing.
  const tests = files();
  tests.set(`${domain}apply/network/ingress.rs`, 'fn a() {}\n#[cfg(test)]\nmod tests { use crate::apply::container::readiness; }');
  tests.set(`${domain}apply/network/hostname/tests.rs`, 'use crate::apply::container::placement;');
  assert.deepEqual(networkPeerViolations(tests), []);
});

test('the committed module map and persistence exceptions are well formed', () => {
  const registry = JSON.parse(readFileSync(new URL('./boundaries.json', import.meta.url), 'utf8'));
  assert.ok(Object.keys(registry.modules).length > 0);
  for (const [key, value] of Object.entries(registry.modules)) {
    assert.equal(typeof parseModuleEntry(value), 'object', `${key}: ${value}`);
  }
  assert.equal('recordAccessExceptions' in registry, false);
  for (const issue of Object.values(registry.persistenceAccessExceptions)) assert.match(issue, /^CVRL-\d+/);
});

const familyRegistry = () => ({
  modules: {
    'canaveral-domain::apply::identity': 'identity converted',
    'canaveral-domain::apply::network': 'network converted',
    'canaveral-domain::identity': 'identity converted',
  },
  recordFamilies: {
    LeaseCredential: 'canaveral-domain::apply::identity',
    Session: 'canaveral-domain::apply::identity',
    Setup: 'canaveral-domain::apply::identity',
  },
  recordFamilyExceptions: {},
});

test('a record family is named only in its owner\'s files', () => {
  const files = new Map([
    ['crates/canaveral-domain/src/apply/network/hostname.rs',
      'fn f(r: &dyn Reader) { r.get(&RecordKey::Session(v)); }'],
    ['crates/canaveral-domain/src/apply/identity.rs', 'fn f() { RecordKey::Session(v); }'],
    ['crates/canaveral-domain/src/apply/identity/session.rs', 'fn f() { RecordKey::Setup(v); }'],
    ['crates/canaveral-domain/src/identity/credentials.rs', 'fn f() { RecordKey::Session(v); }'],
    // Peers use Identity's decisions and queries, never its records.
    ['crates/canaveral-domain/src/apply/network/ports.rs',
      'fn f(g: identity::Grant<\'_>) { identity::project_membership(r, i, p); identity::authorize(r, i, a, t); }'],
    // Tests, persistence and the definition of RecordKey are exempt.
    ['crates/canaveral-domain/src/apply/network_tests.rs', 'fn f() { RecordKey::Session(v); }'],
    ['crates/canaveral-domain/src/apply/remote_service_tests/x.rs', 'fn f() { RecordKey::Session(v); }'],
    ['crates/canaveral-domain/src/persistence.rs', 'fn f() { RecordKey::Session(v); }'],
    ['crates/canaveral-domain/src/apply.rs', 'pub enum RecordKey { Session(Verifier) }\nfn f() { RecordKey::Setup(v); }'],
    ['crates/canaveral-domain/src/apply/network/ingress.rs',
      'fn f() {}\n#[cfg(test)]\nmod tests { fn g() { RecordKey::Session(v); } }'],
    // A family nobody registered is out of scope.
    ['crates/canaveral-domain/src/apply/network/budget.rs', 'fn f() { RecordKey::IngressBudget(p); }'],
    ['crates/canaverald/src/api.rs', 'fn f() { RecordKey::Session(v); }'],
  ]);
  assert.deepEqual(recordFamilyViolations(files, familyRegistry()), [
    'crates/canaveral-domain/src/apply/network/hostname.rs names the record family RecordKey::Session, which canaveral-domain::apply::identity owns',
  ]);
});

test('record family imports through use groups and aliases are caught', () => {
  assert.deepEqual([...recordFamilyNames('use RecordKey::{Session, Setup as S};')].sort(), ['Session', 'Setup']);
  assert.deepEqual([...recordFamilyNames('use crate::apply::RecordKey::{self, LeaseCredential};')],
    ['LeaseCredential']);
  assert.deepEqual([...recordFamilyNames('use super::RecordKey as K;\nfn f() { K::Setup(v); }')].sort(), ['Setup']);
  assert.deepEqual([...recordFamilyNames('// RecordKey::Session\nfn f() { "RecordKey::Setup"; }')], []);
  const files = new Map([
    ['crates/canaveral-domain/src/apply/network.rs', 'use crate::RecordKey::{Session, Subject};'],
    ['crates/canaveral-domain/src/apply/storage.rs', 'use RecordKey as K;\nfn f() { K::Setup(v); }'],
  ]);
  assert.deepEqual(recordFamilyViolations(files, familyRegistry()), [
    'crates/canaveral-domain/src/apply/network.rs names the record family RecordKey::Session, which canaveral-domain::apply::identity owns',
    'crates/canaveral-domain/src/apply/storage.rs names the record family RecordKey::Setup, which canaveral-domain::apply::identity owns',
  ]);
});

test('a stale or unnumbered record family exception fails', () => {
  const registry = familyRegistry();
  registry.recordFamilyExceptions = {
    'crates/canaveral-domain/src/apply/scope.rs Session': 'CVRL-92',
    'crates/canaveral-domain/src/apply/scope.rs Setup': 'CVRL-92',
    'crates/canaveral-domain/src/apply/storage.rs Session': 'later',
  };
  const files = new Map([
    ['crates/canaveral-domain/src/apply/scope.rs', 'fn f() { RecordKey::Session(v); }'],
    ['crates/canaveral-domain/src/apply/storage.rs', 'fn f() { RecordKey::Session(v); }'],
  ]);
  assert.deepEqual(recordFamilyViolations(files, registry), [
    'crates/canaveral-domain/src/apply/scope.rs Setup is a stale record family exception (CVRL-92)',
    'crates/canaveral-domain/src/apply/storage.rs Session has an exception without an issue ID',
  ]);
  registry.recordFamilies.Session = 'canaveral-domain::apply::missing';
  assert.ok(recordFamilyViolations(files, registry)
    .includes('record family Session names canaveral-domain::apply::missing, which is not a module with one owner'));
  const committed = JSON.parse(readFileSync(new URL('./boundaries.json', import.meta.url), 'utf8'));
  for (const issue of Object.values(committed.recordFamilyExceptions)) assert.match(issue, /^CVRL-\d+$/);
  for (const module of Object.values(committed.recordFamilies)) assert.ok(module in committed.modules, module);
});
