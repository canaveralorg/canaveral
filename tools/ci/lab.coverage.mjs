// The lab harness tests drive tools/lab/lab against a stubbed limactl. Each
// platform job inventories its own run, so a test that exists on only one
// platform can supply coverage only for that platform's job.
export const runners = {
  'core/lab-linux': ['ubuntu-24.04'],
  'core/lab-macos': ['macos-15'],
};

export const nodeRuns = Object.keys(runners).map(job => ({
  job,
  files: ['tools/lab/lab.test.mjs'],
  target: 'lab',
  platformJob: true,
  localCheck: true,
  // The multi-step upgrade fixture alone took 61 seconds on macos-15.
  timeout: 120_000,
}));
