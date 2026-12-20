//! The installed QEMU adapter. Socket cancellation never cancels a driver call.
use super::*;
mod directories;
mod maintenance;
// The lab sleep rehearsal exists only in a Linux `lab-sleep-rehearsal` build,
// and in tests, where it has no installed guard.
#[cfg(any(test, all(feature = "lab-sleep-rehearsal", target_os = "linux")))]
mod sleep_rehearsal;
#[cfg(not(any(test, all(feature = "lab-sleep-rehearsal", target_os = "linux"))))]
mod sleep_rehearsal {
    //! Every other build: no guard, so no request is ever read.
    use super::{Binding, Driver, Exact, SampleClock, ScopeProbe, State};

    pub(super) enum Guard {}

    pub(super) fn installed() -> Option<Guard> {
        None
    }

    #[allow(dead_code)]
    pub(super) struct Facts<'a> {
        pub(super) exact: Exact,
        pub(super) boot: Uuid,
        pub(super) clock: &'a SampleClock,
        pub(super) scope_empty: &'a ScopeProbe,
        pub(super) state: State,
        pub(super) launched: bool,
        pub(super) stopping: bool,
        pub(super) report: &'a canaveral_supervisor::Report,
    }

    pub(super) struct Rehearsal;

    impl Rehearsal {
        pub(super) fn new(_: Option<Guard>) -> Self {
            Self
        }

        pub(super) fn sleeping(&self) -> bool {
            false
        }

        pub(super) fn step<D: Driver + Send + Sync + 'static>(
            &mut self,
            _: &mut Binding<'_, D>,
            _: Facts<'_>,
        ) -> bool {
            false
        }

        pub(super) fn interrupt<D: Driver + Send + Sync + 'static>(
            &mut self,
            _: &mut Binding<'_, D>,
            _: Facts<'_>,
            _: &'static str,
        ) {
        }
    }

    use uuid::Uuid;
}
#[cfg(target_os = "linux")]
use crate::node_enrolment::supervisor::linux::generation_scope_empty;
use crate::node_enrolment::supervisor::SignedRenewal;
#[cfg(all(test, not(target_os = "linux")))]
fn generation_scope_empty(_: Uuid) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}
use canaveral_domain::{
    permanent_assignment, Collection, LeaseBinding, NodeActor, ProjectScope, VmBoot,
    LEASE_DURATION_NS,
};
use canaveral_supervisor::{
    renewal::{Message, Roster, VerifiedEnvelope},
    Admission, AppliedPlacement, BootClock, Config as Supervision, Event, Placement, Target,
    Timing, TimingLimits,
};
use canaverald::{
    compute::media::MediaRefusal,
    compute::protected::session_device::{
        Binding, Device, Driver, LinuxMedia, PreparedSpec, ReservedRun, VmState,
    },
    control_proof::Checkpoint,
    control_renewal::{AuthorityEpoch, HostRenewalTrust},
};
use std::{
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

const DRIVER_BOUND: Duration = Duration::from_secs(6);
const POLL: Duration = Duration::from_millis(50);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Manifest {
    host: NodeActor,
    checkpoint: Checkpoint,
    images: Vec<Image>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    project: ProjectScope,
    id: Uuid,
    media: LinuxMedia,
}

#[derive(Serialize)]
struct PlacementStatus {
    host: Option<NodeActor>,
    image_pins: usize,
    roster_loaded: bool,
}

impl Manifest {
    fn placement(&self, key: Key) -> bool {
        self.host == key.work.node()
            && self.checkpoint.installation_id == key.installation
            && self.checkpoint.epoch == key.epoch
            && key.work.replica == 0
            && key.work.permit.id != 0
            && key.work.generation() != 0
            && key.work.permit.reservation_revision.is_some()
            && key.work.permit.protection
                == canaveral_domain::PermanentProtection::FailoverProtected
    }

    fn resolve(&self, key: Key, spec: &VmSpec, private: &Path) -> Result<PreparedSpec, Refusal> {
        let Collection::Permanent {
            project,
            resource_kind: canaveral_domain::PermanentKind::Vm,
        } = key.work.object.collection
        else {
            return Err(Refusal::InvalidRequest);
        };
        let VmBoot::Linux { image } = spec.boot else {
            return Err(Refusal::InvalidRequest);
        };
        let mut candidates = self
            .images
            .iter()
            .filter(|pin| pin.project == project && pin.id == image.id);
        let pin = candidates.next().ok_or(Refusal::ImageMissing)?;
        if candidates.next().is_some() {
            return Err(Refusal::ImageMismatch);
        }
        pin.media.stage(spec, private).map_err(|error| match error {
            MediaRefusal::ImageMissing => Refusal::ImageMissing,
            MediaRefusal::ArchitectureMismatch | MediaRefusal::DigestMismatch => {
                Refusal::ImageMismatch
            }
            _ => Refusal::InvalidRequest,
        })
    }
}

type Job = (Operation, oneshot::Sender<Result<Reply, Failure>>);

pub(in super::super) struct Worker(mpsc::SyncSender<Job>);

impl Worker {
    pub(in super::super) fn spawn(directory: &Path, journal: Journal) -> io::Result<Self> {
        Self::start(Live::open(directory, journal)?)
    }

    /// The installed worker with its maintenance gate opened to a TEST-ONLY
    /// bound. Only the ignored lab entry of `linux::lab_proof10` calls it
    /// on a marked disposable lab guest. The installed watchdog helper is
    /// available to Linux builds with `native-host-fixture`.
    #[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
    pub(in super::super) fn spawn_lab(
        directory: &Path,
        journal: Journal,
        bound: canaveral_supervisor::MaintenanceClockBound,
    ) -> io::Result<Self> {
        let mut state = Live::open_with(directory, journal, Device::prepare_installed_trial)?;
        state.maintenance = maintenance::Gate::qualified_for_test(Some(bound));
        Self::start(state)
    }

    fn start(state: Live) -> io::Result<Self> {
        let (send, receive) = mpsc::sync_channel::<Job>(8);
        std::thread::Builder::new()
            .name("vm-session-journal".into())
            .spawn(move || state.drive(receive))?;
        Ok(Self(send))
    }

    pub(in super::super) async fn answer(
        &self,
        connection: UnixStream,
        uid: u32,
    ) -> Result<(), Failure> {
        exchange_operation(connection, uid, async |operation| {
            let (send, receive) = oneshot::channel();
            self.0
                .try_send((operation, send))
                .map_err(|_| Failure::Network)?;
            receive.await.map_err(|_| Failure::Network)?
        })
        .await
    }
}

type SampleClock = Arc<dyn Fn() -> Option<(Uuid, Instant)> + Send + Sync>;
type ScopeProbe = Arc<dyn Fn(Uuid) -> io::Result<bool> + Send + Sync>;
type RunFactory = dyn Fn(Key, Option<Uuid>, PreparedSpec, HostRenewalTrust, &Path, ScopeProbe) -> io::Result<Run>
    + Send
    + Sync;

struct Live {
    journal: Journal,
    manifest: Option<Manifest>,
    directory: PathBuf,
    runs: BTreeMap<Slot, Run>,
    scope_empty: ScopeProbe,
    new_run: Box<RunFactory>,
    trust: Option<HostRenewalTrust>,
    roster_file: PathBuf,
    /// Closed in production: no qualified maintenance clock bound exists.
    maintenance: maintenance::Gate,
}

type PrepareDevice = fn(
    &Path,
    AppliedPlacement,
    PreparedSpec,
    canaveral_supervisor::renewal::ConfigurationInput<'_>,
) -> io::Result<Device>;

impl Live {
    fn open(directory: &Path, journal: Journal) -> io::Result<Self> {
        Self::open_with(directory, journal, Device::prepare)
    }

    fn open_with(directory: &Path, journal: Journal, prepare: PrepareDevice) -> io::Result<Self> {
        let read = |file: &Path| {
            private_file::open_owned_credential(file).and_then(|pin| {
                serde_json::from_reader(pin.take(FRAME_LIMIT as u64)).map_err(io::Error::other)
            })
        };
        let manifest: Option<Manifest> =
            private_file::open_owned_credential(&directory.join("placement.json"))
                .ok()
                .and_then(|pin| serde_json::from_reader(pin.take(FRAME_LIMIT as u64)).ok());
        let roster_file = directory.join("verified-roster.json");
        let trust = manifest.as_ref().and_then(|manifest| {
            // The provisioned manifest's verified checkpoint fixes the epoch.
            let epoch = AuthorityEpoch::of_verified_checkpoint(&manifest.checkpoint)?;
            let checkpoint: Checkpoint = match read(&roster_file) {
                Ok(checkpoint) => checkpoint,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    manifest.checkpoint.clone()
                }
                Err(_) => return None,
            };
            if checkpoint.installation_id != manifest.checkpoint.installation_id
                || checkpoint.epoch != manifest.checkpoint.epoch
                || checkpoint.position.index < manifest.checkpoint.position.index
            {
                return HostRenewalTrust::from_verified_checkpoint(&manifest.checkpoint, epoch);
            }
            HostRenewalTrust::from_verified_checkpoint(&checkpoint, epoch)
        });
        let status = PlacementStatus {
            host: manifest.as_ref().map(|manifest| manifest.host),
            image_pins: manifest
                .as_ref()
                .map_or(0, |manifest| manifest.images.len()),
            roster_loaded: trust.is_some(),
        };
        let status = serde_json::to_vec(&status).map_err(io::Error::other)?;
        private_file::write_durable(&directory.join("placement-status.json"), &status, true)?;
        let directory = directory.join("vm");
        for &slot in journal.retired.keys() {
            directories::retire(&directory, slot)?;
        }
        Ok(Self {
            journal,
            manifest,
            directory,
            trust,
            roster_file,
            runs: BTreeMap::new(),
            maintenance: maintenance::Gate::default(),
            scope_empty: Arc::new(generation_scope_empty),
            new_run: Box::new(move |key, generation, spec, trust, root, probe| {
                let clock = Arc::new(BootClock::open().ok_or(io::ErrorKind::Unsupported)?);
                spawn_run(
                    key,
                    generation,
                    spec,
                    trust,
                    root,
                    LaunchRuntime {
                        clock: Arc::new(move || clock.sample_non_decreasing()),
                        scope_empty: probe,
                        rehearsal: sleep_rehearsal::installed(),
                    },
                    prepare,
                )
            }),
        })
    }

    fn activate(
        &mut self,
        exact: Option<Exact>,
        handoff: Box<RosterHandoff>,
    ) -> Result<Reply, Failure> {
        let Some(current) = &self.trust else {
            return Ok(Reply::Uncertain);
        };
        let Some(chain) = anchored_successors(current, &handoff) else {
            return Ok(Reply::Refused(Refusal::InvalidGrant));
        };
        if let Some(trust) = chain.last() {
            let checkpoint = &handoff.steps.last().ok_or(Failure::Network)?.checkpoint;
            let bytes = serde_json::to_vec(checkpoint).map_err(|_| Failure::Network)?;
            private_file::write_durable(&self.roster_file, &bytes, true)
                .map_err(|_| Failure::Network)?;
            self.trust = Some(trust.clone());
        }
        match exact {
            Some(exact) => self.with_run(exact, Action::Activate(handoff)),
            None => Ok(Reply::Activated),
        }
    }

    fn drive(mut self, inbox: mpsc::Receiver<Job>) {
        loop {
            match inbox.recv_timeout(POLL) {
                Ok((operation, reply)) => {
                    let _ = reply.send(self.apply(operation));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            self.reconcile();
        }
    }

    fn reconcile(&mut self) {
        let pending: Vec<_> = self.journal.pending.keys().copied().collect();
        for slot in pending {
            let _ = self.journal.settle_prepare(slot);
        }
        self.runs.retain(|_, run| {
            let status = run.status();
            let Some(entry) = self.journal.find(run.exact) else {
                return self.journal.pending.contains_key(&run.exact.key.slot());
            };
            if status.state != State::Prepared
                && entry.state != status.state
                && self.journal.state(run.exact, status.state).is_err()
            {
                return true;
            }
            !matches!(status.state, State::NeverStarted | State::Stopped)
        });
    }

    fn apply(&mut self, operation: Operation) -> Result<Reply, Failure> {
        let reply = match operation {
            Operation::Prepare {
                key,
                spec,
                replacement,
            } => self.prepare(key, spec, replacement)?,
            Operation::Start {
                exact,
                admission,
                mesh,
                launch,
                signed,
            } => self.start(exact, *admission, mesh, launch, signed)?,
            Operation::Record { exact, retry } => self.with_run(exact, Action::Record(retry))?,
            Operation::Deliver { exact, signed } => {
                self.with_run(exact, Action::Deliver(signed))?
            }
            Operation::Continue { exact, evidence } => {
                self.with_run(exact, Action::Continue(evidence))?
            }
            Operation::Activate { exact, handoff } => self.activate(exact, handoff)?,
            Operation::Stop { exact } => {
                if let Some(run) = self
                    .runs
                    .get(&exact.key.slot())
                    .filter(|run| run.exact == exact)
                {
                    let _ = run.call(Action::Stop);
                    self.reconcile();
                }
                self.journal.inventory(Operation::Stop { exact })?
            }
            operation @ (Operation::MaintenanceRequest { .. }
            | Operation::PrepareMaintenance { .. }
            | Operation::InstallMaintenance { .. }) => self.answer_maintenance(operation),
            Operation::Observe { exact } => {
                self.reconcile();
                match self.journal.observe(exact) {
                    Reply::Observation(session) if session.state == State::Running => {
                        let deadline = self
                            .runs
                            .get(&exact.key.slot())
                            .and_then(|run| run.status().deadline);
                        Reply::Live { session, deadline }
                    }
                    reply => reply,
                }
            }
            Operation::Retire { exact, evidence } => {
                self.reconcile();
                let result = self
                    .journal
                    .retire(exact, &evidence)
                    .map_err(|_| Failure::Network)?;
                if matches!(result, Reply::Retired(_)) {
                    directories::retire(&self.directory, exact.key.slot())
                        .map_err(|_| Failure::Network)?;
                }
                result
            }
            operation => self.journal.inventory(operation)?,
        };
        Ok(reply)
    }

    fn prepare(
        &mut self,
        key: Key,
        spec: VmSpec,
        generation: Option<Uuid>,
    ) -> Result<Reply, Failure> {
        let slot = key.slot();
        if let Some(entry) = self.journal.present(slot) {
            if generation
                .is_some_and(|generation| generation != entry.exact.execution.execution_generation)
            {
                return Ok(Reply::Refused(Refusal::Conflict));
            }
            return self
                .journal
                .prepare(key, spec, || None)
                .map_err(|_| Failure::Network);
        }
        if self.journal.retired.contains_key(&slot)
            || generation.is_some_and(|id| self.journal.generation_in_use(id))
        {
            return Ok(Reply::Refused(Refusal::Conflict));
        }
        let (Some(manifest), Some(trust)) = (self.manifest.as_ref(), self.trust.clone()) else {
            return Ok(Reply::Uncertain);
        };
        if !manifest.placement(key) || generation.is_some_and(|id| id.is_nil()) {
            return Ok(Reply::Refused(Refusal::InvalidRequest));
        }
        let root = directories::prepare(&self.directory, slot).map_err(|_| Failure::Network)?;
        let media = match manifest.resolve(key, &spec, &root) {
            Ok(media) => media,
            Err(refusal) => {
                directories::retire(&self.directory, slot).map_err(|_| Failure::Network)?;
                return Ok(Reply::Refused(refusal));
            }
        };
        let mut launched = None;
        let reply = self.journal.prepare(key, spec, || {
            let run = (self.new_run)(
                key,
                generation,
                media,
                trust,
                &root,
                self.scope_empty.clone(),
            )
            .inspect_err(|error| tracing::warn!(permit = key.work.permit.id, %error, "VM reservation failed"))
            .ok()?;
            let reserved = (run.exact.execution, run.heartbeat);
            launched = Some(run);
            Some(reserved)
        });
        if let Some(run) = launched {
            self.runs.insert(slot, run);
        }
        let reply = reply.map_err(|_| Failure::Network)?;
        Ok(reply)
    }

    fn start(
        &mut self,
        exact: Exact,
        admission: LeaseAdmission,
        mesh: MeshReadBack,
        launch: Fingerprint,
        signed: SignedRenewal,
    ) -> Result<Reply, Failure> {
        let Some(entry) = self.journal.find(exact) else {
            return Ok(Reply::Refused(Refusal::InvalidRequest));
        };
        if entry.state != State::Prepared {
            return self.apply(Operation::Observe { exact });
        }
        let Some(run) = self.runs.get(&exact.key.slot()) else {
            return Ok(Reply::Uncertain);
        };
        let Some(now) = (run.clock)().map(|(_, time)| time) else {
            return Ok(Reply::Uncertain);
        };
        if launch != entry.launch
            || !mesh.current(
                exact,
                entry.heartbeat.request,
                now,
                admission.required_revocation,
            )
        {
            return Ok(Reply::Refused(Refusal::InvalidGrant));
        }
        let trust = run.initial_trust.configuration().roster;
        let Some(grant) = initial_grant(exact, admission, entry.heartbeat, &signed, trust) else {
            return Ok(Reply::Refused(Refusal::InvalidGrant));
        };
        self.journal
            .state(exact, State::Uncertain)
            .map_err(|_| Failure::Network)?;
        // If a reply is lost, the execution is still held by this exact permit.
        let _ = run.call(Action::Start(
            Box::new(grant),
            mesh,
            admission.required_revocation,
        ));
        self.apply(Operation::Observe { exact })
    }

    fn with_run(&self, exact: Exact, action: Action) -> Result<Reply, Failure> {
        Ok(self
            .runs
            .get(&exact.key.slot())
            .filter(|run| run.exact == exact)
            .map_or(Reply::Uncertain, |run| run.call(action)))
    }
}

fn initial_grant(
    exact: Exact,
    admission: LeaseAdmission,
    heartbeat: Heartbeat,
    signed: &SignedRenewal,
    roster: &Roster,
) -> Option<VerifiedEnvelope> {
    let verified = VerifiedEnvelope::verify(&signed.envelope, &signed.signature, roster).ok()?;
    let Message::Grant(grant) = verified.message() else {
        return None;
    };
    (admission.execution == exact.execution
        && admission.binding == LeaseBinding::Vm
        && admission.permit_id == exact.key.work.permit.id
        && admission.admission.is_valid()
        && admission.roster.index == heartbeat.policy.roster.index
        && admission.roster.term == heartbeat.policy.roster.term
        && admission.roster.leader == heartbeat.policy.roster.leader
        && admission.voter_keys_digest == heartbeat.policy.voter_keys_digest
        && admission.required_revocation != 0
        && admission.required_revocation <= admission.admission.index
        && grant.required_revocation == admission.required_revocation
        && grant.renewal.index > admission.admission.index
        && grant.renewal.term >= admission.admission.term
        && grant.heartbeat == heartbeat)
        .then_some(verified)
}

#[derive(Clone, Copy)]
struct Status {
    state: State,
    deadline: Option<Deadline>,
}

struct Run {
    exact: Exact,
    heartbeat: Heartbeat,
    initial_trust: HostRenewalTrust,
    clock: SampleClock,
    state: Arc<Mutex<Status>>,
    inbox: mpsc::SyncSender<(Action, mpsc::SyncSender<Reply>)>,
}

impl Run {
    fn status(&self) -> Status {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn call(&self, action: Action) -> Reply {
        let (send, receive) = mpsc::sync_channel(1);
        if self.inbox.try_send((action, send)).is_err() {
            return Reply::Uncertain;
        }
        receive
            .recv_timeout(DRIVER_BOUND)
            .unwrap_or(Reply::Uncertain)
    }
}

enum Action {
    Start(Box<VerifiedEnvelope>, MeshReadBack, u64),
    Record(Option<u64>),
    Deliver(SignedRenewal),
    Continue(Box<ContinuationEvidence>),
    Activate(Box<RosterHandoff>),
    Stop,
    /// Answered on its own channel before the ordinary reply.
    #[cfg_attr(not(test), allow(dead_code))]
    Maintenance(maintenance::Step, maintenance::Reply),
}

struct LaunchRuntime {
    clock: SampleClock,
    scope_empty: ScopeProbe,
    /// Present only in a Linux `lab-sleep-rehearsal` build, or a test.
    rehearsal: Option<sleep_rehearsal::Guard>,
}

fn spawn_run<D: Driver + Send + Sync + 'static>(
    key: Key,
    generation: Option<Uuid>,
    spec: PreparedSpec,
    trust: HostRenewalTrust,
    root: &Path,
    runtime: LaunchRuntime,
    prepare: impl FnOnce(
        &Path,
        AppliedPlacement,
        PreparedSpec,
        canaveral_supervisor::renewal::ConfigurationInput<'_>,
    ) -> io::Result<Device<D>>,
) -> io::Result<Run> {
    private_file::private_state_dir(root)?;
    fs::File::open(root.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?;
    let placement = Placement {
        epoch: key.epoch,
        incarnation: key.work.node().incarnation,
        generation: key.work.generation(),
    };
    let target = Target {
        installation: key.installation,
        host: key.work.node().node_id,
        workload: permanent_assignment(key.work.object, key.work.replica),
    };
    let applied = AppliedPlacement { target, placement };
    let LaunchRuntime {
        clock,
        scope_empty,
        rehearsal,
    } = runtime;
    let (boot, _) = clock().ok_or(io::ErrorKind::Unsupported)?;
    let timing = Timing::new(TimingLimits {
        fast_rate_ppm: 1_001_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 500_000_000,
        completion_host_ns: 8_000_000_000,
        lost_host_ns: 250_000_000,
        timer_quantum_ns: 25_000_000,
    })
    .map_err(|_| io::ErrorKind::InvalidInput)?;
    let native = prepare(root, applied, spec, trust.configuration())?;
    let (send, receive) = mpsc::sync_channel(1);
    let (prepared, ready) = mpsc::sync_channel(1);
    let state = Arc::new(Mutex::new(Status {
        state: State::Prepared,
        deadline: None,
    }));
    let thread_state = state.clone();
    let thread_clock = clock.clone();
    let initial_trust = trust.clone();
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    native.spawn(
        Supervision {
            target,
            boot,
            timing,
            protected: true,
            has_other_node: true,
        },
        DRIVER_BOUND,
        move |mut binding, stop| {
            if binding
                .apply_renewal_configuration(Some(trust.configuration()))
                .is_err()
            {
                return;
            }
            let Ok((reserved, heartbeat)) = binding.reserve_start_generation(generation) else {
                return;
            };
            let exact = Exact {
                key,
                execution: ProtectedExecution {
                    installation_id: key.installation,
                    workload_id: target.workload,
                    node: key.work.node(),
                    generation: placement.generation,
                    execution_generation: heartbeat.execution.generation,
                    epoch: key.epoch,
                    boot_origin: boot,
                    supervisor_origin: heartbeat.request.origin.supervisor,
                },
            };
            if prepared.send((exact, heartbeat)).is_err() {
                return;
            }
            let instance = reserved.reference().clone();
            let mut actor = RunLoop {
                receiver: receive,
                reserved: Some(reserved),
                trust,
                state: thread_state,
                clock: thread_clock,
                scope_empty,
                exact,
                heartbeat,
                stopping: false,
                stop_request: None,
                sleep: sleep_rehearsal::Rehearsal::new(rehearsal),
            };
            tracing::dispatcher::with_default(&dispatch, || {
                actor.drive(&mut binding, applied, || stop(&instance));
            });
        },
    )?;
    let (exact, heartbeat) = ready.recv_timeout(DRIVER_BOUND).map_err(io::Error::other)?;
    Ok(Run {
        exact,
        heartbeat,
        initial_trust,
        clock,
        state,
        inbox: send,
    })
}

struct RunLoop {
    receiver: mpsc::Receiver<(Action, mpsc::SyncSender<Reply>)>,
    reserved: Option<ReservedRun>,
    trust: HostRenewalTrust,
    state: Arc<Mutex<Status>>,
    clock: SampleClock,
    scope_empty: ScopeProbe,
    exact: Exact,
    heartbeat: Heartbeat,
    stopping: bool,
    /// The first request to end a launched run, with its boot-clock sample.
    stop_request: Option<(StopCause, Option<u64>)>,
    /// The lab sleep rehearsal. Inert unless a guard is installed.
    sleep: sleep_rehearsal::Rehearsal,
}

/// What the supervisor was asked before it confirmed a launched run's stop.
/// It names the request, not why the guest exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopCause {
    /// An exact `Stop` operation from the host daemon.
    Requested,
    /// The session dropped the run without a `Stop` operation.
    Released,
    /// Nothing asked: the VM stopped by itself or under the supervisor's
    /// own deadline enforcement.
    Unrequested,
}

impl StopCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Released => "released",
            Self::Unrequested => "unrequested",
        }
    }
}

impl RunLoop {
    fn note_stop_request(&mut self, cause: StopCause) {
        if self.stop_request.is_none() {
            self.stop_request = Some((cause, (self.clock)().map(|(_, now)| now.0)));
        }
    }

    fn drive<D: Driver + Send + Sync + 'static>(
        &mut self,
        binding: &mut Binding<'_, D>,
        applied: AppliedPlacement,
        stop: impl Fn() -> bool,
    ) {
        let mut launched = false;
        let mut driver_halted = false;
        let mut last_deadline = None;
        loop {
            // A verified planned sleep sends the supervisor no tick: it reads the
            // unchanged report until the rehearsal wakes it.
            let report = if self.sleep.sleeping() {
                binding.report()
            } else {
                binding.dispatch(Event::Tick).report
            };
            let state = if !launched && !self.stopping {
                State::Prepared
            } else if let Some(terminal) = terminal_state(
                launched,
                driver_halted
                    || (report.inventory.generation()
                        == Some(self.exact.execution.execution_generation)
                        && matches!(
                            report.inventory.state(),
                            VmState::Stopped | VmState::ExitedUnverified
                        )),
                binding.mutation_quiesced(),
                || (self.scope_empty)(self.exact.execution.execution_generation).unwrap_or(false),
            ) {
                terminal
            } else if report.inventory.state() == VmState::Running && !self.stopping {
                State::Running
            } else {
                State::Uncertain
            };
            let deadline = report.inventory.armed().map(|arm| arm.deadline);
            if let Some(deadline) = deadline.filter(|deadline| Some(*deadline) != last_deadline) {
                last_deadline = Some(deadline);
                record_deadline(
                    self.exact.execution.execution_generation,
                    self.heartbeat.request.origin.boot,
                    deadline.sent.0.saturating_add(deadline.duration_ns),
                );
            }
            if state == State::Stopped {
                if let Some((boot, now)) = (self.clock)() {
                    let (cause, requested_ns) =
                        self.stop_request.unwrap_or((StopCause::Unrequested, None));
                    record_stop(StopRecord {
                        execution: self.exact.execution.execution_generation,
                        boot,
                        permit: self.exact.key.work.permit.id,
                        stopped_ns: now.0,
                        cause,
                        requested_ns,
                        deadline_ns: last_deadline
                            .map(|deadline| deadline.sent.0.saturating_add(deadline.duration_ns)),
                    });
                }
            }
            *self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Status { state, deadline };
            if matches!(state, State::Stopped | State::NeverStarted) {
                return;
            }
            // Field by field, so the rehearsal can borrow the rest mutably.
            macro_rules! facts {
                () => {
                    sleep_rehearsal::Facts {
                        exact: self.exact,
                        boot: self.heartbeat.request.origin.boot,
                        clock: &self.clock,
                        scope_empty: &self.scope_empty,
                        state,
                        launched,
                        stopping: self.stopping,
                        report: &report,
                    }
                };
            }
            if self.sleep.step(binding, facts!()) {
                continue;
            }
            let (action, reply) = match self.receiver.recv_timeout(POLL) {
                Ok(call) => call,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if !launched {
                        return;
                    }
                    self.note_stop_request(StopCause::Released);
                    self.stopping = true;
                    driver_halted |= stop();
                    self.sleep.interrupt(binding, facts!(), "released");
                    std::thread::sleep(POLL);
                    continue;
                }
            };
            let result = match action {
                Action::Start(grant, mesh, required) if !self.stopping => {
                    if let Some(run) = self.reserved.take() {
                        if (self.clock)().is_some_and(|(_, now)| {
                            mesh.current(self.exact, self.heartbeat.request, now, required)
                        }) {
                            launched = true;
                            let from = (self.clock)();
                            let dispatch = binding.start_reserved(
                                run,
                                *grant,
                                applied,
                                Admission {
                                    target: applied.target,
                                    placement: applied.placement,
                                    admitted: true,
                                    required_revocation: required,
                                    applied_revocation: mesh.revision,
                                },
                            );
                            tracing::info!(
                                permit = self.exact.key.work.permit.id,
                                outcome = ?dispatch.outcome,
                                state = ?dispatch.report.inventory.state(),
                                "VM launch dispatch finished"
                            );
                            if let (Some((boot, from)), Some((after, returned))) =
                                (from, (self.clock)())
                            {
                                if boot == after {
                                    record_launch(LaunchRecord {
                                        execution: self.exact.execution.execution_generation,
                                        boot,
                                        permit: self.exact.key.work.permit.id,
                                        dispatched_ns: from.0,
                                        returned_ns: returned.0,
                                        state: dispatch.report.inventory.state(),
                                    });
                                }
                            }
                        } else {
                            self.stopping = true;
                        }
                    }
                    Reply::Uncertain
                }
                Action::Stop => {
                    self.stopping = true;
                    self.reserved = None;
                    if launched {
                        self.note_stop_request(StopCause::Requested);
                        driver_halted |= stop();
                        // Served like any stop, then a sleep wakes normally.
                        self.sleep.interrupt(binding, facts!(), "stop_requested");
                    }
                    Reply::Uncertain
                }
                Action::Record(retry) if state == State::Running => binding
                    .renewal_client()
                    .record_request(retry)
                    .map_or(Reply::Uncertain, |heartbeat| {
                        Reply::Heartbeat(Box::new(heartbeat))
                    }),
                Action::Deliver(signed) if state == State::Running => {
                    let config = self.trust.configuration();
                    if let Ok(verified) =
                        VerifiedEnvelope::verify(&signed.envelope, &signed.signature, config.roster)
                    {
                        binding.renewal_client().deliver(&verified);
                        Reply::Delivered
                    } else {
                        Reply::Refused(Refusal::InvalidGrant)
                    }
                }
                Action::Continue(evidence) if state == State::Running => {
                    let config = self.trust.configuration();
                    let roster =
                        matches!(config.roster.voter_sets.as_slice(), [pair] if pair.len() == 2)
                            .then(|| {
                                canaveral_supervisor::promise::VerifiedRoster::verify(
                                    config.roster,
                                    config.duration,
                                    &evidence.attestations,
                                )
                            })
                            .flatten();
                    let dispatch = roster
                        .as_ref()
                        .and_then(|roster| {
                            roster.continuation(evidence.heartbeat, &evidence.replies)
                        })
                        .map(|proof| binding.renewal_client().continue_with(&proof));
                    match dispatch.as_ref().and_then(|dispatch| dispatch.outcome) {
                        Some(canaveral_supervisor::Outcome::Accepted(deadline)) => {
                            // Only a deadline the timer now holds for this
                            // request is an installed continuation.
                            let armed =
                                dispatch.and_then(|dispatch| dispatch.report.inventory.armed());
                            if let (Some(roster), Some(arm)) = (&roster, armed) {
                                if arm.deadline == deadline
                                    && arm.request == Some(evidence.heartbeat.request)
                                {
                                    record_continuation(ContinuationRecord {
                                        heartbeat: evidence.heartbeat,
                                        permit: self.exact.key.work.permit.id,
                                        deadline,
                                        issuers: roster
                                            .issuers(evidence.heartbeat, &evidence.replies),
                                        installed: (self.clock)(),
                                    });
                                }
                            }
                            Reply::Delivered
                        }
                        Some(canaveral_supervisor::Outcome::Replay(_)) => Reply::Delivered,
                        _ => Reply::Refused(Refusal::InvalidGrant),
                    }
                }
                Action::Activate(handoff) if state == State::Running => {
                    if self.activate(binding, &handoff) {
                        Reply::Activated
                    } else {
                        Reply::Refused(Refusal::InvalidGrant)
                    }
                }
                Action::Maintenance(step, answer) => {
                    let _ = answer.try_send(step.apply(binding, state));
                    Reply::Uncertain
                }
                _ => Reply::Uncertain,
            };
            let _ = reply.send(result);
        }
    }

    fn activate<D: Driver + Send + Sync + 'static>(
        &mut self,
        binding: &mut Binding<'_, D>,
        handoff: &RosterHandoff,
    ) -> bool {
        let Some(chain) = anchored_successors(&self.trust, handoff) else {
            return false;
        };
        for next in chain {
            let previous = self.trust.configuration();
            let incoming = next.configuration();
            if incoming.roster.id.index <= previous.roster.id.index {
                continue;
            }
            if binding
                .activate_renewal_configuration(previous, incoming)
                .is_err()
            {
                return false;
            }
            self.trust = next;
        }
        true
    }
}

fn anchored_successors(
    current: &HostRenewalTrust,
    handoff: &RosterHandoff,
) -> Option<Vec<HostRenewalTrust>> {
    // The session never leaves the epoch of its pinned trust.
    let epoch = current.epoch();
    handoff.verify(epoch).ok()?;
    let policy = |trust: &HostRenewalTrust| {
        let config = trust.configuration();
        config.roster.policy(config.duration)
    };
    let chain: Vec<_> = std::iter::once(&handoff.anchor)
        .chain(handoff.steps.iter().map(|step| &step.checkpoint))
        .map(|checkpoint| HostRenewalTrust::from_verified_checkpoint(checkpoint, epoch))
        .collect::<Option<_>>()?;
    let pinned = chain
        .iter()
        .position(|trust| policy(trust) == policy(current))?;
    Some(chain.into_iter().skip(pinned + 1).collect())
}

// Placement evidence: one JSON record per event on the supervisor's
// CLOCK_BOOTTIME, as documented in docs/vm-dispatch.md. `event` names the
// record; every nanosecond field is a decimal string on `boot`.
fn record_deadline(execution: Uuid, boot: Uuid, deadline_ns: u64) {
    tracing::info!(
        target: "canaveral::vm_placement_evidence",
        event = "deadline", execution = %execution, boot = %boot, deadline_ns = %deadline_ns,
        "protected VM deadline applied"
    );
}

struct ContinuationRecord {
    heartbeat: Heartbeat,
    permit: u64,
    deadline: Deadline,
    issuers: std::collections::BTreeSet<Uuid>,
    installed: Option<(Uuid, Instant)>,
}

/// A continuation the supervisor verified from reserved promises and whose
/// deadline its timer now holds. A replay or a refusal writes nothing.
/// `deadline_ns` is the host's send time plus the signed duration, like a
/// grant's; `due_ns` is the installed due after the loss and quantum charges.
fn record_continuation(record: ContinuationRecord) {
    let heartbeat = record.heartbeat;
    let (execution, request) = (heartbeat.execution, heartbeat.request);
    let issuers = record
        .issuers
        .iter()
        .map(Uuid::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let installed_ns = record
        .installed
        .filter(|(boot, _)| *boot == request.origin.boot)
        .map(|(_, now)| now.0);
    tracing::info!(
        target: "canaveral::vm_placement_evidence",
        event = "continuation", execution = %execution.generation, boot = %request.origin.boot,
        permit = %record.permit, installation = %execution.target.installation,
        host = %execution.target.host, workload = %execution.target.workload,
        epoch = %execution.placement.epoch, incarnation = %execution.placement.incarnation,
        generation = %execution.placement.generation, supervisor = %request.origin.supervisor,
        challenge = %request.challenge, sent_ns = %request.sent.0,
        duration_ns = %record.deadline.duration_ns,
        deadline_ns = %request.sent.0.saturating_add(record.deadline.duration_ns),
        due_ns = %record.deadline.due.0, issuers = %issuers,
        installed_ns = installed_ns.map(tracing::field::display),
        "protected VM continuation installed"
    );
}

struct StopRecord {
    execution: Uuid,
    boot: Uuid,
    permit: u64,
    stopped_ns: u64,
    cause: StopCause,
    requested_ns: Option<u64>,
    deadline_ns: Option<u64>,
}

fn record_stop(record: StopRecord) {
    tracing::info!(
        target: "canaveral::vm_placement_evidence",
        event = "stop", execution = %record.execution, boot = %record.boot,
        permit = %record.permit, stopped_ns = %record.stopped_ns, cause = record.cause.as_str(),
        requested_ns = record.requested_ns.map(tracing::field::display),
        deadline_ns = record.deadline_ns.map(tracing::field::display),
        "protected VM scope confirmed empty"
    );
}

struct LaunchRecord {
    execution: Uuid,
    boot: Uuid,
    permit: u64,
    dispatched_ns: u64,
    returned_ns: u64,
    state: VmState,
}

/// The launch cannot precede `dispatched_ns`; `state` is the driver's
/// inventory when the dispatch returned at `returned_ns`.
fn record_launch(record: LaunchRecord) {
    tracing::info!(
        target: "canaveral::vm_placement_evidence",
        event = "launch", execution = %record.execution, boot = %record.boot,
        permit = %record.permit, dispatched_ns = %record.dispatched_ns,
        returned_ns = %record.returned_ns, state = vm_state_name(record.state),
        "protected VM launch dispatched"
    );
}

fn vm_state_name(state: VmState) -> &'static str {
    match state {
        VmState::Stopped => "stopped",
        VmState::Running => "running",
        VmState::Paused => "paused",
        VmState::Installing => "installing",
        VmState::Installed => "installed",
        VmState::InstallFailed => "install_failed",
        VmState::InstallCancelled => "install_cancelled",
        VmState::Suspended => "suspended",
        VmState::LaunchUnknown => "launch_unknown",
        VmState::ExitedUnverified => "exited_unverified",
        VmState::NotOwned => "not_owned",
        // A state this build cannot name is not guessed at.
        _ => "unknown",
    }
}

fn terminal_state(
    launched: bool,
    driver_halted: bool,
    quiesced: bool,
    scope_empty: impl FnOnce() -> bool,
) -> Option<State> {
    if !quiesced || (launched && !driver_halted) || !scope_empty() {
        return None;
    }
    Some(if launched {
        State::Stopped
    } else {
        State::NeverStarted
    })
}

#[cfg(test)]
mod tests;
