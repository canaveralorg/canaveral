const capability = 'src/core/access/capabilities';
const protocol = 'src/core/compute/backends/vm/guest-agent/protocol';
const daemon = 'src/apps/daemon/src';
const access = 'src/core/access/src';
const command = 'cargo test -p canaveral-capability -p canaveral-agent-protocol -p canaveral-agent --locked';

export const rustRuns = [
  {
    job: 'core/capability-agent',
    command,
    targets: ['contracts', 'protocol', 'node_driver', 'crossings', 'admission', 'agent_conformance', 'canaveral_agent', 'canaveral_agent_protocol'],
  },
  // The agent's tests on ARM64 Linux, the architecture of the guests.
  {
    job: 'core/linux-agent',
    command: 'cargo test -p canaveral-agent-protocol -p canaveral-agent --locked',
    targets: ['canaveral_agent_protocol', 'canaveral_agent', 'agent_conformance'],
    platformJob: true,
  },
  {
    job: 'core/capability-windows',
    command,
    targets: ['contracts', 'protocol', 'node_driver', 'crossings', 'admission', 'canaveral_agent'],
  },
];

export function derive(add, rustMembers, read) {
  const variant = /^    ([A-Z][A-Za-z0-9_]*)[ \t]*[({,=]/gm;
  const snakeCase = name => name.replace(/([a-z])([A-Z])/g, '$1_$2').toLowerCase();
  const constants = (path, pattern) => [...read(path).matchAll(pattern)].map(match => match[1]);

  add('capability-operation', constants(`${capability}/src/lib.rs`, /=> "([a-z]+\.[a-z_]+)":/g));
  add('capability-error', rustMembers(`${capability}/src/lib.rs`, 'pub enum Error', variant).map(snakeCase));
  add('capability-contract-version',
    rustMembers(`${capability}/src/lib.rs`, 'pub enum ContractVersion', variant).map(name => name.toLowerCase()),
  );
  add('agent-message', rustMembers(`${protocol}/src/lib.rs`, 'pub enum Message', variant).map(snakeCase));
  add('capability-limit', rustMembers(`${capability}/src/bounds.rs`, 'pub struct Limits', /^    pub (\w+):/gm));
  add('capability-limit', rustMembers(`${capability}/src/bounds.rs`, 'pub struct NetworkLimits', /^    pub (\w+):/gm)
    .map(limit => `network.${limit}`));
  add('node-deadline', rustMembers(`${protocol}/src/driver.rs`, 'pub struct Deadlines', /^    pub (\w+):/gm));
  add('stream-conformance', rustMembers(`${capability}/src/conformance/streams.rs`, 'pub enum Case', variant).map(snakeCase));
  add('agent-protocol-limit', ['codec.rs', 'session.rs']
    .flatMap(file => constants(`${protocol}/src/${file}`, /^pub const ([A-Z_]+):/gm)));
  add('agent-protocol-limit',
    constants('src/core/compute/backends/vm/guest-agent/src/server.rs', /^const (FRAME_QUEUE_\w+|MAX_INPUT_BEFORE_DISPATCH):/gm));

  // The daemon's lease capability routes, its lease claim in the Identity
  // adapter, and Access's host-side capability providers.
  add('limit', [`${daemon}/api/capabilities.rs`, `${daemon}/api/identity.rs`, `${access}/lib.rs`].flatMap(path =>
    constants(path, /^const (MAX_LEASE_CLAIM_ATTEMPTS|MAX_CAPABILITY_\w+_PER_\w+):/gm)));
  add('limit',
    constants(`${access}/lifecycle.rs`, /^const (MAX_LIFECYCLE_\w+|LIFECYCLE_EFFECT_TIMEOUT):/gm));
  const traits = [
    ['lib.rs', 'TargetConnector'],
    ['lib.rs', 'CapabilityHop'],
    ['providers.rs', 'HostCapabilityProvider'],
    ['lifecycle.rs', 'LifecycleDriver'],
    ['lifecycle.rs', 'LifecycleAuthority'],
    ['rfb.rs', 'RfbEndpoint'],
    ['ssh/transport.rs', 'SshEndpoint'],
    ['ssh/transport.rs', 'SshSecretResolver'],
  ];
  add('trait', traits.flatMap(([path, name]) =>
    rustMembers(`${access}/${path}`, `pub trait ${name}\\b`, /^    (?:async )?fn (\w+)\b/gm)
      .map(method => `${name}.${method}`)));
}
