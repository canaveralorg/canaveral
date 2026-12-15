// The API contract generator and the server crate it writes: the operation
// table, the typed calls and the handler traits. The foundation job runs
// both crates' tests in the step that checks the assembled contract.
export const rustRuns = [{
  job: 'core/foundation',
  command: 'cargo test -p canaveral-api-gen -p canaveral-api --all-features --locked',
  targets: ['operation_emitter', 'operations', 'owners', 'server'],
}];
