#!/usr/bin/env node
// Enforces the boundaries of the Rust core: the daemon links no client program,
// makes no API calls, declares only local commands and serves no static assets.
// Every client reaches the API through the SDK, the CLI links no workspace crate
// but the SDK (its tests may also link the domain, to check a copy against the
// original, and the owner crates the domain links), and the SDK links none.
// No client but the SDK's
// transport opens a connection, and neither does the Console, a workspace of
// its own.
//
// tools/ci/boundaries.json registers every manifest directory as a component of
// a kind, and each kind lists the kinds it may depend on. Components form no
// cycle, and only the domain and the persistence component name the raw
// record layout; see recordAccessViolations.
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const posix = path => path.split(sep).join('/');

const daemon = 'canaverald';
const client = 'canaveral-cli';
const sdk = 'canaveral-sdk';
const sdkTransport = 'src/sdk/rust/src/transport/http.rs';
const clientWorkspaceDependencies = new Set([sdk]);
// Development dependencies are not part of a build: the CLI's tests may link
// these as well, and only through a development dependency of its own. The
// domain reads its routes from the contract crate, so a test that links the
// domain links `canaveral-api` behind it.
const clientTestDependencies = new Set(['canaveral-domain', 'canaveral-api']);
// The domain re-exports the owner crates lifted out of it. A client may reach
// one only behind the domain, never through a declaration of its own.
const domain = 'canaveral-domain';
const isOwner = pkg => pkg.metadata?.canaveral?.component === 'owner';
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
  'MeshWorker', 'HostExecutor', 'HostExecutorClearNamespace', 'Installer', 'MeshRotateLocal', 'VmPlacement', 'Status',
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
    const direct = new Set(graph.get(pkg.id).map(dependency => dependency.pkg));
    function visit(id, testOnly = false, behindDomain = false) {
      if (seen.has(id)) return;
      seen.add(id);
      const dependency = packages.get(id);
      if (id !== pkg.id && members.has(id)) {
        const allowed = name === client
          ? clientWorkspaceDependencies.has(dependency.name)
            || (testOnly && clientTestDependencies.has(dependency.name))
            || (behindDomain && isOwner(dependency) && !direct.has(id))
          : !isClient(dependency);
        if (!allowed) violations.add(`${name} depends on ${dependency.name}`);
      }
      const behind = behindDomain || (id !== pkg.id && dependency?.name === domain);
      // Cargo does not include transitive development dependencies in a build.
      for (const next of graph.get(id)) {
        if (!devOnly(next)) visit(next.pkg, testOnly, behind);
      }
      // The root's own development dependencies come last, so that a crate
      // that a build also reaches is judged as part of the build.
      if (id === pkg.id) {
        for (const next of graph.get(id)) {
          if (devOnly(next)) visit(next.pkg, true);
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
          && sources.some(([path]) => path === 'src/apps/daemon/src/acme/transport.rs')) {
          for (const [path, source] of sources) {
            if (!/^src\/apps\/daemon\/src\/acme\/(?:transport|tests)\.rs$/.test(path)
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
    if (clientLibrary.test(name)) violations.add(`src/apps/console depends on ${name}`);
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

// Startup and transport carry bytes and wire the pieces together. Who may do
// what is decided in the API and the owners, never here, so these files name
// none of the policy vocabulary. The word boundary keeps clap's ArgAction::Set
// from matching Action::.
export const startupFiles = [
  'src/apps/daemon/src/transport.rs',
  'src/apps/daemon/src/config.rs',
  'src/apps/daemon/src/config/compose.rs',
  'src/apps/daemon/src/config/compose/serve.rs',
  'src/apps/daemon/src/main.rs',
  'src/apps/daemon/src/local_cli.rs',
];
const policyWord = /\b(?:(?:authorise|Principal|Visibility|require_operator|ProjectRole|OrganisationRole)\b|Action::)/;

export function startupPolicyViolations(sourceFiles) {
  const violations = [];
  for (const [file, source] of sourceFiles) {
    if (!startupFiles.includes(file)) continue;
    const code = withoutTests(source).replace(/\/\/.*$/gm, '');
    const found = policyWord.exec(code);
    if (found) violations.push(`${file} names policy (${found[0]}); decide it in the API or an owner`);
  }
  return violations;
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

// The component registry, tools/ci/boundaries.json, names the kind of every
// manifest directory. A kind lists the kinds its components may depend on.
export const kinds = ['client', 'contract', 'daemon', 'library', 'persistence', 'sdk', 'test', 'tool'];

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

/**
 * One `components` value: `<kind>`, or `<kind> <owner>` for a component in
 * the owner graph. `mixed` marks a crate whose modules have several owners;
 * the module rules judge it. Returns { kind, owner, malformed }.
 */
export function parseComponent(value) {
  const [kind, owner = null, ...rest] = typeof value === 'string' ? value.split(' ') : [];
  return { kind, owner, malformed: rest.length > 0 };
}
const kindOf = value => parseComponent(value).kind;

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
  for (const [directory, kind] of Object.entries(components).map(([key, value]) => [key, kindOf(value)]).sort()) {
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
      const from = components[directory] && kindOf(components[directory]);
      const to = components[target] && kindOf(components[target]);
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

const contractProbe = 'canaveral-contract-probe';

/**
 * The contract probe is test code: no workspace package depends on it, as a
 * normal, development or build dependency, and the real contract,
 * `src/core/api/openapi.yaml`, never holds its path.
 */
export function contractProbeViolations(metadata, contract) {
  const violations = [];
  for (const pkg of metadata.packages.filter(pkg => metadata.workspace_members.includes(pkg.id))) {
    if (pkg.name !== contractProbe && pkg.dependencies.some(dependency => dependency.name === contractProbe)) {
      violations.push(`${pkg.name} depends on ${contractProbe}, which is test-only`);
    }
  }
  if (/^\s+["']?\/contract-probe\b/m.test(contract)) {
    violations.push('src/core/api/openapi.yaml holds the contract probe path /contract-probe');
  }
  return violations;
}

/** Tarjan's strongly connected components with more than one node, or a self loop, each sorted. */
export function cyclesOf(nodes, edges) {
  let index = 0;
  const indices = new Map();
  const lowest = new Map();
  const stack = [];
  const onStack = new Set();
  const found = [];
  const connect = node => {
    indices.set(node, index);
    lowest.set(node, index);
    index += 1;
    stack.push(node);
    onStack.add(node);
    for (const next of edges.get(node) ?? []) {
      if (!indices.has(next)) {
        connect(next);
        lowest.set(node, Math.min(lowest.get(node), lowest.get(next)));
      } else if (onStack.has(next)) {
        lowest.set(node, Math.min(lowest.get(node), indices.get(next)));
      }
    }
    if (lowest.get(node) !== indices.get(node)) return;
    const component = [];
    let member;
    do {
      member = stack.pop();
      onStack.delete(member);
      component.push(member);
    } while (member !== node);
    if (component.length > 1 || (edges.get(node) ?? []).includes(node)) found.push(component.sort());
  };
  for (const node of [...nodes].sort()) if (!indices.has(node)) connect(node);
  return found.sort((a, b) => a.join().localeCompare(b.join()));
}

// Kinds outside the owner graph: their kind alone governs them.
const unownedKinds = new Set(['client', 'contract', 'sdk', 'test', 'tool']);

/**
 * The owner order of decision 8 at crate level. `registry.owners` lists, for
 * each owner, the owners it may use; the graph is acyclic, Foundation is a
 * leaf and no owner uses composition. Each daemon, library and persistence
 * component names its owner, or `mixed` when its modules have several; client,
 * SDK, tool and contract components name none. Every crate edge between
 * owned components, of any kind, feature or platform, stays within one owner
 * or is permitted. Edges into or out of a `mixed` component pass here, and the
 * module rules judge them. Returns the violations and the owner-level edges.
 */
export function ownerGraph(metadata, registry) {
  const violations = [];
  const graph = registry.owners ?? {};
  for (const owner of Object.keys(graph).sort()) {
    if (!owners.includes(owner)) violations.push(`owners names the unknown owner ${owner}`);
  }
  for (const owner of owners) {
    if (!Array.isArray(graph[owner])) violations.push(`owners has no entry for ${owner}`);
  }
  const permitted = new Map();
  for (const [owner, uses] of Object.entries(graph).sort()) {
    if (!Array.isArray(uses)) continue;
    for (const used of uses) {
      if (!owners.includes(used)) violations.push(`${owner} uses the unknown owner ${used}`);
      else if (used === 'composition') violations.push(`${owner} uses composition, which no owner may use`);
      else if (used === owner) violations.push(`${owner} lists itself in owners`);
    }
    // A use of composition is reported above and kept out of the cycle search.
    permitted.set(owner, uses.filter(used => owners.includes(used) && used !== owner && (owner === 'composition' || used !== 'composition')));
  }
  if (graph.foundation?.length) violations.push(`foundation is a leaf but uses ${graph.foundation.join(', ')}`);
  for (const cycle of cyclesOf(permitted.keys(), permitted)) violations.push(`owners form a cycle: ${cycle.join(', ')}`);

  const components = registry.components ?? {};
  const ownerOf = new Map();
  for (const [directory, value] of Object.entries(components).sort()) {
    const { kind, owner, malformed } = parseComponent(value);
    if (malformed) violations.push(`${directory} has a malformed component entry "${value}": expected a kind and at most one owner`);
    if (unownedKinds.has(kind)) {
      if (owner) violations.push(`${directory} (${kind}) is outside the owner graph but names the owner ${owner}`);
      continue;
    }
    if (!owner) violations.push(`${directory} (${kind}) names no owner`);
    else if (owner !== 'mixed' && !owners.includes(owner)) violations.push(`${directory} has the unknown owner ${owner}`);
    else ownerOf.set(directory, owner);
  }
  const root = metadata.workspace_root;
  const observed = new Map();
  const members = metadata.packages.filter(pkg => metadata.workspace_members.includes(pkg.id));
  for (const pkg of members.sort((a, b) => a.manifest_path.localeCompare(b.manifest_path))) {
    const directory = directoryOf(root, pkg.manifest_path);
    const from = ownerOf.get(directory);
    for (const dependency of pkg.dependencies) {
      if (!dependency.path) continue;
      const target = posix(relative(root, dependency.path));
      const to = ownerOf.get(target);
      if (!from || !to || target === directory || from === 'mixed' || to === 'mixed' || from === to) continue;
      if (!observed.has(from)) observed.set(from, new Set());
      observed.get(from).add(to);
      if ((permitted.get(from) ?? []).includes(to)) continue;
      const how = [
        dependency.kind === 'dev' || dependency.kind === 'build' ? dependency.kind : null,
        dependency.optional ? 'optional' : null,
        dependency.target ? `for ${dependency.target}` : null,
      ].filter(Boolean);
      violations.push(`${directory} (${from}) depends on ${target} (${to})${how.length ? ` (${how.join(', ')})` : ''}: ${from} may not use ${to}`);
    }
  }
  return { violations: [...new Set(violations)], edges: observed };
}

export const ownerGraphViolations = (metadata, registry) => ownerGraph(metadata, registry).violations;

/**
 * One `ownerCrates` or `ownerAdapters` value: `<owner> <rank>`, the rank of
 * the owner in the order of decision 8, Foundation lowest. Returns
 * { owner, rank } or a string naming the problem.
 */
export function parseOwnerRank(value) {
  const [owner, rank, ...rest] = typeof value === 'string' ? value.split(' ') : [];
  if (rest.length || !owners.includes(owner) || owner === 'composition' || !/^\d+$/.test(rank ?? '')) {
    return 'expected an owner and its rank';
  }
  return { owner, rank: Number(rank) };
}

/**
 * The owner order at crate level. `ownerCrates` maps every workspace package
 * whose manifest names `component = "owner"` to its owner and rank, and no
 * other. A dependency of an owner crate on a workspace member, of any kind
 * and on any target, is an owner crate of strictly lower rank or one of the
 * owner's `ownerAllowances`; so a sibling of the same rank, an upward edge,
 * the cycle an upward development dependency closes, and any edge to the
 * coordinator, the store, the daemon, a client or an engine all fail. An
 * engine in `ownerAdapters` reaches only its own owner's crate and owner
 * crates of lower rank, and never the coordinator, except through a
 * shrink-only `adapterExceptions` entry that names its issue.
 */
export function ownerOrderViolations(metadata, registry) {
  const violations = [];
  const members = metadata.packages.filter(pkg => metadata.workspace_members.includes(pkg.id));
  const byName = new Map(members.map(pkg => [pkg.name, pkg]));
  const ranked = (section) => {
    const parsed = new Map();
    for (const [name, value] of Object.entries(registry[section] ?? {}).sort()) {
      const entry = parseOwnerRank(value);
      if (typeof entry === 'string') violations.push(`${section} ${name} has a malformed entry "${value}": ${entry}`);
      else parsed.set(name, entry);
      if (!byName.has(name)) violations.push(`${section} ${name} is not a workspace package`);
    }
    return parsed;
  };
  const crates = ranked('ownerCrates');
  const adapters = ranked('ownerAdapters');
  for (const pkg of [...members].sort((a, b) => a.name.localeCompare(b.name))) {
    if (isOwner(pkg) && !crates.has(pkg.name)) violations.push(`${pkg.name} is an owner crate missing from ownerCrates`);
    if (crates.has(pkg.name) && !isOwner(pkg)) violations.push(`ownerCrates ${pkg.name} is not an owner crate`);
    if (isOwner(pkg) && adapters.has(pkg.name)) violations.push(`ownerAdapters ${pkg.name} is an owner crate`);
  }
  const allowances = registry.ownerAllowances ?? {};
  for (const [owner, names] of Object.entries(allowances).sort()) {
    if (!owners.includes(owner)) violations.push(`ownerAllowances names the unknown owner ${owner}`);
    for (const name of Array.isArray(names) ? names : []) {
      if (!byName.has(name)) violations.push(`ownerAllowances ${owner} names ${name}, which is not a workspace package`);
      else if (crates.has(name)) violations.push(`ownerAllowances ${owner} names the owner crate ${name}`);
    }
  }
  const how = dependency => {
    const parts = [
      dependency.kind === 'dev' || dependency.kind === 'build' ? dependency.kind : null,
      dependency.optional ? 'optional' : null,
      dependency.target ? `for ${dependency.target}` : null,
    ].filter(Boolean);
    return parts.length ? ` (${parts.join(', ')})` : '';
  };
  const workspaceDependencies = pkg => pkg.dependencies
    .filter(dependency => dependency.path && byName.has(dependency.name) && dependency.name !== pkg.name);
  for (const [name, { owner, rank }] of crates) {
    const pkg = byName.get(name);
    if (!pkg) continue;
    const allowed = new Set(allowances[owner] ?? []);
    for (const dependency of workspaceDependencies(pkg)) {
      const used = crates.get(dependency.name);
      if (used ? used.rank < rank : allowed.has(dependency.name)) continue;
      const why = !used ? 'which is not a lower owner crate or an allowance of ' + owner
        : used.rank === rank ? `a sibling of the same rank ${rank}` : `of higher rank ${used.rank}`;
      violations.push(`${name} (${owner} ${rank}) depends on ${dependency.name}${how(dependency)}, ${why}`);
    }
  }
  const exceptions = registry.adapterExceptions ?? {};
  const excepted = new Set();
  for (const [name, { owner, rank }] of adapters) {
    const pkg = byName.get(name);
    if (!pkg) continue;
    for (const dependency of workspaceDependencies(pkg)) {
      const used = crates.get(dependency.name);
      if (used) {
        if (used.owner === owner || used.rank < rank) continue;
        violations.push(`${name} (${owner} adapter) depends on ${dependency.name}${how(dependency)}, an owner crate it may not use`);
      } else if (dependency.name === domain) {
        if (name in exceptions) excepted.add(name);
        else violations.push(`${name} (${owner} adapter) depends on ${domain}${how(dependency)}, the coordinator`);
      }
    }
  }
  for (const [name, issue] of Object.entries(exceptions).sort()) {
    if (!issueId.test(issue)) violations.push(`adapterExceptions ${name} has no issue ID`);
    if (!adapters.has(name)) violations.push(`adapterExceptions ${name} is not an adapter`);
    else if (!excepted.has(name)) violations.push(`adapterExceptions ${name} is stale (${issue})`);
  }
  return violations;
}

// The owner names of the consumer table in docs/ownership.md.
const documentedOwners = {
  Access: 'access', Cluster: 'cluster', Compute: 'compute', Container: 'container', Environment: 'environment',
  'Foundation primitives': 'foundation', Identity: 'identity', Network: 'network', Storage: 'storage',
};

/**
 * The domain owners' permitted dependencies as the consumer table under
 * 'Permitted dependencies' in docs/ownership.md grants them: each writer
 * row lists its consumers, and this inverts it into owner -> owners it uses.
 */
export function documentedOwnerGraph(markdown) {
  const section = /^## Permitted dependencies\n([\s\S]*?)(?=^## |(?![\s\S]))/m.exec(markdown);
  if (!section) throw new Error('ownership.md has no Permitted dependencies section');
  const lines = section[1].split('\n');
  const header = lines.findIndex(line => /^\| Writer and publisher \|.*\| Domain consumers \|$/.test(line));
  if (header === -1) throw new Error('ownership.md has no consumer table');
  const rows = [];
  for (const line of lines.slice(header + 2)) {
    if (!line.startsWith('|')) break;
    rows.push(line);
  }
  const domain = Object.values(documentedOwners).filter(owner => owner !== 'foundation');
  const uses = new Map(Object.values(documentedOwners).map(owner => [owner, new Set()]));
  let table = 0;
  for (const row of rows) {
    // The writer is the first column and its consumers the last.
    const cells = row.split('|').slice(1, -1).map(cell => cell.trim());
    const [writer, consumers] = [cells[0], cells.at(-1)];
    const provider = documentedOwners[writer];
    if (!provider) throw new Error(`ownership.md names the unknown writer ${writer}`);
    table += 1;
    const listed = /^All\b/.test(consumers) ? domain
      : consumers === 'None' ? []
        : consumers.split(',').map(name => documentedOwners[name.trim()] ?? `unknown:${name.trim()}`);
    for (const consumer of listed) {
      if (!uses.has(consumer)) throw new Error(`ownership.md names the unknown consumer ${consumer}`);
      uses.get(consumer).add(provider);
    }
  }
  if (!table) throw new Error('ownership.md has no consumer table');
  return Object.fromEntries([...uses].map(([owner, set]) => [owner, [...set].sort()]).sort());
}

/** The differences between the documented consumer table and `owners`, for the domain owners. */
export function ownerDocDrift(markdown, registryOwners) {
  const documented = documentedOwnerGraph(markdown);
  const drift = [];
  for (const [owner, uses] of Object.entries(documented)) {
    const listed = [...(registryOwners?.[owner] ?? [])].sort();
    if (listed.join() !== uses.join()) {
      drift.push(`${owner}: ownership.md grants [${uses.join(', ')}] but boundaries.json lists [${listed.join(', ')}]`);
    }
  }
  return drift;
}

// Seeded checks revisit the same sources with different overlays. Key by
// contents so edits are always scanned, and bound the cache for long runs.
const scannedSources = new Map();
function rustCode(source) {
  if (scannedSources.has(source)) return scannedSources.get(source);
  const code = maskRustLiterals(source);
  if (scannedSources.size >= 4096) scannedSources.delete(scannedSources.keys().next().value);
  scannedSources.set(source, code);
  return code;
}

/** Comments, strings and character literals become spaces. */
function maskRustLiterals(source) {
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
const recordOwner = 'src/core/domain';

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
    .filter(([, value]) => kindOf(value) === 'persistence').map(([directory]) => directory)];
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
    .filter(([, value]) => kindOf(value) === 'persistence').map(([directory]) => directory)];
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

// The module map, the `modules` key of tools/ci/boundaries.json, names the
// owner of every module below these crate roots, keyed `<crate>::<path>`.
// `canaverald-bin` is the daemon's binary root.
export const moduleRoots = {
  'canaveral-domain': 'src/core/domain/src/lib.rs',
  canaverald: 'src/apps/daemon/src/lib.rs',
  'canaverald-bin': 'src/apps/daemon/src/main.rs',
};
// Composition is the daemon's composition and the transaction coordinator:
// it may use every owner, and no owner may use it.
export const owners = [
  'access', 'cluster', 'composition', 'compute', 'container', 'environment', 'foundation', 'host',
  'identity', 'lifecycle', 'network', 'storage',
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
const networkDomain = 'src/core/domain/src/';
const isNetworkFile = path => path.startsWith(networkDomain)
  && (path.startsWith(`${networkDomain}apply/network/`) || path.startsWith(`${networkDomain}network/`)
    || [`${networkDomain}apply/network.rs`, `${networkDomain}network.rs`,
      `${networkDomain}apply/project_network.rs`, `${networkDomain}apply/project_endpoints.rs`].includes(path));
const networkPorts = `${networkDomain}apply/network/ports.rs`;
const endpointComposition = `${networkDomain}apply/endpoint_projection.rs`;
const containerInternals = /\b(?:permanent\s*::\s*service|container\s*::\s*(?:readiness|placement)|remote_service\s*::|mutation\s*::\s*cluster)\b/;
const readinessPath = /\b(?:readiness|permanent\s*::\s*service)\s*::\s*(?:ready|ready_set|ReadyReplica)\b/;
const identityKey = /\bRecordKey\s*::\s*(?:OrganisationGrant|ProjectGrant|Password|AccountMemberships|MembershipRevision|OrganisationWatchRevision|ProjectWatchRevision|OrganisationRevision|Session|JoinVerifier|JoinBinding)\b/;
const clusterKey = /\bRecordKey\s*::\s*(?:CapacityLedger|AssignmentNode|AssignmentRevision|PermanentUsage|PermanentPermit|PermanentPermitSequence|PermanentFence|PermanentDrain|PermanentExecutionFence|PermanentReservation|NodeDefaults|HostContact|LeaseAdmission|LeasePermit)\b/;
const clusterHelper = /(?<![\w])(?:current_node|node_ledger|write_ledger)\b/;
const networkName = /\b(?:EndpointCandidate|ProjectEndpointSnapshot|endpoint_snapshot|IngressBackend|committed_project_network)\b/;

/**
 * Network peer violations in the domain crate. Network files, outside their
 * tests, name no Container readiness or placement, no remote-service
 * placement and no Cluster mutation module; Identity and Cluster record
 * keys and the Cluster helpers current_node, node_ledger and write_ledger
 * appear only in Network's ports file; and only the endpoint composition
 * combines Container readiness with Network. `files` maps repository paths to sources.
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
        const cluster = clusterKey.exec(code);
        if (cluster) violations.push(`${path} reads the Cluster key ${cluster[0].replace(/\s/g, '')} outside ${networkPorts}`);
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
const domainSource = 'src/core/domain/src/';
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

// The rules a converted module keeps, by the name an exception cites.
export const moduleRules = ['glob', 'owner-order', 'record', 'root-path'];
const recordNames = new Set([...recordItems].filter(item => item !== 'apply'));
const exceptionValue = new RegExp(`^CVRL-\\d+(?: (?:${moduleRules.join('|')}))+$`);

/** The items a crate root declares itself, as opposed to re-exporting them. */
function rootDeclarations(source) {
  const code = rustCode(withoutTests(source));
  return new Set([
    ...[...code.matchAll(/\b(?:struct|enum|union|trait|type|fn|const|static|mod)\s+([A-Za-z_]\w*)/g)].map(match => match[1]),
    ...[...code.matchAll(/\bmacro_rules\s*!\s*([A-Za-z_]\w*)/g)].map(match => match[1]),
  ]);
}

/** The `use` declarations of a source: whether each is public, and the paths it names. */
function useDeclarations(code) {
  return [...code.matchAll(/(?<![\w:])(pub(?:\s*\([^)]*\))?\s+)?use\s+([^;]+);/g)].map(match => {
    const paths = [];
    expandTree('', match[2], paths, new Set());
    return { exported: Boolean(match[1]), paths: paths.map(path => path.replace(/^::/, '')) };
  });
}

/**
 * The owner rules for modules, found in every mapped module so that
 * `--report` can list what blocks a conversion; only a `converted` module is
 * held to them. Outside test code, a module:
 * - glob: imports no glob from the crate root, its parent or a peer, and
 *   re-exports no glob;
 * - root-path: names no single-segment `crate::Name` that the crate root
 *   only re-exports;
 * - owner-order: reaches another owner's module only as `owners` permits, and
 *   never a composition module;
 * - record: names no Record, RecordKey, Reader, Transaction, read_view or
 *   scan_changes path.
 * Returns the findings and the owner-level edges of converted modules.
 */
export function moduleRuleFindings(files, registry) {
  const entries = new Map();
  for (const [key, value] of Object.entries(registry.modules ?? {})) {
    const entry = parseModuleEntry(value);
    if (typeof entry === 'object' && key.split('::')[0] in moduleRoots) entries.set(key, entry);
  }
  const locations = [...entries.keys()].map(key => [key, moduleLocation(files, key)]).filter(([, location]) => location);
  const moduleOf = path => {
    let found = null;
    for (const [key, { file, directory }] of locations) {
      if ((path === file || path.startsWith(`${directory}/`))
        && (!found || key.split('::').length > found.split('::').length)) found = key;
    }
    return found;
  };
  const roots = new Map(Object.entries(moduleRoots)
    .map(([crate, root]) => [crate, files.has(root) ? rootDeclarations(files.get(root)) : new Set()]));
  const permitted = registry.owners ?? {};
  const findings = [];
  const edges = [];
  for (const [path, source] of [...files].sort(([a], [b]) => a.localeCompare(b))) {
    if (isTestSource(path) || /_tests\//.test(path)) continue;
    const module = moduleOf(path);
    if (!module) continue;
    const entry = entries.get(module);
    const crate = module.split('::')[0];
    const owner = entry.status === 'unsplit' ? null : entry.owners[0];
    const add = (rule, text) => findings.push({ module, rule, path, text });
    const code = rustCode(withoutTests(source));
    const ownPrefix = module.split('::').slice(1).join('::');
    for (const { exported, paths } of useDeclarations(code)) {
      for (const used of paths.filter(item => item.endsWith('*'))) {
        const target = used.replace(/::\*$|^\*$/, '');
        if (exported) add('glob', `re-exports the glob ${used}`);
        else if (used === 'crate::*' || /^super(?:::|$)/.test(target)) add('glob', `imports the glob ${used}`);
        else if (target.startsWith('crate::')) {
          const inner = target.slice('crate::'.length);
          if (inner !== ownPrefix && !inner.startsWith(`${ownPrefix}::`)) add('glob', `imports the glob ${used}`);
        }
      }
    }
    const crateUses = new Set(rustPaths(withoutTests(source), 'crate'));
    for (const used of crateUses) {
      const segments = used.split('::');
      if (segments.length === 1 && used !== '*' && !roots.get(crate).has(used)) {
        add('root-path', `names crate::${used}, which the crate root only re-exports`);
      }
      if (segments.some(segment => recordNames.has(segment))) add('record', `names the record layout as crate::${used}`);
      let target = null;
      for (let depth = segments.length; depth > 0 && !target; depth -= 1) {
        const key = [crate, ...segments.slice(0, depth)].join('::');
        if (entries.has(key)) target = key;
      }
      if (!target || !owner) continue;
      const related = target === module || target.startsWith(`${module}::`) || module.startsWith(`${target}::`);
      const peer = entries.get(target);
      if (related || peer.status === 'unsplit' || peer.owners[0] === owner) continue;
      const to = peer.owners[0];
      const allowed = to !== 'composition' && (permitted[owner] ?? []).includes(to);
      if (entry.status === 'converted') edges.push({ module, from: owner, to, allowed });
      if (to === 'composition') add('owner-order', `imports the composition module ${target}`);
      else if (!allowed) add('owner-order', `reaches ${target} (${to}), which ${owner} may not use`);
    }
    for (const used of new Set(rustPaths(withoutTests(source), 'super'))) {
      if (used.split('::').some(segment => recordNames.has(segment))) add('record', `names the record layout as super::${used}`);
    }
  }
  const unique = new Map(findings.map(finding => [`${finding.module}|${finding.rule}|${finding.path}|${finding.text}`, finding]));
  return { findings: [...unique.values()], edges };
}

/**
 * Violations of the owner rules by converted modules, after their listed
 * exceptions. `moduleExceptions` maps a converted module to the issue that
 * removes its remaining crossings and the rules they break; `recordAccess`
 * marks the persistence port (`port`) or a module that still names the
 * record layout, with its issue. Both lists only shrink: an entry whose module
 * no longer breaks the rule fails. `fixtures` names, per module, the
 * negative-compile fixtures that its crate's src/boundary_fixtures.rs must
 * hold as headings. Converted modules' owner edges, with `crateEdges`, form no
 * cycle.
 */
export function moduleRuleViolations(files, registry, crateEdges = new Map()) {
  const { findings, edges } = moduleRuleFindings(files, registry);
  const modules = registry.modules ?? {};
  const status = key => (typeof parseModuleEntry(modules[key]) === 'object' ? parseModuleEntry(modules[key]).status : null);
  const exceptions = registry.moduleExceptions ?? {};
  const recordAccessEntries = registry.recordAccess ?? {};
  const excused = new Map(Object.entries(exceptions).map(([key, value]) => [key, new Set(String(value).split(' ').slice(1))]));
  const violations = [];
  const broken = new Set();
  for (const finding of findings) {
    broken.add(`${finding.module}|${finding.rule}`);
    if (status(finding.module) !== 'converted') continue;
    if (excused.get(finding.module)?.has(finding.rule)) continue;
    if (finding.rule === 'record' && finding.module in recordAccessEntries) continue;
    violations.push(`${finding.path} in converted ${finding.module} ${finding.text}`);
  }
  for (const [key, value] of Object.entries(exceptions).sort()) {
    if (!exceptionValue.test(value)) {
      violations.push(`${key} has a malformed module exception "${value}": expected an issue ID and rules from ${moduleRules.join(', ')}`);
      continue;
    }
    if (status(key) !== 'converted') violations.push(`${key} has a module exception but is not converted`);
    for (const rule of excused.get(key)) {
      if (!broken.has(`${key}|${rule}`)) violations.push(`${key} is a stale module exception for ${rule} (${value.split(' ')[0]})`);
    }
  }
  for (const [key, value] of Object.entries(recordAccessEntries).sort()) {
    if (!(key in modules)) violations.push(`${key} has a record access entry but is not mapped`);
    if (value === 'port') continue;
    if (!issueId.test(value)) violations.push(`${key} has a record access entry without an issue ID`);
    else if (!broken.has(`${key}|record`)) violations.push(`${key} is a stale record access entry (${value})`);
  }
  for (const [key, names] of Object.entries(registry.fixtures ?? {}).sort()) {
    if (!(key in modules)) {
      violations.push(`${key} lists fixtures but is not mapped`);
      continue;
    }
    const root = moduleRoots[key.split('::')[0]];
    const fixturesPath = `${root.slice(0, root.lastIndexOf('/'))}/boundary_fixtures.rs`;
    const headings = new Set([...(files.get(fixturesPath) ?? '').matchAll(/^\/\/[/!] # (.+?)\s*$/gm)].map(match => match[1]));
    for (const name of Array.isArray(names) ? names : []) {
      if (!headings.has(name)) violations.push(`${key} lists the fixture "${name}" but ${fixturesPath} has no such heading`);
    }
  }
  // A crossing that an exception excuses is known debt, not a new cycle.
  const combined = new Map();
  const link = (from, to) => {
    if (!combined.has(from)) combined.set(from, new Set());
    combined.get(from).add(to);
  };
  for (const { module, from, to, allowed } of edges) {
    if (allowed || !excused.get(module)?.has('owner-order')) link(from, to);
  }
  for (const [from, targets] of crateEdges) for (const to of targets) link(from, to);
  const nodes = new Set([...combined.keys(), ...[...combined.values()].flatMap(set => [...set])]);
  const lists = new Map([...combined].map(([from, set]) => [from, [...set]]));
  for (const cycle of cyclesOf(nodes, lists)) violations.push(`owner edges form a cycle: ${cycle.join(', ')}`);
  return [...new Set(violations)].sort();
}

/** What `--complete` adds: every module converted and no exception left. */
export function completeViolations(registry) {
  const violations = [];
  for (const [key, value] of Object.entries(registry.modules ?? {}).sort()) {
    const entry = parseModuleEntry(value);
    if (typeof entry === 'object' && entry.status !== 'converted') {
      violations.push(`${key} is ${entry.status === 'mapped' ? 'not converted' : `${entry.status} (${entry.issue})`}`);
    }
  }
  for (const section of ['moduleExceptions', 'persistenceAccessExceptions', 'recordAccessExceptions']) {
    for (const [key, value] of Object.entries(registry[section] ?? {}).sort()) {
      violations.push(`${key} still has a ${section} entry (${value})`);
    }
  }
  for (const [key, value] of Object.entries(registry.recordAccess ?? {}).sort()) {
    if (value !== 'port') violations.push(`${key} still names the record layout (${value})`);
  }
  return violations;
}

/** For `--report`: what each module not yet converted, or excused, would break as converted. */
export function conversionReport(files, registry) {
  const { findings } = moduleRuleFindings(files, registry);
  const modules = registry.modules ?? {};
  const lines = [];
  const byModule = new Map();
  for (const finding of findings) {
    const entry = parseModuleEntry(modules[finding.module]);
    const converted = typeof entry === 'object' && entry.status === 'converted';
    if (converted && !(registry.moduleExceptions ?? {})[finding.module]?.split(' ').includes(finding.rule)
      && !(finding.rule === 'record' && finding.module in (registry.recordAccess ?? {}))) continue;
    if (converted && finding.rule === 'record' && registry.recordAccess?.[finding.module] === 'port') continue;
    if (!byModule.has(finding.module)) byModule.set(finding.module, []);
    byModule.get(finding.module).push(`  ${finding.rule}: ${finding.path} ${finding.text}`);
  }
  for (const [module, items] of [...byModule].sort(([a], [b]) => a.localeCompare(b))) {
    lines.push(`${module} (${modules[module]})`, ...[...new Set(items)].sort());
  }
  return lines.length ? ['To convert or to clear:', ...lines].join('\n') : 'Every module passes the owner rules.';
}

// CVRL-97: Compute owns the VM driver crate. Outside canaveral-vm itself,
// only canaverald::compute and canaveral-supervisor name canaveral_vm;
// `vmDriverExceptions` lists the other modules that still do, each with the
// issues that remove it. An exception covers its module's own file only.
const vmDriverOwners = ['src/core/compute/backends/vm', 'src/core/compute/supervisor'];
const vmDriverModule = 'canaverald::compute';
const vmDriverIssue = /^CVRL-\d+(?: CVRL-\d+)*$/;

/**
 * Non-test sources that name canaveral_vm outside its owners. A listed
 * exception holds only while its module's file still names the crate; a
 * stale or unnumbered one is a violation, so the list only shrinks. `files`
 * maps repository paths to sources.
 */
export function vmDriverViolations(files, registry) {
  const exceptions = registry.vmDriverExceptions ?? {};
  const own = moduleLocation(files, vmDriverModule);
  // A nested package does not inherit the enclosing VM crate's permissions.
  const components = [...new Set([...vmDriverOwners, ...Object.keys(registry.components ?? {})])]
    .sort((a, b) => b.length - a.length);
  const excepted = new Map();
  for (const key of Object.keys(exceptions)) {
    const file = moduleLocation(files, key)?.file;
    if (file) excepted.set(file, key);
  }
  const violations = [];
  const offenders = new Set();
  for (const [path, source] of [...files].sort(([a], [b]) => a.localeCompare(b))) {
    if (isTestSource(path) || path === own?.file || (own?.directory && path.startsWith(`${own.directory}/`))) continue;
    if (!rustPaths(withoutTests(source), 'canaveral_vm').length) continue;
    if (vmDriverOwners.includes(components.find(dir => path.startsWith(dir + '/')))) continue;
    if (excepted.has(path)) offenders.add(excepted.get(path));
    else violations.push(`${path} names canaveral_vm outside ${vmDriverModule} and canaveral-supervisor`);
  }
  for (const [key, issue] of Object.entries(exceptions).sort()) {
    if (!offenders.has(key)) violations.push(`${key} is a stale VM driver exception (${issue})`);
    if (!vmDriverIssue.test(issue)) violations.push(`${key} has a VM driver exception without its issue IDs`);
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
  return { id: 'src/apps/console', name: 'canaveral-console', manifest_path: manifestPath, dependencies };
}

/**
 * The repository's files as the checks read them: the disk under `root`, with
 * `overlay` (repository-relative path to contents) read instead of the disk
 * and adding files the disk lacks.
 */
function repositoryFiles(root, overlay) {
  const walk = (directory, keep, skip) => {
    const absolute = join(root, directory);
    const found = existsSync(absolute) ? readdirSync(absolute, { withFileTypes: true }).flatMap(entry => {
      const path = directory ? `${directory}/${entry.name}` : entry.name;
      if (entry.isDirectory()) return skip(entry.name) ? [] : walk(path, keep, skip);
      return keep(entry.name) ? [path] : [];
    }) : [];
    return found;
  };
  const list = (directory, keep, skip = () => false) => {
    const prefix = `${directory}/`;
    const added = [...overlay.keys()].filter(path => path.startsWith(prefix) && keep(path.split('/').pop()));
    return [...new Set([...walk(directory, keep, skip), ...added])].sort();
  };
  return {
    exists: path => overlay.has(path) || existsSync(join(root, path)),
    read: path => (overlay.has(path) ? overlay.get(path) : readFileSync(join(root, path), 'utf8')),
    // Every Rust source below a directory, skipping build output and hidden directories.
    rust: directory => list(directory, name => name.endsWith('.rs'), name => name === 'target' || name.startsWith('.')),
    // Every Rust, HTML, JavaScript and CSS source below a directory.
    assets: directory => list(directory, name => /\.(?:rs|html?|js|css)$/.test(name)),
  };
}

/** The module map's sources and its violations, which need no Cargo metadata. */
function moduleChecks(files, registry, crateEdges) {
  const moduleSources = new Map([...new Set(Object.values(moduleRoots).map(root => dirname(root)))]
    .flatMap(files.rust).map(path => [path, files.read(path)]));
  return {
    moduleSources,
    violations: [
      ...moduleMapViolations(moduleSources, registry.modules),
      ...networkPeerViolations(moduleSources),
      ...recordFamilyViolations(moduleSources, registry),
      ...moduleRuleViolations(moduleSources, registry, crateEdges),
    ],
  };
}

/**
 * Every boundary violation of the repository at `root`, in the order the CLI
 * prints them. `metadata` is `cargo metadata --locked --all-features
 * --format-version 1`; `consoleMetadata` is the Console's package, read from
 * its manifest when left out. `overlay` maps repository-relative paths to
 * contents read instead of the disk, so a test can seed a violation without
 * touching the tree. `complete` adds the `--complete` rules.
 */
export function checkRepository({ root = ROOT, metadata, consoleMetadata, overlay = new Map(), complete = false }) {
  const files = repositoryFiles(root, overlay);
  const registry = JSON.parse(files.read('tools/ci/boundaries.json'));
  const toRepository = path => posix(relative(root, path));
  const member = name => {
    const found = metadata.packages.find(pkg => pkg.name === name && metadata.workspace_members.includes(pkg.id));
    if (!found) throw new Error(`Missing core package ${name}`);
    return found;
  };
  const read = path => [path, files.read(path)];
  const daemonPackage = member(daemon);
  const daemonSources = [
    ...files.assets(`${toRepository(dirname(daemonPackage.manifest_path))}/src`),
    ...daemonPackage.targets.filter(target => target.kind.includes('custom-build'))
      .map(target => toRepository(target.src_path)),
  ].map(read);
  const rust = directory => files.assets(directory).filter(path => path.endsWith('.rs'));
  const sdkSources = rust(`${toRepository(dirname(member(sdk).manifest_path))}/src`).map(read);
  const clientSources = metadata.packages
    .filter(pkg => metadata.workspace_members.includes(pkg.id) && isClient(pkg) && pkg.name !== sdk)
    .flatMap(pkg => rust(`${toRepository(dirname(pkg.manifest_path))}/src`))
    .map(read);
  const consoleSources = ['src/apps/console/src', 'src/apps/console/examples']
    .filter(files.exists)
    .flatMap(rust)
    .map(read);
  const consoleManifest = 'src/apps/console/Cargo.toml';
  const hasConsole = files.exists(consoleManifest);
  const owners = ownerGraph(metadata, registry);
  const modules = moduleChecks(files, registry, owners.edges);
  const core = [
    ...daemonAssetViolations(daemonPackage, daemonSources),
    ...coreDependencyViolations(metadata, daemonSources),
    ...startupPolicyViolations(daemonSources),
    ...sdkViolations(metadata, sdkSources, clientSources),
    ...(hasConsole ? consoleViolations(files.read(consoleManifest), consoleSources) : []),
    ...daemonCommandViolations(files.read('src/apps/daemon/src/local_cli.rs')),
  ];
  const componentSources = [...new Set(Object.keys(registry.components ?? {})
    .filter(files.exists)
    .flatMap(files.rust))]
    .map(read);
  core.push(
    ...registryViolations(metadata, consoleMetadata !== undefined ? consoleMetadata
      : hasConsole ? consolePackage(join(root, consoleManifest), files.read(consoleManifest)) : null, registry),
    ...owners.violations,
    ...ownerOrderViolations(metadata, registry),
    ...contractProbeViolations(metadata, files.exists('src/core/api/openapi.yaml') ? files.read('src/core/api/openapi.yaml') : ''),
    ...recordAccessViolations(componentSources, registry),
    ...persistenceAccessViolations(componentSources, registry),
    ...vmDriverViolations(new Map(componentSources), registry),
    ...modules.violations,
    ...(complete ? completeViolations(registry) : []),
  );
  return core;
}

/** The Cargo metadata the check reads: every feature, every platform. */
export function cargoMetadata(root = ROOT) {
  return JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--all-features', '--format-version', '1'], {
    cwd: root, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024,
  }));
}

/**
 * `--seed-compile`: proves in a scratch copy of the domain crate that a module
 * outside Cluster cannot build a sealed protected-execution key. The copy is
 * a standalone workspace with the same lock; the seeded copy must fail with a
 * privacy error and the unseeded copy must compile. Local only: it compiles
 * the domain crate from cold.
 */
export function seedCompile(root = ROOT) {
  const scratch = mkdtempSync(join(tmpdir(), 'canaveral-seed-compile-'));
  try {
    const workspace = readFileSync(join(root, 'Cargo.toml'), 'utf8')
      .replace(/^members\s*=\s*\[[^\]]*\]/m, 'members = ["src/core/domain"]')
      .replace(/^exclude\s*=\s*\[[^\]]*\]\n/m, '');
    writeFileSync(join(scratch, 'Cargo.toml'), workspace);
    for (const file of ['Cargo.lock', 'rust-toolchain.toml']) {
      if (existsSync(join(root, file))) cpSync(join(root, file), join(scratch, file));
    }
    cpSync(join(root, 'src/core/domain'), join(scratch, 'src/core/domain'), {
      recursive: true, filter: path => !path.split(sep).includes('target'),
    });
    const check = () => spawnSync('cargo', ['check', '--offline', '-j', '4', '-p', 'canaveral-domain'], {
      cwd: scratch, encoding: 'utf8', env: { ...process.env, CARGO_TARGET_DIR: join(scratch, 'target') },
    });
    const apply = join(scratch, 'src/core/domain/src/apply.rs');
    const original = readFileSync(apply, 'utf8');
    writeFileSync(apply, `${original}\nmod seeded_compile;\n`);
    writeFileSync(join(scratch, 'src/core/domain/src/apply/seeded_compile.rs'), [
      '// Seeded by check-boundaries.mjs --seed-compile: outside Cluster, the key is sealed.',
      'use crate::cluster::AdmissionId;',
      'use crate::persistence::RecordKey;',
      '',
      '#[allow(dead_code)]',
      'fn seeded() -> RecordKey {',
      '    RecordKey::LeaseAdmission(AdmissionId(uuid::Uuid::nil()))',
      '}',
      '',
    ].join('\n'));
    const seeded = check();
    if (seeded.error) throw seeded.error;
    const privacy = /error\[E0(?:451|603|616|624)\]|is private|private field|cannot initialize a tuple struct which contains private fields/;
    if (seeded.status === 0) return { ok: false, message: 'The seeded copy compiled: a module outside Cluster can build a sealed key.' };
    if (!privacy.test(seeded.stderr)) {
      return { ok: false, message: `The seeded copy failed without a privacy error:\n${seeded.stderr.split('\n').filter(line => line.startsWith('error')).join('\n')}` };
    }
    const errors = [...new Set(seeded.stderr.split('\n').filter(line => /^error\[/.test(line)))];
    writeFileSync(apply, original);
    rmSync(join(scratch, 'src/core/domain/src/apply/seeded_compile.rs'));
    const clean = check();
    if (clean.status !== 0) {
      return { ok: false, message: `The unseeded copy did not compile:\n${clean.stderr.split('\n').filter(line => line.startsWith('error')).join('\n')}` };
    }
    return { ok: true, message: `The seeded copy fails with ${errors.join('; ')}, and the unseeded copy compiles.` };
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  if (process.argv.includes('--seed-compile')) {
    let result;
    try {
      result = seedCompile();
    } catch (error) {
      result = { ok: false, message: error.code === 'ENOENT'
        ? 'Cargo is required for the compile seed. Add cargo to PATH and rerun.'
        : `The compile seed could not run: ${error.message}` };
    }
    (result.ok ? console.log : console.error)(result.message);
    process.exit(result.ok ? 0 : 1);
  }
  // The module map needs no cargo: print it with its violations and stop.
  if (process.argv.includes('--report')) {
    const files = repositoryFiles(ROOT, new Map());
    const registry = JSON.parse(files.read('tools/ci/boundaries.json'));
    const { moduleSources, violations } = moduleChecks(files, registry, new Map());
    console.log(moduleReport(registry.modules));
    console.log(`\n${conversionReport(moduleSources, registry)}`);
    for (const violation of violations) console.error(`Core boundary crossing: ${violation}`);
    process.exit(violations.length ? 1 : 0);
  }
  let metadata;
  try {
    metadata = cargoMetadata();
  } catch (error) {
    console.error(error.code === 'ENOENT'
      ? 'Cargo is required to check the core boundary. Add cargo to PATH and rerun.'
      : `Could not read Cargo metadata for the core boundary: ${error.message}`);
    process.exit(1);
  }
  const core = checkRepository({ metadata, complete: process.argv.includes('--complete') });
  for (const violation of core) console.error(`Core boundary crossing: ${violation}`);
  if (core.length) process.exit(1);
  console.log('Core boundaries hold.');
}
