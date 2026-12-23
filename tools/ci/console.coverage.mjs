// Canaveral Console is its own Cargo workspace, so its tests are listed only in
// its own job: the central check runs on the core's toolchain. The
// `snapshot` target has no test harness to list; `cargo test` runs it.
export const runners = { 'core/console': ['macos-26'] };
export const rustRuns = [{
  job: 'core/console',
  command: 'cargo test --locked --features daemon-integration',
  cwd: 'src/apps/console',
  targets: ['canaveral_console', 'boundaries', 'session', 'window', 'sign_in', 'profiles', 'setup', 'live', 'dialogs', 'invitations', 'installation', 'organisations', 'nodes', 'control', 'join', 'placement', 'members', 'projects', 'keys', 'vms', 'queue', 'routes', 'databases'],
  platformJob: true,
}];
