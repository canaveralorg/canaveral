#!/usr/bin/env node
// Enforces the boundaries of the Rust core: the daemon links no client program,
// makes no API calls, declares only local commands and serves no static assets.
// Every client reaches the API through the SDK, the CLI links no workspace crate
// but the SDK (its tests may also link the domain, to check a copy against the
// original), and the SDK links none. No client but the SDK's
// transport opens a connection, and neither does the Console, a workspace of
// its own.
//
// script/boundaries.json registers every manifest directory as a component of
// a kind, and each kind lists the kinds it may depend on. Components form no
// cycle, and only the domain and the persistence component name the raw
// record layout; see recordAccessViolations.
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
const clientWorkspaceDependencies = new Set([sdk]);
// Development dependencies are not part of a build: the CLI's tests may link
// these as well, and only through a development dependency of its own.
const clientTestDependencies = new Set(['canaveral-domain']);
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
    const devOnly = dependency => dependency.dep_kinds.every(({ kind }) => kind === 'dev');
    function visit(id, testOnly = false) {
      if (seen.has(id)) return;
      seen.add(id);
      if (id !== pkg.id && members.has(id)) {
        const dependency = packages.get(id);
        const allowed = name === client
          ? clientWorkspaceDependencies.has(dependency.name)
            || (testOnly && clientTestDependencies.has(dependency.name))
          : !isClient(dependency);
        if (!allowed) violations.add(`${name} depends on ${dependency.name}`);
      }
      // Cargo does not include transitive development dependencies in a build.
      for (const dependency of graph.get(id)) {
        if (!devOnly(dependency)) visit(dependency.pkg, testOnly);
      }
      // The root's own development dependencies come last, so that a crate
      // that a build also reaches is judged as part of the build.
      if (id === pkg.id) {
        for (const dependency of graph.get(id)) {
          if (devOnly(dependency)) visit(dependency.pkg, true);
        }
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

// The component registry, script/boundaries.json, names the kind of every
// manifest directory. A kind lists the kinds its components may depend on.
export const kinds = ['client', 'contract', 'daemon', 'library', 'persistence', 'sdk', 'tool'];

/** The registry as it is written: sorted, one entry per line. */
export function formatRegistry(registry) {
  const sorted = object => Object.keys(object).sort();
  const value = item => Array.isArray(item)
    ? `[${[...item].sort().map(entry => JSON.stringify(entry)).join(', ')}]`
    : JSON.stringify(item);
  const sections = sorted(registry).map(section => {
    const entries = sorted(registry[section])
      .map(key => `    ${JSON.stringify(key)}: ${value(registry[section][key])}`);
    return entries.length
      ? `  ${JSON.stringify(section)}: {\n${entries.join(',\n')}\n  }`
      : `  ${JSON.stringify(section)}: {}`;
  });
  return `{\n${sections.join(',\n')}\n}\n`;
}

const directoryOf = (root, manifestPath) => posix(relative(root, dirname(manifestPath)));

/**
 * Registry violations: a manifest directory without a component, a component
 * without a manifest, an unknown kind, an edge its kind does not allow and a
 * cycle between components. `consoleMetadata` is the Console's package in the
 * same shape as a Cargo metadata package, or null.
 */
export function registryViolations(metadata, consoleMetadata, registry) {
  const root = metadata.workspace_root;
  const members = metadata.packages.filter(pkg => metadata.workspace_members.includes(pkg.id));
  const packages = consoleMetadata ? [...members, consoleMetadata] : members;
  const components = registry.components ?? {};
  const rules = registry.kinds ?? {};
  const violations = [];
  const directories = new Map(packages.map(pkg => [directoryOf(root, pkg.manifest_path), pkg]));
  for (const directory of [...directories.keys()].sort()) {
    if (!(directory in components)) violations.push(`${directory} is not a registered component`);
  }
  for (const [directory, kind] of Object.entries(components).sort()) {
    if (!directories.has(directory)) violations.push(`${directory} is registered but has no manifest`);
    if (!kinds.includes(kind) || !Array.isArray(rules[kind])) violations.push(`${directory} has the unknown kind ${kind}`);
  }
  const edges = new Map();
  for (const [directory, pkg] of directories) {
    const targets = new Set();
    for (const dependency of pkg.dependencies) {
      if (!dependency.path) continue;
      const target = posix(relative(root, dependency.path));
      if (target === directory || !directories.has(target)) continue;
      targets.add(target);
      const from = components[directory];
      const to = components[target];
      if (from && to && Array.isArray(rules[from]) && !rules[from].includes(to)) {
        violations.push(`${directory} (${from}) depends on ${target} (${to})`);
      }
    }
    edges.set(directory, [...targets].sort());
  }
  const cycles = new Set();
  const visit = (directory, path) => {
    const at = path.indexOf(directory);
    if (at !== -1) {
      const cycle = path.slice(at);
      const start = cycle.indexOf([...cycle].sort()[0]);
      const ordered = [...cycle.slice(start), ...cycle.slice(0, start)];
      cycles.add([...ordered, ordered[0]].join(' -> '));
      return;
    }
    for (const target of edges.get(directory) ?? []) visit(target, [...path, directory]);
  };
  for (const directory of [...edges.keys()].sort()) visit(directory, []);
  for (const cycle of [...cycles].sort()) violations.push(`components form a cycle: ${cycle}`);
  return violations;
}

/** Comments, strings and character literals become spaces. */
function rustCode(source) {
  let code = '';
  for (let at = 0; at < source.length;) {
    const rest = source.slice(at);
    let match;
    if (rest.startsWith('//')) {
      const end = source.indexOf('\n', at);
      match = end === -1 ? rest : source.slice(at, end);
    } else if (rest.startsWith('/*')) {
      let depth = 0;
      let end = at;
      for (; end < source.length; end += 1) {
        if (source.startsWith('/*', end)) { depth += 1; end += 1; } else if (source.startsWith('*/', end)) {
          end += 1;
          if (--depth === 0) break;
        }
      }
      match = source.slice(at, end + 1);
    } else if ((match = /^b?r(#*)"/.exec(rest))) {
      const close = `"${match[1]}`;
      const end = source.indexOf(close, at + match[0].length);
      match = end === -1 ? rest : source.slice(at, end + close.length);
    } else if ((match = /^b?"(?:\\[\s\S]|[^"\\])*"/.exec(rest))) {
      match = match[0];
    } else if ((match = /^b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^'\\\n])'/.exec(rest))) {
      match = match[0];
    } else if ((match = /^[A-Za-z_][\w]*/.exec(rest))) {
      code += match[0];
      at += match[0].length;
      continue;
    }
    if (typeof match === 'string') {
      code += match.replace(/[^\n]/g, ' ');
      at += match.length;
    } else {
      code += source[at];
      at += 1;
    }
  }
  return code;
}

/** The text of the group that opens at `open`, without its braces. */
function group(code, open) {
  let depth = 0;
  for (let end = open; end < code.length; end += 1) {
    if (code[end] === '{') depth += 1;
    if (code[end] === '}' && --depth === 0) return code.slice(open + 1, end);
  }
  return code.slice(open + 1);
}

/** The paths a `use` tree names, `a::{b, c::{d as e}}` giving `a::b` and `a::c::d`. */
function expandTree(prefix, tree, found, aliases) {
  const parts = [];
  let depth = 0;
  let start = 0;
  for (let index = 0; index < tree.length; index += 1) {
    if (tree[index] === '{') depth += 1;
    if (tree[index] === '}') depth -= 1;
    if (tree[index] === ',' && depth === 0) {
      parts.push(tree.slice(start, index));
      start = index + 1;
    }
  }
  parts.push(tree.slice(start));
  for (const part of parts.map(part => part.replace(/\s+/g, ' ').trim()).filter(Boolean)) {
    const open = part.indexOf('{');
    if (open !== -1) {
      const head = part.slice(0, open).replace(/\s/g, '');
      expandTree(prefix + head, group(part, open), found, aliases);
      continue;
    }
    const [path, alias] = part.split(/\s+as\s+/).map(item => item.replace(/\s/g, ''));
    if (path === 'self') {
      if (prefix) found.push(prefix.replace(/::$/, ''));
      else if (alias && alias !== '_') aliases.add(alias);
      continue;
    }
    found.push(prefix + path);
  }
}

/**
 * Every path named after `crateName::` in a Rust source, in `use` trees and
 * inline, without comments and strings: groups are expanded, renames dropped,
 * and an alias of the crate itself (`use crate_name as alias;`) is followed.
 */
export function rustPaths(source, crateName) {
  const name = crateName.replace(/-/g, '_');
  const code = rustCode(source);
  const found = [];
  const aliases = new Set([name]);
  for (const match of code.matchAll(new RegExp(`\\b${name}\\s+as\\s+([A-Za-z_]\\w*)`, 'g'))) {
    if (match[1] !== '_') aliases.add(match[1]);
  }
  const scan = alias => {
    const head = new RegExp(`(?<![\\w:])${alias}\\s*::\\s*`, 'g');
    for (const match of code.matchAll(head)) {
      let at = match.index + match[0].length;
      if (code[at] === '{') {
        const before = aliases.size;
        expandTree('', group(code, at), found, aliases);
        for (const added of [...aliases].slice(before)) scan(added);
        continue;
      }
      const path = /^(?:[A-Za-z_]\w*\s*::\s*)*(?:[A-Za-z_]\w*|\*)/.exec(code.slice(at));
      if (!path) continue;
      at += path[0].length;
      const rest = /^\s*::\s*\{/.exec(code.slice(at));
      const prefix = path[0].replace(/\s/g, '');
      if (rest) expandTree(`${prefix}::`, group(code, at + rest[0].length - 1), found, aliases);
      else found.push(prefix);
    }
  };
  for (const alias of [...aliases]) scan(alias);
  return found;
}

// The record layout belongs to the persistence component. Everything else
// reaches it through canaveral_domain::persistence, if at all.
const recordItems = new Set(['Record', 'RecordKey', 'Reader', 'Transaction', 'read_view', 'scan_changes', 'apply']);
const recordOwner = 'crates/canaveral-domain';

/**
 * The raw record items a source names from canaveral_domain. A glob import
 * names nothing by itself; the items it brings in are named bare.
 */
export function recordAccess(source) {
  const named = new Set();
  for (const path of rustPaths(source, 'canaveral_domain')) {
    const [first] = path.split('::');
    if (recordItems.has(first)) named.add(first);
  }
  return [...named].sort();
}

/**
 * Sources outside the persistence component and the domain that name the
 * record layout, the store's read and write traits or the apply entry points
 * from canaveral_domain. A listed exception holds only while the file still
 * offends; a stale one is a violation, so the list can only shrink.
 */
export function recordAccessViolations(sources, registry) {
  const owners = [recordOwner, ...Object.entries(registry.components ?? {})
    .filter(([, kind]) => kind === 'persistence').map(([directory]) => directory)];
  const exceptions = registry.recordAccessExceptions ?? {};
  const violations = [];
  const offenders = new Set();
  for (const [path, source] of sources) {
    if (owners.some(owner => path.startsWith(`${owner}/`))) continue;
    const named = recordAccess(source);
    if (!named.length) continue;
    offenders.add(path);
    if (!(path in exceptions)) {
      violations.push(`${path} names canaveral_domain::{${named.join(', ')}} outside canaveral_domain::persistence`);
    }
  }
  for (const [path, issue] of Object.entries(exceptions).sort()) {
    if (!offenders.has(path)) violations.push(`${path} is a stale record access exception (${issue})`);
    if (!/^CVRL-\d+$/.test(issue)) violations.push(`${path} has an exception without an issue ID`);
  }
  return violations.sort();
}

// Test sources: a tests, benches or examples directory, or a file named
// tests.rs, test.rs or ending in _tests.rs, which a #[cfg(test)] module loads.
const isTestSource = path => /(?:^|\/)(?:tests|benches|examples)\/|(?:^|\/|_)tests?\.rs$/.test(path);
const persistenceIssue = /^CVRL-\d+(?: [\w-]+)*$/;

/**
 * Non-test sources outside the domain and the persistence component that
 * name canaveral_domain::persistence. The record layout stays inside the
 * domain and the store; `persistenceAccessExceptions` lists the daemon files
 * that still reach it, each with its issue. A stale exception is a
 * violation, so the list only shrinks.
 */
export function persistenceAccessViolations(sources, registry) {
  const owners = [recordOwner, ...Object.entries(registry.components ?? {})
    .filter(([, kind]) => kind === 'persistence').map(([directory]) => directory)];
  const exceptions = registry.persistenceAccessExceptions ?? {};
  const violations = [];
  const offenders = new Set();
  for (const [path, source] of sources) {
    if (isTestSource(path) || owners.some(owner => path.startsWith(`${owner}/`))) continue;
    const named = rustPaths(withoutTests(source), 'canaveral_domain')
      .some(path => path.split('::')[0] === 'persistence');
    if (!named) continue;
    offenders.add(path);
    if (!(path in exceptions)) {
      violations.push(`${path} names canaveral_domain::persistence outside the domain and the store`);
    }
  }
  for (const [path, issue] of Object.entries(exceptions).sort()) {
    if (!offenders.has(path)) violations.push(`${path} is a stale persistence access exception (${issue})`);
    if (!persistenceIssue.test(issue)) violations.push(`${path} has an exception without an issue ID`);
  }
  return violations.sort();
}

// The module map, the `modules` key of script/boundaries.json, names the
// owner of every module below these crate roots, keyed `<crate>::<path>`.
// `canaverald-bin` is the daemon's binary root.
export const moduleRoots = {
  'canaveral-domain': 'crates/canaveral-domain/src/lib.rs',
  canaverald: 'crates/canaverald/src/lib.rs',
  'canaverald-bin': 'crates/canaverald/src/main.rs',
};
export const owners = [
  'access', 'cluster', 'compute', 'container', 'environment', 'foundation', 'host', 'identity',
  'lifecycle', 'network', 'storage',
];
const issueId = /^CVRL-\d+$/;

/**
 * One module map value: `<owner>`, `<owner> converted`, `unsplit <owner>
 * <owner>... <issue>` for a module that still holds several owners' code, or
 * `alias <owner> <issue>` for a path kept for old callers. Returns
 * { owners, status, issue } or a string naming the problem.
 */
export function parseModuleEntry(value) {
  const words = typeof value === 'string' ? value.split(' ') : [];
  const known = list => list.length > 0 && list.every(owner => owners.includes(owner));
  const [first, ...rest] = words;
  if (first === 'unsplit' || first === 'alias') {
    const issue = rest.at(-1);
    const named = rest.slice(0, -1);
    if (!issueId.test(issue ?? '')) return `${first} needs the issue that resolves it`;
    if (!known(named) || (first === 'alias' ? named.length !== 1 : named.length < 2)) {
      return first === 'alias' ? 'alias needs one known owner' : 'unsplit needs two or more known owners';
    }
    return { owners: named, status: first, issue };
  }
  if (!known([first]) || (rest.length && (rest.length > 1 || rest[0] !== 'converted'))) {
    return `expected an owner from ${owners.join(', ')}, optionally followed by converted`;
  }
  return { owners: [first], status: rest[0] ?? 'mapped' };
}

const isTestModule = name => name === 'tests' || name.endsWith('_tests');

/** The modules and the `use … as name;` aliases a source declares at its top level. */
export function declaredModules(source) {
  const code = rustCode(source);
  const visibility = '(?:pub(?:\\s*\\([^)]*\\))?\\s+)?';
  const modules = [...code.matchAll(new RegExp(`^${visibility}mod\\s+([A-Za-z_]\\w*)\\s*[;{]`, 'gm'))]
    .map(match => match[1]).filter(name => !isTestModule(name));
  const aliases = [...code.matchAll(new RegExp(`^${visibility}use\\s+[^;]*?\\bas\\s+([A-Za-z_]\\w*)\\s*;`, 'gm'))]
    .map(match => match[1]);
  return { modules: [...new Set(modules)].sort(), aliases: [...new Set(aliases)].sort() };
}

/**
 * The file of a module and the directory of its children. `files` maps
 * repository paths to sources. An inline module has no file.
 */
function moduleLocation(files, key) {
  const [crate, ...segments] = key.split('::');
  const root = moduleRoots[crate];
  if (!root) return null;
  const src = root.slice(0, root.lastIndexOf('/'));
  if (!segments.length) return { file: root, directory: src };
  const directory = `${src}/${segments.join('/')}`;
  const file = [`${directory}.rs`, `${directory}/mod.rs`].find(path => files.has(path)) ?? null;
  return { file, directory };
}

const parentOf = key => key.slice(0, key.lastIndexOf('::'));

/**
 * Module map violations: a module below a crate root or below a mapped
 * module with mapped children that has no entry, an entry whose module is no
 * longer declared, a malformed entry, and a `converted` module that reaches
 * a mapped peer's submodule through `crate::` instead of the peer's root.
 * `files` maps repository paths to the Rust sources of the root crates.
 */
export function moduleMapViolations(files, modules) {
  const violations = [];
  const entries = new Map();
  for (const [key, value] of Object.entries(modules ?? {})) {
    const entry = parseModuleEntry(value);
    if (typeof entry === 'string') violations.push(`${key} has a malformed module entry "${value}": ${entry}`);
    else entries.set(key, entry);
    if (!(key.split('::')[0] in moduleRoots) || !key.includes('::')) {
      violations.push(`${key} is not below a mapped crate root (${Object.keys(moduleRoots).join(', ')})`);
    }
  }
  const declared = new Map();
  const declarations = key => {
    if (!declared.has(key)) {
      const location = moduleLocation(files, key);
      const source = location?.file ? files.get(location.file) : null;
      declared.set(key, source == null ? { modules: [], aliases: [] } : declaredModules(source));
    }
    return declared.get(key);
  };
  // A crate root, and a module with at least one mapped child, map all of
  // their children.
  const expanded = new Set(Object.keys(moduleRoots));
  for (const key of Object.keys(modules ?? {})) if (key.includes('::')) expanded.add(parentOf(key));
  for (const parent of [...expanded].sort()) {
    for (const child of declarations(parent).modules) {
      if (!(`${parent}::${child}` in (modules ?? {}))) violations.push(`${parent}::${child} is not mapped to an owner`);
    }
  }
  for (const [key, entry] of entries) {
    if (!key.includes('::') || !(key.split('::')[0] in moduleRoots)) continue;
    const name = key.slice(key.lastIndexOf('::') + 2);
    const parent = declarations(parentOf(key));
    if (!parent.modules.includes(name) && !(entry.status === 'alias' && parent.aliases.includes(name))) {
      violations.push(`${key} is mapped but no longer declared`);
    }
  }
  for (const [key, entry] of [...entries].sort()) {
    if (entry.status !== 'converted') continue;
    const [crate] = key.split('::');
    const location = moduleLocation(files, key);
    if (!location) continue;
    const own = [...files].filter(([path]) => !isTestSource(path)
      && (path === location.file || path.startsWith(`${location.directory}/`)));
    for (const [path, source] of own.sort(([a], [b]) => a.localeCompare(b))) {
      for (const used of new Set(rustPaths(withoutTests(source), 'crate'))) {
        const segments = used.split('::');
        for (let depth = segments.length - 1; depth > 0; depth -= 1) {
          const peer = [crate, ...segments.slice(0, depth)].join('::');
          if (!entries.has(peer)) continue;
          const related = peer === key || peer.startsWith(`${key}::`) || key.startsWith(`${peer}::`);
          if (!related && declarations(peer).modules.includes(segments[depth])) {
            violations.push(`${path} in converted ${key} reaches crate::${segments.slice(0, depth + 1).join('::')} instead of the root of ${peer}`);
          }
          break;
        }
      }
    }
  }
  return [...new Set(violations)].sort();
}

// Decision 8: Container > Network, so Network never reads Container or
// Cluster internals. Its files are the Network owner's modules in the domain.
const networkDomain = 'crates/canaveral-domain/src/';
const isNetworkFile = path => path.startsWith(networkDomain)
  && (path.startsWith(`${networkDomain}apply/network/`) || path.startsWith(`${networkDomain}network/`)
    || [`${networkDomain}apply/network.rs`, `${networkDomain}network.rs`,
      `${networkDomain}apply/project_network.rs`, `${networkDomain}apply/project_endpoints.rs`].includes(path));
const networkPorts = `${networkDomain}apply/network/ports.rs`;
const endpointComposition = `${networkDomain}apply/endpoint_projection.rs`;
const containerInternals = /\b(?:permanent\s*::\s*service|container\s*::\s*(?:readiness|placement)|remote_service\s*::|mutation\s*::\s*cluster)\b/;
const readinessPath = /\b(?:readiness|permanent\s*::\s*service)\s*::\s*(?:ready|ready_set|ReadyReplica)\b/;
const identityKey = /\bRecordKey\s*::\s*(?:OrganisationGrant|ProjectGrant|Password|AccountMemberships|MembershipRevision|OrganisationWatchRevision|ProjectWatchRevision|OrganisationRevision|Session|JoinVerifier|JoinBinding)\b/;
const clusterHelper = /(?<![\w])(?:current_node|node_ledger|write_ledger)\b/;
const networkName = /\b(?:EndpointCandidate|ProjectEndpointSnapshot|endpoint_snapshot|IngressBackend|committed_project_network)\b/;

/**
 * Network peer violations in the domain crate. Network files, outside their
 * tests, name no Container readiness or placement, no remote-service
 * placement and no Cluster mutation module; Identity record keys and the
 * Cluster helpers current_node, node_ledger and write_ledger appear only in
 * Network's ports file; and only the endpoint composition combines Container
 * readiness with Network. `files` maps repository paths to sources.
 */
export function networkPeerViolations(files) {
  const violations = [];
  for (const [path, source] of [...files].sort(([a], [b]) => a.localeCompare(b))) {
    if (!path.startsWith(networkDomain) || isTestSource(path) || /_tests\//.test(path)) continue;
    const code = rustCode(withoutTests(source));
    if (isNetworkFile(path)) {
      const peer = containerInternals.exec(code);
      if (peer) violations.push(`${path} is Network and names ${peer[0].replace(/\s/g, '')}`);
      if (path !== networkPorts) {
        const key = identityKey.exec(code);
        if (key) violations.push(`${path} reads the Identity key ${key[0].replace(/\s/g, '')} outside ${networkPorts}`);
        const helper = clusterHelper.exec(code);
        if (helper) violations.push(`${path} calls the Cluster helper ${helper[0]} outside ${networkPorts}`);
      }
    } else if (path !== endpointComposition && !path.startsWith(`${networkDomain}apply/container/`)
      && readinessPath.test(code) && networkName.test(code)) {
      violations.push(`${path} combines Container readiness with Network outside ${endpointComposition}`);
    }
  }
  return violations;
}

// Record families: `recordFamilies` maps a RecordKey variant to the module
// that owns it, and only that owner's files in the domain name it.
const domainSource = 'crates/canaveral-domain/src/';
const familyIssue = /^CVRL-\d+$/;
const pathRoots = ['crate', 'super', 'self', 'canaveral_domain'];

/** The RecordKey variants a Rust source names, in paths, `use` groups and aliases. */
export function recordFamilyNames(source) {
  const named = new Set(rustPaths(source, 'RecordKey').map(path => path.split('::')[0]));
  for (const root of pathRoots) {
    for (const path of rustPaths(source, root)) {
      const segments = path.split('::');
      const at = segments.indexOf('RecordKey');
      if (at !== -1 && at + 1 < segments.length) named.add(segments[at + 1]);
    }
  }
  return named;
}

/** The repository path prefixes of a domain module key, its file and its directory. */
const modulePaths = key => {
  const [crate, ...segments] = key.split('::');
  if (crate !== 'canaveral-domain' || !segments.length) return [];
  const base = `${domainSource}${segments.join('/')}`;
  return [`${base}.rs`, `${base}/`];
};

/**
 * Record family violations in the domain crate. A family is named outside
 * its owner's files, the domain modules the module map gives to the owner of
 * the family's module, unless `recordFamilyExceptions` lists the file and
 * family (`"<path> <Family>": "<issue>"`). Tests, persistence.rs and the
 * file that defines `enum RecordKey` are exempt. An exception whose file no
 * longer names its family is stale, so the list only shrinks. `files` maps
 * repository paths to sources.
 */
export function recordFamilyViolations(files, registry) {
  const families = registry.recordFamilies ?? {};
  const exceptions = registry.recordFamilyExceptions ?? {};
  const modules = registry.modules ?? {};
  const violations = [];
  const ownerOf = key => {
    const entry = parseModuleEntry(modules[key]);
    return typeof entry === 'object' && entry.owners.length === 1 ? entry.owners[0] : null;
  };
  const ownerFiles = new Map();
  for (const [family, module] of Object.entries(families).sort()) {
    const owner = ownerOf(module);
    if (!owner) {
      violations.push(`record family ${family} names ${module}, which is not a module with one owner`);
      continue;
    }
    const prefixes = Object.keys(modules)
      .filter(key => {
        const entry = parseModuleEntry(modules[key]);
        return typeof entry === 'object' && entry.status !== 'alias'
          && entry.owners.length === 1 && entry.owners[0] === owner;
      })
      .flatMap(modulePaths);
    ownerFiles.set(family, prefixes);
  }
  const named = new Set();
  for (const [path, source] of [...files].sort(([a], [b]) => a.localeCompare(b))) {
    if (!path.startsWith(domainSource) || isTestSource(path) || /_tests\//.test(path)
      || path === `${domainSource}persistence.rs` || /\benum\s+RecordKey\b/.test(rustCode(source))) continue;
    for (const family of [...recordFamilyNames(withoutTests(source))].sort()) {
      const prefixes = ownerFiles.get(family);
      if (!prefixes || prefixes.some(prefix => path === prefix || path.startsWith(prefix))) continue;
      const key = `${path} ${family}`;
      named.add(key);
      if (!(key in exceptions)) {
        violations.push(`${path} names the record family RecordKey::${family}, which ${families[family]} owns`);
      }
    }
  }
  for (const [key, issue] of Object.entries(exceptions).sort()) {
    if (!named.has(key)) violations.push(`${key} is a stale record family exception (${issue})`);
    if (!familyIssue.test(issue)) violations.push(`${key} has an exception without an issue ID`);
  }
  return violations.sort();
}

/** The module map as a table, one module per line, for `--report`. */
export function moduleReport(modules) {
  const rows = Object.entries(modules ?? {}).sort(([a], [b]) => a.localeCompare(b)).map(([key, value]) => {
    const entry = parseModuleEntry(value);
    if (typeof entry === 'string') return [key, 'malformed', value];
    return [key, entry.issue ? `${entry.status} (${entry.issue})` : entry.status, entry.owners.join(', ')];
  });
  const header = ['Module', 'Status', 'Owner'];
  const widths = header.map((title, column) => Math.max(title.length, ...rows.map(row => row[column].length)));
  const line = row => row.map((cell, column) => cell.padEnd(widths[column])).join('  ').trimEnd();
  const counts = new Map();
  for (const [, , owner] of rows) for (const name of owner.split(', ')) counts.set(name, (counts.get(name) ?? 0) + 1);
  const summary = [...counts].sort(([a], [b]) => a.localeCompare(b)).map(([name, count]) => `${name} ${count}`);
  return [line(header), ...rows.map(line), '', `${rows.length} modules: ${summary.join(', ')}`].join('\n');
}

/** The Console's package, read from its manifest, in the shape of Cargo metadata. */
export function consolePackage(manifestPath, manifest) {
  const dependencies = [];
  let section = '';
  for (const line of manifest.split('\n')) {
    const header = /^\s*\[([^\]]+)\]\s*$/.exec(line);
    if (header) {
      section = header[1].replace(/\s+/g, '');
      continue;
    }
    if (!/(?:^|\.)(?:dev-|build-)?dependencies$/.test(section)) continue;
    const entry = /^\s*([\w-]+)\s*=.*\bpath\s*=\s*"([^"]+)"/.exec(line);
    if (entry) dependencies.push({ name: entry[1], path: resolve(dirname(manifestPath), entry[2]) });
  }
  return { id: 'apps/console', name: 'canaveral-console', manifest_path: manifestPath, dependencies };
}

/** Every Rust source below a directory, skipping build output and hidden directories. */
function rustSources(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap(entry => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return entry.name === 'target' || entry.name.startsWith('.') ? [] : rustSources(path);
    return entry.name.endsWith('.rs') ? [path] : [];
  });
}

function assetSources(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap(entry => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return assetSources(path);
    return /\.(?:rs|html?|js|css)$/.test(entry.name) ? [path] : [];
  });
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  const registry = JSON.parse(readFileSync(join(ROOT, 'script/boundaries.json'), 'utf8'));
  const moduleSources = new Map([...new Set(Object.values(moduleRoots).map(root => join(ROOT, dirname(root))))]
    .flatMap(rustSources).map(path => [posix(relative(ROOT, path)), readFileSync(path, 'utf8')]));
  const modules = [
    ...moduleMapViolations(moduleSources, registry.modules),
    ...networkPeerViolations(moduleSources),
    ...recordFamilyViolations(moduleSources, registry),
  ];
  // The module map needs no cargo: print it with its violations and stop.
  if (process.argv.includes('--report')) {
    console.log(moduleReport(registry.modules));
    for (const violation of modules) console.error(`Core boundary crossing: ${violation}`);
    process.exit(modules.length ? 1 : 0);
  }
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
  const componentSources = Object.keys(registry.components ?? {})
    .map(directory => join(ROOT, directory))
    .filter(directory => existsSync(directory))
    .flatMap(rustSources)
    .map(read);
  core.push(
    ...registryViolations(metadata, existsSync(consoleManifest)
      ? consolePackage(consoleManifest, readFileSync(consoleManifest, 'utf8'))
      : null, registry),
    ...recordAccessViolations(componentSources, registry),
    ...persistenceAccessViolations(componentSources, registry),
    ...modules,
  );
  for (const violation of core) console.error(`Core boundary crossing: ${violation}`);
  if (core.length) process.exit(1);
  console.log('Core boundaries hold.');
}
