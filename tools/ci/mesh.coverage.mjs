export const rustRuns = [{
  job: 'core/mesh-control',
  command: 'cargo test -p canaveral-mesh --locked',
  targets: ['canaveral_mesh', 'mesh'],
  platformJob: true,
}];

export function derive(add, rustMembers) {
  const sources = 'src/core/cluster/mesh/src';
  for (const [file, name] of [
    ['lib', 'Adapter'],
    ['lib', 'ContinuousClock'],
    ['journal', 'RevisionStore'],
    ['relay', 'RelayAuthority'],
  ]) {
    add('trait', rustMembers(`${sources}/${file}.rs`, `pub trait ${name}\\b`, /^    fn (\w+)\b/gm)
      .map(method => `${name}.${method}`));
  }
  for (const [file, declaration, name] of [
    ['lib', 'impl<.*> Mesh<.*>', 'Mesh'],
    ['relay', 'impl<.*> Relay<.*>', 'Relay'],
    ['relay', 'impl Pair', 'Pair'],
    ['journal', 'impl FileRevisionStore', 'FileRevisionStore'],
  ]) {
    add('mesh-operation', rustMembers(`${sources}/${file}.rs`, declaration, /^    pub fn (\w+)\b/gm)
      .map(method => `${name}.${method}`));
  }
  for (const [file, name] of [['lib', 'MeshError'], ['relay', 'RelayError']]) {
    add('error', rustMembers(`${sources}/${file}.rs`, `pub enum ${name}`, /^    ([A-Z]\w*)[,(]/gm)
      .map(variant => `${name}.${variant}`));
  }
  for (const name of ['RelayLimits', 'Quota']) {
    add('limit', rustMembers(`${sources}/relay.rs`, `pub struct ${name}`, /^    pub (\w+):/gm)
      .map(field => `${name}.${field}`));
  }
  // What a peer can be to this receiver. The crate has no enum of these
  // states: the packet gate and the durable revision produce them together.
  add('state', ['Unknown', 'Planned', 'Enforced', 'Revoking', 'Revoked'].map(state => `MeshPeer.${state}`));
}
