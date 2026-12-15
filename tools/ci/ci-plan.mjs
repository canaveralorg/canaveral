import { execFileSync } from 'node:child_process';
import { appendFileSync, existsSync, readFileSync, realpathSync } from 'node:fs';
import { dirname, posix, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { mergeInputReaders, packageRoot, repositoryInputs, treeInputs, undeclaredInputs } from './ci-discovery.mjs';
import { carryTitle, readyScoped, matrices, smokeTargets } from './ci-gate.mjs';
import { archivedMetadata, changedCoverageJobs, changedLockPackages, changedMembers, coverageCheckerInput, inventoryJobs, packageKey, workflowJobs } from './ci-inputs.mjs';


export const config = JSON.parse(readFileSync(new URL('./ci-areas.json', import.meta.url), 'utf8'));
export const draftFeedback = "github.event_name == 'pull_request' && github.event.pull_request.draft == true";
// On a ready pull request, a label other than `ci:full` or a title or body
// edit changes no validation input. That run must not cancel or repeat the
// full run for the same head and base: it has its own concurrency group and
// skips every job. Its check suite is still the newest for the head, and
// GitHub reads the required check from that suite only, so its gate reports
// `ci-required` with the conclusion of the newest full run for the head (see
// carryForward in ci-gate.mjs), waiting up to carryTimeout minutes for it.
// A base change (`changes.base`) is an input change and runs in full.
// Adding `ci:full` asks for a full run: on a ready pull request it restarts
// the full run for the head, and on a draft the planner selects every job.
export const activeEvent = "github.event_name != 'pull_request' || github.event.pull_request.draft == true || (github.event.action != 'labeled' || github.event.label.name == 'ci:full') && (github.event.action != 'edited' || github.event.changes.base)";
export const concurrencyGroup = "validate-${{ github.event_name == 'pull_request' && format('{0}-{1}', github.event.pull_request.number, (" + activeEvent + ") && 'run' || 'unchanged') || github.run_id }}";
export const gateName = "${{ github.event_name == 'pull_request' && github.event.pull_request.draft == true && 'ci-draft' || 'ci-required' }}";
export const unchangedInput = '${{ !(' + activeEvent + ') }}';
// Carried runs carry this title so people can tell them apart. Every other
// run keeps GitHub's default title, which a blank run-name selects.
export const runName = "${{ !(" + activeEvent + ") && '" + carryTitle + "' || '' }}";
export const carryTimeout = 120;
// A full run of a ready pull request uploads its gate's proof (see proofName
// in ci-gate.mjs), whether the gate passed or failed.
export const readyFullRun = "github.event_name == 'pull_request' && github.event.pull_request.draft != true && (" + activeEvent + ")";
export const proofUpload = Object.freeze({ if: 'always() && !cancelled() && ' + readyFullRun,
  with: Object.freeze({ name: 'ci-required-proof-${{ github.run_attempt }}', path: 'ci-required-proof.json', 'retention-days': 30, 'if-no-files-found': 'error' }) });
export const gateTimeout = '${{ !(' + activeEvent + ') && ' + carryTimeout + ' || 5 }}';
// Only a ready pull request's run can go stale against a moving base branch.
export const baseCheck = "${{ github.event_name == 'pull_request' && github.event.pull_request.draft != true }}";
export const gateEnv = Object.freeze({
  CI_STAGE: "${{ needs.detect.outputs.stage || 'full' }}",
  RESULTS: '${{ toJSON(needs) }}',
  DRAFT_FEEDBACK: '${{ ' + draftFeedback + ' }}',
  UNCHANGED_INPUT: unchangedInput,
  BASE_CHECK: baseCheck,
  PR_NUMBER: '${{ github.event.pull_request.number }}',
  GATE_TOKEN: '${{ github.token }}',
});
// Change detection plans every active pull request event: a draft gets its
// scoped selection and a ready pull request its ready-scoped omissions.
export const planEvent = "github.event_name == 'pull_request' && (" + activeEvent + ")";
// Drafts and ready pull requests pass the planned core flags. Every other
// event passes the empty input, which selects every core job.
export const coreJobsInput = "${{ github.event_name == 'pull_request' && toJSON(fromJSON(needs.detect.outputs.plan).core) || '' }}";
export const coreResultsOutput = '${{ toJSON(jobs) }}';
// The core wrapper follows the nested selection on both kinds of pull request.
// The gate accounts for its omission via the nested jobs.
export const matrixJobs = ['smoke'];
export const smokeCondition = "(!cancelled() && !failure() && needs.detect.outputs.smoke != '' && (github.event_name != 'pull_request' || (needs.validate.result == 'success' && needs.workflow-lint.result == 'success')))";
export const condition = id => id === 'smoke' ? smokeCondition : id.startsWith('core/')
  ? `inputs.jobs == '' || fromJSON(inputs.jobs)['${id.slice(5)}'] == true`
  : ['validate', 'workflow-lint'].includes(id) ? activeEvent
      : `(${activeEvent}) && (github.event_name != 'pull_request' || fromJSON(needs.detect.outputs.plan).validate['${id}'] == true)`;

const root = fileURLToPath(new URL('../../', import.meta.url));
const run = (cwd, cmd, args) => execFileSync(cmd, args, { cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, timeout: 120_000 });
export function matches(path, entry) {
  if (entry.endsWith('/*')) return dirname(path) === entry.slice(0, -2);
  return entry.endsWith('/') ? path.startsWith(entry) : path === entry;
}

function rustDependencies(metadata, selectors, allowMissing = false) {
  const members = new Set(metadata.workspace_members);
  const nodes = new Map(metadata.resolve.nodes.map(node => [node.id, node.dependencies]));
  const areas = new Map(metadata.packages.map(pkg => [pkg.id, new Set()]));
  for (const [area, selector] of Object.entries(selectors)) {
    const roots = metadata.packages.filter(pkg => members.has(pkg.id)
      && (selector.packages.includes(pkg.name) || selector.prefixes?.some(prefix => pkg.name.startsWith(prefix))));
    for (const name of allowMissing ? [] : selector.packages) {
      if (!roots.some(pkg => pkg.name === name)) throw Error(`Missing Cargo root ${name} for ${area}`);
    }
    const pending = roots.map(pkg => pkg.id);
    const visited = new Set();
    while (pending.length) {
      const id = pending.pop();
      if (visited.has(id)) continue;
      visited.add(id);
      if (areas.has(id)) areas.get(id).add(area);
      if (!nodes.has(id)) throw Error(`Missing dependency node for ${id}`);
      pending.push(...nodes.get(id));
    }
  }
  return areas;
}

export function rustAreas(metadata, cwd, selectors = config.cargo, allowMissing = false) {
  const dependencies = rustDependencies(metadata, selectors, allowMissing);
  return new Map(metadata.packages.filter(pkg => pkg.source === null)
    .map(pkg => [relative(cwd, dirname(pkg.manifest_path)).replaceAll('\\', '/') + '/', dependencies.get(pkg.id)]));
}

export function lockAreas(packages, ...graphs) {
  const areas = new Set();
  for (const metadata of graphs) {
    const dependencies = rustDependencies(metadata, config.cargo, true);
    for (const pkg of metadata.packages) {
      if (packages.has(packageKey(pkg.name, pkg.version, pkg.source))) for (const area of dependencies.get(pkg.id)) areas.add(area);
    }
  }
  return areas;
}

// Harnesses can read a document without its path appearing in their source.
const documentInputs = [...config.paths['lease-model'], ...config.paths.lab];
const markdown = path => (/\.md$/i.test(path) || /(^|\/)README(?:\.[^/]+)?$/i.test(path))
  && !documentInputs.some(entry => matches(path, entry));

const workflowFile = path => /^\.github\/workflows\/[\w.-]+\.ya?ml$/.test(path);
// A workflow that reads a changed input is a reader, not a change: its jobs
// are selected through readerJobs. A changed workflow is a global path.
const refined = path => ['Cargo.lock', 'Cargo.toml', 'tools/ci/coverage.yaml', 'script/ci/coverage.yaml'].includes(path) || workflowFile(path);
// Any workflow, the planner, the gate, the area map and the coverage checker
// decide what runs or what passes, so a change to one of them runs the full
// suite. Everything under .github/ counts. Package inventories (*.coverage.mjs)
// and the checker's tests select the jobs that run the inventory instead.
const communityDoc = /^\.github\/(?:CODE_OF_CONDUCT|CONTRIBUTING|SECURITY|SUPPORT)\.md$/;
export const globalPath = path => path.startsWith('.github/') && !communityDoc.test(path) || path === 'tools/ci/check-coverage.mjs' ||
  path.startsWith('tools/ci/') && !coverageCheckerInput(path) && !Object.values(config.paths).flat().some(entry => matches(path, entry)) ||
  /^(?:package(?:-lock)?\.json|rust-toolchain(?:\.toml)?|\.cargo\/.*|\.nvmrc|\.node-version)$/.test(path);

// Whether the area map places a path, judged without the Cargo graph. A change
// to a path it does not place, or to an input such a path reads, selects the
// full set, so neither needs a declaration in sharedInputs. A workflow counts
// as placed: its readers are selected job by job.
export const scopedPath = (path, hasManifest = manifest => existsSync(resolve(root, manifest))) => {
  return workflowFile(path) || Boolean(packageRoot(path, hasManifest))
    || Object.values(config.paths).flat().some(entry => matches(path, entry));
};

export function classify(paths, cargo, docInputs = new Map()) {
  const areas = Object.fromEntries(Object.keys(config.paths).map(area => [area, false]));
  const full = reason => ({ areas: Object.fromEntries(Object.keys(areas).map(area => [area, true])), full: true, reason });
  if (!paths) return full('full event or unavailable diff');
  function areasFor(path) {
    const found = Object.entries(config.paths).filter(([, entries]) => entries.some(entry => matches(path, entry))).map(([area]) => area);
    // The generator discovers new owner fragments before the area map knows their names.
    if (/^src\/core\/.+\/api\/[^/]+\.yaml$/.test(path)) found.push('foundation', 'generated', 'sdk');
    if (coverageCheckerInput(path)) found.push('coverage-checker');
    const owner = packageRoot(path, manifest => cargo.has(dirname(manifest) + '/'));
    if (owner) found.push(...cargo.get(owner));
    // cargo-deny checks licenses and advisories for the workspace graph.
    if (owner && path === owner + 'Cargo.toml') found.push(...config.workspaceGraph);
    return found;
  }
  for (const path of paths) {
    if (globalPath(path)) return full(`global input ${path}`);
    const inputs = markdown(path) ? docInputs.get(path) ?? [] : [path];
    for (const input of inputs) {
      const found = areasFor(input);
      if (!found.length) return full(`unknown input ${input}`);
      for (const area of found) areas[area] = true;
    }
  }
  return { areas, full: false, reason: 'classified diff' };
}

export function planJobs(scope, validate, core) {
  const jobs = new Set(scope.jobs);
  if (scope.areas['coverage-checker'] && !scope.full) {
    for (const id of inventoryJobs(validate, core)) jobs.add(id);
  }
  const selected = id => {
    const areas = config.jobs[id];
    return jobs.has(id) || !areas || areas.some(area => scope.areas[area]);
  };
  const nested = Object.fromEntries(Object.keys(core.jobs).map(id => [id, selected(`core/${id}`)]));
  const top = Object.fromEntries(Object.keys(validate.jobs).filter(id => !['detect', 'ci-required', ...matrixJobs].includes(id))
    .map(id => [id, selected(id)]));
  top.core = Object.values(nested).some(Boolean);
  return { ...scope, jobs: [...jobs], validate: top, core: nested };
}

export function diffPaths(cwd, base, head, incremental = false) {
  if (!/^[\da-f]{40}$/i.test(base ?? '') || !/^[\da-f]{40}$/i.test(head ?? '')) throw Error('Expected base and head commit IDs');
  const mergeBase = incremental ? base : run(cwd, 'git', ['merge-base', base, head]).trim();
  return run(cwd, 'git', ['diff', '--no-renames', '--name-only', '-z', mergeBase, head, '--']).split('\0').filter(Boolean);
}

const readMetadata = dir => JSON.parse(run(dir, 'cargo', ['metadata', '--locked', '--all-features', '--format-version', '1']));

function readersOf(path, discovery) {
  const paths = new Set([path]);
  for (const input of paths) for (const reader of discovery.get(input) ?? []) paths.add(reader);
  return [...paths];
}

function changedInputs(path, discovery, documentReaders) {
  const inputs = readersOf(path, discovery);
  for (const reader of documentReaders.get(path) ?? []) inputs.push(...readersOf(reader, discovery));
  return [...new Set(inputs)];
}

function readerJobs(paths, validate, core) {
  const jobs = new Set();
  for (const reader of paths.filter(workflowFile)) {
    const target = reader === '.github/workflows/validate.yaml' ? validate : reader === '.github/workflows/core.yaml' ? core : undefined;
    if (!target) {
      for (const id of workflowJobs(reader, validate, core)) jobs.add(id);
      continue;
    }
    const prefix = target === core ? 'core/' : '';
    for (const [id, job] of Object.entries(target.jobs)) {
      const source = JSON.stringify(job);
      if (paths.some(input => !workflowFile(input) && source.includes(input))) jobs.add(prefix + id);
    }
  }
  return jobs;
}

export function declaredInputJobs(validate, core, cargo, discovery, documentReaders = new Map()) {
  const all = planJobs(classify(null, cargo), validate, core);
  const selected = plan => [...Object.keys(plan.validate).filter(id => id !== 'core' && plan.validate[id]),
    ...Object.keys(plan.core).filter(id => plan.core[id]).map(id => 'core/' + id)];
  const every = selected(all);
  return path => {
    if (workflowFile(path)) return []; // The entire workflow subtree is hashed separately.
    if (['Cargo.lock', 'Cargo.toml'].includes(path)) {
      const scope = classify([], cargo);
      for (const area of Object.keys(config.cargo)) scope.areas[area] = true;
      return selected(planJobs(scope, validate, core));
    }
    const paths = changedInputs(path, discovery, documentReaders);
    const scope = classify(paths.filter(input => !workflowFile(input) && !markdown(input)), cargo);
    scope.jobs = [...readerJobs(paths, validate, core)];
    return scope.full ? every : selected(planJobs(scope, validate, core));
  };
}

export function classifyCheckout(cwd, base, head, graphRoot = cwd, {
  incremental = false, validate, core, oldGraph, newGraph, discovery,
} = {}) {
  try {
    const graphDirectory = newGraph?.directory ?? realpathSync(graphRoot);
    const paths = diffPaths(cwd, base, head, incremental);
    discovery ??= repositoryInputs(cwd);
    const global = paths.find(globalPath);
    if (global) return classify([global], new Map());
    const start = incremental ? base : run(cwd, 'git', ['merge-base', base, head]).trim();
    const readAt = (revision, path) => run(cwd, 'git', ['show', `${revision}:${path}`]);
    const inTree = revision => new Set(run(cwd, 'git', ['ls-tree', '-r', '--name-only', revision]).split('\n'));
    const beforeFiles = inTree(start), afterFiles = inTree(head);
    const missing = undeclaredInputs(discovery, config.sharedInputs, path =>
      scopedPath(path, manifest => beforeFiles.has(manifest) || afterFiles.has(manifest)));
    if (missing.length) throw Error(missing.join('\n'));
    const workspacePath = (path, files) => packageRoot(path, manifest => files.has(manifest));
    const docs = paths.filter(markdown);
    const inputDocs = new Map(docs.map(path => {
      const isReadme = /(^|\/)README(?:\.[^/]+)?$/i.test(path);
      // A crate can embed its own README by relative path, as canaveral-store does.
      const readers = [[start, beforeFiles], [head, afterFiles]].flatMap(([revision, files]) => {
        if (!files.has(path)) return [];
        const needle = isReadme || workspacePath(path, files) ? posix.basename(path) : path;
        // These fixtures mention sample paths. Keep real readers such as
        // check-boundaries.test.mjs, which reads the ownership guide.
        const search = isReadme && workspacePath(path, files) ? [dirname(path)]
          : ['src', 'tools', 'crates', 'apps', 'sdk', 'script',
            ...['tools/ci', 'script/ci'].flatMap(dir => [
              'ci-plan.test.mjs', 'ci-integration.test.mjs', 'check-links.test.mjs',
              'workflow-startup.test.mjs', 'ci-areas.json',
            ].map(file => `:(exclude)${dir}/${file}`))];
        try {
          return run(cwd, 'git', ['grep', '-n', '-F', '-e', needle, revision, '--', ...search])
            .split('\n').flatMap(line => {
              const match = /^[a-f0-9]{40}:([^:]+):[0-9]+:(.*)$/.exec(line);
              if (!match || markdown(match[1]) || /^\s*(?:\/\/|#\s|\*)/.test(match[2])) return [];
              // A URL or a Rust include of a different crate's README can
              // contain the same basename without reading this document.
              let source = match[2].replace(/https?:\/\/[^\s"']+/g, '');
              if (match[1].endsWith('.rs')) {
                source = source.replace(/include_(?:str|bytes)!\s*\(\s*"([^"]+)"\s*\)/g,
                  (literal, file) => posix.join(posix.dirname(match[1]), file) === path ? literal : '');
              }
              return source.includes(needle) ? [match[1]] : [];
            });
        } catch (error) {
          if (error.status === 1) return [];
          throw error;
        }
      });
      return [path, [...new Set(readers)]];
    }));
    const expanded = paths.map(path => changedInputs(path, discovery, inputDocs));
    const inputs = [...new Set(expanded.flat())].filter(path => !markdown(path));
    const cargoSource = inputs.some(path => workspacePath(path, afterFiles) || workspacePath(path, beforeFiles));
    let metadata = newGraph?.metadata;
    const graph = () => metadata ??= readMetadata(graphDirectory);
    const cargo = cargoSource ? rustAreas(graph(), graphDirectory) : new Map();
    const scope = classify(inputs.filter(path => !refined(path)), cargo);
    if (scope.full) return scope;
    const jobs = new Set();
    if (validate && core) for (const readers of expanded) {
      for (const id of readerJobs(readers, validate, core)) jobs.add(id);
    }
    const coveragePath = files => files.has('tools/ci/coverage.yaml') ? 'tools/ci/coverage.yaml' : 'script/ci/coverage.yaml';
    const oldCoverage = coveragePath(beforeFiles), newCoverage = coveragePath(afterFiles);
    if (paths.includes(oldCoverage) || paths.includes(newCoverage)) {
      for (const job of changedCoverageJobs(readAt(start, oldCoverage), readAt(head, newCoverage))) jobs.add(job);
    }
    if (paths.includes('Cargo.lock') || paths.includes('Cargo.toml')) {
      // Jobs that read the whole graph (cargo deny) are due on any change to it.
      for (const area of config.workspaceGraph) scope.areas[area] = true;
      try {
        const previous = () => (oldGraph ??= archivedMetadata(cwd, start, readMetadata));
        if (paths.includes('Cargo.lock')) {
          const before = readAt(start, 'Cargo.lock'), after = readAt(head, 'Cargo.lock');
          const format = text => /^version = (\d+)$/m.exec(text)?.[1];
          const affected = format(before) === format(after)
            ? lockAreas(changedLockPackages(before, after), graph(), previous().metadata)
            : new Set(Object.keys(config.cargo));
          for (const area of affected) scope.areas[area] = true;
        }
        if (paths.includes('Cargo.toml')) {
          const members = changedMembers(readAt(start, 'Cargo.toml'), readAt(head, 'Cargo.toml'));
          if (!members || [...members].some(member => /[*?\[]/.test(member))) {
            for (const area of Object.keys(config.cargo)) scope.areas[area] = true;
          } else if (members.size) {
            const old = previous();
            const mappings = [rustAreas(graph(), graphDirectory), rustAreas(old.metadata, old.directory, config.cargo, true)];
            for (const member of members) {
              const key = member.replace(/^\.\//, '').replace(/\/$/, '') + '/';
              if (!mappings.some(mapping => mapping.has(key))) throw Error(`unresolved workspace member ${member}`);
              for (const mapping of mappings) for (const area of mapping.get(key) ?? []) scope.areas[area] = true;
            }
          }
        }
      } catch (error) {
        console.error(`Cargo scope unavailable, selecting all Rust jobs: ${error.message}`);
        for (const area of Object.keys(config.cargo)) scope.areas[area] = true;
        scope.reason = 'Cargo graph unavailable, all Rust jobs selected';
      }
    }
    return { ...scope, jobs: [...jobs], documentReaders: inputDocs };
  } catch (error) {
    console.error(`Scope unavailable, running the full required suite: ${error.message}`);
    return classify(null, new Map());
  }
}

// Both PR stages use the complete merge diff. If we cannot prove impact,
// select every target in the current stage.
export function planReady(cwd, event, validate, core, { sha, attempt = 1, discovery, newGraph } = {}) {
  const pr = event?.pull_request;
  const full = reason => readyPlan(planJobs(classify(null, new Map()), validate, core), reason);
  const sameRepository = typeof pr?.head?.repo?.full_name === 'string'
    && pr.head.repo.full_name === pr?.base?.repo?.full_name;
  if (!sameRepository) return full('fork or unknown head repository');
  if (pr.labels?.some(label => label?.name === 'ci:full')) return full('ci:full label');
  if (attempt > 1) return full('rerun');
  if (event.action === 'edited' && event.changes?.base) return full('base retargeted');
  let tested;
  try {
    const [tree, base, head, ...extra] = run(cwd, 'git', ['rev-list', '--parents', '-n', '1', 'HEAD']).trim().split(' ');
    // The tested base is the merge commit's first parent. The event's
    // base.sha can be older when GitHub has already remade the merge commit on
    // a newer base tip; the gate checks this parent against the live base.
    if (!extra.length && [tree, base, head].every(id => /^[\da-f]{40}$/i.test(id ?? '')) && tree === sha && head === pr.head?.sha) {
      tested = { base, head, tree };
    }
  } catch {
    // Reported below as an unverified checkout.
  }
  if (!tested) return full('merge checkout unverified');
  try {
    const entries = run(cwd, 'git', ['ls-tree', '-r', '-z', tested.tree]).split('\0');
    if (entries.some(entry => /^(?:120000|160000) /.test(entry))) return full('merge tree contains links without an input proof');
    discovery ??= mergeInputReaders(treeInputs(cwd, tested.base), treeInputs(cwd, tested.tree));
    const scope = classifyCheckout(cwd, tested.base, tested.tree, cwd, { incremental: true, validate, core, discovery, newGraph });
    return readyPlan(planJobs(scope, validate, core), scope.full ? scope.reason : 'merge tree against tested base', tested);
  } catch (error) {
    console.error('Ready scope unavailable, running every job:', error.message);
    return full('scope unavailable');
  }
}

function readyPlan(selected, reason, tested) {
  const flag = id => id.startsWith('core/') ? selected.core[id.slice(5)] : selected.validate[id];
  const omitted = selected.full || !tested ? [] : readyScoped.filter(id => flag(id) === false);
  const validate = Object.fromEntries(Object.keys(selected.validate)
    .map(id => [id, !omitted.includes(id)]));
  const core = Object.fromEntries(Object.keys(selected.core).map(id => [id, !omitted.includes('core/' + id)]));
  validate.core = Object.values(core).some(Boolean);
  return {
    areas: selected.areas, full: selected.full, reason, jobs: selected.jobs ?? [], validate, core, omitted,
    ...tested ? { ready: tested } : {},
  };
}

// A job is selected by its areas, so every file its commands read must fall
// in one of them. Commands that read a whole workspace or a glob of files are
// checked here: Cargo commands without a package list, cargo-deny, Cargo
// package lists, Cargo commands in a workspace that the root one excludes and
// `node --test` globs, including npm scripts. No area reads every crate, so
// only a job that runs on every event may start Cargo without a package list.
// Those jobs need no area. A separate workspace is read as a whole, so its
// area lists its directory under `paths`.
//
// A script a job runs can start Cargo itself, as tools/lab/mesh/test-linux.sh
// does for one crate's tests. With `read`, the check follows what a job runs
// and fails closed: it reads a fixed set of forms and reports everything else.
//
// - Shell text (a step, a followed shell script, an npm script, `bash -c` or a
//   here-document fed to bash), split by lexShell: each command's program must
//   be a literal, or `$0` in a followed shell script. `cd` to a literal
//   relative path moves the working directory. `node`, `tsx`, `bash`, `sh`,
//   `source` and a program given by path run a script, which must resolve to a
//   tracked file and is followed from the caller's working directory. `npm`
//   expands the scripts of the package in its working directory or `--prefix`,
//   with their lifecycle scripts, and runs them in that directory. `npx`,
//   `env`, `exec` and similar wrappers run their operand.
// - A followed JavaScript or TypeScript file, and `node -e` code: every use of
//   a `child_process` function must be a direct call (or through `promisify`)
//   whose program is a literal (see literalValue), whose arguments are an array
//   literal and whose `cwd`, if any, is a literal. The call is read as the
//   command it runs, a computed element being a word of unknown value. Any
//   other use, alias or way of loading `child_process` is reported. A call
//   `f('cargo', [...])` and a string that starts with `cargo ` are read as
//   Cargo commands whatever `f` is.
//
// A script that cannot be resolved to a tracked file, a working directory that
// cannot be resolved where one is needed, a program that is not a literal and
// a Cargo command with a computed package are reported. A file that does such
// things must be declared in `opaqueScripts` of ci-areas.json with the areas
// its unread commands reach and the reason. The check then accepts the file's
// unread forms, still reads its literal ones, and requires the declared areas
// to be areas of every job that runs it. A declaration must name a tracked
// file, known areas and a reason, and must cover at least one unread form.
// Relative imports are not followed, nor are test runners other than
// `node --test` (vitest, playwright), nor code that `trap` or `xargs` runs.
//
// The coverage checker is not followed: the registry check proves that each
// Cargo command its inventory runs is a step of the same job.
const unfollowed = new Set(['tools/ci/check-coverage.mjs']);
const jsFile = /\.(?:mjs|cjs|js|ts|mts|cts)$/;
const shellFile = /\.(?:sh|bash)$/;
const processFunctions = new Set(['spawn', 'spawnSync', 'exec', 'execSync', 'execFile', 'execFileSync', 'fork']);
// Programs that run the command given by their remaining operands, with the
// number of operands they take first.
const wrappers = { env: 0, exec: 0, command: 0, time: 0, nohup: 0, sudo: 0, nice: 0, timeout: 1, 'xvfb-run': 0 };
const nodeValueFlags = new Set(['-r', '--require', '--import', '--loader', '--experimental-loader', '-C', '--conditions',
  '--env-file', '--input-type', '--test-reporter', '--test-reporter-destination', '--test-name-pattern', '--test-concurrency']);

// A small JavaScript lexer: enough to find calls and their literal
// arguments without matching text inside strings, comments or regexes.
export function lexJs(text) {
  const tokens = [];
  const keywordBeforeRegex = /^(?:return|typeof|case|do|else|in|of|new|delete|void|throw|instanceof|yield|await)$/;
  const regexAllowed = () => {
    const last = tokens.at(-1);
    return !last || last.type === 'punct' && !/^[)\]}]$/.test(last.value) || last.type === 'ident' && keywordBeforeRegex.test(last.value);
  };
  let i = text.startsWith('#!') ? text.indexOf('\n') : 0;
  if (i < 0) return tokens;
  while (i < text.length) {
    const c = text[i];
    if (/\s/.test(c)) { i++; continue; }
    if (c === '/' && text[i + 1] === '/') {
      const end = text.indexOf('\n', i);
      i = end < 0 ? text.length : end;
      continue;
    }
    if (c === '/' && text[i + 1] === '*') {
      const end = text.indexOf('*/', i + 2);
      i = end < 0 ? text.length : end + 2;
      continue;
    }
    if (c === '"' || c === "'") {
      let j = i + 1, value = '';
      while (j < text.length && text[j] !== c && text[j] !== '\n') {
        if (text[j] === '\\') { value += text[j + 1] ?? ''; j += 2; } else value += text[j++];
      }
      tokens.push({ type: 'str', value });
      i = j + 1;
      continue;
    }
    if (c === '`') {
      let j = i + 1, value = '', dynamic = false;
      const begin = j;
      while (j < text.length && text[j] !== '`') {
        if (text[j] === '\\') { value += text[j + 1] ?? ''; j += 2; continue; }
        if (text[j] === '$' && text[j + 1] === '{') {
          dynamic = true;
          let depth = 1;
          j += 2;
          while (j < text.length && depth) {
            if (text[j] === '{') depth++;
            else if (text[j] === '}') depth--;
            j++;
          }
          value += '${}';
          continue;
        }
        value += text[j++];
      }
      tokens.push({ type: 'str', value, dynamic, raw: text.slice(begin, j) });
      i = j + 1;
      continue;
    }
    if (c === '/' && regexAllowed()) {
      let j = i + 1, inClass = false;
      while (j < text.length && text[j] !== '\n') {
        if (text[j] === '\\') { j += 2; continue; }
        if (text[j] === '[') inClass = true;
        else if (text[j] === ']') inClass = false;
        else if (text[j] === '/' && !inClass) break;
        j++;
      }
      j++;
      while (/[a-z]/i.test(text[j] ?? '')) j++;
      tokens.push({ type: 'regex' });
      i = j;
      continue;
    }
    if (/[\w$]/.test(c)) {
      let j = i;
      while (j < text.length && /[\w$]/.test(text[j])) j++;
      tokens.push({ type: 'ident', value: text.slice(i, j) });
      i = j;
      continue;
    }
    const punct = text.startsWith('...', i) ? '...' : c;
    tokens.push({ type: 'punct', value: punct });
    i += punct.length;
  }
  return tokens;
}

const isPunct = (token, value) => token?.type === 'punct' && token.value === value;
const isIdent = (token, value) => token?.type === 'ident' && (value === undefined || token.value === value);
const paren = { type: 'punct', value: '(' }, close = { type: 'punct', value: ')' };

// The arguments of the call whose `(` is at `open`, as token lists.
function callArguments(tokens, open) {
  const args = [[]];
  let depth = 0;
  for (let k = open + 1; k < tokens.length; k++) {
    const token = tokens[k];
    if (token.type === 'punct' && '([{'.includes(token.value)) depth++;
    else if (token.type === 'punct' && ')]}'.includes(token.value)) {
      if (depth === 0) return args.at(-1).length ? args : args.slice(0, -1);
      depth--;
    } else if (depth === 0 && isPunct(token, ',')) {
      args.push([]);
      continue;
    }
    args.at(-1).push(token);
  }
  return undefined;
}
const listItems = tokens => callArguments([paren, ...tokens, close], 0) ?? [];

// A path relative to the repository root, whatever the working directory.
export const rooted = path => '\0' + posix.normalize(path);
const sequence = (arg, start, ...parts) => parts.every((part, index) => {
  const token = arg[start + index];
  return part === '' ? token?.type === 'str' && !token.dynamic : token?.value === part && token.type !== 'str';
});

// The value of a literal argument in `file`: a string without substitutions,
// `String.raw` of one, `process.execPath` (Node), or a file beside `file` as
// `new URL('<path>', import.meta.url)`, its `pathname` or `fileURLToPath` of it.
function literalValue(arg, file) {
  if (arg?.length === 1 && arg[0].type === 'str' && !arg[0].dynamic) return arg[0].value;
  if (arg?.length === 4 && sequence(arg, 0, 'String', '.', 'raw', '') && arg[3].raw !== undefined) return arg[3].raw;
  if (arg?.length === 3 && sequence(arg, 0, 'process', '.', 'execPath')) return 'node';
  if (!file || !arg) return undefined;
  let inner = arg;
  if (sequence(inner, 0, 'fileURLToPath', '(') && isPunct(inner.at(-1), ')')) inner = inner.slice(2, -1);
  else if (inner.length > 2 && isPunct(inner.at(-2), '.') && ['pathname', 'href'].includes(inner.at(-1).value)) inner = inner.slice(0, -2);
  if (inner.length === 10 && sequence(inner, 0, 'new', 'URL', '(', '', ',', 'import', '.', 'meta', '.', 'url') ||
    inner.length === 11 && sequence(inner, 0, 'new', 'URL', '(', '', ',', 'import', '.', 'meta', '.', 'url', ')')) {
    return rooted(posix.join(posix.dirname(file), inner[3].value));
  }
  return undefined;
}

function literalArray(arg, file) {
  if (!isPunct(arg?.[0], '[') || !isPunct(arg.at(-1), ']')) return undefined;
  const values = listItems(arg.slice(1, -1)).map(item => literalValue(item, file));
  return values.some(value => value === undefined) ? undefined : values;
}

// An option in an options object: undefined when absent, its literal value,
// or null when it is not a literal.
function optionValue(arg, key, file) {
  if (!isPunct(arg?.[0], '{')) return undefined;
  for (const item of listItems(arg.slice(1, -1))) {
    if (isPunct(item[0], '...')) return null;
    if (!isIdent(item[0], key) && !(item[0]?.type === 'str' && item[0].value === key)) continue;
    if (item.length === 1) return null;
    const value = item.slice(2);
    return literalValue(value, file) ?? (value.length === 1 && isIdent(value[0], 'true') ? true : null);
  }
  return undefined;
}

// The calls a JavaScript text makes to child_process functions, the uses of
// them that cannot be read, and the strings that start with `cargo `.
export function processCalls(text) {
  const tokens = lexJs(text);
  const calls = [], unreadable = [];
  const bare = new Map(), namespaces = new Set(), excluded = new Set();
  const bindPattern = (start, end) => {
    // `{ a, b: c }` or `{ a, b as c }` between start and end (exclusive).
    for (const part of listItems(tokens.slice(start + 1, end))) {
      // A TypeScript `type X` specifier imports no value.
      if (part.length >= 2 && isIdent(part[0], 'type')) continue;
      const name = part[0]?.value;
      const alias = part.length === 1 ? name : part.length === 3 && (isPunct(part[1], ':') || isIdent(part[1], 'as')) ? part[2].value : undefined;
      if (!isIdent(part[0]) || !alias) unreadable.push('a child_process binding');
      else if (processFunctions.has(name)) bare.set(alias, name);
    }
  };
  tokens.forEach((token, k) => {
    if (token.type !== 'str' || !/^(?:node:)?child_process$/.test(token.value)) return;
    if (isIdent(tokens[k - 1], 'from')) {
      let start = k - 2;
      while (start >= 0 && !isIdent(tokens[start], 'import') && !isIdent(tokens[start], 'export')) start--;
      for (let index = Math.max(start, 0); index <= k; index++) excluded.add(index);
      if (!isIdent(tokens[start], 'import')) return unreadable.push('a re-export of child_process');
      let index = start + 1;
      if (isPunct(tokens[index], '*') && isIdent(tokens[index + 1], 'as')) return namespaces.add(tokens[index + 2].value);
      if (isIdent(tokens[index])) {
        namespaces.add(tokens[index].value);
        index++;
        if (isPunct(tokens[index], ',')) index++;
      }
      if (isPunct(tokens[index], '{')) bindPattern(index, tokens.findIndex((part, at) => at > index && isPunct(part, '}')));
      return;
    }
    // require('child_process') or import('child_process'), possibly awaited.
    if (isPunct(tokens[k - 1], '(') && isPunct(tokens[k + 1], ')') && (isIdent(tokens[k - 2], 'require') || isIdent(tokens[k - 2], 'import'))) {
      let index = k - 3;
      if (isIdent(tokens[index], 'await')) index--;
      for (let at = index; at <= k + 1; at++) excluded.add(at);
      if (isPunct(tokens[index], '=') && isIdent(tokens[index - 1]) && /^(?:const|let|var)$/.test(tokens[index - 2]?.value ?? '')) {
        excluded.add(index - 1);
        return namespaces.add(tokens[index - 1].value);
      }
      if (isPunct(tokens[index], '=') && isPunct(tokens[index - 1], '}')) {
        let open = index - 1;
        while (open >= 0 && !isPunct(tokens[open], '{')) open--;
        for (let at = open; at < index; at++) excluded.add(at);
        return bindPattern(open, index - 1);
      }
    }
    unreadable.push('a form of loading child_process');
  });
  // `const run = promisify(execFile)` makes `run` an alias of execFile.
  const promisified = (k, name, end) => {
    const call = k - 2;
    if (!isIdent(tokens[call], 'promisify') || !isPunct(tokens[k - 1], '(') || !isPunct(tokens[end], ')')) return false;
    let before = call - 1;
    if (isPunct(tokens[before], '.') && isIdent(tokens[before - 1])) before -= 2;
    if (!isPunct(tokens[before], '=') || !isIdent(tokens[before - 1])) return false;
    bare.set(tokens[before - 1].value, name);
    excluded.add(before - 1);
    return true;
  };
  // Two passes: the first finds promisified aliases used before their use.
  let issues = [];
  for (let pass = 0; pass < 2; pass++) {
    calls.length = 0;
    issues = [];
    tokens.forEach((token, k) => {
      if (!isIdent(token) || excluded.has(k) || isPunct(tokens[k - 1], '.')) return;
      // An object key (`{ exec: ... }`) is not a use.
      if (isPunct(tokens[k + 1], ':') && (isPunct(tokens[k - 1], '{') || isPunct(tokens[k - 1], ','))) return;
      let name, open;
      if (bare.has(token.value)) {
        name = bare.get(token.value);
        open = k + 1;
      } else if (namespaces.has(token.value)) {
        if (!isPunct(tokens[k + 1], '.')) return issues.push(`child_process as ${token.value}`);
        if (!processFunctions.has(tokens[k + 2]?.value)) return;
        name = tokens[k + 2].value;
        open = k + 3;
      } else return;
      if (isPunct(tokens[open], '(')) {
        const args = callArguments(tokens, open);
        if (args) calls.push({ name, args, at: open - 1 });
        else issues.push(`a ${name} call`);
      } else if (!promisified(k, name, open)) issues.push(`${name} other than in a direct call`);
    });
  }
  unreadable.push(...issues);
  // Any call with Cargo as its first argument, whatever the function.
  const seen = new Set(calls.map(call => call.at));
  tokens.forEach((token, k) => {
    if (token.type !== 'str' || token.dynamic || token.value !== 'cargo' || !isPunct(tokens[k - 1], '(') || !isIdent(tokens[k - 2]) || seen.has(k - 2)) return;
    if (!isPunct(tokens[k + 1], ',') && !isPunct(tokens[k + 1], ')')) return;
    const args = callArguments(tokens, k - 1);
    if (args) calls.push({ name: 'cargo', args, at: k - 2 });
  });
  const inCall = new Set(calls.flatMap(call => call.args.flat()));
  const strings = tokens.filter(token => token.type === 'str' && /^cargo\s/.test(token.value) && !inCall.has(token));
  return { calls, unreadable, strings };
}

// A shell lexer: enough of POSIX and Bash syntax to split a script into
// simple commands. A word keeps its unquoted value, its source text and
// whether an expansion makes the value unknown; the command substitutions it
// contains are lexed into token lists of their own. Redirections are dropped
// (their substitutions kept), and a here-document's body is attached to the
// command that reads it.
export function lexShell(source) {
  // A Windows checkout can convert line endings, including after a `\` continuation.
  const text = source.replace(/\r\n/g, '\n');
  let i = 0;
  const variable = /[A-Za-z_][A-Za-z0-9_]*/y;
  const expands = next => next !== undefined && /[\w({@*#?$!-]/.test(next);
  // Skip to the `end` that closes a region opened before `i`.
  function skip(open, end) {
    let depth = 1;
    while (i < text.length) {
      const c = text[i];
      if (c === '\\') { i += 2; continue; }
      if (c === "'") { i = text.indexOf("'", i + 1) + 1 || text.length; continue; }
      if (c === '"') { word('"'); continue; }
      if (depth === 1 && text.startsWith(end, i)) { i += end.length; return; }
      if (c === open) depth++;
      else if (c === end[0]) depth--;
      i++;
    }
  }
  // An expansion at `$`; a command substitution adds its tokens to `subs`.
  function expansion(subs) {
    if (text.startsWith('$((', i)) { i += 3; return skip('(', '))'); }
    if (text.startsWith('$(', i)) { i += 2; return subs.push(tokens(')')); }
    if (text.startsWith('${', i)) { i += 2; return skip('{', '}'); }
    i++;
    variable.lastIndex = i;
    if (variable.test(text)) i = variable.lastIndex;
    else i++;
  }
  // A word, or with `quote` the double-quoted string starting at `i`.
  function word(quote) {
    const begin = i;
    let value = '', dynamic = false;
    const subs = [];
    if (quote) i++;
    while (i < text.length) {
      const c = text[i];
      if (quote) {
        if (c === '"') { i++; break; }
        if (c === '\\' && /[\\"$`\n]/.test(text[i + 1])) { value += text[i + 1]; i += 2; continue; }
      } else {
        if (/[\s;&|()<>]/.test(c)) {
          // `x=(a b)` assigns an array.
          if (c === '(' && /^\w+\+?=$/.test(value) && !dynamic) { i++; skip('(', ')'); dynamic = true; continue; }
          // `<(...)` and `>(...)` substitute a process.
          if ((c === '<' || c === '>') && text[i + 1] === '(' && i > begin) { i += 2; subs.push(tokens(')')); dynamic = true; continue; }
          break;
        }
        if (c === '\\') { if (text[i + 1] !== '\n') value += text[i + 1] ?? ''; i += 2; continue; }
        if (c === "'" || c === '$' && text[i + 1] === "'") {
          if (c === '$') i++;
          const end = text.indexOf("'", i + 1);
          value += text.slice(i + 1, end < 0 ? text.length : end);
          i = end < 0 ? text.length : end + 1;
          continue;
        }
        if (c === '"') {
          const inner = word('"');
          value += inner.value;
          dynamic ||= inner.dynamic;
          subs.push(...inner.subs);
          continue;
        }
      }
      if (c === '$' && expands(text[i + 1])) { dynamic = true; expansion(subs); continue; }
      if (c === '`') { dynamic = true; i++; subs.push(tokens('`')); continue; }
      value += c;
      i++;
    }
    return { type: 'word', value, dynamic, subs, raw: text.slice(begin, i) };
  }
  // Tokens up to the unmatched `end` (`)` or a backtick), or the end of text.
  function tokens(end) {
    const list = [], pending = [];
    let depth = 0;
    const commandStart = () => {
      const last = list.at(-1);
      return !last || last.type === 'op' || last.type === 'word' && /^(?:then|do|else|elif|if|while|until|!|\{|time)$/.test(last.raw);
    };
    while (i < text.length) {
      const c = text[i];
      if (c === '\\' && text[i + 1] === '\n') { i += 2; continue; }
      if (c === ' ' || c === '\t' || c === '\r') { i++; continue; }
      if (end === '`' && c === '`') { i++; return list; }
      if (end === ')' && c === ')' && depth === 0) { i++; return list; }
      if (c === '#') {
        while (i < text.length && text[i] !== '\n') i++;
        continue;
      }
      if (c === '\n') {
        i++;
        list.push({ type: 'op', value: '\n' });
        // Here-document bodies follow the line that redirects them.
        for (const doc of pending.splice(0)) {
          const lines = [];
          while (i < text.length) {
            const stop = text.indexOf('\n', i);
            let line = text.slice(i, stop < 0 ? text.length : stop);
            i = stop < 0 ? text.length : stop + 1;
            if (doc.strip) line = line.replace(/^\t+/, '');
            if (line === doc.delimiter) break;
            lines.push(line);
          }
          doc.body = lines.join('\n');
          doc.dynamic = !doc.quoted && /[$`]/.test(doc.body);
        }
        continue;
      }
      // Arithmetic runs no command.
      if (text.startsWith('((', i) && (commandStart() || list.at(-1)?.raw === 'for')) { i += 2; skip('(', '))'); continue; }
      // A conditional expression runs no command, except its substitutions.
      if (commandStart() && /^\[\[\s/.test(text.slice(i, i + 3))) {
        i += 2;
        const subs = [];
        while (i < text.length && !/^\]\](?=[\s;&|)]|$)/.test(text.slice(i, i + 3))) {
          if (text[i] === '"') subs.push(...word('"').subs);
          else if (text[i] === "'") i = text.indexOf("'", i + 1) + 1 || text.length;
          else if (text[i] === '$' && expands(text[i + 1])) expansion(subs);
          else if (text[i] === '`') { i++; subs.push(tokens('`')); }
          else if (text[i] === '\\') i += 2;
          else i++;
        }
        i += 2;
        list.push({ type: 'word', value: '[[', dynamic: false, subs, raw: '[[' });
        continue;
      }
      // `<(...)` and `>(...)` substitute a process.
      if (/^[<>]\(/.test(text.slice(i, i + 2))) {
        i += 2;
        list.push({ type: 'word', value: '', dynamic: true, subs: [tokens(')')], raw: '<()' });
        continue;
      }
      const redirect = /^(?:\d+|\{\w+\})?(?:<<<|<<-|<<|<>|<&|>&|>>|>\||&>>|&>|<|>)/.exec(text.slice(i));
      if (redirect) {
        i += redirect[0].length;
        while (text[i] === ' ' || text[i] === '\t') i++;
        const target = word();
        if (/<<-?$/.test(redirect[0])) {
          const doc = { delimiter: target.value, strip: redirect[0].endsWith('-'), quoted: /['"\\]/.test(target.raw) };
          pending.push(doc);
          list.push({ type: 'heredoc', doc });
        } else list.push({ type: 'redirect', subs: target.subs });
        continue;
      }
      const op = /^(?:&&|\|\||;;&|;;|;&|\|&|[;&|()])/.exec(text.slice(i));
      if (op) {
        if (op[0] === '(') depth++;
        if (op[0] === ')') depth--;
        list.push({ type: 'op', value: op[0] });
        i += op[0].length;
        continue;
      }
      const next = word();
      // Other whitespace separates words too.
      if (next.raw) list.push(next);
      else i++;
    }
    return list;
  }
  return tokens();
}

const literalWord = value => ({ type: 'word', value, dynamic: false, subs: [], raw: value.replace(/^\0/, '') });
const computedWord = { type: 'word', value: '', dynamic: true, subs: [], raw: '<computed>' };
// Cargo options whose value selects no package, so it may be computed.
const cargoValueFlags = new Set(['--target-dir', '--target', '-j', '--jobs', '--features', '-F', '--color', '--message-format',
  '--profile', '--test', '--bin', '--example', '--bench', '--config', '-Z']);

// The path dependencies a Cargo manifest names, from every dependency and
// patch table: `name = { path = "..." }` lines and `[dependencies.name]`
// tables with a `path` key. The package name is the `package` key when the
// dependency is renamed.
export function pathDependencies(text) {
  const found = [];
  let section = '', table;
  const dependencyTable = header => /(?:^|\.)(?:dev-|build-)?dependencies$/.test(header) || /^patch\./.test(header);
  const flush = () => {
    if (table?.path !== undefined) found.push({ name: table.package ?? table.name, path: table.path });
    table = undefined;
  };
  for (const raw of text.split('\n')) {
    const line = raw.replace(/\s+#.*$/, '').trim();
    if (!line || line.startsWith('#')) continue;
    const header = /^\[([^\[\]]+)\]$/.exec(line)?.[1]?.replace(/\s+/g, '');
    if (header !== undefined) {
      flush();
      section = header;
      const nested = /^(.*)\.([\w-]+|"[^"]+")$/.exec(header);
      if (nested && dependencyTable(nested[1])) table = { name: nested[2].replace(/"/g, '') };
      continue;
    }
    if (/^\[\[/.test(line)) { flush(); section = ''; continue; }
    if (table) {
      const pair = /^([\w-]+)\s*=\s*"([^"]*)"/.exec(line);
      if (pair?.[1] === 'path' || pair?.[1] === 'package') table[pair[1]] = pair[2];
      continue;
    }
    if (!dependencyTable(section)) continue;
    const entry = /^([\w-]+|"[^"]+")\s*=\s*\{(.*)\}$/.exec(line);
    const path = entry && /(?:^|[,{\s])path\s*=\s*"([^"]*)"/.exec(entry[2])?.[1];
    if (path === undefined || path === null) continue;
    const renamed = /(?:^|[,{\s])package\s*=\s*"([^"]*)"/.exec(entry[2])?.[1];
    found.push({ name: renamed ?? entry[1].replace(/"/g, ''), path });
  }
  flush();
  return found;
}

export function commandScopeIssues(commands, { scopes = config, always = [], tracked = [], scripts = {}, read } = {}) {
  const issues = [];
  const files = new Set(tracked);
  const declared = scopes.opaqueScripts ?? {};
  const covering = new Set();
  for (const [path, entry] of Object.entries(declared)) {
    if (read && !files.has(path)) issues.push(`Declared opaque script ${path} is not a tracked file`);
    if (typeof entry?.reason !== 'string' || !entry.reason.trim()) issues.push(`Declared opaque script ${path} needs a reason`);
    if (!Array.isArray(entry?.areas) || !entry.areas.length || entry.areas.some(area => !Object.hasOwn(scopes.paths ?? {}, area))) {
      issues.push(`Declared opaque script ${path} must reach a nonempty list of known areas`);
    }
  }
  const selectors = id => (scopes.jobs?.[id] ?? []).map(area => [area, scopes.cargo?.[area]]);
  const covers = (selector, name) => selector?.packages?.includes(name) || selector?.prefixes?.some(prefix => name.startsWith(prefix));
  const globPattern = pattern => new RegExp('^' + pattern.split('*').map(part => part.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('[^/]*') + '$');
  const join = (cwd, path) => path.startsWith('\0') ? path.slice(1)
    : cwd === undefined ? undefined : posix.normalize(posix.join(cwd, path.replace(/^\.\//, '')));
  // `$0` and `${BASH_SOURCE[0]}` in a followed shell script name the script.
  const self = (word, file) => file && shellFile.test(file) && /^"?\$(?:0|\{0\}|\{BASH_SOURCE(?:\[0\])?\})"?$/.test(word.raw);
  for (const [id, runs] of Object.entries(commands)) {
    if (always.includes(id)) continue;
    const areas = selectors(id);
    const jobAreas = new Set(areas.map(([area]) => area));
    const followed = new Set();
    const expanded = new Set();
    const report = (message, via) => issues.push(via ? `${message} (through ${via})` : message);
    // A form the check cannot read is accepted only inside a declared file.
    const opaque = (message, via) => {
      if (via && Object.hasOwn(declared, via)) covering.add(via);
      else report(`Job ${id} ${message}`, via);
    };
    const globArea = (file, pattern, via) => {
      const scope = classify([file], new Map());
      if (!scope.full && !areas.some(([area]) => scope.areas[area])) {
        report(`Job ${id} runs ${file} through ${pattern} but no area of the job contains it`, via);
      }
    };
    // The nearest directory at or above `cwd` with its own tracked Cargo.lock,
    // below the repository root: a workspace that the root one excludes.
    const separateWorkspace = cwd => {
      for (let directory = cwd; directory && directory !== '.' && !directory.startsWith('..'); directory = posix.dirname(directory)) {
        if (files.has(directory + '/Cargo.lock')) return directory;
      }
    };
    function cargo(words, via, cwd) {
      const separator = words.findIndex(word => word.value === '--' && !word.dynamic);
      const own = separator < 0 ? words : words.slice(0, separator);
      if (own.some((word, index) => word.dynamic && !cargoValueFlags.has(own[index - 1]?.value)
        && !(cargoValueFlags.has(word.value.split('=')[0]) && !/[$`]/.test(word.raw.split('=')[0])))) {
        return opaque('starts Cargo with arguments the scope check cannot read', via);
      }
      const args = own.map(word => word.value).filter(token => !token.startsWith('+'));
      const command = args.find(token => !token.startsWith('-'));
      const values = flag => args.flatMap((token, index) => token === flag ? [args[index + 1]]
        : token.startsWith(flag + '=') ? [token.slice(flag.length + 1)] : []);
      const packages = [...values('-p'), ...values('--package')];
      const manifest = values('--manifest-path')[0];
      const workspace = separateWorkspace(manifest === undefined ? cwd : cwd && posix.dirname(join(cwd, manifest)));
      if (workspace) {
        // Cargo reads that whole workspace there, whatever packages it names.
        if (!areas.some(([area]) => scopes.paths?.[area]?.includes(workspace + '/'))) {
          report(`Job ${id} runs \`cargo ${command}\` in the separate workspace ${workspace}/ but no area of the job lists it`, via);
        }
        // It also reads every path dependency its manifest names, so a change
        // there must select the job too.
        const manifestPath = workspace + '/Cargo.toml';
        if (read && files.has(manifestPath)) {
          for (const { name, path } of pathDependencies(read(manifestPath))) {
            const directory = posix.normalize(posix.join(workspace, path));
            if (directory === workspace || directory.startsWith(workspace + '/')) continue;
            const placed = areas.some(([area, selector]) => covers(selector, name)
              || scopes.paths?.[area]?.some(entry => entry.endsWith('/') && (directory + '/').startsWith(entry)));
            if (!placed) {
              report(`Job ${id} runs \`cargo ${command}\` in the separate workspace ${workspace}/, which reads the path dependency ${directory}/ (${name}) outside its areas`, via);
            }
          }
        }
        return;
      }
      if (command === 'deny' || command === 'metadata') {
        if (!areas.some(([area]) => scopes.workspaceGraph?.includes(area))) {
          report(`Job ${id} runs cargo ${command} over the workspace graph but has no area in workspaceGraph`, via);
        }
      } else if (args.includes('--workspace') || args.includes('--all') || !packages.length) {
        // Without a package list, Cargo reads every workspace member.
        report(`Job ${id} runs workspace-wide \`cargo ${command}\` but no area covers every workspace member it reads`, via);
      } else {
        for (const name of packages) {
          if (!areas.some(([, selector]) => covers(selector, name))) {
            report(`Job ${id} runs \`cargo ${command}\` on ${name} outside its areas`, via);
          }
        }
      }
    }
    // A script is visited once per job for each working directory it runs in.
    function follow(path, kind, cwd, via) {
      if (unfollowed.has(path)) return;
      const key = `${path}@${cwd}`;
      if (followed.has(key)) return;
      followed.add(key);
      for (const area of declared[path]?.areas ?? []) {
        if (!jobAreas.has(area)) report(`Job ${id} runs ${path}, declared to reach ${area}, outside its areas`, via);
      }
      const text = read(path);
      if (kind === 'shell') shell(text, path, cwd);
      else javascript(text, path, cwd);
    }
    function javascript(text, via, cwd) {
      const { calls, unreadable, strings } = processCalls(text);
      for (const form of unreadable) opaque(`uses ${form}, which the scope check cannot read`, via);
      for (const { name, args } of calls) {
        if (name === 'cargo') {
          const list = literalArray(args[1], via) ?? args.slice(1).map(arg => literalValue(arg, via));
          if (list.every(value => value !== undefined)) cargo(list.map(literalWord), via, cwd);
          else opaque('starts Cargo with arguments the scope check cannot read', via);
          continue;
        }
        const options = args.slice(1).find(arg => isPunct(arg[0], '{'));
        const directory = optionValue(options, 'cwd', via);
        const state = { cwd: directory === undefined ? cwd : typeof directory === 'string' ? join(cwd, directory) : undefined };
        if (name === 'exec' || name === 'execSync') {
          const line = literalValue(args[0], via);
          if (line === undefined) opaque('starts a shell command the scope check cannot read', via);
          else shell(line, via, state.cwd);
          continue;
        }
        const head = literalValue(args[0], via);
        if (head === undefined) {
          opaque('starts a program the scope check cannot read', via);
          continue;
        }
        // An argument array is read element by element: a computed element
        // or a spread is a word whose value is unknown.
        const rest = args[1] === undefined || args[1] === options ? [] : isPunct(args[1][0], '[') && isPunct(args[1].at(-1), ']')
          ? listItems(args[1].slice(1, -1)).map(item => {
            const value = isPunct(item[0], '...') ? undefined : literalValue(item, via);
            return value === undefined ? computedWord : literalWord(value);
          }) : undefined;
        const words = [...(name === 'fork' ? [literalWord('node')] : []), literalWord(head), ...(rest ?? [])];
        if (optionValue(options, 'shell', via) !== undefined && optionValue(options, 'shell', via) !== false) {
          if (rest?.every(word => !word.dynamic) && optionValue(options, 'shell', via) === true) shell(words.map(word => word.value).join(' '), via, state.cwd);
          else opaque('starts a shell command the scope check cannot read', via);
        } else command(words, via, state, rest !== undefined);
      }
      for (const token of strings) {
        if (token.dynamic) opaque('starts Cargo with arguments the scope check cannot read', via);
        else shell(token.value, via, cwd);
      }
    }
    // The scripts of the npm package in a directory: the root's from `scripts`,
    // another package's from its tracked package.json.
    const packageScripts = directory => directory === '.' ? scripts
      : files.has(directory + '/package.json') ? JSON.parse(read(directory + '/package.json')).scripts ?? {} : undefined;
    function npm(words, via, state) {
      const separator = words.findIndex(word => word.value === '--' && !word.dynamic);
      const own = separator < 0 ? words : words.slice(0, separator);
      const tokens = own.map(word => word.value);
      const valueFlags = new Set(['--prefix', '-C', '--workspace', '-w']);
      const flag = name => tokens.flatMap((token, index) => token === name ? [tokens[index + 1]]
        : token.startsWith(name + '=') ? [token.slice(name.length + 1)] : [])[0];
      const operands = tokens.filter((token, index) => !token.startsWith('-') && !valueFlags.has(tokens[index - 1]));
      const [subcommand, name] = operands;
      const install = ['preinstall', 'install', 'postinstall', 'prepare'];
      const run = ['run', 'run-script'].includes(subcommand);
      const lifecycle = run ? name && [`pre${name}`, name, `post${name}`] : {
        test: ['pretest', 'test', 'posttest'], t: ['pretest', 'test', 'posttest'], start: ['prestart', 'start', 'poststart'],
        ci: install, install, i: install, pack: ['prepack', 'prepare', 'postpack'],
        publish: ['prepublishOnly', 'prepack', 'prepare', 'postpack', 'publish', 'postpublish'],
      }[subcommand];
      if (own.some(word => word.dynamic)) return opaque('runs npm with arguments the scope check cannot read', via);
      if (!lifecycle || lifecycle === install && tokens.includes('--ignore-scripts')) return;
      if (flag('--workspace') !== undefined || flag('-w') !== undefined || tokens.includes('--workspaces')) {
        return opaque('runs npm workspaces, which the scope check cannot read', via);
      }
      const prefix = flag('--prefix') ?? flag('-C');
      const directory = prefix === undefined ? state.cwd : join(state.cwd, prefix);
      if (directory === undefined) return opaque('runs npm from a working directory the scope check cannot resolve', via);
      if (!read && directory !== '.') return;
      const bodies = packageScripts(directory);
      if (!bodies) return opaque(`runs npm in ${directory}, which has no tracked package.json`, via);
      const rest = separator < 0 ? '' : ' ' + words.slice(separator + 1).map(word => word.raw).join(' ');
      const manifest = directory === '.' ? 'package.json' : directory + '/package.json';
      for (const script of lifecycle) {
        const key = directory + ':' + script;
        if (typeof bodies[script] !== 'string' || expanded.has(key)) continue;
        expanded.add(key);
        // npm runs a package's scripts in its directory.
        shell(bodies[script] + (script === (run ? name : subcommand) ? rest : ''), manifest, directory);
      }
    }
    // Run the script a word names, resolved against the working directory.
    function script(word, kind, via, state, glob = false) {
      if (!read) {
        const path = glob ? join(state.cwd, word.value) : undefined;
        for (const file of path ? [...files].filter(file => globPattern(path).test(file)) : []) globArea(file, word.value, via);
        return;
      }
      if (self(word, via)) return follow(via, 'shell', state.cwd, via);
      if (word.dynamic) return opaque(`runs ${word.raw}, which the scope check cannot resolve to a tracked file`, via);
      const target = word.value;
      if (target.startsWith('/')) return opaque(`runs ${target}, outside the repository`, via);
      const path = join(state.cwd, target);
      if (path === undefined) return opaque(`runs ${target} from a working directory the scope check cannot resolve`, via);
      if (path.startsWith('../') || path === '..') return opaque(`runs ${target}, outside the repository`, via);
      if (glob) {
        for (const file of [...files].filter(file => globPattern(path).test(file))) {
          globArea(file, target, via);
          follow(file, kind, state.cwd, via);
        }
        return;
      }
      if (!files.has(path)) {
        // A program built by Cargo in an earlier step starts no Cargo command.
        if (kind === 'program' && path.startsWith('target/')) return;
        return opaque(`runs ${path}, which is not a tracked file`, via);
      }
      let type = kind;
      if (kind === 'program') {
        const shebang = /^#!.*\b(node|bash|sh|zsh|tsx)\b/.exec(read(path))?.[1];
        type = shellFile.test(path) || /sh$/.test(shebang ?? '') ? 'shell' : jsFile.test(path) || shebang ? 'js' : undefined;
        if (!type) return opaque(`runs ${path}, which the scope check cannot read`, via);
      }
      follow(path, type, state.cwd, via);
    }
    // Code given inline or on standard input.
    function inline(word, kind, via, state) {
      if (word?.dynamic) return opaque(`runs ${kind === 'shell' ? 'shell' : 'Node'} code the scope check cannot read`, via);
      if (!word) return opaque(`runs ${kind === 'shell' ? 'a shell' : 'Node'} on standard input, which the scope check cannot read`, via);
      if (kind === 'shell') shell(word.value, via, state.cwd);
      else javascript(word.value, via, state.cwd);
    }
    function node(words, via, state, heredoc) {
      const values = words.map(word => word.value);
      const evaluate = values.findIndex(token => ['-e', '--eval', '-p', '--print'].includes(token));
      if (evaluate >= 0) return inline(words[evaluate + 1], 'js', via, state);
      if (values.includes('--check') || values.includes('-c')) return;
      const operands = words.filter((word, index) => !word.value.startsWith('-') && !nodeValueFlags.has(values[index - 1]));
      if (values.includes('--test')) {
        if (!operands.length) return opaque('runs `node --test` without files, which the scope check cannot resolve', via);
        for (const word of operands) script(word, 'js', via, state, !word.dynamic && word.value.includes('*'));
        return;
      }
      if (operands.length) return script(operands[0], 'js', via, state);
      if (values.some(token => /^--?(?:v|version|h|help)$/.test(token))) return;
      inline(heredoc && { value: heredoc.body, dynamic: heredoc.dynamic }, 'js', via, state);
    }
    // One simple command: shell words, or a call's program and arguments.
    function command(words, via, state, readable = true, heredoc) {
      let start = 0;
      while (start < words.length) {
        const word = words[start];
        if (/^\w+\+?=/.test(word.raw)) { start++; continue; }
        if (word.dynamic || !Object.hasOwn(wrappers, word.value) && word.value !== 'npx') break;
        // `command -v` and `command -V` only look a program up.
        if (word.value === 'command' && /^-[vV]$/.test(words[start + 1]?.value ?? '')) return;
        start++;
        while (words[start]?.value.startsWith('-') && !words[start].dynamic) start++;
        start += wrappers[word.value] ?? 0;
      }
      if (start >= words.length) return;
      const head = words[start];
      // An absolute path names an installed program; only an interpreter's
      // operands are read.
      const absolute = !head.dynamic && head.value.startsWith('/');
      const program = absolute ? posix.basename(head.value) : head.value;
      if (absolute && !['node', 'tsx', 'bash', 'sh', 'zsh'].includes(program)) return;
      const args = words.slice(start + 1);
      if (self(head, via)) return follow(via, 'shell', state.cwd, via);
      if (head.dynamic || program === 'eval') return opaque(`runs ${head.raw}, a program the scope check cannot read`, via);
      const runner = ['cargo', 'node', 'tsx', 'bash', 'sh', 'zsh', 'source', '.', 'npm'].includes(program) || program.includes('/');
      if (!readable) return runner ? opaque(`starts ${program} with arguments the scope check cannot read`, via) : undefined;
      if (program === 'cargo') return cargo(args, via, state.cwd);
      if (program === 'npm') return npm(args, via, state);
      if (program === 'node' || program === 'tsx') return node(args, via, state, heredoc);
      if (['bash', 'sh', 'zsh'].includes(program)) {
        const flag = args.findIndex(word => /^-\w*c$/.test(word.value));
        if (flag >= 0) return inline(args[flag + 1], 'shell', via, state);
        const operand = args.find(word => !word.value.startsWith('-') || word.dynamic);
        if (operand) return script(operand, 'shell', via, state);
        return inline(heredoc && { value: heredoc.body, dynamic: heredoc.dynamic }, 'shell', via, state);
      }
      if (program === 'source' || program === '.') return args.length ? script(args[0], 'shell', via, state) : undefined;
      if (program.includes('/')) return script(head, 'program', via, state);
    }
    // `cwd` is undefined after a `cd` the check cannot resolve; nested code keeps it.
    function shell(text, via, cwd) {
      run(lexShell(text), via, { cwd });
    }
    // Walk a token list, keeping the working directory and skipping syntax
    // that runs no command: keywords, case patterns and function headers.
    function run(tokens, via, state) {
      let words = [], heredoc, pattern = false, cases = 0;
      const subshells = [];
      const flush = trigger => {
        const current = words, doc = heredoc;
        words = [];
        heredoc = undefined;
        for (const word of current) for (const sub of word.subs) run(sub, via, { cwd: state.cwd });
        let first = 0;
        while (first < current.length && !current[first].dynamic && /^(?:if|then|else|elif|do|while|until|!|\{|\}|time|fi|done)$/.test(current[first].raw)) first++;
        const simple = current.slice(first);
        if (!simple.length) return;
        const keyword = simple[0].dynamic ? '' : simple[0].raw;
        if (keyword === 'case') {
          // On one line, the first pattern may already have ended at `)`.
          const words = simple.findIndex(word => word.raw === 'in');
          cases++;
          pattern = !(words >= 0 && words < simple.length - 1 && trigger?.value === ')');
          return;
        }
        if (keyword === 'esac') { cases--; return; }
        if (/^(?:for|select|function|\[\[)$/.test(keyword)) return;
        if (keyword === 'cd') {
          const target = simple[1];
          state.cwd = simple.length === 2 && !target.dynamic && /^[\w./-]+$/.test(target.value) && !target.value.startsWith('/')
            ? join(state.cwd, target.value) : undefined;
          return;
        }
        command(simple, via, state, true, doc);
      };
      for (let k = 0; k < tokens.length; k++) {
        const token = tokens[k];
        if (pattern) {
          // Skip a case item's pattern, up to its `)`.
          if (token.type === 'op' && token.value === ')') pattern = false;
          else if (token.type === 'word' && token.raw === 'esac') { pattern = false; cases--; }
          continue;
        }
        if (token.type === 'word') { words.push(token); continue; }
        if (token.type === 'heredoc') { heredoc = token.doc; continue; }
        if (token.type === 'redirect') {
          for (const sub of token.subs) run(sub, via, { cwd: state.cwd });
          continue;
        }
        // `name() {` defines a function.
        if (token.value === '(' && words.length === 1 && tokens[k + 1]?.value === ')') {
          words = [];
          k++;
          continue;
        }
        flush(token);
        if (token.value === '(') subshells.push(state.cwd);
        else if (token.value === ')' && subshells.length) state.cwd = subshells.pop();
        else if (/^;;&?$|^;&$/.test(token.value) && cases > 0) pattern = true;
      }
      flush();
    }
    for (const text of runs) shell(text, undefined, '.');
  }
  for (const path of Object.keys(declared)) {
    if (read && !covering.has(path)) issues.push(`Declared opaque script ${path} covers nothing the scope check cannot read`);
  }
  return [...new Set(issues)];
}

// A broad impact runs every check in the current stage. Only an explicit
// full run or the queue can substitute the entire release suite for PR checks.
export function pullRequestPlan(impact, sha, draft) {
  const stage = draft ? 'draft' : 'ready';
  const validate = Object.fromEntries(Object.keys(impact.validate).map(id => [id, ['validate', 'workflow-lint'].includes(id)]));
  const core = Object.fromEntries(Object.keys(impact.core).map(id => [id, false]));
  return {
    stage, ready: { tree: sha }, impact, ...matrices(impact, stage),
    validate, core, omitted: readyScoped,
  };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const readWorkflow = name => parse(readFileSync(resolve(root, '.github/workflows', name), 'utf8'));
  const [base, head] = process.argv.slice(2);
  const event = process.env.GITHUB_EVENT_PATH ? JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH, 'utf8')) : {};
  const validate = readWorkflow('validate.yaml'), core = readWorkflow('core.yaml');
  const pr = event.pull_request;
  const sha = process.env.GITHUB_SHA;
  let plan;
  if (base || head) {
    plan = planJobs(classifyCheckout(root, base, head, root, { validate, core }), validate, core);
  } else if (process.env.GITHUB_EVENT_NAME === 'pull_request' && pr && !pr.labels?.some(label => label.name === 'ci:full')) {
    if (run(root, 'git', ['rev-parse', 'HEAD']).trim() !== sha) throw Error('Checkout differs from the event revision');
    const impact = planReady(root, event, validate, core, { sha, attempt: Number(process.env.GITHUB_RUN_ATTEMPT ?? 1) });
    plan = pullRequestPlan(impact, sha, pr.draft);
  } else {
    plan = { ...planJobs(classify(null, new Map()), validate, core), stage: 'full', smoke: smokeTargets };
  }
  delete plan.documentReaders;
  const result = JSON.stringify(plan);
  if (process.env.GITHUB_OUTPUT) {
    const output = (key, value) => appendFileSync(process.env.GITHUB_OUTPUT, key + '=' + value + '\n');
    output('plan', result);
    output('stage', plan.stage);
    if (plan.smoke?.length) output('smoke', JSON.stringify(plan.smoke));
  }
  if (process.env.GITHUB_STEP_SUMMARY) {
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, [
      '## Validation stage: ' + plan.stage,
      '- Smoke tests: ' + (plan.smoke?.join(', ') || (pr?.draft ? 'deferred until ready' : 'unaffected')),
      '- Full validation: ' + (plan.stage === 'full' ? 'required' : 'deferred to the merge queue'), '',
    ].join('\n'));
  }
  console.log(result);
}
