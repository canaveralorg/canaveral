#!/usr/bin/env node
// Enforces the boundaries of the Rust core: the daemon links no client program,
// makes no API calls, declares only local commands and serves no static assets.
// Every client reaches the API through the SDK, the CLI links no workspace crate
// but the domain and the SDK, and the SDK links none. No client but the SDK's
// transport opens a connection, and neither does the Console, a workspace of
// its own.
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const posix = path => path.split(sep).join('/');

const daemon = 'canaverald';
const client = 'canaveral-cli';
const sdk = 'canaveral-sdk';
const sdkTransport = 'sdk/rust/src/transport/http.rs';
const clientWorkspaceDependencies = new Set(['canaveral-domain', sdk]);
const isClient = pkg => pkg.metadata?.canaveral?.component === 'client'
  || /(?:^|[-_])(?:cli|client|mcp|dashboard)(?:$|[-_])/.test(pkg.name);
const httpClients = new Set(['reqwest', 'ureq', 'isahc', 'curl', 'awc', 'tokio-tungstenite']);
const isHttpClient = dependency => httpClients.has(dependency.name)
  || (['hyper', 'hyper-util'].includes(dependency.name)
    && dependency.features.some(feature => feature === 'full' || feature.startsWith('client')));
const staticAssetCrates = new Set([
  'include_dir', 'rust-embed', 'axum-embed', 'memory-serve',
  'static-files', 'static_files', 'actix-web-static-files',
]);
const localCommands = new Set([
  'Serve', 'Join', 'ControlRequest', 'Install', 'Uninstall', 'SetupCredential',
  'MeshWorker', 'HostExecutor', 'HostExecutorClearNamespace', 'Installer', 'MeshRotateLocal', 'Status',
]);

export function coreDependencyViolations(metadata, sources = []) {
  const members = new Set(metadata.workspace_members);
  const packages = new Map(metadata.packages.map(pkg => [pkg.id, pkg]));
  const graph = new Map(metadata.resolve.nodes.map(node => [node.id, node.deps]));
  const violations = new Set();
  for (const name of [daemon, client]) {
    const pkg = metadata.packages.find(pkg => pkg.name === name && members.has(pkg.id));
    if (!pkg) throw new Error(`Missing core package ${name}`);
    const seen = new Set();
    function visit(id) {
      if (seen.has(id)) return;
      seen.add(id);
      if (id !== pkg.id && members.has(id)) {
        const dependency = packages.get(id);
        const allowed = name === client ? clientWorkspaceDependencies.has(dependency.name) : !isClient(dependency);
        if (!allowed) violations.add(`${name} depends on ${dependency.name}`);
      }
      for (const dependency of graph.get(id)) {
        // Cargo does not include transitive development dependencies in a build.
        if (id === pkg.id || dependency.dep_kinds.some(({ kind }) => kind !== 'dev')) visit(dependency.pkg);
      }
    }
    visit(pkg.id);
    // Inspect direct non-dev declarations. Workspace metadata unifies resolved
    // features across roots and dev targets. It cannot attribute transitive
    // HTTP clients or additive features to API calls versus OCI registry I/O.
    if (name === daemon) {
      for (const dependency of pkg.dependencies) {
        if (dependency.kind === 'dev') continue;
        // Hostname issuance needs an ACME transport. Confine the Hyper client
        // to that adapter and its fixture, keeping API clients out of the daemon.
        if (dependency.name === 'hyper-util' && dependency.features.includes('client-legacy')
          && dependency.features.every(feature => ['client-legacy', 'service', 'tokio'].includes(feature))
          && sources.some(([path]) => path === 'crates/canaverald/src/acme/transport.rs')) {
          for (const [path, source] of sources) {
            if (!/^crates\/canaverald\/src\/acme\/(?:transport|tests)\.rs$/.test(path)
              && /\b(?:hyper_rustls|HttpsConnectorBuilder|client\s*::\s*legacy)\b/.test(source)) {
              violations.add(path + ' uses the ACME HTTP client outside its adapter');
            }
          }
          continue;
        }
        if (isHttpClient(dependency)) {
          violations.add(`${daemon} has an HTTP client dependency on ${dependency.name}`);
        }
      }
    }
  }
  return [...violations].sort();
}

// HTTP and WebSocket client libraries, with their extensions such as
// reqwest-middleware. A client names none of them except through the SDK.
const clientLibrary = /^(?:reqwest|ureq|isahc|curl|awc|surf|attohttpc|minreq|ehttp|http_req|hyper|h2|h3|quinn|tungstenite|tokio-tungstenite|async-tungstenite|tokio-websockets|fastwebsockets|websocket)(?:$|[-_])/;
// Rust paths of those libraries.
const libraryPath = /\b(?:reqwest|ureq|isahc|hyper|hyper_util|h2|tungstenite|tokio_tungstenite|async_tungstenite|fastwebsockets)\s*::/;
// Standard and Tokio items that open a connection. Address types such as
// std::net::SocketAddr stay allowed.
const connectionPath = /\b(?:std\s*::\s*net\s*::\s*(?:\{[^}]*\b)?(?:TcpStream|TcpListener|UdpSocket|ToSocketAddrs)\b|tokio\s*::\s*net\b|std\s*::\s*os\s*::\s*unix\s*::\s*net\b)/;

/** The source without the items that `#[cfg(test)]` marks. */
export function withoutTests(source) {
  let result = source;
  for (let at = result.indexOf('#[cfg(test)]'); at !== -1; at = result.indexOf('#[cfg(test)]', at)) {
    const open = result.indexOf('{', at);
    const statement = result.indexOf(';', at);
    if (open === -1 || (statement !== -1 && statement < open)) {
      result = result.slice(0, at) + result.slice(statement === -1 ? result.length : statement + 1);
      continue;
    }
    let depth = 0;
    let end = open;
    for (; end < result.length; end += 1) {
      if (result[end] === '{') depth += 1;
      if (result[end] === '}' && --depth === 0) break;
    }
    result = result.slice(0, at) + result.slice(end + 1);
  }
  return result;
}

const opensConnection = code => libraryPath.test(code) || connectionPath.test(code);

// The SDK is the one client of the API. Only its transport knows how bytes
// travel, and no other client can build a request or open a connection of its
// own. `clientSources` holds the sources of the other clients.
export function sdkViolations(metadata, sdkSources, clientSources = []) {
  const members = metadata.packages.filter(pkg => metadata.workspace_members.includes(pkg.id));
  const names = new Set(members.map(pkg => pkg.name));
  if (!names.has(sdk)) throw new Error(`Missing core package ${sdk}`);
  const violations = [];
  for (const pkg of members.filter(isClient)) {
    for (const dependency of pkg.dependencies) {
      if (pkg.name !== sdk && (isHttpClient(dependency) || clientLibrary.test(dependency.name))) {
        violations.push(`${pkg.name} depends on ${dependency.name} instead of reaching the API through ${sdk}`);
      }
      if (pkg.name === sdk && dependency.kind !== 'dev' && names.has(dependency.name)) {
        violations.push(`${sdk} depends on ${dependency.name}`);
      }
    }
  }
  for (const [path, source] of sdkSources) {
    const code = withoutTests(source);
    if (path !== sdkTransport && opensConnection(code)) {
      violations.push(`${path} uses an HTTP or WebSocket library outside ${sdkTransport}`);
    }
    // The client is the SDK's surface; its transport stays inside.
    if (/\bpub\s+mod\s+(?:transport|http)\b/.test(code)
      || /\bpub\s+use\s+[^;]*\b(?:transport|reqwest|hyper|hyper_util|tungstenite|tokio_tungstenite)\b/.test(code)) {
      violations.push(`${path} exposes the transport or its library`);
    }
  }
  for (const [path, source] of clientSources) {
    if (opensConnection(withoutTests(source))) {
      violations.push(`${path} opens a connection instead of reaching the API through ${sdk}`);
    }
  }
  return violations.sort();
}

// The Console is a workspace of its own, which the core's Cargo metadata does
// not list. Its own tests keep its internal layers; this keeps it on the SDK.
export function consoleViolations(manifest, sources) {
  const violations = new Set();
  const dependency = name => {
    if (clientLibrary.test(name)) violations.add(`apps/console depends on ${name}`);
  };
  let section = '';
  for (const line of manifest.split('\n')) {
    const header = /^\s*\[([^\]]+)\]\s*$/.exec(line);
    if (header) {
      section = header[1].replace(/\s+/g, '');
      const table = /(?:^|\.)(?:dev-|build-)?dependencies\.([\w-]+)$/.exec(section);
      if (table) dependency(table[1]);
      continue;
    }
    if (!/(?:^|\.)(?:dev-|build-)?dependencies(?:\.[\w-]+)?$/.test(section)) continue;
    const renamed = /\bpackage\s*=\s*"([\w-]+)"/.exec(line);
    if (renamed) dependency(renamed[1]);
    const key = /^\s*([\w-]+)\s*=/.exec(line);
    if (key && /(?:^|\.)(?:dev-|build-)?dependencies$/.test(section)) dependency(key[1]);
  }
  for (const [path, source] of sources) {
    const code = withoutTests(source);
    if (opensConnection(code) || /\bstd\s*::\s*net\b/.test(code)) {
      violations.add(`${path} opens a connection instead of reaching the API through ${sdk}`);
    }
  }
  return [...violations].sort();
}

export function daemonCommandViolations(source) {
  const operation = /^enum Operation \{\n([\s\S]*?)^\}/m.exec(source);
  if (!operation) throw new Error('Canaverald command declaration is missing');
  const variants = [...operation[1].matchAll(/^    ([A-Z]\w*)[\s(,]/gm)].map(match => match[1]);
  return variants.filter(variant => !localCommands.has(variant))
    .map(variant => `${daemon} declares non-local command ${variant}`);
}

export function daemonAssetViolations(pkg, sourceFiles) {
  const violations = [];
  if (Object.keys(pkg.features).some(feature => /dashboard/i.test(feature))) {
    violations.push(`${daemon} declares a dashboard feature`);
  }
  for (const dep of pkg.dependencies) {
    if (dep.kind !== 'dev' && (staticAssetCrates.has(dep.name)
      || (dep.name === 'tower-http' && dep.features.some(feature => ['fs', 'full'].includes(feature))))) {
      violations.push(`${daemon} depends on ${dep.name} for static assets`);
    }
  }
  const assetPath = /\.(?:html?|js|css)$|(?:^|\/)dashboard(?:\.rs|\/)/i;
  const staticServing = /\b(?:ServeDir|ServeFile|Html|include_dir|embedded_digest)\b|text\/html/;
  const embedsBytes = /\binclude_bytes\s*!/;
  const embedsText = /\binclude_str\s*!\s*\([^;]*?(?:\bOUT_DIR\b|\.(?:html?|js|css|zip|tar|gz|tgz|bz2|xz|zst|br|7z|pak|bundle)")/;
  for (const [file, source] of sourceFiles) {
    if (assetPath.test(file) || staticServing.test(source) || embedsBytes.test(source) || embedsText.test(source)) {
      violations.push(`${file} embeds or serves static assets`);
    }
  }
  return violations;
}

function assetSources(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap(entry => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return assetSources(path);
    return /\.(?:rs|html?|js|css)$/.test(entry.name) ? [path] : [];
  });
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  let metadata;
  try {
    metadata = JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--format-version', '1'], {
      cwd: ROOT, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024,
    }));
  } catch (error) {
    console.error(error.code === 'ENOENT'
      ? 'Cargo is required to check the core boundary. Add cargo to PATH and rerun.'
      : `Could not read Cargo metadata for the core boundary: ${error.message}`);
    process.exit(1);
  }
  const member = name => {
    const found = metadata.packages.find(pkg => pkg.name === name && metadata.workspace_members.includes(pkg.id));
    if (!found) throw new Error(`Missing core package ${name}`);
    return found;
  };
  const read = path => [posix(relative(ROOT, path)), readFileSync(path, 'utf8')];
  const daemonPackage = member(daemon);
  const daemonSources = [
    ...assetSources(join(dirname(daemonPackage.manifest_path), 'src')),
    ...daemonPackage.targets.filter(target => target.kind.includes('custom-build'))
      .map(target => target.src_path),
  ].map(read);
  const rust = directory => assetSources(directory).filter(path => path.endsWith('.rs'));
  const sdkSources = rust(join(dirname(member(sdk).manifest_path), 'src')).map(read);
  const clientSources = metadata.packages
    .filter(pkg => metadata.workspace_members.includes(pkg.id) && isClient(pkg) && pkg.name !== sdk)
    .flatMap(pkg => rust(join(dirname(pkg.manifest_path), 'src')))
    .map(read);
  const consoleRoot = join(ROOT, 'apps/console');
  const consoleSources = ['src', 'examples']
    .map(directory => join(consoleRoot, directory))
    .filter(directory => existsSync(directory))
    .flatMap(rust)
    .map(read);
  const consoleManifest = join(consoleRoot, 'Cargo.toml');
  const core = [
    ...daemonAssetViolations(daemonPackage, daemonSources),
    ...coreDependencyViolations(metadata, daemonSources),
    ...sdkViolations(metadata, sdkSources, clientSources),
    ...(existsSync(consoleManifest)
      ? consoleViolations(readFileSync(consoleManifest, 'utf8'), consoleSources)
      : []),
    ...daemonCommandViolations(readFileSync(join(ROOT, 'crates/canaverald/src/local_cli.rs'), 'utf8')),
  ];
  for (const violation of core) console.error(`Core boundary crossing: ${violation}`);
  if (core.length) process.exit(1);
  console.log('Core boundaries hold.');
}
