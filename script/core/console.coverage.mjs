// Canaveral Console is its own Cargo workspace, so its tests are listed only in
// its own job: the central check runs on the core's toolchain.
export const runners = { 'core/console': ['macos-26'] };
export const rustRuns = [{
  job: 'core/console',
  command: 'cargo test --locked',
  cwd: 'apps/console',
  targets: ['canaveral_console', 'boundaries', 'window'],
  platformJob: true,
}];
