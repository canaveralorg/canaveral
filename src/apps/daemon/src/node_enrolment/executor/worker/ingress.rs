use super::*;
use canaverald::ingress::{
    bind_public, same_backend, BoundAddress, BoundPort, Connector, GateWindow, Horizon, Platform,
    PreparedPorts, MAX_SNAPSHOT_AGE,
};
use rustix::thread::{move_into_link_name_space, LinkNameSpaceType};
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::net::{SocketAddr, SocketAddrV4, TcpStream};
use std::os::fd::AsFd;
use tokio::sync::{mpsc, oneshot};

pub(super) struct Task {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<Option<()>>>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn start(host: &Host) -> Result<Option<Task>, Failure> {
    if !host.settings.ingress {
        return Ok(None);
    }
    let settings = host
        .settings
        .routed_network
        .as_ref()
        .ok_or_else(|| local("ingress_requires_routed_network"))?;
    let runtime_dir = settings.mesh_runtime.clone();
    let host = host.clone();
    let subject = host.queue.subject;
    let (stop, closed) = oneshot::channel();
    let thread = threads::spawn("host-ingress", move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::error!(kind = ?error.kind(), "ingress runtime unavailable");
                return;
            }
        };
        runtime.block_on(async {
            tokio::select! {
                _ = closed => {},
                _ = async {
                    let platform = retry_start(|| LinuxPlatform::open(Arc::new(host.clone()))).await;
                    crate::node_enrolment::ingress::drive(
                    &host.queue.root,
                    subject,
                    Some(Arc::new(platform)),
                    |controller| std::future::ready(mesh::runtime_grant(&runtime_dir, &host.state_dir, subject, controller)),
                    |request| async {
                        let state = host.member()?;
                        let (identity, key) = state.local_identity()?;
                        if identity != subject {
                            return Err(local("host_executor_enrolment_changed"));
                        }
                        member::contact_ingress(&state, &key, request).await
                    },
                ).await
                } => {},
            }
        });
    })
    .map_err(engine_unavailable)?;
    Ok(Some(Task {
        stop: Some(stop),
        thread: Some(thread),
    }))
}

async fn retry_start<T>(mut open: impl FnMut() -> Result<T, Failure>) -> T {
    loop {
        match open() {
            Ok(platform) => return platform,
            Err(error) => tracing::warn!(
                condition = "ingress_platform_start_failed", %error, "ingress startup will retry"
            ),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[derive(Default)]
pub(super) struct Supervisor {
    task: Option<Task>,
    retry_at: Option<std::time::Instant>,
}

impl Supervisor {
    pub(super) fn poll(&mut self, host: &Host) {
        let now = std::time::Instant::now();
        if !host.settings.ingress
            || self.task.as_ref().is_some_and(|task| {
                task.thread
                    .as_ref()
                    .is_some_and(|thread| !thread.is_finished())
            })
            || self.retry_at.is_some_and(|retry| retry > now)
        {
            return;
        }
        self.task.take();
        self.retry_at = Some(now + Duration::from_secs(2));
        match start(host) {
            Ok(task) => self.task = task,
            Err(error) => tracing::warn!(
                condition = "ingress_platform_start_failed", %error, "ingress startup will retry"
            ),
        }
    }
}

type Key = (Object, Version);

fn key(retirement: IngressRetirement) -> Key {
    (retirement.route, retirement.generation)
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    retirement: IngressRetirement,
    assignment: network::AssignmentId,
    network: network::Network,
    subnet: network::Subnet,
    source: Ipv4Addr,
}

impl Row {
    fn from(publication: &IngressPublication) -> io::Result<Self> {
        Self::new(
            IngressRetirement {
                route: publication.route,
                generation: publication.generation,
            },
            publication.assignment_id,
            publication.source,
            publication.source_slice_generation,
        )
    }

    fn new(
        retirement: IngressRetirement,
        assignment: Uuid,
        source: Ipv4Addr,
        generation: Version,
    ) -> io::Result<Self> {
        let project = retirement.route.collection.project().ok_or_else(invalid)?;
        let subnet = network::Subnet {
            base: (u32::from(source) & !63).into(),
            prefix: 26,
        };
        if !subnet.routed() || !subnet.usable(source) {
            return Err(invalid());
        }
        Ok(Self {
            retirement,
            assignment: assignment.try_into().map_err(network_error)?,
            network: network::Network {
                project: project.project_id.try_into().map_err(network_error)?,
                generation: NonZeroU64::new(generation).ok_or_else(invalid)?,
            },
            subnet,
            source,
        })
    }
}

fn next_obsolete(rows: impl Iterator<Item = Row>, after: Option<Key>) -> Option<Row> {
    rows.min_by_key(|row| {
        let candidate = key(row.retirement);
        (after.is_some_and(|after| candidate <= after), candidate)
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    recipient: SubjectId,
    rows: Vec<Row>,
}

struct Live {
    namespace: Arc<network::NetNamespace>,
    activated: bool,
    /// What the kernel gate admits, as last installed or narrowed. `None`
    /// once a change may have committed something else.
    gate: Option<InstalledGate>,
    /// A change may have committed and no read back has shown the gate
    /// closed since. Nothing is installed until one does.
    closing: bool,
}

/// A failed gate change and what it left in the kernel, as
/// `ProjectNetworks::gate_ingress` reports it.
type GateError = (io::Error, Option<network::Confirmation>);

struct InstalledGate {
    backends: Vec<InstalledBackend>,
    flow_until: u64,
}

#[derive(Clone, Copy)]
struct InstalledBackend {
    backend: IngressBackend,
    /// The attachment a local backend was verified on.
    attachment: Option<network::AttachmentHandle>,
    /// Boot deadline requested for the admission set. The reactor's
    /// wall-clamped deadline can precede this by almost a second.
    timer_until: u64,
    accept_until: u64,
}

/// A backend that is eligible now, with a local backend's observation.
type Current = (IngressBackend, Option<Observation>);

impl InstalledBackend {
    fn matches<'a>(&self, current: &'a [Current]) -> Option<&'a Current> {
        current.iter().find(|(backend, observed)| {
            same_backend(&self.backend, backend)
                && self.attachment == observed.map(|observed| observed.handle)
        })
    }
}

struct State {
    path: PathBuf,
    journal: Journal,
    live: BTreeMap<Key, Live>,
    next: usize,
    cleanup_after: Option<Key>,
}

impl State {
    fn remember(&mut self, row: Row) -> io::Result<()> {
        if let Some(previous) = self
            .journal
            .rows
            .iter()
            .find(|row_| row_.retirement == row.retirement)
        {
            return if *previous == row {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        if self.journal.rows.len() >= usize::from(MAX_INGRESS_LISTENERS_PER_NODE) {
            return Err(invalid());
        }
        self.journal.rows.push(row);
        if save(&self.path, &self.journal, true).is_err() {
            self.journal.rows.pop();
            return Err(invalid());
        }
        Ok(())
    }

    fn remove(&mut self, row: Row) -> io::Result<()> {
        let index = self
            .journal
            .rows
            .iter()
            .position(|old| *old == row)
            .ok_or_else(invalid)?;
        self.journal.rows.remove(index);
        if save(&self.path, &self.journal, true).is_err() {
            self.journal.rows.insert(index, row);
            return Err(invalid());
        }
        Ok(())
    }
}

/// This host's passing observation of one replica, and when it stops holding.
#[derive(Clone, Copy)]
struct Observation {
    handle: network::AttachmentHandle,
    until: Instant,
}

type LocalBackends = BTreeMap<(network::Network, Version), Observation>;

/// A replica this host runs, as its execution loop last published it.
#[derive(Clone, Copy)]
struct LocalReplica {
    network: network::Network,
    permit: Version,
    handle: network::AttachmentHandle,
    consumer_refused: bool,
    /// Until when the last passing observation of its task and probes holds.
    local_until: Option<Instant>,
}

/// The replicas whose own observation still passes at `observed_at`, by exact
/// network generation and permit. This is this host's half of a local
/// backend's readiness. Control's projection is the other, and the network
/// layer separately checks the attachment behind the handle.
fn observed_backends(
    replicas: impl Iterator<Item = LocalReplica>,
    observed_at: Instant,
) -> LocalBackends {
    replicas
        .filter(|replica| !replica.consumer_refused)
        .filter_map(|replica| {
            let until = replica.local_until.filter(|until| observed_at < *until)?;
            let handle = replica.handle;
            Some((
                (replica.network, replica.permit),
                Observation { handle, until },
            ))
        })
        .collect()
}

trait IngressHost: Send + Sync {
    fn queue(&self) -> &Queue;
    fn networks(&self) -> io::Result<std::sync::MutexGuard<'_, Networks>>;
    fn installed_prefixes(&self) -> &routed::Installed;

    fn remote_prefixes(&self) -> routed::Prefixes {
        // Discovery and ingress use the same fail-closed freshness signal.
        self.installed_prefixes()
            .read(std::time::Instant::now(), |installed| {
                installed.cloned().unwrap_or_default()
            })
    }
    fn local_backends(&self, observed_at: Instant) -> io::Result<LocalBackends>;
    fn activate_ingress(&self, row: Row) -> io::Result<()>;
}

impl IngressHost for Host {
    fn queue(&self) -> &Queue {
        &self.queue
    }

    fn networks(&self) -> io::Result<std::sync::MutexGuard<'_, Networks>> {
        Host::networks(self).map_err(|_| unavailable())
    }

    fn installed_prefixes(&self) -> &routed::Installed {
        &self.mesh_prefixes
    }

    fn local_backends(&self, observed_at: Instant) -> io::Result<LocalBackends> {
        let publications = self.publications().map_err(|_| unavailable())?;
        let replicas = publications.values().map(|entry| LocalReplica {
            network: entry.network,
            permit: entry.work.permit.id,
            handle: entry.handle,
            consumer_refused: entry.consumer_refused,
            local_until: entry.local_until,
        });
        Ok(observed_backends(replicas, observed_at))
    }

    fn activate_ingress(&self, row: Row) -> io::Result<()> {
        let settings = self.settings.routed_network.as_ref().ok_or_else(invalid)?;
        let (boot, identity) = self
            .networks()
            .map_err(|_| unavailable())?
            .controller
            .routed_boundary(row.subnet)
            .map_err(network_error)?;
        save(
            &settings.project_guard,
            &mesh::ProjectGuard {
                boot,
                device: identity.device,
                inode: identity.inode,
            },
            true,
        )
        .map_err(|_| unavailable())?;
        let project = row
            .retirement
            .route
            .collection
            .project()
            .ok_or_else(invalid)?;
        let generation = row.network.generation.get();
        let (networks, _) = self
            .network_sync(
                Some(placement::NetworkChange::Activate {
                    project,
                    generation,
                    range_base: self.settings.range.base,
                    range_prefix: self.settings.range.prefix,
                }),
                None,
            )
            .map_err(|_| unavailable())?;
        if !networks.iter().any(|entry| {
            entry.project == project
                && entry.slice.routed
                && entry.slice.generation == generation
                && entry.slice.base == row.subnet.base
                && entry.slice.node == self.queue.subject.actor()
        }) {
            return Err(unavailable());
        }
        Ok(())
    }
}

/// The observation behind a local backend, only while the network layer also
/// finds its exact live attachment.
fn attached(
    network: &mut Networks,
    row: Row,
    backend: IngressBackend,
    observed: &LocalBackends,
) -> Option<Observation> {
    let observation = *observed.get(&(row.network, backend.permit))?;
    let Networks { controller, floors } = network;
    matches!(
        controller.ingress_local_attachment(
            row.network,
            observation.handle,
            backend.address,
            floors,
        ),
        Ok(true)
    )
    .then_some(observation)
}

#[derive(Clone)]
struct LinuxPlatform {
    host: Arc<dyn IngressHost>,
    state: Arc<Mutex<State>>,
    dialer: Arc<Dialer>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn unavailable() -> io::Error {
    io::ErrorKind::NotConnected.into()
}

fn network_error(_: network::Error) -> io::Error {
    unavailable()
}

impl LinuxPlatform {
    fn open(host: Arc<dyn IngressHost>) -> Result<Self, Failure> {
        let path = host.queue().root.join("ingress-attachments.json");
        let recipient = host.queue().subject;
        let mut journal = load::<Journal>(&path)?.unwrap_or(Journal {
            recipient,
            rows: Vec::new(),
        });
        if journal.recipient.installation_id != recipient.installation_id
            || journal.recipient.node_id != recipient.node_id
            || journal.recipient.incarnation > recipient.incarnation
            || journal.rows.len() > usize::from(MAX_INGRESS_LISTENERS_PER_NODE)
        {
            return Err(local("invalid ingress attachment journal"));
        }
        // Open the file before any namespace or attachment can exist.
        if !path.exists() {
            save(&path, &journal, false)?;
        } else if journal.recipient != recipient {
            journal.recipient = recipient;
            save(&path, &journal, true)?;
        }
        Ok(Self {
            host,
            dialer: Arc::new(Dialer::open().map_err(engine_unavailable)?),
            state: Arc::new(Mutex::new(State {
                path,
                journal,
                live: BTreeMap::new(),
                next: 0,
                cleanup_after: None,
            })),
        })
    }

    fn prepare_blocking(
        &self,
        projection: &IngressProjection,
        horizon: Horizon,
        already_bound: &[BoundAddress],
    ) -> io::Result<PreparedPorts> {
        if projection.node != self.host.queue().subject.actor() {
            return Err(invalid());
        }
        let (attachment_deadline, gate_deadline) =
            deadlines(projection, horizon).ok_or_else(invalid)?;
        let mut state = self.state.lock().map_err(|_| unavailable())?;
        let obsolete = state
            .journal
            .rows
            .iter()
            .filter(|row| {
                !projection
                    .preparations
                    .iter()
                    .any(|preparation| preparation.listener == row.retirement)
                    && !projection.publications.iter().any(|publication| {
                        publication.route == row.retirement.route
                            && publication.generation == row.retirement.generation
                    })
            })
            .copied();
        if let Some(row) = next_obsolete(obsolete, state.cleanup_after) {
            state.cleanup_after = Some(key(row.retirement));
            // The reactor has already restricted its listeners to this projection.
            // Clean one old row per refresh without waiting on other projects.
            let _ = self.remove_attachment(&mut state, row);
        }
        if let Some(preparation) = projection.preparations.first() {
            let row = Row::new(
                preparation.listener,
                preparation.assignment_id,
                preparation.source,
                preparation.source_slice_generation,
            )?;
            if let Err(error) = self.prepare_attachment(&mut state, row, attachment_deadline) {
                tracing::debug!(kind = ?error.kind(), "ingress source slice preparation deferred");
            }
        }
        let count = projection.publications.len();
        let mut ports = Vec::new();
        let mut gates = BTreeMap::new();
        let mut address_in_use = BTreeSet::new();
        let mut targets = BTreeMap::new();
        let remote = self.host.remote_prefixes();
        // Batch a bounded number of namespace transactions per snapshot. A
        // visit is independent of whether the rest of the batch admits flows.
        let batch = usize::from(projection.limits.node_listeners);
        let mut visited = 0;
        for offset in 0..count {
            let index = (state.next + offset) % count;
            let publication = &projection.publications[index];
            let may_update = offset == visited
                && visited < batch
                && self.host.queue().sample().is_some_and(|(boot, now)| {
                    boot == horizon.boot && now.0 / 1_000_000 + 1_000 < gate_deadline.millis.get()
                });
            if may_update {
                visited += 1;
            }
            let row = Row::from(publication)?;
            let observed = self.observe(horizon.boot);
            let eligible: Vec<_> = publication
                .backends
                .iter()
                .copied()
                .filter(|backend| {
                    let subnet = network::Subnet {
                        base: backend.slice_base,
                        prefix: 26,
                    };
                    backend.port != 0
                        && subnet.routed()
                        && subnet.usable(backend.address)
                        && row.subnet.routed_project_contains(backend.address)
                        && if backend.node == projection.node {
                            subnet == row.subnet
                                && backend.slice_generation == row.network.generation.get()
                                && observed.contains_key(&(row.network, backend.permit))
                        } else {
                            canaveral_mesh::ProjectPrefix::try_from(backend.slice_base)
                                .is_ok_and(|prefix| remote.contains(&(backend.node, prefix)))
                        }
                })
                .collect();
            let row_key = key(row.retirement);
            let connections = publication.project_connections;
            // A gate whose contents became unknown has no cached tuples and
            // no dial targets. Try to confirm it closed on every pass, and
            // install nothing in it until that succeeds.
            if let Some(live) = state.live.get_mut(&row_key).filter(|live| live.closing) {
                let namespace = live.namespace.clone();
                match self.host.networks().and_then(|mut network| {
                    network
                        .controller
                        .close_ingress(&namespace)
                        .map_err(network_error)
                }) {
                    Ok(()) => live.closing = false,
                    Err(error) => {
                        tracing::debug!(kind = ?error.kind(), "ingress packet gate closure unconfirmed")
                    }
                }
            }
            let closing = state.live.get(&row_key).is_some_and(|live| live.closing);
            if may_update && !closing && connections != 0 && !eligible.is_empty() {
                // All backend tuples for this namespace are replaced together.
                if let Err(error) = self.refresh_gate(
                    &mut state,
                    row,
                    &eligible,
                    projection.clock,
                    horizon,
                    attachment_deadline,
                    gate_deadline,
                ) {
                    tracing::debug!(kind = ?error.kind(), "ingress packet gate update deferred");
                }
            }
            // A skipped or failed update leaves older tuples. Check the
            // evidence again and close whatever it no longer covers.
            let mut current = if connections == 0 {
                Vec::new()
            } else {
                self.current(row, &eligible, horizon.boot)
            };
            let sample = self
                .host
                .queue()
                .sample()
                .filter(|(boot, _)| *boot == horizon.boot);
            current.retain(|(_, observed)| {
                sample.is_some_and(|(_, now)| observed.is_none_or(|observed| now < observed.until))
            });
            self.withdraw_obsolete(&mut state, row, &current, horizon.boot);
            let Some((_, now)) = sample else {
                continue;
            };
            let Some(live) = state.live.get(&row_key) else {
                continue;
            };
            let Some(installed) = live.gate.as_ref() else {
                continue;
            };
            if now.0 >= installed.flow_until {
                continue;
            }
            let mut admitting = false;
            for entry in &installed.backends {
                let Some((backend, observed)) = entry.matches(&current).copied() else {
                    continue;
                };
                let accept_until = observed.map_or(entry.accept_until, |observed| {
                    entry.accept_until.min(observed.until.0)
                });
                gates.insert(
                    (publication.route, backend.permit),
                    GateWindow {
                        accept_until,
                        flow_until: installed.flow_until,
                    },
                );
                if now.0 < accept_until {
                    admitting = true;
                    targets.insert(
                        (row_key, backend.permit),
                        Target {
                            backend,
                            source: row.source,
                            peer: SocketAddrV4::new(backend.address, backend.port),
                            namespace: live.namespace.clone(),
                        },
                    );
                }
            }
            if !admitting {
                continue;
            }
            for address in &publication.addresses {
                let address = SocketAddr::new(*address, publication.port);
                if already_bound
                    .iter()
                    .any(|bound| bound.listener == row.retirement && bound.address == address)
                {
                    continue;
                }
                match bind_public(address) {
                    Ok(listener) => ports.push(BoundPort {
                        route: publication.route,
                        generation: publication.generation,
                        listener,
                    }),
                    Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                        address_in_use.insert(row_key);
                    }
                    Err(error) => {
                        tracing::debug!(kind = ?error.kind(), "ingress listener bind refused")
                    }
                }
            }
        }
        if count > 0 {
            state.next = (state.next + visited.max(1)) % count;
        }
        *self.dialer.targets.lock().map_err(|_| unavailable())? = targets;
        Ok(PreparedPorts {
            ports,
            gates,
            address_in_use,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn refresh_gate(
        &self,
        state: &mut State,
        row: Row,
        eligible: &[IngressBackend],
        clock: Timestamp,
        horizon: Horizon,
        attachment: network::Deadline,
        admission: network::Deadline,
    ) -> io::Result<()> {
        self.prepare_attachment(state, row, attachment)?;
        let row_key = key(row.retirement);
        let live = state
            .live
            .get_mut(&row_key)
            .filter(|live| !live.closing)
            .ok_or_else(invalid)?;
        let through = eligible
            .iter()
            .map(|backend| {
                let lifetime = backend.valid_until.saturating_sub(clock);
                (horizon.sent_nanos / 1_000_000).saturating_add(lifetime.saturating_mul(1_000))
            })
            .min()
            .unwrap_or_default()
            .min(attachment.millis.get());
        let through = NonZeroU64::new(through).ok_or_else(invalid)?;
        let deadline = network::Deadline {
            millis: through,
            ..attachment
        };
        let fresh = network::Deadline {
            millis: admission.millis.min(through),
            ..admission
        };
        let started = std::time::Instant::now();
        let installed = self.gate(row, live, eligible, fresh, deadline);
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            installed = installed.is_ok(),
            "ingress packet gate installation finished"
        );
        match installed {
            Ok(installed) => {
                live.gate = Some(installed);
                Ok(())
            }
            // Nothing changed, so the cached gate still says what the kernel
            // admits. Stale tuples in it are withdrawn after this.
            Err((error, None)) => Err(error),
            Err((error, outcome)) => {
                // The change may have committed. Forget every cached tuple,
                // remote ones included, and stop dialling through this
                // namespace. Unless a read back showed the gate closed, keep
                // closing it before anything is installed again.
                live.gate = None;
                live.closing = outcome != Some(network::Confirmation::Absent);
                self.dialer
                    .targets
                    .lock()
                    .map_err(|_| unavailable())?
                    .retain(|(candidate, _), _| *candidate != row_key);
                Err(error)
            }
        }
    }

    fn prepare_attachment(
        &self,
        state: &mut State,
        row: Row,
        deadline: network::Deadline,
    ) -> io::Result<()> {
        let started = std::time::Instant::now();
        state.remember(row)?;
        let row_key = key(row.retirement);
        if state.live.get(&row_key).is_some_and(|live| live.closing) {
            return Err(unavailable());
        }
        {
            let mut network = self.host.networks()?;
            let Networks { controller, floors } = &mut *network;
            let endpoint = controller
                .ingress_endpoint(row.network, row.assignment, floors)
                .map_err(network_error)?;
            let live = state.live.contains_key(&row_key);
            let now = controller.clock().map_err(network_error)?;
            let reuse = live
                && endpoint.as_ref().is_some_and(|endpoint| {
                    endpoint.address == row.source
                        && endpoint.state == network::EndpointState::Attached
                        && endpoint.spec.deadline.is_some_and(|previous| {
                            previous.clock == deadline.clock
                                && previous.clock == now.clock
                                && previous.millis > now.millis
                        })
                });
            if reuse {
                let endpoint = endpoint.expect("ingress endpoint checked");
                let previous = endpoint.spec.deadline.expect("ingress deadline checked");
                if deadline.millis > previous.millis
                    && controller
                        .renew_deadline(endpoint.handle, previous, deadline, floors)
                        .map_err(network_error)?
                        != network::Outcome::Updated
                {
                    return Err(unavailable());
                }
            } else {
                if live || endpoint.is_some() {
                    self.discard_gate(state, row_key)?;
                    Self::detach(state, row, controller, floors)?;
                }
                controller
                    .ensure_ingress(row.network, row.subnet, floors)
                    .map_err(network_error)?;
                let namespace = Arc::new(network::NetNamespace::ingress().map_err(network_error)?);
                let attachment = Uuid::new_v4();
                let service = "canaveral-ingress"
                    .to_owned()
                    .try_into()
                    .map_err(network_error)?;
                let replica = format!("ingress-{}", attachment.simple())
                    .try_into()
                    .map_err(network_error)?;
                let spec = network::AttachmentSpec {
                    network: row.network,
                    attachment: attachment.try_into().map_err(network_error)?,
                    assignment: row.assignment,
                    service,
                    replica,
                    egress: network::Egress::None,
                    deadline: Some(deadline),
                };
                controller
                    .attach_ingress(spec, row.source, &namespace, floors)
                    .map_err(network_error)?;
                state.live.insert(
                    row_key,
                    Live {
                        namespace,
                        activated: false,
                        gate: None,
                        closing: false,
                    },
                );
            }
        }
        let live = state.live.get_mut(&row_key).ok_or_else(unavailable)?;
        if !live.activated {
            self.host.activate_ingress(row)?;
            live.activated = true;
        }
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            "ingress attachment preparation finished"
        );
        Ok(())
    }

    /// This host's observations on the lease's boot clock. No observation
    /// counts if they cannot be read or the clock is another boot's.
    fn observe(&self, boot: Uuid) -> LocalBackends {
        self.host
            .queue()
            .sample()
            .filter(|(current, _)| *current == boot)
            .and_then(|(_, now)| self.host.local_backends(now).ok())
            .unwrap_or_default()
    }

    /// The candidates that hold now. A local one needs a passing observation
    /// and the exact live attachment behind it.
    fn current(&self, row: Row, candidates: &[IngressBackend], boot: Uuid) -> Vec<Current> {
        let observed = self.observe(boot);
        let mut current = Vec::new();
        for &backend in candidates {
            if backend.node != self.host.queue().subject.actor() {
                current.push((backend, None));
                continue;
            }
            let Ok(mut network) = self.host.networks() else {
                continue;
            };
            if let Some(observation) = attached(&mut network, row, backend, &observed) {
                current.push((backend, Some(observation)));
            }
        }
        current
    }

    /// Delete the kernel tuples of cached backends that no longer hold, and
    /// end new admission to a local backend at its observation's cutoff once
    /// that comes before the installed one. Its established flows keep their
    /// cutoff. This runs on every pass, whether or not a gate update runs,
    /// and renews nothing. If the change fails, the whole attachment goes.
    fn withdraw_obsolete(&self, state: &mut State, row: Row, current: &[Current], boot: Uuid) {
        let Some(live) = state.live.get_mut(&key(row.retirement)) else {
            return;
        };
        let Some(gate) = live.gate.as_mut() else {
            return;
        };
        let address =
            |entry: &InstalledBackend| SocketAddrV4::new(entry.backend.address, entry.backend.port);
        let mut kept = Vec::new();
        let mut obsolete = Vec::new();
        // Per destination: the admission installed, and the latest one its
        // current evidence still supports.
        let mut admission = BTreeMap::<SocketAddrV4, (u64, u64)>::new();
        for entry in gate.backends.drain(..) {
            let Some((_, observed)) = entry.matches(current) else {
                obsolete.push(entry);
                continue;
            };
            let supported = observed.map_or(entry.timer_until, |observed| {
                entry.timer_until.min(observed.until.0)
            });
            let (installed, held) = admission.entry(address(&entry)).or_default();
            *installed = (*installed).max(entry.timer_until);
            *held = (*held).max(supported);
            kept.push(entry);
        }
        let stale: BTreeSet<_> = obsolete
            .iter()
            .map(address)
            .filter(|destination| !admission.contains_key(destination))
            .collect();
        let narrowed: BTreeMap<_, _> = admission
            .into_iter()
            .filter(|(_, (installed, held))| held < installed)
            .map(|(destination, (_, held))| (destination, held))
            .collect();
        // Record the narrower admission first. If the kernel change fails,
        // the attachment goes anyway.
        for entry in &mut kept {
            if let Some(held) = narrowed.get(&address(entry)) {
                entry.timer_until = entry.timer_until.min(*held);
                entry.accept_until = entry.accept_until.min(*held);
            }
        }
        gate.backends = kept;
        // A wall-clock step can make even an apparently elapsed rule
        // effective again until the corresponding kernel member expires.
        if stale.is_empty() && narrowed.is_empty() {
            return;
        }
        // Round down. The kernel timer starts when the change commits, so it
        // can run past this only by that short preparation.
        let narrowed: BTreeMap<_, _> = narrowed
            .into_iter()
            .map(|(destination, held)| {
                let millis = NonZeroU64::new(held / 1_000_000).unwrap_or(NonZeroU64::MIN);
                (
                    destination,
                    network::Deadline {
                        clock: boot,
                        millis,
                    },
                )
            })
            .collect();
        let namespace = live.namespace.clone();
        let revoked = self.host.networks().and_then(|mut network| {
            network
                .controller
                .revoke_ingress(&namespace, &stale, &narrowed)
                .map_err(network_error)
        });
        if let Err(error) = revoked {
            tracing::debug!(kind = ?error.kind(), "ingress tuple withdrawal failed; detaching");
            if let Err(error) = self.remove_attachment(state, row) {
                tracing::debug!(kind = ?error.kind(), "ingress detach deferred");
            }
        }
    }

    fn gate(
        &self,
        row: Row,
        live: &Live,
        eligible: &[IngressBackend],
        fresh: network::Deadline,
        deadline: network::Deadline,
    ) -> Result<InstalledGate, GateError> {
        // Nothing changes the kernel gate before `gate_ingress`.
        let unchanged = |error: io::Error| -> GateError { (error, None) };
        // Observe after attachment preparation, which can be slow, and before
        // taking the network lock.
        let observed = self.observe(deadline.clock);
        let mut network = self.host.networks().map_err(unchanged)?;
        let endpoint = {
            let Networks { controller, floors } = &mut *network;
            controller
                .ingress_endpoint(row.network, row.assignment, floors)
                .map_err(network_error)
                .and_then(|endpoint| endpoint.ok_or_else(unavailable))
                .map_err(unchanged)?
        };
        let mut admitted = Vec::new();
        let mut destinations = BTreeMap::new();
        for &backend in eligible {
            let mut attachment = None;
            let mut own = None;
            if backend.node == self.host.queue().subject.actor() {
                let Some(observation) = attached(&mut network, row, backend, &observed) else {
                    continue;
                };
                let Some(millis) = NonZeroU64::new(observation.until.0 / 1_000_000) else {
                    continue;
                };
                attachment = Some(observation.handle);
                own = Some(network::Deadline { millis, ..deadline });
            }
            let destination = SocketAddrV4::new(backend.address, backend.port);
            admitted.push((backend, attachment, destination));
            destinations.insert(destination, own);
        }
        let deadline = if destinations.is_empty() {
            endpoint
                .spec
                .deadline
                .ok_or_else(|| unchanged(unavailable()))?
        } else {
            deadline
        };
        let Networks { controller, floors } = &mut *network;
        let (installed, flow) = controller
            .gate_ingress(
                &endpoint,
                &live.namespace,
                &destinations,
                fresh,
                deadline,
                floors,
            )
            .map_err(|(error, outcome)| (network_error(error), outcome))?;
        Ok(InstalledGate {
            backends: admitted
                .into_iter()
                .filter_map(|(backend, attachment, destination)| {
                    let accept = installed.get(&destination)?;
                    let timer = destinations[&destination]
                        .map_or(fresh.millis, |own| own.millis.min(fresh.millis));
                    Some(InstalledBackend {
                        backend,
                        attachment,
                        timer_until: timer.get().saturating_mul(1_000_000),
                        accept_until: accept.millis.get().saturating_mul(1_000_000),
                    })
                })
                .collect(),
            flow_until: flow.millis.get().saturating_mul(1_000_000),
        })
    }

    fn retire_blocking(&self, retirement: IngressRetirement) -> io::Result<()> {
        let mut state = self.state.lock().map_err(|_| unavailable())?;
        let Some(row) = state
            .journal
            .rows
            .iter()
            .find(|row| row.retirement == retirement)
            .copied()
        else {
            // The journal is written before the first kernel mutation.
            return Ok(());
        };
        self.remove_attachment(&mut state, row)
    }

    // Both replacement and removal must stop publishing the previous
    // targets before any fallible part of detach. Keep the namespace to
    // retry closure even if the network controller becomes unavailable.
    fn discard_gate(&self, state: &mut State, row_key: Key) -> io::Result<()> {
        if let Some(live) = state.live.get_mut(&row_key) {
            live.gate = None;
            live.closing = true;
        }
        self.dialer
            .targets
            .lock()
            .map_err(|_| unavailable())?
            .retain(|(candidate, _), _| *candidate != row_key);
        Ok(())
    }

    fn detach(
        state: &mut State,
        row: Row,
        controller: &mut network::ProjectNetworks<network::Linux>,
        floors: &network::AuthorityFloors,
    ) -> io::Result<()> {
        let row_key = key(row.retirement);
        if let Some(live) = state.live.get(&row_key) {
            // A confirmed detach isolates the namespace even if its
            // packet filter cannot be read back.
            let _ = controller.close_ingress(&live.namespace);
        }
        if !controller
            .detach_ingress(row.network, row.subnet, row.assignment, row.source, floors)
            .map_err(network_error)?
        {
            return Err(unavailable());
        }
        state.live.remove(&row_key);
        Ok(())
    }

    fn remove_attachment(&self, state: &mut State, row: Row) -> io::Result<()> {
        self.discard_gate(state, key(row.retirement))?;
        {
            let mut network = self.host.networks()?;
            let Networks { controller, floors } = &mut *network;
            Self::detach(state, row, controller, floors)?;
        }
        state.remove(row)
    }
}

fn deadlines(
    projection: &IngressProjection,
    horizon: Horizon,
) -> Option<(network::Deadline, network::Deadline)> {
    let lifetime = projection
        .grant_deadline
        .checked_sub(projection.clock)?
        .checked_sub(INGRESS_ACTIVATION_MARGIN_SECONDS)?;
    let duration = Duration::from_secs(lifetime);
    let cutoff = |duration: Duration| {
        Some(network::Deadline {
            clock: horizon.boot,
            millis: NonZeroU64::new(
                horizon
                    .sent_nanos
                    .checked_add(duration.as_nanos().try_into().ok()?)?
                    .min(horizon.lease_deadline_nanos)
                    / 1_000_000,
            )?,
        })
    };
    Some((cutoff(duration)?, cutoff(duration.min(MAX_SNAPSHOT_AGE))?))
}

impl Platform for LinuxPlatform {
    fn connector(&self) -> Arc<dyn Connector> {
        self.dialer.clone()
    }

    fn prepare<'a>(
        &'a self,
        projection: &'a IngressProjection,
        horizon: Horizon,
        already_bound: &'a [BoundAddress],
    ) -> Pin<Box<dyn Future<Output = io::Result<PreparedPorts>> + Send + 'a>> {
        let (platform, projection, bound) =
            (self.clone(), projection.clone(), already_bound.to_vec());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                platform.prepare_blocking(&projection, horizon, &bound)
            })
            .await
            .map_err(|_| unavailable())?
        })
    }

    fn withdrawn(
        &self,
        retirement: IngressRetirement,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>> {
        let platform = self.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || platform.retire_blocking(retirement))
                .await
                .map_err(|_| unavailable())?
        })
    }
}

#[derive(Clone)]
struct Target {
    backend: IngressBackend,
    source: Ipv4Addr,
    peer: SocketAddrV4,
    namespace: Arc<network::NetNamespace>,
}

struct Dialer {
    targets: Mutex<BTreeMap<(Key, Version), Target>>,
    sockets: mpsc::Sender<(Target, oneshot::Sender<io::Result<TcpStream>>)>,
}

impl Dialer {
    fn open() -> io::Result<Self> {
        let (sockets, mut requests) =
            mpsc::channel::<(Target, oneshot::Sender<io::Result<TcpStream>>)>(64);
        std::thread::Builder::new()
            .name("ingress-socket".into())
            .spawn(move || {
                // Only this thread creates sockets in the private attachment
                // namespaces. The reactor only polls sockets returned to it.
                let Ok(home) = File::open("/proc/thread-self/ns/net") else {
                    return;
                };
                while let Some((target, reply)) = requests.blocking_recv() {
                    if !reply.is_closed() {
                        let socket = open_socket(&target);
                        if let Err(error) = move_into_link_name_space(
                            home.as_fd(),
                            Some(LinkNameSpaceType::Network),
                        ) {
                            let _ = reply.send(Err(error.into()));
                            break;
                        }
                        let _ = reply.send(socket);
                    }
                }
            })?;
        Ok(Self {
            targets: Mutex::default(),
            sockets,
        })
    }
}

impl Connector for Dialer {
    fn connect<'a>(
        &'a self,
        publication: &'a IngressPublication,
        backend: IngressBackend,
    ) -> Pin<Box<dyn Future<Output = io::Result<tokio::net::TcpStream>> + Send + 'a>> {
        Box::pin(async move {
            let target = self
                .targets
                .lock()
                .map_err(|_| unavailable())?
                .get(&((publication.route, publication.generation), backend.permit))
                .cloned()
                .filter(|target| target.backend == backend && target.source == publication.source)
                .ok_or_else(unavailable)?;
            let (reply, result) = oneshot::channel();
            self.sockets
                .try_send((target, reply))
                .map_err(|_| unavailable())?;
            let stream =
                tokio::net::TcpStream::from_std(result.await.map_err(|_| unavailable())??)?;
            stream.writable().await?;
            match stream.take_error()? {
                Some(error) => Err(error),
                None => Ok(stream),
            }
        })
    }
}

fn open_socket(target: &Target) -> io::Result<TcpStream> {
    let namespace = target.namespace.descriptor().map_err(network_error)?;
    move_into_link_name_space(namespace.as_fd(), Some(LinkNameSpaceType::Network))?;
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_nonblocking(true)?;
    // Advertise a receive MSS that fits the mesh MTU over IPv4/TCP.
    socket.set_tcp_mss(u32::from(canaveral_mesh::MESH_MTU) - 40)?;
    socket.bind(&SocketAddr::V4(SocketAddrV4::new(target.source, 0)).into())?;
    match socket.connect(&SocketAddr::V4(target.peer).into()) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => {}
        Err(error) => return Err(error),
    }
    Ok(socket.into())
}

#[cfg(all(test, feature = "native-host-fixture"))]
mod native;

#[cfg(all(test, feature = "native-host-fixture"))]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    #[ignore = "run by the Linux executor fixture job"]
    async fn ingress_platform_retries_startup_after_a_local_failure() {
        let mut calls = 0;
        let opened = retry_start(|| {
            calls += 1;
            if calls == 1 {
                Err(local("invalid ingress attachment journal"))
            } else {
                Ok(7)
            }
        })
        .await;
        assert_eq!((calls, opened), (2, 7));
    }

    #[test]
    #[ignore = "run by the Linux executor fixture job"]
    fn obsolete_ingress_cleanup_rotates_past_a_held_row() {
        let row = |id| {
            Row::new(
                IngressRetirement {
                    route: Object {
                        id: Uuid::from_u128(id),
                        collection: Collection::Permanent {
                            project: ProjectScope {
                                organisation_id: Uuid::from_u128(1),
                                project_id: Uuid::from_u128(2),
                            },
                            resource_kind: PermanentKind::Route,
                        },
                    },
                    generation: 1,
                },
                Uuid::from_u128(id),
                "10.128.0.2".parse().unwrap(),
                1,
            )
            .unwrap()
        };
        let held = row(10);
        let ready = row(11);
        assert!(next_obsolete([ready, held].into_iter(), None) == Some(held));
        assert!(
            next_obsolete([ready, held].into_iter(), Some(key(held.retirement))) == Some(ready)
        );
        assert!(next_obsolete([held].into_iter(), Some(key(ready.retirement))) == Some(held));
    }
}
