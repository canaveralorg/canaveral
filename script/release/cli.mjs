#!/usr/bin/env node
/** Release tooling. Only `publish --destination github` reaches the network; see docs/core/releasing.md. */
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { checkCompatibility, commitMessages, renderNotes, renderReleaseNotes } from './notes.mjs';
import { ROOT, cleanCommit, describeBuild, packageRelease, parseRecord, verifyRelease } from './package.mjs';
import { DirectoryDestination, GitHubDestination, publishRelease } from './publish.mjs';
import { checkWorkspaceVersion, parseVersion, versionFromTag, workspaceVersion } from './version.mjs';

const USAGE = `Usage: node script/release/cli.mjs <command>
  version <tag or version> [--matches-workspace]
  version --workspace
  describe --build <directory> --target <os-arch>
  package --builds <directory> --output <new directory> --version <version> --commit <sha> --run <identifier> [--allow-test-data]
  verify --assets <directory> [--version <version>] [--commit <sha>] [--allow-test-data]
  notes --from <revision> --to <revision> [--version <version> [--candidate <candidate.json>]] [--output <file>]
  gate --previous <release.json> --next <release.json> --notes <file>
  publish --assets <directory> --destination dir --root <directory> [--notes <file>] [--allow-test-data]
  publish --assets <directory> --destination github --repository <owner/name> [--notes <file>]   (token in GITHUB_TOKEN)`;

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
    const { from, to, output, version, candidate } = options(args, ['from', 'to'], ['output', 'version', 'candidate']);
    if (candidate && !version) throw new Error(`--candidate needs --version.\n${USAGE}`);
    const messages = commitMessages({ root: ROOT, from, to });
    // With a version, the notes add the support statement and how to verify the release.
    const notes = version ? renderReleaseNotes({ version, messages, candidate: candidate ? JSON.parse(readFileSync(candidate, 'utf8')) : undefined }) : renderNotes(messages);
    if (!output) return notes.trimEnd();
    writeFileSync(output, notes);
    return `Wrote ${output}.`;
  },
  gate(args) {
    const { previous, next, notes } = options(args, ['previous', 'next', 'notes']);
    checkCompatibility({ previous: parseRecord(readFileSync(previous)), next: parseRecord(readFileSync(next)), notes: readFileSync(notes, 'utf8') });
    return 'The notes cover every state format change.';
  },
  async publish(args) {
    const values = options(args, ['assets', 'destination'], ['root', 'repository', 'notes'], ['allow-test-data']);
    let destination;
    if (values.destination === 'dir') {
      if (!values.root) throw new Error(`Missing --root.\n${USAGE}`);
      destination = new DirectoryDestination(resolve(values.root));
    } else if (values.destination === 'github') {
      // Test data never reaches GitHub.
      if (values['allow-test-data']) throw new Error('--allow-test-data works with --destination dir only.');
      destination = new GitHubDestination({ repository: values.repository, token: process.env.GITHUB_TOKEN });
    } else throw new Error(`Unknown destination ${values.destination}.\n${USAGE}`);
    const notes = values.notes ? readFileSync(values.notes, 'utf8') : '';
    const { tag, state, uploaded } = await publishRelease({ assets: resolve(values.assets), destination, notes, allowTestData: values['allow-test-data'] });
    if (state === 'published') return `Release ${tag} was published already and matches ${resolve(values.assets)}.`;
    return `Published release ${tag} after uploading ${uploaded.length} assets${state === 'draft' ? ' to the existing draft' : ''}.`;
  },
};

const [command, ...args] = process.argv.slice(2);
try {
  if (!Object.hasOwn(commands, command ?? '')) throw new Error(USAGE);
  console.log(await commands[command](args));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
