// A fake guest for service-upgrade.test.mjs. Every command the guest helper
// runs, except the allowlisted platform tools, jq and bash builtins, is a
// wrapper that execs this file with its own name. State lives in
// $LAB_GUEST/.world.json and every call is appended to $LAB_GUEST/.calls.
// Nothing here starts a process, unit, containerd, a mesh, a VM or a network
// operation, and nothing here runs another command: units, tasks, mounts and
// DNS answers are JSON records under a temporary directory.
import { createHash } from 'node:crypto';
import {
  appendFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, rmdirSync, statSync, symlinkSync, writeFileSync,
} from 'node:fs';
import { join, resolve } from 'node:path';

const G = process.env.LAB_GUEST;
const worldPath = join(G, '.world.json');
const [name, ...args] = process.argv.slice(2);
const world = JSON.parse(readFileSync(worldPath, 'utf8'));
const save = () => writeFileSync(worldPath, JSON.stringify(world, null, 1));
const out = text => process.stdout.write(text);
const done = (code = 0) => { save(); process.exit(code); };
const root = join(G, 'var/lib/canaveral-upgrade-lab');
const cgroupParent = join(G, 'sys/fs/cgroup/canaveral-upgrade-lab');
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const flag = (list, key) => { const i = list.indexOf(key); return i < 0 ? undefined : list[i + 1]; };
const unitName = short => `canaveral-upgrade-lab-${short}`;
const active = short => world.units[unitName(short)]?.active === true;
// The sh fast path of systemctl is-active and show reads these files.
const unitFile = unit => join(G, '.units', unit);
function markUnit(unit, pid) {
  mkdirSync(join(G, '.units'), { recursive: true });
  if (pid) writeFileSync(unitFile(unit), String(pid));
  else rmSync(unitFile(unit), { force: true });
}

appendFileSync(join(G, '.calls'), JSON.stringify([name, ...(name === 'curl'
  ? args.map((arg, i) => (args[i - 1] === '--config' ? '<config>' : arg)) : args)]) + '\n');

function startProcess(comm, exe) {
  const pid = world.nextPid++;
  const dir = join(G, 'proc', String(pid));
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'stat'), `${pid} (${comm}) S 1 1 1 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 ${pid * 10} 0 0\n`);
  if (exe) symlinkSync(exe, join(dir, 'exe'));
  return pid;
}
const stopProcess = pid => rmSync(join(G, 'proc', String(pid)), { recursive: true, force: true });
const releaseOf = exe => (readFileSync(exe, 'utf8').includes('# release new') ? 'new' : 'old');

function journal(magic) {
  const dir = join(root, 'host/runtime/org');
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, '.replicas'), magic + '{"replicas":[]}');
}

// The change log the watch reads: the service after each commit.
function commit() {
  (world.changes ??= []).push(structuredClone({ generation: world.service.generation, observed: world.service.observed }));
}

function launch(release) {
  const permit = world.nextPermit++;
  const id = (release === 'old' ? 'cnv-' : 'cvl-') + sha(String(permit));
  const pid = startProcess('httpd');
  const replica = `r-${permit}`;
  const address = `10.84.0.${world.tasks.length + world.nextPermit}`;
  writeFileSync(join(G, 'proc', String(pid), 'cgroup'), `0::/canaveral-upgrade-lab/${replica}/${id}\n`);
  mkdirSync(join(G, 'proc', String(pid), 'root/etc'), { recursive: true });
  writeFileSync(join(G, 'proc', String(pid), 'root/etc/resolv.conf'),
    `nameserver 10.84.0.1\nsearch ${release === 'old' ? 'cnv' : 'cvl'}\n`);
  mkdirSync(join(cgroupParent, replica, id), { recursive: true });
  world.tasks.push({ id, pid, address, permit, replica, release });
  world.containers.push(id);
  world.snapshots.push(id);
  mkdirSync(join(root, 'host/queue'), { recursive: true });
  writeFileSync(join(root, 'host/queue', `${permit}-intent.json`), '{}');
  world.service.observed.push({ permitId: permit, replica: 0, generation: 1, sequence: world.sequence++,
    state: 'ready', exits: 0, restarts: 0, stopEvidence: null });
  commit();
}

// The new executor contains every surviving replica before it opens
// containerd; control then records absence and offers a fresh permit.
function fence(task) {
  world.tasks = world.tasks.filter(item => item !== task);
  if (!world.keepOldObjects) {
    world.containers = world.containers.filter(id => id !== task.id);
    world.snapshots = world.snapshots.filter(id => id !== task.id);
    rmSync(join(cgroupParent, task.replica), { recursive: true, force: true });
  }
  stopProcess(task.pid);
  const entry = world.service.observed.find(item => item.permitId === task.permit);
  // world.stopUncommitted replaces the permit without ever committing a stop;
  // world.stopUnpolled commits it and clears it before any poll can see it.
  if (!world.stopUncommitted) {
    Object.assign(entry, world.exitOnFence
      ? { state: 'stopped', stopEvidence: 'exit_confirmed', exits: 1 }
      : { state: 'stopped', stopEvidence: 'absence_confirmed' });
    commit();
  }
  if (world.stopUncommitted || world.stopUnpolled) {
    world.service.observed = world.service.observed.filter(item => item !== entry);
    commit();
  }
}

function systemdRun() {
  const unit = args.find(arg => arg.startsWith('--unit=')).slice('--unit='.length);
  const command = args.slice(args.indexOf('--') + 1);
  const env = Object.fromEntries(args.filter(arg => arg.startsWith('--setenv=')).map(arg => {
    const [key, ...value] = arg.slice('--setenv='.length).split('=');
    return [key, value.join('=')];
  }));
  const props = args.flatMap((arg, i) => (arg === '-p' ? [args[i + 1]] : arg.startsWith('--property=') ? [arg.slice(11)] : []));
  if (world.units[unit]?.active) return done(1);
  const short = unit.replace('canaveral-upgrade-lab-', '');
  const pid = startProcess(short, command[0]);
  world.units[unit] = { active: true, pid, command, env, props };
  markUnit(unit, pid);
  const release = existsSync(command[0]) && command[0].endsWith('canaverald') ? releaseOf(command[0]) : null;
  if (short === 'serve') {
    const state = flag(command, '--state-dir');
    if (!existsSync(join(state, 'identity.json'))) {
      writeFileSync(join(state, 'identity.json'), JSON.stringify({ epoch: 1, installationId: world.installation, nodeId: world.node }));
      writeFileSync(join(state, 'operator-setup.token'), 'SETUP-CREDENTIAL-do-not-print');
    }
    if (command.includes('--host')) {
      writeFileSync(join(state, 'node-enrolment.json'), '{}');
      world.gate = world.gateNeverOpens ? 'closed' : 'open';
    }
  } else if (short === 'mesh') {
    writeFileSync(flag(command, '--socket'), '');
  } else if (short === 'containerd') {
    const config = readFileSync(flag(command, '--config'), 'utf8');
    writeFileSync(/address = "([^"]+)"/.exec(config)[1], '');
  } else if (short === 'executor') {
    journal(release === 'old' ? 'CNVREPL4' : 'CNVREPL5');
    if (world.service) {
      const survivors = world.tasks.slice();
      survivors.forEach(fence);
      if (survivors.length) world.pendingLaunch = { release, after: world.launchDelay ?? 3 };
      else launch(release);
    }
  }
  return done(0);
}

function systemctl() {
  const [verb, ...rest] = args;
  const unit = rest.filter(arg => !arg.startsWith('-')).pop();
  switch (verb) {
    case 'is-active': {
      const on = world.units[unit]?.active === true;
      if (!rest.includes('--quiet')) out(on ? 'active\n' : 'inactive\n');
      return done(on ? 0 : 3);
    }
    case 'show': out(`${world.units[unit]?.active ? world.units[unit].pid : 0}\n`); return done(0);
    case 'stop': {
      const record = world.units[unit];
      if (record?.active) {
        record.active = false;
        markUnit(unit, 0);
        stopProcess(record.pid);
        if (unit === unitName('serve')) world.gate = 'closed';
      }
      return done(0);
    }
    case 'list-units': out(world.knownUnits ?? ''); return done(0);
    case 'list-unit-files': out(world.unitFiles ?? ''); return done(0);
    default: return done(0);
  }
}

function serviceResource() {
  if (world.pendingLaunch && --world.pendingLaunch.after <= 0) {
    const { release } = world.pendingLaunch;
    world.pendingLaunch = null;
    world.service.observed = world.service.observed.filter(entry => entry.state !== 'stopped');
    launch(release);
  }
  const { id, generation, observed } = world.service;
  return { id, version: 4, generation, state: 'running', project: world.project, spec: { name: 'upgrade-web' },
    observed, conditions: [], drift: null, managedBy: null, ingressRoutes: [], replicaOutput: null,
    replicaSteps: [{ replica: 0, remotePlacement: { state: 'placed', nodeId: world.node } }] };
}

// The flags each binary's help lists, as both refs define them. A test can
// remove one with world.helpMissing, keyed "RELEASE BINARY COMMAND".
const DAEMON_HELP = {
  serve: ['--config', '--system', '--bind', '--replication-bind', '--enrolment-bind', '--mesh-advertise', '--node-name',
    '--state-dir', '--runtime-dir', '--control', '--ordinary-renewal', '--host', '--registry-imports'],
  status: ['--local', '--system', '--config', '--state-dir', '--runtime-dir'],
  'mesh-worker': ['--socket', '--bpffs', '--adapter-runtime', '--project-guard', '--inside', '--outside', '--underlay'],
  'host-executor': ['--state-dir', '--queue', '--config'],
};
const CLI_HELP = {
  '': ['--output', '--api', '--session-file', '--profile', '--ca-cert', '--operation-id'],
  setup: ['--credential-file', '--password-file', '--display-name', '--accept'],
  login: ['--password-file'],
  'org create': ['--id', '--first-owner', '--self-owner'],
  'project create': ['--id', '--first-owner'],
  'node update': ['--version', '--name', '--roles-file', '--budgets-file', '--tenancy-file'],
  permanent: ['--organisation', '--project'],
  'permanent service create': ['--spec'],
  'permanent service watch': ['--cursor'],
};
// The daemon has no operator commands; clap refuses them as unknown.
const OPERATOR_COMMANDS = ['setup', 'login', 'logout', 'org', 'project', 'node', 'permanent', 'whoami'];

function globals(list, names) {
  const options = {};
  while (names.includes(list[0])) {
    options[list[0]] = list[1];
    list = list.slice(2);
  }
  return { options, list };
}

// One message per call: the change after the cursor, or a checkpoint when there
// is none or no cursor was given.
function watchMessage(more) {
  const cursor = flag(more, '--cursor');
  if (world.watchRefused || (cursor !== undefined && world.watchFails)) return done(1);
  const changes = world.changes ?? [];
  const at = cursor === undefined ? changes.length : Number(cursor.split('-').pop());
  const next = n => `CURSOR-must-stay-in-the-guest-${n}`;
  if (at >= changes.length) {
    out(JSON.stringify({ version: 1, type: 'checkpoint', cursor: next(at) }) + '\n');
    return done(0);
  }
  const { id } = world.service;
  out(JSON.stringify({ version: 1, type: 'upsert', cursor: next(at + 1),
    subject: { kind: 'service', id, organisationId: flag(more, '--organisation'), projectId: flag(more, '--project') },
    resourceVersion: at + 1, resource: { id, spec: { name: 'upgrade-web' }, ...changes[at] } }) + '\n');
  return done(0);
}

function help(binary, release, table, list) {
  const words = list.slice(0, list.indexOf('--help')).filter(word => !word.startsWith('-'));
  const key = words.join(' ');
  if (!(key in table)) {
    process.stderr.write(`error: unrecognized subcommand '${words[0]}'\n`);
    return done(2);
  }
  const missing = world.helpMissing?.[`${release} ${binary} ${key}`] ?? [];
  out(`Usage: ${binary} ${key}\n\nOptions:\n` + table[key].filter(flag => !missing.includes(flag))
    .map(flag => `      ${flag} <VALUE>\n`).join('') + '  -h, --help  Print help\n');
  return done(0);
}

function canaverald() {
  const [release, ...rest] = args;
  const { list } = globals(rest, ['--output']);
  const [command] = list;
  if (command === '--version') {
    out((release === 'old' ? world.oldVersion ?? 'canaverald 0.10.0-rc.1' : world.newVersion ?? 'canaverald 0.10.0') + '\n');
    return done(0);
  }
  if (list.includes('--help')) return help('canaverald', release, DAEMON_HELP, list);
  if (OPERATOR_COMMANDS.includes(command) || list.includes('--api') || list.includes('--session-file')) {
    world.daemonRefusals = [...(world.daemonRefusals ?? []), list];
    process.stderr.write(`error: unrecognized subcommand '${command}'\n`);
    return done(2);
  }
  if (command === 'status') {
    if (!list.includes('--system') || !existsSync(flag(list, '--config'))) return done(1);
    out(JSON.stringify({ daemonRunning: active('serve'), mesh: { gate: active('serve') ? world.gate : 'closed' } }) + '\n');
    return done(0);
  }
  return done(2);
}

// The operator CLI. It reaches the API only while serve runs.
function canaveral() {
  const [release, ...rest] = args;
  const { options, list } = globals(rest, ['--output', '--api', '--session-file']);
  const [command, ...more] = list;
  if (command === '--version') {
    out((release === 'old' ? world.oldCliVersion ?? 'canaveral 0.10.0-rc.1' : world.newCliVersion ?? 'canaveral 0.10.0') + '\n');
    return done(0);
  }
  if (rest.includes('--help')) return help('canaveral', release, CLI_HELP, rest.filter(arg => arg !== '--output' && arg !== 'json'));
  if (options['--api'] !== 'http://127.0.0.1:18080' || !options['--session-file']) return done(2);
  if (!active('serve')) return done(1);
  switch (command) {
    case 'setup':
      if (!existsSync(flag(more, '--credential-file'))) return done(1);
      out(JSON.stringify({ id: world.account }) + '\n');
      return done(0);
    case 'login':
      writeFileSync(options['--session-file'], JSON.stringify({ token: world.token, accountId: more[0] }), { mode: 0o600 });
      out(JSON.stringify({ token: world.token }) + '\n');
      return done(0);
    case 'org': world.org = flag(more, '--id'); out('{}\n'); return done(0);
    case 'project': world.project = flag(more, '--id'); out('{}\n'); return done(0);
    case 'node':
      if (more[0] === 'show') { out(JSON.stringify({ id: more[1], version: 7 }) + '\n'); return done(0); }
      world.nodeUpdate = { node: more[1], version: flag(more, '--version'),
        roles: JSON.parse(readFileSync(flag(more, '--roles-file'), 'utf8')),
        tenancy: JSON.parse(readFileSync(flag(more, '--tenancy-file'), 'utf8')) };
      out('{}\n');
      return done(0);
    case 'permanent': {
      const verb = more[more.indexOf('service') + 1];
      if (verb === 'create') {
        world.service = { id: more[more.indexOf('service') + 2], generation: 1, observed: [],
          spec: JSON.parse(readFileSync(flag(more, '--spec'), 'utf8')) };
        if (active('executor')) launch(releaseOf(world.units[unitName('executor')].command[0]));
        out('{}\n');
        return done(0);
      }
      if (!world.service) return done(1);
      if (verb === 'watch') return watchMessage(more);
      out(JSON.stringify(serviceResource()) + '\n');
      return done(0);
    }
    default: return done(2);
  }
}

function ctr() {
  let list = args;
  const options = {};
  while (['--address', '--namespace', '--timeout'].includes(list[0])) {
    options[list[0]] = list[1];
    list = list.slice(2);
  }
  if (list[0] === 'version') return done(active('containerd') ? 0 : 1);
  // A read the guest could not complete: a timeout or a refused connection.
  if (world.ctrFails > 0) {
    world.ctrFails -= 1;
    process.stderr.write('ctr: failed to dial "containerd.sock": context deadline exceeded\n');
    return done(1);
  }
  if (!active('containerd') || options['--namespace'] !== `org-${(world.org ?? '').replaceAll('-', '')}`) return done(1);
  const key = list.join(' ');
  if (key === 'tasks list') out('TASK PID STATUS\n' + world.tasks.map(task => `${task.id}    ${task.pid}    RUNNING\n`).join(''));
  else if (key === 'containers list -q') out(world.containers.map(id => id + '\n').join(''));
  else if (key === 'snapshots ls') out('KEY PARENT KIND\n' + world.snapshots.map(id => `${id} sha256:00 Active\n`).join(''));
  else return done(2);
  return done(0);
}

function nsenter() {
  const pid = Number(flag(args, '--target'));
  const task = world.tasks.find(item => item.pid === pid);
  const command = args.slice(args.indexOf('--') + 1);
  if (!task) return done(1);
  if (command[0] === 'ip') { out(`2: eth0    inet ${task.address}/28 brd 10.84.0.15 scope global eth0\n`); return done(0); }
  if (command[0] === 'busybox' && command[1] === 'nslookup') {
    const options = command.slice(2).filter(arg => arg.startsWith('-'));
    if (options.some(option => option !== '-type=a' || world.nslookupTypes === false)) return done(1);
    const [queried, server] = command.slice(2).filter(arg => !arg.startsWith('-'));
    const zone = queried.split('.').pop();
    out(`Server:\t\t${server}\nAddress:\t${server}:53\n\n`);
    if ((world.dnsDown ?? []).includes(zone)) { out(';; connection timed out; no servers could be reached\n'); return done(1); }
    const answers = queried === `svc-${world.service.id}.${zone}` && (zone === 'cnv' || task.release === 'new');
    if (!answers) { out(`** server can't find ${queried}: NXDOMAIN\n`); return done(1); }
    out(`Name:\t${queried}\nAddress: ${task.address}\n\n`);
    return done(0);
  }
  if (command[0] === 'busybox' && command[1] === 'wget') return done(world.httpFails ? 1 : 0);
  return done(2);
}

function ip() {
  const key = args.join(' ');
  const extraAddresses = world.extraAddresses ?? '';
  if (key === '-4 -o addr show dev eth0 scope global') out('2: eth0    inet 192.168.104.10/24 metric 100 brd 192.168.104.255 scope global dynamic eth0\n');
  else if (key === '-4 -o addr show') out('1: lo    inet 127.0.0.1/8 scope host lo\n2: eth0    inet 192.168.104.10/24 scope global eth0\n' + extraAddresses);
  else if (key === '-4 route show default') out('default via 192.168.104.2 dev eth0 proto dhcp src 192.168.104.10 metric 100\n');
  else if (key === '-4 route show table all') out('default via 192.168.104.2 dev eth0 proto dhcp\n' + (world.extraRoutes ?? ''));
  else if (args[0] === 'link' && args[1] === 'show') return done((world.links ?? []).includes(args[3]) ? 0 : 1);
  else if (key === '-o link show') out('1: lo: <LOOPBACK,UP> mtu 65536\n2: eth0: <UP> mtu 1500\n' + (world.links ?? []).map((link, i) => `${i + 3}: ${link}: <UP> mtu 1500\n`).join(''));
  else if (key === 'netns list') out((world.netns ?? []).map(entry => entry + '\n').join(''));
  else return done(2);
  return done(0);
}

function sha256sum() {
  if (args.includes('--check')) {
    const file = args[args.length - 1];
    const ok = readFileSync(file, 'utf8').trim().split('\n').every(line => {
      const [digest, path] = line.split(/\s+/);
      return existsSync(path) && sha(readFileSync(path)) === digest;
    });
    return done(ok ? 0 : 1);
  }
  const file = args.filter(arg => arg !== '--')[0];
  if (!existsSync(file)) { process.stderr.write(`sha256sum: ${file}: No such file\n`); return done(1); }
  out(`${sha(readFileSync(file))}  ${file}\n`);
  return done(0);
}

const handlers = {
  uname: () => { out((args[0] === '-s' ? world.kernel ?? 'Linux' : world.machine ?? 'aarch64') + '\n'); return done(0); },
  'systemd-detect-virt': () => { const virt = world.virt ?? 'kvm'; out(virt + '\n'); return done(virt === 'none' ? 1 : 0); },
  stat: () => {
    const path = args[args.length - 1];
    if (world.stat?.[path]) { out(world.stat[path] + '\n'); return done(0); }
    out(`0 ${(statSync(path).mode & 0o777).toString(8)}\n`);
    return done(0);
  },
  'systemd-run': systemdRun,
  systemctl,
  canaverald,
  canaveral,
  ctr,
  nsenter,
  ip,
  sha256sum,
  // world.processes names executables; pgrep -x sees Linux's 15-character comm.
  pgrep: () => done((world.processes ?? []).some(process => process.slice(0, 15) === args[args.length - 1]) ? 0 : 1),
  ss: () => { out(world.listeners ?? ''); return done(0); },
  nft: () => { out(world.nft ?? ''); return done(0); },
  busybox: () => {
    if (args[0] === 'nslookup' && args[1] === '--help') {
      process.stderr.write(world.nslookupTypes === false ? 'Usage: nslookup HOST [DNS_SERVER]\n'
        : 'Usage: nslookup [-type=QUERY_TYPE] [-debug] HOST [DNS_SERVER]\n');
      return done(1);
    }
    if (args[0] !== '--list') return done(1);
    out((world.busyboxApplets ?? ['httpd', 'nslookup', 'wget']).join('\n') + '\n');
    return done(0);
  },
  flock: () => done(0),
  mount: () => { world.mounts.push(resolve(args[args.length - 1])); return done(0); },
  umount: () => {
    const target = resolve(args[args.length - 1]);
    if ((world.stuckMounts ?? []).includes(target)) return done(32);
    world.mounts = world.mounts.filter(item => item !== target);
    return done(0);
  },
  mountpoint: () => done(world.mounts.includes(resolve(args[args.length - 1])) ? 0 : 1),
  findmnt: () => { out(world.mounts.map(item => item + '\n').join('')); return done(0); },
  sysctl: () => {
    if (args[0] === '-n') {
      if (!(args[1] in world.sysctl)) return done(1);
      out(world.sysctl[args[1]] + '\n');
      return done(0);
    }
    for (const setting of args.filter(arg => arg.includes('='))) {
      const [key, value] = setting.split('=');
      world.sysctl[key] = value;
    }
    return done(0);
  },
  curl: () => { out(args.includes('PUT') ? '{}\n' : '{"imageSources":["upload"],"maximumTtlSeconds":3600}\n'); return done(0); },
  truncate: () => { writeFileSync(args[args.length - 1], ''); return done(0); },
  'mkfs.ext4': () => done(0),
  conntrack: () => done(0),
  sleep: () => done(0),
  'fake-uuid': () => {
    world.uuid += 1;
    out(`00000000-0000-4000-8000-${String(world.uuid).padStart(12, '0')}\n`);
    return done(0);
  },
  // cgroupfs removes a directory together with its interface files.
  rmdir: () => {
    const path = resolve(args[args.length - 1]);
    if (!path.startsWith(G + '/')) return done(1);
    try {
      if (path.startsWith(join(G, 'sys/fs/cgroup'))) {
        if (readdirSync(path, { withFileTypes: true }).some(entry => entry.isDirectory())) return done(1);
        const events = join(path, 'cgroup.events');
        if (existsSync(events) && readFileSync(events, 'utf8').includes('populated 1')) return done(1);
        rmSync(path, { recursive: true });
      } else {
        rmdirSync(path);
      }
    } catch {
      return done(1);
    }
    return done(0);
  },
};

if (!handlers[name]) {
  process.stderr.write(`fake: no handler for ${name}\n`);
  done(127);
}
handlers[name]();
