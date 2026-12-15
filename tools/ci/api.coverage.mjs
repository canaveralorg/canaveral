// The API contract generator and the server crate it writes: the operation
// table, the typed calls and the handler traits, and the test-only contract
// probe that proves one fragment and one handler define an operation. The
// foundation job runs all three crates' tests, doctests included, in the
// step that checks the assembled contract.
export const rustRuns = [{
  job: 'core/foundation',
  command: 'cargo test -p canaveral-api-gen -p canaveral-api -p canaveral-contract-probe --all-features --locked',
  targets: ['operation_emitter', 'operations', 'owners', 'server', 'probe', 'single_source'],
}];
