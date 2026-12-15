#!/usr/bin/env node
/** Release tooling. It reads and writes local files only; see docs/core/releasing.md. */
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { checkCompatibility, commitMessages, renderNotes } from './notes.mjs';
import { ROOT, cleanCommit, describeBuild, packageRelease, parseRecord, verifyRelease } from './package.mjs';
import { checkWorkspaceVersion, parseVersion, versionFromTag, workspaceVersion } from './version.mjs';

const USAGE = `Usage: node script/release/cli.mjs <command>
  version <tag or version> [--matches-workspace]
  version --workspace
  describe --build <directory> --target <os-arch>
  package --builds <directory> --output <new directory> --version <version> --commit <sha> --run <identifier> [--allow-test-data]
  verify --assets <directory> [--version <version>] [--commit <sha>] [--allow-test-data]
  notes --from <revision> --to <revision> [--output <file>]
  gate --previous <release.json> --next <release.json> --notes <file>`;

function options(args, required, optional = [], flags = []) {
  const { values } = parseArgs({
    args,
    options: { ...Object.fromEntries([...required, ...optional].map(name => [name, { type: 'string' }])), ...Object.fromEntries(flags.map(name => [name, { type: 'boolean' }])) },
  });
  for (const name of required) if (!values[name]) throw new Error(`Missing --${name}.\n${USAGE}`);
  return values;
}

const commands = {
  version(args) {
    const { values, positionals } = parseArgs({
      args, allowPositionals: true,
      options: { workspace: { type: 'boolean' }, 'matches-workspace': { type: 'boolean' } },
    });
    if (values.workspace) {
      if (positionals.length || values['matches-workspace']) throw new Error(USAGE);
      return workspaceVersion(ROOT);
    }
    const [value, ...rest] = positionals;
    if (!value || rest.length) throw new Error(USAGE);
    const version = value.startsWith('v') ? versionFromTag(value) : parseVersion(value).version;
    if (values['matches-workspace']) checkWorkspaceVersion(version, ROOT);
    return version;
  },
  describe(args) {
    const { build, target } = options(args, ['build', 'target']);
    return JSON.stringify(describeBuild({ directory: resolve(build), target, commit: cleanCommit() }), null, 2);
  },
  package(args) {
    const values = options(args, ['builds', 'output', 'version', 'commit', 'run'], [], ['allow-test-data']);
    // The SBOM, licences and notices come from this checkout.
    if (cleanCommit() !== values.commit) throw new Error(`Check out ${values.commit} to package it.`);
    const release = packageRelease({ builds: resolve(values.builds), output: resolve(values.output), version: values.version, commit: values.commit, candidateRun: values.run, allowTestData: values['allow-test-data'], root: ROOT });
    return `Packaged release ${release.version} for ${release.targets.length} targets.`;
  },
  verify(args) {
    const values = options(args, ['assets'], ['version', 'commit'], ['allow-test-data']);
    const release = verifyRelease({ directory: resolve(values.assets), version: values.version, commit: values.commit, allowTestData: values['allow-test-data'] });
    return `Release ${release.version} of commit ${release.commit} is complete and unaltered${release.test_data ? ', and is test data' : ''}.`;
  },
  notes(args) {
    const { from, to, output } = options(args, ['from', 'to'], ['output']);
    const notes = renderNotes(commitMessages({ root: ROOT, from, to }));
    if (!output) return notes.trimEnd();
    writeFileSync(output, notes);
    return `Wrote ${output}.`;
  },
  gate(args) {
    const { previous, next, notes } = options(args, ['previous', 'next', 'notes']);
    checkCompatibility({ previous: parseRecord(readFileSync(previous)), next: parseRecord(readFileSync(next)), notes: readFileSync(notes, 'utf8') });
    return 'The notes cover every state format change.';
  },
};

const [command, ...args] = process.argv.slice(2);
try {
  if (!Object.hasOwn(commands, command ?? '')) throw new Error(USAGE);
  console.log(commands[command](args));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
