#!/usr/bin/env node
/**
 * Plan a release candidate run: check the version and name the runner of each
 * build and trial. The release candidate workflow calls this first; see
 * docs/core/releasing.md.
 */
import { appendFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { TARGETS } from './assets.mjs';
import { ROOT } from './package.mjs';
import { checkWorkspaceVersion, parseVersion } from './version.mjs';

/**
 * Where each target is built, on GitHub-hosted runners. Linux builds run in a
 * Debian 12 container, so the binaries link against glibc 2.36, the floor in
 * assets.mjs. macOS binaries keep the linker's ad-hoc signature: Developer ID
 * signing needs credentials the workflow does not have.
 */
export const BUILDERS = {
  'linux-x86_64': { runner: 'ubuntu-24.04', container: 'debian:12', signature: 'none' },
  'linux-arm64': { runner: 'ubuntu-24.04-arm', container: 'debian:12', signature: 'none' },
  'macos-arm64': { runner: 'macos-15', container: '', signature: 'adhoc' },
};
/** The install trial needs root and a service manager it may change: the hosted Linux runners. */
export const TRIAL_RUNNERS = { 'linux-x86_64': 'ubuntu-24.04', 'linux-arm64': 'ubuntu-24.04-arm' };

/**
 * Check that `version` is a release candidate, `X.Y.Z-rc.N`, and the version
 * the workspace carries, and return the plan of the run.
 */
export function planCandidate({ version, root = ROOT }) {
  const parsed = parseVersion(version);
  if (parsed.rc === undefined) throw new Error(`Version ${version} is not a release candidate. The candidate workflow builds X.Y.Z-rc.N only.`);
  checkWorkspaceVersion(version, root);
  if (JSON.stringify(Object.keys(BUILDERS)) !== JSON.stringify(Object.keys(TARGETS))) throw new Error('Every release target needs one builder.');
  return {
    version,
    tag: `v${version}`,
    build: { include: Object.entries(BUILDERS).map(([target, builder]) => ({ target, triple: TARGETS[target].triple, ...builder })) },
    trial: { include: Object.entries(TRIAL_RUNNERS).map(([target, runner]) => ({ target, runner })) },
  };
}

/** The plan as `name=value` lines for `$GITHUB_OUTPUT`. */
export function outputLines(plan) {
  return ['version', 'tag', 'build', 'trial'].map(name => `${name}=${typeof plan[name] === 'string' ? plan[name] : JSON.stringify(plan[name])}\n`).join('');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const { values, positionals } = parseArgs({ allowPositionals: true, options: { version: { type: 'string' }, 'github-output': { type: 'string' } } });
    if (positionals[0] !== 'plan' || positionals.length !== 1 || !values.version) throw new Error('Usage: node script/release/candidate.mjs plan --version <X.Y.Z-rc.N> [--github-output <file>]');
    const lines = outputLines(planCandidate({ version: values.version }));
    if (values['github-output']) appendFileSync(values['github-output'], lines);
    process.stdout.write(lines);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
