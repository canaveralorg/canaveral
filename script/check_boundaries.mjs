#!/usr/bin/env node
// Enforces the boundaries of the Rust core: the daemon links no client program,
// makes no API calls, declares only local commands and serves no static assets.
// Every client reaches the API through the SDK, the CLI links no workspace crate
// but the domain and the SDK, and the SDK links none.
import { execFileSync } from 'node:child_process';
import { readdirSync, readFileSync } from 'node:fs';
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

// The SDK is the one client of the API. Only its transport knows how bytes
// travel, and no other client can build a request of its own.
export function sdkViolations(metadata, sdkSources) {
  const members = metadata.packages.filter(pkg => metadata.workspace_members.includes(pkg.id));
  const names = new Set(members.map(pkg => pkg.name));
  if (!names.has(sdk)) throw new Error(`Missing core package ${sdk}`);
  const violations = [];
  for (const pkg of members.filter(isClient)) {
    for (const dependency of pkg.dependencies) {
      if (pkg.name !== sdk && isHttpClient(dependency)) {
        violations.push(`${pkg.name} depends on ${dependency.name} instead of reaching the API through ${sdk}`);
      }
      if (pkg.name === sdk && dependency.kind !== 'dev' && names.has(dependency.name)) {
        violations.push(`${sdk} depends on ${dependency.name}`);
      }
    }
  }
  for (const [path, source] of sdkSources) {
    if (path !== sdkTransport && /\b(?:reqwest|tokio_tungstenite|tungstenite|hyper|hyper_util)\s*::/.test(source)) {
      violations.push(`${path} uses an HTTP or WebSocket library outside ${sdkTransport}`);
    }
  }
  return violations.sort();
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
  const sdkSources = assetSources(join(dirname(member(sdk).manifest_path), 'src')).map(read);
  const core = [
    ...daemonAssetViolations(daemonPackage, daemonSources),
    ...coreDependencyViolations(metadata, daemonSources),
    ...sdkViolations(metadata, sdkSources),
    ...daemonCommandViolations(readFileSync(join(ROOT, 'crates/canaverald/src/local_cli.rs'), 'utf8')),
  ];
  for (const violation of core) console.error(`Core boundary crossing: ${violation}`);
  if (core.length) process.exit(1);
  console.log('Core boundaries hold.');
}
