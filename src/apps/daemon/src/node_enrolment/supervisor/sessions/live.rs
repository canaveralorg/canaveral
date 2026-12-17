//! The installed QEMU adapter. Socket cancellation never cancels a driver call.
use super::*;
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
        Binding, Device, LinuxMedia, PreparedSpec, ReservedRun, VmState,
    },
    control_proof::Checkpoint,
    control_renewal::HostRenewalTrust,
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
struct Manifest {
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

    fn resolve(&self, key: Key, spec: &VmSpec) -> Result<PreparedSpec, Refusal> {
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
        pin.media.verify(spec).map_err(|error| match error {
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
        let file = directory.join("placement.json");
        let manifest = match private_file::open_owned_credential(&file) {
            Ok(pin) => Some(
                serde_json::from_reader(pin.take(FRAME_LIMIT as u64)).map_err(io::Error::other)?,
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let state = Live {
            journal,
            manifest,
            directory: directory.join("executions"),
            runs: BTreeMap::new(),
        };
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

struct Live {
    journal: Journal,
    manifest: Option<Manifest>,
    directory: PathBuf,
    runs: BTreeMap<Slot, Run>,
}

impl Live {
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
        self.runs.retain(|_, run| {
            let status = run.status();
            let Some(entry) = self.journal.find(run.exact) else {
                return false;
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
            Operation::Activate { exact, handoff } => {
                self.with_run(exact, Action::Activate(handoff))?
            }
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
                    let directory = private_run(&self.directory, exact.key.slot());
                    match fs::remove_dir_all(&directory) {
                        Ok(()) => fs::File::open(&self.directory)
                            .and_then(|dir| dir.sync_all())
                            .map_err(|_| Failure::Network)?,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(_) => return Err(Failure::Network),
                    }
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
        if let Some(entry) = self.journal.entries.get(&slot) {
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
        let Some(manifest) = self.manifest.as_ref() else {
            return Ok(Reply::Uncertain);
        };
        if !manifest.placement(key) || generation.is_some_and(|id| id.is_nil()) {
            return Ok(Reply::Refused(Refusal::InvalidRequest));
        }
        let media = match manifest.resolve(key, &spec) {
            Ok(media) => media,
            Err(refusal) => return Ok(Reply::Refused(refusal)),
        };
        let Some(trust) = HostRenewalTrust::from_verified_checkpoint(&manifest.checkpoint) else {
            return Ok(Reply::Uncertain);
        };
        let mut launched = None;
        let reply = self
            .journal
            .prepare(key, spec, || {
                let run = spawn_run(
                    key,
                    generation,
                    media,
                    trust,
                    &private_run(&self.directory, slot),
                )
                .ok()?;
                let reserved = (run.exact.execution, run.heartbeat);
                launched = Some(run);
                Some(reserved)
            })
            .map_err(|_| Failure::Network)?;
        if let Some(run) = launched {
            self.runs.insert(slot, run);
        }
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
        let Some(now) = run.clock.sample_non_decreasing().map(|(_, time)| time) else {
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

fn private_run(root: &Path, slot: Slot) -> PathBuf {
    root.join(format!(
        "{}-{}-{}",
        slot.installation, slot.epoch, slot.permit
    ))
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
    clock: Arc<BootClock>,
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
    Activate(Box<RosterHandoff>),
    Stop,
}

fn spawn_run(
    key: Key,
    generation: Option<Uuid>,
    spec: PreparedSpec,
    trust: HostRenewalTrust,
    root: &Path,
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
    let clock = Arc::new(BootClock::open().ok_or(io::ErrorKind::Unsupported)?);
    let (boot, _) = clock
        .sample_non_decreasing()
        .ok_or(io::ErrorKind::Unsupported)?;
    let timing = Timing::new(TimingLimits {
        fast_rate_ppm: 1_001_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 500_000_000,
        completion_host_ns: 8_000_000_000,
        lost_host_ns: 250_000_000,
        timer_quantum_ns: 25_000_000,
    })
    .map_err(|_| io::ErrorKind::InvalidInput)?;
    let native = Device::prepare(root, applied, spec, trust.configuration())?;
    let (send, receive) = mpsc::sync_channel(1);
    let (prepared, ready) = mpsc::sync_channel(1);
    let state = Arc::new(Mutex::new(Status {
        state: State::Prepared,
        deadline: None,
    }));
    let thread_state = state.clone();
    let thread_clock = clock.clone();
    let initial_trust = trust.clone();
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
                exact,
                heartbeat,
                stopping: false,
            };
            actor.drive(&mut binding, applied, || stop(&instance));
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
    clock: Arc<BootClock>,
    exact: Exact,
    heartbeat: Heartbeat,
    stopping: bool,
}

impl RunLoop {
    fn drive(
        &mut self,
        binding: &mut Binding<'_>,
        applied: AppliedPlacement,
        stop: impl Fn() -> bool,
    ) {
        let mut launched = false;
        let mut driver_halted = false;
        loop {
            let tick = binding.dispatch(Event::Tick);
            let state = if !launched && !self.stopping {
                State::Prepared
            } else if let Some(terminal) = terminal_state(
                launched,
                driver_halted
                    || (tick.report.inventory.generation()
                        == Some(self.exact.execution.execution_generation)
                        && matches!(
                            tick.report.inventory.state(),
                            VmState::Stopped | VmState::ExitedUnverified
                        )),
                binding.mutation_quiesced(),
                || {
                    generation_scope_empty(self.exact.execution.execution_generation)
                        .unwrap_or(false)
                },
            ) {
                terminal
            } else if tick.report.inventory.state() == VmState::Running && !self.stopping {
                State::Running
            } else {
                State::Uncertain
            };
            *self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Status {
                state,
                deadline: tick.report.inventory.armed().map(|arm| arm.deadline),
            };
            if matches!(state, State::Stopped | State::NeverStarted) {
                return;
            }
            let (action, reply) = match self.receiver.recv_timeout(POLL) {
                Ok(call) => call,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if !launched {
                        return;
                    }
                    self.stopping = true;
                    driver_halted |= stop();
                    std::thread::sleep(POLL);
                    continue;
                }
            };
            let result = match action {
                Action::Start(grant, mesh, required) if !self.stopping => {
                    if let Some(run) = self.reserved.take() {
                        if self.clock.sample_non_decreasing().is_some_and(|(_, now)| {
                            mesh.current(self.exact, self.heartbeat.request, now, required)
                        }) {
                            launched = true;
                            binding.start_reserved(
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
                        driver_halted |= stop();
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
                Action::Activate(handoff) if state == State::Running => {
                    if self.activate(binding, &handoff) {
                        Reply::Activated
                    } else {
                        Reply::Refused(Refusal::InvalidGrant)
                    }
                }
                _ => Reply::Uncertain,
            };
            let _ = reply.send(result);
        }
    }

    fn activate(&mut self, binding: &mut Binding<'_>, handoff: &RosterHandoff) -> bool {
        if handoff.verify().is_err() {
            return false;
        }
        let Some(anchor) = HostRenewalTrust::from_verified_checkpoint(&handoff.anchor) else {
            return false;
        };
        let config = anchor.configuration();
        let policy = config.roster.policy(config.duration);
        let chain = std::iter::once(anchor).chain(
            handoff
                .steps
                .iter()
                .filter_map(|step| HostRenewalTrust::from_verified_checkpoint(&step.checkpoint)),
        );
        let current = self.trust.configuration();
        let current = current.roster.policy(current.duration);
        if policy != current
            && !handoff.steps.iter().any(|step| {
                HostRenewalTrust::from_verified_checkpoint(&step.checkpoint).is_some_and(|trust| {
                    let config = trust.configuration();
                    config.roster.policy(config.duration) == current
                })
            })
        {
            return false;
        }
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
