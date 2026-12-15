import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { before, describe, test } from 'node:test';
import {
  consolePackage, consoleViolations, contractProbeViolations, coreDependencyViolations, daemonAssetViolations, startupPolicyViolations,
  daemonCommandViolations, declaredModules, formatRegistry, kinds, moduleMapViolations, moduleReport,
  networkPeerViolations, parseModuleEntry, persistenceAccessViolations, recordAccessViolations, recordFamilyNames,
  recordFamilyViolations, registryViolations, rustPaths,
  sdkViolations, vmDriverViolations, parseComponent, ownerGraph, ownerGraphViolations, ownerDocDrift, documentedOwnerGraph, cyclesOf,
  ownerOrderViolations, parseOwnerRank,
  moduleRuleFindings, moduleRuleViolations, completeViolations, conversionReport, checkRepository, cargoMetadata, owners,
} from './check-boundaries.mjs';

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
  const names = ['canaverald', 'canaveral-cli', 'canaveral-sdk', 'canaveral-domain', 'canaveral-store', 'canaveral-api'];
  const metadata = cli => ({
    workspace_members: names,
    packages: names.map(packageInfo),
    resolve: { nodes: [
      node('canaverald'), node('canaveral-cli', cli), node('canaveral-sdk', [edge('canaveral-domain', 'dev')]),
      node('canaveral-domain', [edge('canaveral-api')]), node('canaveral-store', [edge('canaveral-domain')]),
      node('canaveral-api'),
    ] },
  });
  // A test may check a copy against the domain's original.
  // The contract crate the domain links comes with it.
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
  // A build may not link the contract crate either.
  assert.deepEqual(coreDependencyViolations(metadata([edge('canaveral-sdk'), edge('canaveral-api')])),
    ['canaveral-cli depends on canaveral-api']);
  // Only the domain, and nothing behind it but the SDK.
  assert.deepEqual(coreDependencyViolations(metadata([edge('canaveral-store', 'dev')])),
    ['canaveral-cli depends on canaveral-store']);
});

test('the CLI reaches an owner crate only behind the domain', () => {
  const edge = (pkg, ...kinds) => ({ pkg, dep_kinds: (kinds.length ? kinds : [null]).map(kind => ({ kind })) });
  const node = (id, deps = []) => ({ id, deps });
  const owner = 'canaveral-domain-foundation';
  const names = ['canaverald', 'canaveral-cli', 'canaveral-sdk', 'canaveral-domain', 'canaveral-api', owner];
  const metadata = cli => ({
    workspace_members: names,
    packages: names.map(name => ({
      id: name, name, dependencies: [],
      ...(name === owner ? { metadata: { canaveral: { component: 'owner' } } } : {}),
    })),
    resolve: { nodes: [
      node('canaverald'), node('canaveral-cli', cli), node('canaveral-sdk'),
      node('canaveral-domain', [edge('canaveral-api'), edge(owner)]), node('canaveral-api'), node(owner),
    ] },
  });
  // The domain's own owner crates come with a test's link to the domain.
  assert.deepEqual(coreDependencyViolations(metadata([
    edge('canaveral-sdk'), edge('canaveral-domain', 'dev'),
  ])), []);
  // A direct link to an owner crate is refused, in a build or a test.
  for (const kind of [null, 'dev']) {
    assert.deepEqual(coreDependencyViolations(metadata([
      edge('canaveral-sdk'), edge(owner, kind), edge('canaveral-domain', 'dev'),
    ])), [`canaveral-cli depends on ${owner}`], String(kind));
    assert.deepEqual(coreDependencyViolations(metadata([
      edge('canaveral-sdk'), edge('canaveral-domain', 'dev'), edge(owner, kind),
    ])), [`canaveral-cli depends on ${owner}`], String(kind));
  }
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
  const result = spawnSync(process.execPath, [fileURLToPath(new URL('./check-boundaries.mjs', import.meta.url))], { env: { ...process.env, PATH: '' }, encoding: 'utf8' });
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
  sdk: ['library'], test: ['contract', 'tool'], tool: ['contract', 'library'],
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

test('startup and transport name no policy', () => {
  const seed = (file, source) => startupPolicyViolations([[`crates/canaverald/src/${file}`, source]]);
  assert.deepEqual(seed('transport.rs', 'fn serve() { let who = Principal::Anonymous; }'), [
    'crates/canaverald/src/transport.rs names policy (Principal); decide it in the API or an owner',
  ]);
  assert.deepEqual(seed('config/compose.rs', 'if require_operator(&actor) {}').length, 1);
  assert.deepEqual(seed('config/compose/serve.rs', 'if require_operator(&actor) {}').length, 1);
  assert.deepEqual(seed('main.rs', 'let a = Action::Read;').length, 1);
  assert.deepEqual(seed('config.rs', 'fn f(role: ProjectRole) {}').length, 1);
  assert.deepEqual(seed('local_cli.rs', 'x.authorise(y);').length, 1);
  // Clap's ArgAction is not policy, nor is a comment, a test or another file.
  assert.deepEqual(seed('local_cli.rs', '#[arg(action = clap::ArgAction::Set)] flag: String'), []);
  assert.deepEqual(seed('transport.rs', '// the API decides Visibility and authorise\nfn serve() {}'), []);
  assert.deepEqual(seed('transport.rs', '#[cfg(test)] mod tests { fn t() { let _ = Visibility::Open; } }'), []);
  assert.deepEqual(seed('api.rs', 'fn f() { authorise(); Principal::A; }'), []);
});

test('the API contract is server-only: the daemon and the domain may use it, clients and the SDK may not', () => {
  const registry = {
    components: {
      'apps/cli': 'client', 'crates/canaveral-api': 'contract', 'crates/canaveral-domain': 'library',
      'crates/canaverald': 'daemon', 'sdk/rust': 'sdk',
    },
    kinds: registryKinds,
  };
  const edges = {
    'apps/cli': ['sdk/rust'], 'crates/canaveral-api': [], 'crates/canaveral-domain': ['crates/canaveral-api'],
    'crates/canaverald': ['crates/canaveral-api', 'crates/canaveral-domain'], 'sdk/rust': [],
  };
  assert.deepEqual(registryViolations(registryMetadata(edges), null, registry), []);
  assert.deepEqual(registryViolations(registryMetadata({
    ...edges, 'apps/cli': ['crates/canaveral-api'], 'sdk/rust': ['crates/canaveral-api'],
  }), null, registry), [
    'apps/cli (client) depends on crates/canaveral-api (contract)',
    'sdk/rust (sdk) depends on crates/canaveral-api (contract)',
  ]);
  assert.deepEqual(registryViolations(registryMetadata({
    ...edges, 'crates/canaveral-api': ['crates/canaveral-domain'], 'crates/canaveral-domain': [],
  }), null, registry), ['crates/canaveral-api (contract) depends on crates/canaveral-domain (library)']);
});

test('the contract probe is test-only: nothing depends on it and the real contract never holds its path', () => {
  const registry = {
    components: {
      'apps/cli': 'client', 'crates/canaveral-api': 'contract', 'crates/canaveral-api-gen': 'tool',
      'crates/canaveral-contract-probe': 'test', 'crates/canaverald': 'daemon', 'sdk/rust': 'sdk',
    },
    kinds: registryKinds,
  };
  const edges = {
    'apps/cli': ['sdk/rust'], 'crates/canaveral-api': [], 'crates/canaveral-api-gen': [],
    'crates/canaveral-contract-probe': ['crates/canaveral-api', 'crates/canaveral-api-gen'],
    'crates/canaverald': ['crates/canaveral-api'], 'sdk/rust': [],
  };
  const contract = 'paths:\n  /installation:\n    get:\n      operationId: getInstallation\n';
  assert.deepEqual(registryViolations(registryMetadata(edges), null, registry), []);
  assert.deepEqual(contractProbeViolations(registryMetadata(edges), contract), []);
  // Seeded: the daemon, the CLI and the SDK each depend on the probe.
  const seeded = registryMetadata({
    ...edges,
    'apps/cli': ['sdk/rust', 'crates/canaveral-contract-probe'],
    'crates/canaverald': ['crates/canaveral-api', 'crates/canaveral-contract-probe'],
    'sdk/rust': ['crates/canaveral-contract-probe'],
  });
  assert.deepEqual(registryViolations(seeded, null, registry), [
    'apps/cli (client) depends on crates/canaveral-contract-probe (test)',
    'crates/canaverald (daemon) depends on crates/canaveral-contract-probe (test)',
    'sdk/rust (sdk) depends on crates/canaveral-contract-probe (test)',
  ]);
  assert.deepEqual(contractProbeViolations(seeded, contract), [
    'cli depends on canaveral-contract-probe, which is test-only',
    'canaverald depends on canaveral-contract-probe, which is test-only',
    'rust depends on canaveral-contract-probe, which is test-only',
  ]);
  // Seeded: the probe's path in the real contract.
  assert.deepEqual(contractProbeViolations(registryMetadata(edges), `${contract}  /contract-probe:\n    get:\n`), [
    'api/openapi.yaml holds the contract probe path /contract-probe',
  ]);
  assert.deepEqual(contractProbeViolations(registryMetadata(edges), readFileSync(new URL('../api/openapi.yaml', import.meta.url), 'utf8')), []);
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
  for (const value of Object.values(registry.components)) assert.ok(kinds.includes(parseComponent(value).kind), value);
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
  // Identity and Cluster keys and Cluster helpers belong to ports.rs alone.
  const keys = files();
  keys.set(`${domain}apply/network/ingress.rs`, 'fn f() { node_ledger(); }');
  keys.set(`${domain}apply/network/hostname.rs`, 'fn f() { reader.get(&RecordKey::ProjectGrant(p, id)); }');
  keys.set(`${domain}apply/project_network.rs`, 'fn f() { reader.get(&RecordKey::PermanentReservation(id)); }');
  assert.deepEqual(networkPeerViolations(keys), [
    `${domain}apply/network/hostname.rs reads the Identity key RecordKey::ProjectGrant outside ${domain}apply/network/ports.rs`,
    `${domain}apply/network/ingress.rs calls the Cluster helper node_ledger outside ${domain}apply/network/ports.rs`,
    `${domain}apply/project_network.rs reads the Cluster key RecordKey::PermanentReservation outside ${domain}apply/network/ports.rs`,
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

const committed = () => JSON.parse(readFileSync(new URL('./boundaries.json', import.meta.url), 'utf8'));

test('the committed registry keeps Environment\'s records inside Environment', () => {
  const registry = committed();
  const families = Object.keys(registry.recordFamilies).filter(family => family.startsWith('Ephemeral'));
  assert.ok(families.includes('EphemeralQueue') && families.includes('EphemeralService'), families.join());
  for (const family of families) assert.equal(registry.recordFamilies[family], 'canaveral-domain::apply::environment', family);
  const files = new Map([
    ['crates/canaveral-domain/src/apply/cluster/x.rs', 'fn f(r: &impl Reader) { r.get(&RecordKey::EphemeralQueue); }'],
    ['crates/canaveral-domain/src/apply/compute/x.rs', 'use crate::apply::RecordKey::EphemeralService;'],
    ['crates/canaveral-domain/src/apply/environment/x.rs', 'fn f() { RecordKey::EphemeralQueue; }'],
    ['crates/canaveral-domain/src/environment/x.rs', 'fn f() { RecordKey::EphemeralService(s); }'],
  ]);
  assert.deepEqual(recordFamilyViolations(files, { ...registry, recordFamilyExceptions: {} }), [
    'crates/canaveral-domain/src/apply/cluster/x.rs names the record family RecordKey::EphemeralQueue, which canaveral-domain::apply::environment owns',
    'crates/canaveral-domain/src/apply/compute/x.rs names the record family RecordKey::EphemeralService, which canaveral-domain::apply::environment owns',
    // Environment's contract left the domain for its own crate, so a domain
    // module named environment is no longer Environment's.
    'crates/canaveral-domain/src/environment/x.rs names the record family RecordKey::EphemeralService, which canaveral-domain::apply::environment owns',
  ]);
});
const emptyMetadata = { workspace_root: '/w', workspace_members: [], packages: [] };
const ownedPackage = (directory, dependencies = []) => ({
  id: directory, name: directory.split('/').pop(), manifest_path: `/w/${directory}/Cargo.toml`,
  dependencies: dependencies.map(({ to, kind = null, optional = false, target = null }) => ({
    name: to.split('/').pop(), kind, optional, target, path: `/w/${to}`,
  })),
});

test('the owner graph accepts the permitted crate edges and rejects every other kind of edge', () => {
  const registry = {
    owners: committed().owners,
    components: {
      'crates/access-lib': 'library access', 'crates/cluster-lib': 'library cluster', 'crates/dom': 'library mixed',
      'crates/env-lib': 'library environment', 'crates/foundation-lib': 'persistence foundation',
      'crates/net-lib': 'library network', 'crates/store-lib': 'library storage', 'crates/tool': 'tool',
    },
  };
  const metadata = edges => {
    const packages = Object.keys(registry.components).map(directory => ownedPackage(directory, edges[directory] ?? []));
    return { workspace_root: '/w', workspace_members: packages.map(pkg => pkg.id), packages };
  };
  const permitted = {
    'crates/store-lib': [{ to: 'crates/cluster-lib' }, { to: 'crates/foundation-lib' }],
    'crates/env-lib': [{ to: 'crates/cluster-lib', kind: 'dev' }],
    'crates/access-lib': [{ to: 'crates/env-lib' }, { to: 'crates/access-lib', kind: 'dev' }],
    // A mixed crate's edges pass here; the module rules judge them.
    'crates/cluster-lib': [{ to: 'crates/dom' }],
    'crates/dom': [{ to: 'crates/access-lib' }],
    // A tool is outside the owner graph.
    'crates/tool': [{ to: 'crates/access-lib' }],
  };
  assert.deepEqual(ownerGraphViolations(metadata(permitted), registry), []);
  const { edges } = ownerGraph(metadata(permitted), registry);
  assert.deepEqual([...edges.get('storage')].sort(), ['cluster', 'foundation']);
  const seeded = {
    ...permitted,
    // Storage reaching up to Access.
    'crates/store-lib': [...permitted['crates/store-lib'], { to: 'crates/access-lib' }],
    // A reverse edge through a development dependency.
    'crates/cluster-lib': [...permitted['crates/cluster-lib'], { to: 'crates/env-lib', kind: 'dev' }],
    // A reverse edge behind a feature.
    'crates/net-lib': [{ to: 'crates/store-lib', optional: true }],
    // A reverse edge for one platform, at build time.
    'crates/foundation-lib': [{ to: 'crates/cluster-lib', kind: 'build', target: 'cfg(unix)' }],
  };
  assert.deepEqual(ownerGraphViolations(metadata(seeded), registry).sort(), [
    'crates/cluster-lib (cluster) depends on crates/env-lib (environment) (dev): cluster may not use environment',
    'crates/foundation-lib (foundation) depends on crates/cluster-lib (cluster) (build, for cfg(unix)): foundation may not use cluster',
    'crates/net-lib (network) depends on crates/store-lib (storage) (optional): network may not use storage',
    'crates/store-lib (storage) depends on crates/access-lib (access): storage may not use access',
  ]);
});

test('the owner graph is acyclic, Foundation is a leaf and no owner uses composition', () => {
  const graph = committed().owners;
  assert.deepEqual(Object.keys(graph).sort(), [...owners].sort());
  assert.deepEqual(graph.foundation, []);
  assert.deepEqual(graph.composition, owners.filter(owner => owner !== 'composition'));
  assert.deepEqual(ownerGraphViolations(emptyMetadata, { owners: graph, components: {} }), []);
  const seeded = change => ownerGraphViolations(emptyMetadata, { owners: { ...graph, ...change }, components: {} });
  // A back edge: Identity using Cluster.
  assert.deepEqual(seeded({ identity: ['cluster', 'foundation'] }), ['owners form a cycle: cluster, identity']);
  assert.deepEqual(seeded({ foundation: ['identity'] }), [
    'foundation is a leaf but uses identity',
    'owners form a cycle: foundation, identity',
  ]);
  assert.deepEqual(seeded({ network: [...graph.network, 'composition'] }), [
    'network uses composition, which no owner may use',
  ]);
  const { lifecycle, ...withoutLifecycle } = graph;
  assert.ok(lifecycle);
  assert.deepEqual(ownerGraphViolations(emptyMetadata, {
    owners: { ...withoutLifecycle, billing: ['foundation'], storage: [...graph.storage, 'billing'] }, components: {},
  }), [
    'owners names the unknown owner billing',
    'owners has no entry for lifecycle',
    'storage uses the unknown owner billing',
  ]);
  assert.deepEqual(cyclesOf(['a', 'b', 'c'], new Map([['a', ['b']], ['b', ['a']], ['c', ['c']]])), [['a', 'b'], ['c']]);
});

// The owner crates and the engines of the committed order, with the edges
// the workspace has today.
const orderEdges = {
  'canaveral-domain-foundation': [],
  'canaveral-domain-identity': ['canaveral-domain-foundation'],
  'canaveral-domain-cluster': ['canaveral-domain-foundation'],
  'canaveral-domain-compute': ['canaveral-domain-cluster', 'canaveral-domain-foundation'],
  'canaveral-domain-container': ['canaveral-domain-cluster', 'canaveral-domain-foundation'],
  'canaveral-domain-network': ['canaveral-domain-foundation'],
  'canaveral-domain-storage': ['canaveral-domain-cluster', 'canaveral-domain-foundation'],
  'canaveral-domain-environment': ['canaveral-domain-cluster', 'canaveral-domain-foundation'],
  'canaveral-domain-access': [
    'canaveral-agent-protocol', 'canaveral-capability', 'canaveral-domain-cluster',
    'canaveral-domain-environment', 'canaveral-domain-foundation', 'canaveral-domain-identity',
  ],
  'canaveral-domain': ['canaveral-domain-environment', 'canaveral-domain-foundation'],
  'canaveral-container': ['canaveral-domain'],
  'canaveral-capability': [],
  'canaveral-agent-protocol': ['canaveral-capability'],
};
const orderMetadata = (change = {}) => {
  const edges = { ...orderEdges, ...change };
  const packages = Object.entries(edges).map(([name, uses]) => ({
    id: name, name, manifest_path: `/w/crates/${name}/Cargo.toml`,
    ...(name.startsWith('canaveral-domain-') ? { metadata: { canaveral: { component: 'owner' } } } : {}),
    dependencies: uses.map(use => typeof use === 'string' ? { name: use } : use)
      .map(({ name: to, kind = null, target = null }) => ({ name: to, kind, optional: false, target, path: `/w/crates/${to}` })),
  }));
  return { workspace_root: '/w', workspace_members: packages.map(pkg => pkg.id), packages };
};
const orderRegistry = () => {
  const { ownerCrates, ownerAllowances, ownerAdapters, adapterExceptions } = committed();
  return { ownerCrates, ownerAllowances, ownerAdapters, adapterExceptions };
};

test('the real owner crate order passes', () => {
  assert.deepEqual(ownerOrderViolations(orderMetadata(), orderRegistry()), []);
  assert.deepEqual(parseOwnerRank('access 6'), { owner: 'access', rank: 6 });
  assert.equal(parseOwnerRank('composition 7'), 'expected an owner and its rank');
});

test('an owner crate depending on a higher rank fails', () => {
  assert.deepEqual(ownerOrderViolations(orderMetadata({
    'canaveral-domain-identity': ['canaveral-domain-cluster', 'canaveral-domain-foundation'],
  }), orderRegistry()), [
    'canaveral-domain-identity (identity 1) depends on canaveral-domain-cluster, of higher rank 2',
  ]);
});

test('an owner crate depending on a sibling of the same rank fails', () => {
  assert.deepEqual(ownerOrderViolations(orderMetadata({
    'canaveral-domain-network': ['canaveral-domain-foundation', 'canaveral-domain-storage'],
  }), orderRegistry()), [
    'canaveral-domain-network (network 3) depends on canaveral-domain-storage, a sibling of the same rank 3',
  ]);
});

test('an upward development dependency, the cycle Cargo allows, fails', () => {
  assert.deepEqual(ownerOrderViolations(orderMetadata({
    'canaveral-domain-foundation': [{ name: 'canaveral-domain-access', kind: 'dev', target: 'cfg(unix)' }],
  }), orderRegistry()), [
    'canaveral-domain-foundation (foundation 0) depends on canaveral-domain-access (dev, for cfg(unix)), of higher rank 6',
  ]);
});

test('an owner crate depending on the coordinator fails', () => {
  assert.deepEqual(ownerOrderViolations(orderMetadata({
    'canaveral-domain-access': [...orderEdges['canaveral-domain-access'], 'canaveral-domain'],
    'canaveral-domain-cluster': ['canaveral-domain-foundation', 'canaveral-capability'],
  }), orderRegistry()), [
    'canaveral-domain-access (access 6) depends on canaveral-domain, which is not a lower owner crate or an allowance of access',
    'canaveral-domain-cluster (cluster 2) depends on canaveral-capability, which is not a lower owner crate or an allowance of cluster',
  ]);
});

test('an owner crate missing from ownerCrates fails', () => {
  const registry = orderRegistry();
  delete registry.ownerCrates['canaveral-domain-compute'];
  assert.deepEqual(ownerOrderViolations(orderMetadata(), registry), [
    'canaveral-domain-compute is an owner crate missing from ownerCrates',
  ]);
});

test('a stale ownerCrates entry fails', () => {
  const registry = orderRegistry();
  registry.ownerCrates = { ...registry.ownerCrates, 'canaveral-domain-removed': 'container 4' };
  assert.deepEqual(ownerOrderViolations(orderMetadata(), registry), [
    'ownerCrates canaveral-domain-removed is not a workspace package',
  ]);
});

test('an adapter depending on the coordinator fails unless excepted, and the exception only shrinks', () => {
  const registry = orderRegistry();
  assert.deepEqual(ownerOrderViolations(orderMetadata(), { ...registry, adapterExceptions: {} }), [
    'canaveral-container (container adapter) depends on canaveral-domain, the coordinator',
  ]);
  assert.deepEqual(ownerOrderViolations(orderMetadata({
    'canaveral-container': ['canaveral-domain-environment'],
  }), registry), [
    'canaveral-container (container adapter) depends on canaveral-domain-environment, an owner crate it may not use',
    'adapterExceptions canaveral-container is stale (CVRL-98)',
  ]);
});

test('a component names a known owner, and only inside the owner graph', () => {
  const registry = {
    owners: committed().owners,
    components: {
      'crates/a': 'library', 'crates/b': 'tool storage', 'crates/c': 'library billing',
      'crates/d': 'library storage extra', 'crates/e': 'daemon mixed', 'sdk/rust': 'sdk',
    },
  };
  assert.deepEqual(ownerGraphViolations(emptyMetadata, registry), [
    'crates/a (library) names no owner',
    'crates/b (tool) is outside the owner graph but names the owner storage',
    'crates/c has the unknown owner billing',
    'crates/d has a malformed component entry "library storage extra": expected a kind and at most one owner',
  ]);
  assert.deepEqual(parseComponent('persistence foundation'), { kind: 'persistence', owner: 'foundation', malformed: false });
  assert.deepEqual(parseComponent('client'), { kind: 'client', owner: null, malformed: false });
  // Every library, daemon and persistence component of the committed registry has its owner.
  assert.deepEqual(ownerGraphViolations(emptyMetadata, committed()), []);
});

test('the committed owner graph matches the consumer table in ownership.md', () => {
  const markdown = readFileSync(new URL('../docs/ownership.md', import.meta.url), 'utf8');
  const registry = committed();
  assert.deepEqual(ownerDocDrift(markdown, registry.owners), []);
  assert.deepEqual(documentedOwnerGraph(markdown).identity, ['foundation']);
  assert.deepEqual(documentedOwnerGraph(markdown).foundation, []);
  // The document grants Storage the use of Network: the copy drifts.
  const row = '| Network | `canaveral-domain-network` | Project attachment, endpoint lease and publication result | Compute, Container |';
  assert.ok(markdown.includes(row));
  assert.deepEqual(ownerDocDrift(markdown.replace(row, row.replace('Compute, Container', 'Compute, Container, Storage')), registry.owners), [
    'storage: ownership.md grants [cluster, foundation, identity, network] but boundaries.json lists [cluster, foundation, identity]',
  ]);
  // boundaries.json drops a grant the document makes.
  const narrowed = { ...registry.owners, access: registry.owners.access.filter(owner => owner !== 'identity') };
  assert.deepEqual(ownerDocDrift(markdown, narrowed), [
    'access: ownership.md grants [cluster, compute, container, environment, foundation, identity] but boundaries.json lists [cluster, compute, container, environment, foundation]',
  ]);
  assert.throws(() => documentedOwnerGraph('# Core ownership\n'), /no Permitted dependencies section/);
});

const domain = 'crates/canaveral-domain/src';
const ruleFiles = () => new Map([
  [`${domain}/lib.rs`, 'mod apply;\nmod boundary_fixtures;\nmod cluster;\nmod compose;\nmod identity;\nmod lease_scope;\nmod persistence;\npub use cluster::*;\npub struct Version;'],
  [`${domain}/apply.rs`, 'mod storage;\npub struct Plan;'],
  [`${domain}/apply/storage.rs`, 'use crate::cluster::Permit;\nuse crate::Version;\nfn f(_: Permit, _: Version) {}'],
  [`${domain}/boundary_fixtures.rs`, '//! # sealed-keys\n//!\n//! ```compile_fail\n//! ```'],
  [`${domain}/cluster/mod.rs`, 'mod protected;\npub use protected::Permit;\nuse crate::identity::Actor;'],
  [`${domain}/cluster/protected.rs`, 'pub struct Permit;'],
  [`${domain}/compose.rs`, 'pub struct Coordinator;'],
  [`${domain}/identity.rs`, 'pub struct Actor;\n#[cfg(test)]\nmod tests { use super::*; use crate::Permit; }'],
  [`${domain}/lease_scope.rs`, 'pub struct Scope;'],
  [`${domain}/persistence.rs`, 'pub struct RecordKey;\nfn read(_: &dyn crate::persistence::Reader) {}'],
]);
const ruleRegistry = () => ({
  owners: committed().owners,
  fixtures: { 'canaveral-domain::cluster': ['sealed-keys'] },
  modules: {
    'canaveral-domain::apply': 'unsplit composition storage CVRL-95',
    'canaveral-domain::apply::storage': 'storage converted',
    'canaveral-domain::boundary_fixtures': 'foundation converted',
    'canaveral-domain::cluster': 'cluster converted',
    'canaveral-domain::compose': 'composition',
    'canaveral-domain::identity': 'identity converted',
    'canaveral-domain::lease_scope': 'environment converted',
    'canaveral-domain::persistence': 'foundation converted',
  },
  recordAccess: { 'canaveral-domain::persistence': 'port' },
});
const storageFile = `${domain}/apply/storage.rs`;
const inStorage = `${storageFile} in converted canaveral-domain::apply::storage`;
const seededRules = (path, source, registry = ruleRegistry()) => {
  const files = ruleFiles();
  files.set(path, `${files.get(path)}\n${source}`);
  return moduleRuleViolations(files, registry);
};

test('the synthetic module map passes the module rules', () => {
  assert.deepEqual(moduleMapViolations(ruleFiles(), ruleRegistry().modules), []);
  assert.deepEqual(moduleRuleViolations(ruleFiles(), ruleRegistry()), []);
});

test('a converted module imports no glob from the root, its parent or a peer, and re-exports none', () => {
  assert.deepEqual(seededRules(storageFile, 'use crate::*;\nuse crate::cluster::*;\nuse super::*;\npub use self::inner::*;\nuse crate::apply::storage::inner::*;'), [
    `${inStorage} imports the glob crate::*`,
    `${inStorage} imports the glob crate::cluster::*`,
    `${inStorage} imports the glob super::*`,
    `${inStorage} re-exports the glob self::inner::*`,
  ]);
  // A test may glob its parent.
  assert.deepEqual(seededRules(storageFile, '#[cfg(test)]\nmod tests { use super::*; }'), []);
});

test('a converted module names no item the crate root only re-exports', () => {
  assert.deepEqual(seededRules(storageFile, 'fn g(_: crate::Permit, _: crate::Version) {}'), [
    `${inStorage} names crate::Permit, which the crate root only re-exports`,
  ]);
});

test('a converted module reaches other owners only in the owner order and never composition', () => {
  assert.deepEqual(seededRules(storageFile, 'use crate::lease_scope::Scope;\nuse crate::compose::Coordinator;'), [
    `${inStorage} imports the composition module canaveral-domain::compose`,
    `${inStorage} reaches canaveral-domain::lease_scope (environment), which storage may not use`,
  ]);
  // A peer implementation import: past the peer's published root.
  const files = ruleFiles();
  files.set(storageFile, 'use crate::cluster::protected::Permit;');
  assert.deepEqual(moduleMapViolations(files, ruleRegistry().modules), [
    `${inStorage} reaches crate::cluster::protected instead of the root of canaveral-domain::cluster`,
  ]);
  // A module that is only mapped is not held to the order.
  const registry = ruleRegistry();
  registry.modules['canaveral-domain::apply::storage'] = 'storage';
  assert.deepEqual(seededRules(storageFile, 'use crate::lease_scope::Scope;', registry), []);
});

test('owner edges of converted modules and crates form no cycle', () => {
  const identity = `${domain}/identity.rs in converted canaveral-domain::identity`;
  assert.deepEqual(seededRules(`${domain}/identity.rs`, 'fn g(_: crate::cluster::Permit) {}'), [
    `${identity} reaches canaveral-domain::cluster (cluster), which identity may not use`,
    'owner edges form a cycle: cluster, identity',
  ]);
  // A crate edge closes the cycle as well.
  assert.deepEqual(moduleRuleViolations(ruleFiles(), ruleRegistry(), new Map([['identity', new Set(['cluster'])]])), [
    'owner edges form a cycle: cluster, identity',
  ]);
});

test('a converted module names the record layout only as the port or with its issue', () => {
  const seeded = 'fn g(_: crate::persistence::RecordKey) {}';
  assert.deepEqual(seededRules(storageFile, seeded), [
    `${inStorage} names the record layout as crate::persistence::RecordKey`,
  ]);
  const registry = ruleRegistry();
  registry.recordAccess['canaveral-domain::apply::storage'] = 'CVRL-92';
  assert.deepEqual(seededRules(storageFile, seeded, registry), []);
  // The entry only shrinks: once the module is clean it fails, and it names its issue.
  assert.deepEqual(moduleRuleViolations(ruleFiles(), registry), [
    'canaveral-domain::apply::storage is a stale record access entry (CVRL-92)',
  ]);
  registry.recordAccess['canaveral-domain::apply::storage'] = 'later';
  assert.deepEqual(moduleRuleViolations(ruleFiles(), registry), [
    'canaveral-domain::apply::storage has a record access entry without an issue ID',
  ]);
});

test('module exceptions name their issue and rules and only shrink', () => {
  const registry = ruleRegistry();
  registry.moduleExceptions = { 'canaveral-domain::apply::storage': 'CVRL-108 glob' };
  assert.deepEqual(seededRules(storageFile, 'use crate::*;', registry), []);
  assert.deepEqual(seededRules(storageFile, 'use crate::*;\nfn g(_: crate::Permit) {}', registry), [
    `${inStorage} names crate::Permit, which the crate root only re-exports`,
  ]);
  assert.deepEqual(moduleRuleViolations(ruleFiles(), registry), [
    'canaveral-domain::apply::storage is a stale module exception for glob (CVRL-108)',
  ]);
  registry.moduleExceptions = {
    'canaveral-domain::apply::storage': 'CVRL-108 everything',
    'canaveral-domain::compose': 'CVRL-108 glob',
  };
  assert.deepEqual(seededRules(`${domain}/compose.rs`, 'use crate::*;', registry), [
    'canaveral-domain::apply::storage has a malformed module exception "CVRL-108 everything": expected an issue ID and rules from glob, owner-order, record, root-path',
    'canaveral-domain::compose has a module exception but is not converted',
  ]);
});

test('every fixture a module lists is a heading in its boundary fixtures', () => {
  const registry = ruleRegistry();
  registry.fixtures['canaveral-domain::cluster'].push('missing');
  registry.fixtures['canaveral-domain::gone'] = ['sealed-keys'];
  assert.deepEqual(moduleRuleViolations(ruleFiles(), registry), [
    'canaveral-domain::cluster lists the fixture "missing" but crates/canaveral-domain/src/boundary_fixtures.rs has no such heading',
    'canaveral-domain::gone lists fixtures but is not mapped',
  ]);
});

test('a synthetic module is converted end to end', () => {
  const files = ruleFiles();
  const registry = ruleRegistry();
  files.set(`${domain}/lib.rs`, `${files.get(`${domain}/lib.rs`)}\nmod billing;`);
  assert.deepEqual(moduleMapViolations(files, registry.modules), ['canaveral-domain::billing is not mapped to an owner']);
  // Mapped first: the rules are reported as its to-do list, not enforced.
  registry.modules['canaveral-domain::billing'] = 'storage';
  files.set(`${domain}/billing.rs`, 'use crate::*;\nuse crate::lease_scope::Scope;');
  assert.deepEqual(moduleRuleViolations(files, registry), []);
  assert.equal(conversionReport(files, registry), [
    'To convert or to clear:',
    'canaveral-domain::billing (storage)',
    `  glob: ${domain}/billing.rs imports the glob crate::*`,
    `  owner-order: ${domain}/billing.rs reaches canaveral-domain::lease_scope (environment), which storage may not use`,
  ].join('\n'));
  assert.ok(completeViolations(registry).includes('canaveral-domain::billing is not converted'));
  // The extraction clears the crossings and flips its own line.
  files.set(`${domain}/billing.rs`, 'use crate::cluster::Permit;\npub struct Invoice(Permit);');
  assert.equal(conversionReport(files, registry), 'Every module passes the owner rules.');
  registry.modules['canaveral-domain::billing'] = 'storage converted';
  assert.deepEqual(moduleMapViolations(files, registry.modules), []);
  assert.deepEqual(moduleRuleViolations(files, registry), []);
  assert.ok(!completeViolations(registry).some(violation => violation.startsWith('canaveral-domain::billing')));
});

test('--complete fails on every module not yet converted and every exception left', () => {
  const registry = ruleRegistry();
  registry.moduleExceptions = { 'canaveral-domain::cluster': 'CVRL-108 root-path' };
  registry.recordAccess['canaveral-domain::cluster'] = 'CVRL-92';
  registry.persistenceAccessExceptions = { 'crates/canaverald/src/control.rs': 'CVRL-95' };
  registry.modules['canaveral-domain::alias'] = 'alias cluster CVRL-95';
  assert.deepEqual(completeViolations(registry), [
    'canaveral-domain::alias is alias (CVRL-95)',
    'canaveral-domain::apply is unsplit (CVRL-95)',
    'canaveral-domain::compose is not converted',
    'canaveral-domain::cluster still has a moduleExceptions entry (CVRL-108 root-path)',
    'crates/canaverald/src/control.rs still has a persistenceAccessExceptions entry (CVRL-95)',
    'canaveral-domain::cluster still names the record layout (CVRL-92)',
  ]);
  delete registry.modules['canaveral-domain::alias'];
  registry.modules['canaveral-domain::apply'] = 'composition converted';
  registry.modules['canaveral-domain::compose'] = 'composition converted';
  delete registry.moduleExceptions;
  delete registry.persistenceAccessExceptions;
  delete registry.recordAccess['canaveral-domain::cluster'];
  assert.deepEqual(completeViolations(registry), []);
});

describe('seeded violations against the repository', () => {
  let metadata;
  before(() => {
    try {
      metadata = cargoMetadata();
    } catch (error) {
      // A skipped test supplies no coverage, so a missing cargo fails.
      throw new Error(`The seeded boundary tests need cargo on PATH to read the workspace metadata: ${error.message}`);
    }
  });
  const registry = committed();
  const root = fileURLToPath(new URL('..', import.meta.url)).replace(/\/$/, '');
  const read = path => readFileSync(`${root}/${path}`, 'utf8');
  const copy = () => structuredClone(metadata);
  const pkg = (data, name) => data.packages.find(item => item.name === name && data.workspace_members.includes(item.id));
  const entries = Object.entries(registry.modules).map(([key, value]) => [key, parseModuleEntry(value)]);
  const fileOf = key => {
    const base = `${domain}/${key.split('::').slice(1).join('/')}`;
    return [`${base}.rs`, `${base}/mod.rs`].find(path => existsSync(`${root}/${path}`));
  };
  const converted = entries.filter(([key, entry]) => key.startsWith('canaveral-domain::') && entry.status === 'converted' && fileOf(key));

  test('the unmodified repository passes', () => {
    assert.deepEqual(checkRepository({ metadata }), []);
  });

  test('a seeded peer implementation import into a converted module fails', () => {
    // A converted module, and a peer of another owner it may use that has a private submodule.
    let seed;
    for (const [key, entry] of converted) {
      for (const [peer, peerEntry] of entries) {
        if (!peer.startsWith('canaveral-domain::') || peerEntry.status === 'unsplit' || !fileOf(peer)) continue;
        if (peer === key || peer.startsWith(`${key}::`) || key.startsWith(`${peer}::`)) continue;
        if (!(registry.owners[entry.owners[0]] ?? []).includes(peerEntry.owners[0])) continue;
        const child = declaredModules(read(fileOf(peer))).modules.find(name => !(`${peer}::${name}` in registry.modules));
        if (child) {
          seed = { key, peer, child };
          break;
        }
      }
      if (seed) break;
    }
    assert.ok(seed, 'no converted module with a permitted peer that has a private submodule');
    const path = fileOf(seed.key);
    const peerPath = seed.peer.split('::').slice(1).join('::');
    const overlay = new Map([[path, `${read(path)}\nuse crate::${peerPath}::${seed.child}::Seeded;\n`]]);
    assert.deepEqual(checkRepository({ metadata, overlay }), [
      `${path} in converted ${seed.key} reaches crate::${peerPath}::${seed.child} instead of the root of ${seed.peer}`,
    ]);
  });

  test('a seeded crate edge against the owner order fails', () => {
    const data = copy();
    const container = pkg(data, 'canaveral-container');
    pkg(data, 'canaveral-mesh').dependencies.push({
      name: 'canaveral-container', source: null, req: '*', kind: null, rename: null, optional: false,
      uses_default_features: true, features: [], target: null, registry: null,
      path: container.manifest_path.replace(/\/Cargo\.toml$/, ''),
    });
    const found = checkRepository({ metadata: data });
    assert.deepEqual(found.filter(violation => !violation.startsWith('owner edges form a cycle')), [
      'crates/canaveral-mesh (network) depends on crates/canaveral-container (container): network may not use container',
    ]);
    for (const cycle of found.filter(violation => violation.startsWith('owner edges form a cycle'))) {
      assert.match(cycle, /container.*network/);
    }
  });

  test('a seeded crate cycle fails', () => {
    const data = copy();
    const store = pkg(data, 'canaveral-store');
    pkg(data, 'canaveral-domain').dependencies.push({
      name: 'canaveral-store', source: null, req: '*', kind: 'dev', rename: null, optional: false,
      uses_default_features: true, features: [], target: null, registry: null,
      path: store.manifest_path.replace(/\/Cargo\.toml$/, ''),
    });
    assert.deepEqual(checkRepository({ metadata: data }), [
      'components form a cycle: crates/canaveral-domain -> crates/canaveral-store -> crates/canaveral-domain',
    ]);
  });

  test('seeded direct record access in the daemon fails', () => {
    const overlay = new Map([
      ['crates/canaverald/src/seeded.rs', 'pub fn seeded(_: canaveral_domain::persistence::RecordKey) {}\n'],
      ['crates/canaverald/src/seeded_root.rs', 'pub fn seeded(_: canaveral_domain::RecordKey) {}\n'],
    ]);
    assert.deepEqual(checkRepository({ metadata, overlay }), [
      'crates/canaverald/src/seeded_root.rs names canaveral_domain::{RecordKey} outside canaveral_domain::persistence',
      'crates/canaverald/src/seeded.rs names canaveral_domain::persistence outside the domain and the store',
    ]);
  });

  test('a seeded daemon link to a client and an HTTP client fails', () => {
    const data = copy();
    const daemon = pkg(data, 'canaverald');
    const client = pkg(data, 'canaveral-sdk');
    daemon.dependencies.push(
      { name: 'canaveral-sdk', source: null, req: '*', kind: null, rename: null, optional: false,
        uses_default_features: true, features: [], target: null, registry: null,
        path: client.manifest_path.replace(/\/Cargo\.toml$/, '') },
      { name: 'reqwest', source: 'registry+https://github.com/rust-lang/crates.io-index', req: '*', kind: null,
        rename: null, optional: false, uses_default_features: true, features: [], target: null, registry: null },
    );
    data.resolve.nodes.find(node => node.id === daemon.id).deps
      .push({ name: 'canaveral_sdk', pkg: client.id, dep_kinds: [{ kind: null, target: null }] });
    assert.deepEqual(checkRepository({ metadata: data }), [
      'canaverald depends on canaveral-sdk',
      'canaverald has an HTTP client dependency on reqwest',
      'crates/canaverald (daemon) depends on sdk/rust (sdk)',
    ]);
  });

  test('a seeded unregistered component fails', () => {
    const data = copy();
    const id = 'path+file:///seeded#canaveral-seeded@0.0.0';
    data.packages.push({
      id, name: 'canaveral-seeded', manifest_path: `${data.workspace_root}/crates/canaveral-seeded/Cargo.toml`,
      dependencies: [], targets: [], features: {},
    });
    data.workspace_members.push(id);
    data.resolve.nodes.push({ id, deps: [], dependencies: [], features: [] });
    assert.deepEqual(checkRepository({ metadata: data }), ['crates/canaveral-seeded is not a registered component']);
  });

  test('a seeded unregistered module fails', () => {
    const overlay = new Map([
      [`${domain}/seeded.rs`, 'pub struct Seeded;\n'],
      [`${domain}/lib.rs`, `${read(`${domain}/lib.rs`)}\nmod seeded;\n`],
    ]);
    assert.deepEqual(checkRepository({ metadata, overlay }), ['canaveral-domain::seeded is not mapped to an owner']);
  });

  test('a seeded glob import in a converted module fails', () => {
    const [key] = converted.find(([module]) => !(registry.moduleExceptions?.[module] ?? '').split(' ').includes('glob'));
    const path = fileOf(key);
    const overlay = new Map([[path, `${read(path)}\nuse crate::*;\n`]]);
    assert.deepEqual(checkRepository({ metadata, overlay }), [`${path} in converted ${key} imports the glob crate::*`]);
  });

  test('a seeded canaveral_vm import outside Compute fails', () => {
    const path = 'crates/canaverald/src/watch.rs';
    const overlay = new Map([[path, `${read(path)}\nuse canaveral_vm::VmState;\n`]]);
    assert.deepEqual(checkRepository({ metadata, overlay }), [
      `${path} names canaveral_vm outside canaverald::compute and canaveral-supervisor`,
    ]);
  });

  test('a seeded Network import of Compute internals fails', () => {
    const path = `${domain}/apply/network.rs`;
    const overlay = new Map([[path, `${read(path)}\nuse crate::apply::compute::VmView;\n`]]);
    assert.deepEqual(checkRepository({ metadata, overlay }), [
      `${path} in converted canaveral-domain::apply::network reaches canaveral-domain::apply::compute (compute), which network may not use`,
    ]);
  });

  test('--complete reports what CVRL-108 must still finish', () => {
    const found = checkRepository({ metadata, complete: true });
    assert.ok(found.length > 0);
    assert.ok(found.includes('canaveral-domain::apply is unsplit (CVRL-95)'), found.join('\n'));
  });
});

const vmFiles = extra => new Map([
  ['crates/canaverald/src/lib.rs', 'pub mod compute;\nmod watch;\n'],
  ['crates/canaverald/src/main.rs', 'mod node_enrolment;\n'],
  ['crates/canaverald/src/compute.rs', 'use canaveral_vm::Driver;\nmod journal;\n'],
  ['crates/canaverald/src/compute/journal.rs', 'use canaveral_vm::VmState;\n'],
  ['crates/canaverald/src/node_enrolment.rs', 'mod executor;\n'],
  ['crates/canaverald/src/node_enrolment/executor.rs', 'mod worker;\n'],
  ['crates/canaverald/src/node_enrolment/executor/worker.rs', 'mod driver;\n'],
  ['crates/canaverald/src/node_enrolment/executor/worker/driver.rs', 'use canaveral_vm::{Driver, VmState};\n'],
  ['crates/canaveral-supervisor/src/driver.rs', 'use canaveral_vm::Driver;\n'],
  ['crates/canaverald/tests/http/compute_vm.rs', 'use canaveral_vm::Driver;\n'],
  ...extra,
]);
const carveOut = { 'canaverald-bin::node_enrolment::executor::worker::driver': 'CVRL-98 CVRL-103' };

test('only Compute, the supervisor and the listed driver carve-out name canaveral_vm', () => {
  assert.deepEqual(vmDriverViolations(vmFiles([]), { vmDriverExceptions: carveOut }), []);
  assert.deepEqual(vmDriverViolations(vmFiles([
    ['crates/canaverald/src/watch.rs', 'fn boot() { canaveral_vm::Driver::start(); }\n'],
    ['crates/canaverald/src/watch/inner.rs', '// canaveral_vm::Driver in a comment\n'],
  ]), { vmDriverExceptions: carveOut }), [
    'crates/canaverald/src/watch.rs names canaveral_vm outside canaverald::compute and canaveral-supervisor',
  ]);
});

test('a stale or unnumbered VM driver carve-out fails', () => {
  const files = vmFiles([
    ['crates/canaverald/src/node_enrolment/executor/worker/driver.rs', 'use canaveral_supervisor::Driver;\n'],
  ]);
  assert.deepEqual(vmDriverViolations(files, { vmDriverExceptions: carveOut }), [
    'canaverald-bin::node_enrolment::executor::worker::driver is a stale VM driver exception (CVRL-98 CVRL-103)',
  ]);
  assert.deepEqual(vmDriverViolations(vmFiles([]), {
    vmDriverExceptions: { 'canaverald-bin::node_enrolment::executor::worker::driver': 'later' },
  }), [
    'canaverald-bin::node_enrolment::executor::worker::driver has a VM driver exception without its issue IDs',
  ]);
});

test('the Rust source scan is memoized by exact text, so an edited source is never stale', () => {
  const clean = '// canaveral_domain::Record\nfn f() {}\n';
  const dirty = 'fn f() { canaveral_domain::Record::new(); }\n';
  assert.deepEqual(rustPaths(clean, 'canaveral_domain'), []);
  assert.deepEqual(rustPaths(dirty, 'canaveral_domain'), ['Record::new']);
  assert.deepEqual(rustPaths(clean, 'canaveral_domain'), []);
  assert.deepEqual(rustPaths(dirty, 'canaveral_domain'), ['Record::new']);
});
