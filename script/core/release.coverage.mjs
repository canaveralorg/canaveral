// The release tooling has no derived capability surface. core/tools runs its
// tests with the other script tests; the central check lists them by name.
export const nodeRuns = [{
  job: 'core/tools',
  command: 'npm run test:tools',
  files: ['notes', 'package', 'version'].map(name => `script/release/${name}.test.mjs`),
  target: 'release',
}];
