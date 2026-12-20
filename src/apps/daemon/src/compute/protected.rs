//! Staged supervised launch of a protected VM. An admitted protected VM
//! execution and its resolved host spec become a run owned by the
//! host-side self-stop supervisor, in the order the protected container
//! start uses: issue a supervisor token, provision its record, prepare the
//! instance through the token-scoped driver, recover the binding, take
//! placement authority, then start paused, arm the deadline and resume.
//!
//! Routing VM dispatch here belongs to the host executor (CVRL-103); the
//! placement authority comes from the control client through `authorize`.

use super::journal;
use crate::control_renewal::{
    AuthorityEpoch, HostRenewalTrust, SupervisorHeartbeat, VerifiedRosterHandoff,
};
use canaveral_domain::{
    permanent_assignment, Collection, LeaseAdmission, LeaseBinding, PermanentKind,
    PermanentProtection, PermanentWork, ReplicaReport, ReplicaState, StopEvidence,
};
use canaveral_supervisor::{
    renewal::{ConfigurationInput, Heartbeat, Message, RenewalPolicy, VerifiedEnvelope},
    Admission, AppliedPlacement, Config, Dispatch, DriverBinding, Event, FileStore, FirstPlacement,
    Outcome, Placement, PlacementAuthority, Report, Request, Store as _, Target, Timing,
};
use canaveral_vm::{Driver, DriverError, InstanceHandle, RunRef, SupervisorToken, VmSpec, VmState};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{error::TryRecvError, Receiver};
use uuid::Uuid;

/// Linux service integration for starting and confining the QEMU watchdog.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod service {
    pub use canaveral_vm::qemu::{
        run_helper, vm_scope, SCOPE_BROKER_ENV, VM_SLICE, VM_SLICE_CGROUP,
    };
}

#[cfg(any(target_os = "linux", feature = "testing"))]
#[doc(hidden)]
pub mod session_device;

/// Why a protected launch did not proceed.
#[derive(Debug, Eq, PartialEq)]
pub enum ProtectedRefusal {
    /// The admission is not for a VM, or not for this execution and host.
    AdmissionMismatch,
    /// This execution already has a supervisor record: never a second boot.
    AlreadyPlaced,
    /// This execution has no supervisor record and prepared instance.
    NotPlaced,
    /// The Compute or supervisor state could not be read or written.
    Storage,
    Driver(DriverError),
    /// The supervisor refused, or placement authority was not granted.
    Supervisor(Option<Outcome>),
    /// The supervisor did not report the run as running.
    NotRunning(VmState),
}

/// Attachment and containment are separate results. Only the supervisor
/// report can establish whether the run actually stopped.
#[derive(Debug)]
#[must_use]
pub struct RenewalExit {
    pub attachment: Result<(), ProtectedRefusal>,
    pub report: Report,
}

/// Compute's private record of one protected execution: the prepared
/// instance and every run the supervisor started for it.
#[derive(Default, Deserialize, Serialize)]
struct Launches {
    handle: Option<InstanceHandle>,
    runs: Vec<RunRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserved: Option<ReservedStart>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct ReservedStart {
    heartbeat: Heartbeat,
    dispatched: bool,
}

/// The local supervisor settings of protected VM launches on this host.
pub struct ProtectedVmHost {
    installation: Uuid,
    host: Uuid,
    epoch: AuthorityEpoch,
    root: PathBuf,
    boot: Uuid,
    timing: Timing,
    timeout: Duration,
}

impl ProtectedVmHost {
    /// `epoch` is the host's own, from its locally verified control chain:
    /// admissions, rosters and records of any other epoch are refused.
    /// `boot` identifies this host boot's continuous clock, `timing` the
    /// supervisor's limits and `timeout` the bound of each driver call.
    pub fn new(
        installation: Uuid,
        host: Uuid,
        epoch: AuthorityEpoch,
        state_root: &Path,
        boot: Uuid,
        timing: Timing,
        timeout: Duration,
    ) -> std::io::Result<Self> {
        Ok(Self {
            installation,
            host,
            epoch,
            root: std::path::absolute(state_root)?
                .join("compute")
                .join("protected"),
            boot,
            timing,
            timeout,
        })
    }

    pub fn target(&self, work: PermanentWork) -> Target {
        Target {
            installation: self.installation,
            host: self.host,
            workload: permanent_assignment(work.object, work.replica),
        }
    }

    pub fn placement(admission: &LeaseAdmission, work: PermanentWork) -> Placement {
        Placement {
            epoch: admission.execution.epoch,
            incarnation: work.node().incarnation,
            generation: work.generation(),
        }
    }

    fn directory(&self, work: PermanentWork) -> PathBuf {
        self.root.join(format!(
            "{}-{}",
            permanent_assignment(work.object, work.replica),
            work.permit.id
        ))
    }

    fn store(&self, work: PermanentWork) -> FileStore {
        FileStore::new(self.directory(work).join("authority"))
    }

    fn launches_path(&self, work: PermanentWork) -> PathBuf {
        self.directory(work).join("launches.json")
    }

    fn launches(&self, work: PermanentWork) -> Result<Launches, ProtectedRefusal> {
        journal::read(&self.launches_path(work))
            .map(Option::unwrap_or_default)
            .map_err(|_| ProtectedRefusal::Storage)
    }

    fn lock_start(&self, work: PermanentWork) -> Result<std::fs::File, ProtectedRefusal> {
        // The journal creates this owner-only permit directory before launch.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.directory(work).join("start.lock"))
            .map_err(|_| ProtectedRefusal::Storage)?;
        file.try_lock().map_err(|_| ProtectedRefusal::Storage)?;
        Ok(file)
    }

    /// Recover the one request that could have received authority before
    /// dispatch. A retained reservation is never reconstructed or reused.
    /// Holding the launch lock rules out an owner still receiving its grant.
    pub fn abandoned_start(
        &self,
        work: PermanentWork,
    ) -> Result<Option<Heartbeat>, ProtectedRefusal> {
        if !self.accepts_work(work) {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        let _lock = self.lock_start(work)?;
        Ok(self
            .launches(work)?
            .reserved
            .filter(|start| !start.dispatched)
            .map(|start| start.heartbeat))
    }

    fn config(&self, work: PermanentWork) -> Config {
        Config {
            target: self.target(work),
            boot: self.boot,
            timing: self.timing,
            protected: true,
            has_other_node: true,
        }
    }

    fn accepts_work(&self, work: PermanentWork) -> bool {
        matches!(
            work.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Vm,
                ..
            }
        ) && work.replica == 0
            && work.permit.protection == PermanentProtection::Local
            && work.permit.reservation_revision.is_some()
            && work.permit.id != 0
            && work.generation() != 0
            && work.node().node_id == self.host
            && work.node().incarnation != 0
            && !self.boot.is_nil()
    }

    /// Whether `admission` admits exactly `work` as a protected VM on this
    /// host and boot.
    pub fn admits(&self, admission: &LeaseAdmission, work: PermanentWork) -> bool {
        let execution = admission.execution;
        self.accepts_work(work)
            && self.epoch.admits(execution.epoch)
            && !execution.execution_generation.is_nil()
            && !execution.boot_origin.is_nil()
            && execution.supervisor_origin != 0
            && admission.binding == LeaseBinding::Vm
            && admission.permit_id == work.permit.id
            && execution.installation_id == self.installation
            && execution.workload_id == permanent_assignment(work.object, work.replica)
            && execution.node == work.node()
            && execution.node.node_id == self.host
            && execution.generation == work.generation()
            && execution.boot_origin == self.boot
    }

    /// Issue the supervisor token, provision its record, then prepare the
    /// instance through the driver scoped by that token. An execution whose
    /// prepared instance is already recorded is refused: it is recovered,
    /// never placed again. A record without a saved instance (a prepare that
    /// failed, or a crash before the instance was saved) resumes with the
    /// recorded token: preparing the same instance again adopts the one
    /// already prepared, so a retry never orphans or duplicates it.
    pub fn place<D: Driver>(
        &self,
        driver: &D,
        admission: &LeaseAdmission,
        work: PermanentWork,
        spec: &VmSpec,
    ) -> Result<(), ProtectedRefusal> {
        if !self.admits(admission, work) {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        self.prepare(driver, work, spec, None)
    }

    /// Prepare a committed local VM permit under its verified control pin.
    /// No execution has been admitted yet. The driver receives no start
    /// request until control signs for the reserved generation.
    pub fn prepare_for_renewal<D: Driver>(
        &self,
        driver: &D,
        work: PermanentWork,
        spec: &VmSpec,
        trust: &HostRenewalTrust,
    ) -> Result<(), ProtectedRefusal> {
        let config = trust.configuration();
        if !self.accepts_work(work)
            || config.roster.installation != self.installation
            || !self.epoch.admits(config.roster.epoch)
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        self.prepare(driver, work, spec, Some(config))
    }

    fn renewal_config<'a>(
        &self,
        admission: &LeaseAdmission,
        work: PermanentWork,
        trust: &'a HostRenewalTrust,
    ) -> Result<ConfigurationInput<'a>, ProtectedRefusal> {
        let config = trust.configuration();
        self.check_renewal_context(admission, work, config)?;
        let policy = config.roster.policy(config.duration);
        if admission.roster.index != policy.roster.index
            || admission.roster.term != policy.roster.term
            || admission.roster.leader != policy.roster.leader
            || admission.voter_keys_digest != policy.voter_keys_digest
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        Ok(config)
    }

    fn check_renewal_context(
        &self,
        admission: &LeaseAdmission,
        work: PermanentWork,
        config: ConfigurationInput<'_>,
    ) -> Result<(), ProtectedRefusal> {
        if !self.admits(admission, work)
            || config.roster.installation != self.installation
            || config.roster.epoch != admission.execution.epoch
            || !admission.admission.is_valid()
            || !(admission.roster.is_valid() || admission.roster.is_genesis())
            || admission.roster.index > admission.admission.index
            || admission.required_revocation > admission.admission.index
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        Ok(())
    }

    fn prepare<D: Driver>(
        &self,
        driver: &D,
        work: PermanentWork,
        spec: &VmSpec,
        config: Option<ConfigurationInput<'_>>,
    ) -> Result<(), ProtectedRefusal> {
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(self.directory(work))
                .map_err(|_| ProtectedRefusal::Storage)?;
        }
        if self.launches(work)?.handle.is_some() {
            return Err(ProtectedRefusal::AlreadyPlaced);
        }
        let target = self.target(work);
        let first = |owner| {
            let first = FirstPlacement::from_verified_new_placement(
                AppliedPlacement {
                    target,
                    placement: Placement {
                        epoch: self.epoch.get(),
                        incarnation: work.node().incarnation,
                        generation: work.generation(),
                    },
                },
                owner,
            );
            match config {
                Some(config) => first
                    .with_renewal_configuration(config)
                    .map_err(|_| ProtectedRefusal::AdmissionMismatch),
                None => Ok(first),
            }
        };
        let issued = SupervisorToken::issue();
        let owner = match self.store(work).provision(first(issued)?) {
            Ok(()) => issued,
            Err(canaveral_supervisor::RecordError::Io(error))
                if error.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                // A failed prepare can only resume the untouched first record.
                // Containment alone authorizes stopping, never a new prepare.
                let saved = self
                    .store(work)
                    .load()
                    .map_err(|_| ProtectedRefusal::Storage)?;
                if saved != first(saved.supervisor_token)?.initial_record() {
                    return Err(ProtectedRefusal::AdmissionMismatch);
                }
                saved.supervisor_token
            }
            Err(_) => return Err(ProtectedRefusal::Storage),
        };
        let prepared = driver
            .for_supervisor(&owner)
            .prepare(target.workload, spec)
            .map_err(ProtectedRefusal::Driver)?;
        let launches = Launches {
            handle: Some(prepared.instance),
            runs: Vec::new(),
            reserved: None,
        };
        journal::save(&self.launches_path(work), &launches).map_err(|_| ProtectedRefusal::Storage)
    }

    /// Recover the supervisor binding of a placed execution from its
    /// persisted record and run `run` with it. A record that fails its
    /// recovery checks leaves the binding able to observe and stop a
    /// surviving run, never to start one.
    pub fn supervise<D: Driver + 'static, T>(
        &self,
        driver: Arc<D>,
        work: PermanentWork,
        run: impl FnOnce(&mut DriverBinding<'_, D, FileStore>) -> T,
    ) -> Result<T, ProtectedRefusal> {
        let handle = self
            .launches(work)?
            .handle
            .ok_or(ProtectedRefusal::NotPlaced)?;
        let mut store = self.store(work);
        let mut binding =
            DriverBinding::recover(driver, &mut store, handle, self.config(work), self.timeout)
                .map_err(|outcome| ProtectedRefusal::Supervisor(Some(outcome)))?;
        Ok(run(&mut binding))
    }

    /// Run the binding of a placed execution on its own thread.
    pub fn spawn<D: Driver + 'static, T: Send + 'static>(
        &self,
        driver: Arc<D>,
        work: PermanentWork,
        run: impl for<'store> FnOnce(DriverBinding<'store, D, FileStore>) -> T + Send + 'static,
    ) -> Result<std::thread::JoinHandle<Result<T, Outcome>>, ProtectedRefusal> {
        let handle = self
            .launches(work)?
            .handle
            .ok_or(ProtectedRefusal::NotPlaced)?;
        DriverBinding::spawn(
            driver,
            self.store(work),
            handle,
            self.config(work),
            self.timeout,
            run,
        )
        .map_err(|_| ProtectedRefusal::Storage)
    }

    /// Take placement authority for a new request of the binding and start
    /// the run: the supervisor starts it paused, arms its deadline and only
    /// then resumes it. The run is recorded in Compute's journal.
    pub fn launch<D: Driver + 'static>(
        &self,
        binding: &mut DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        authorize: impl FnOnce(Request) -> Option<PlacementAuthority>,
    ) -> Result<RunRef, ProtectedRefusal> {
        let (launches, instance) = self.stopped(binding, work, false)?;
        let request = binding
            .record_placement_request()
            .map_err(|outcome| ProtectedRefusal::Supervisor(Some(outcome)))?;
        let authority = authorize(request).ok_or(ProtectedRefusal::Supervisor(None))?;
        match binding.dispatch(Event::Authority(&authority)).outcome {
            Some(Outcome::Accepted(_) | Outcome::Replay(_)) => {}
            outcome => return Err(ProtectedRefusal::Supervisor(outcome)),
        }
        let started = binding.dispatch(Event::Start);
        self.record_start(work, launches, instance, started)
    }

    /// The callback contacts the authenticated placement server. It must
    /// check the reply's recipient and nonce independently of the signature.
    pub fn launch_with_renewal<D: Driver + 'static>(
        &self,
        binding: &mut DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        trust: &HostRenewalTrust,
        authorize: impl FnOnce(Heartbeat) -> Option<(LeaseAdmission, VerifiedEnvelope)>,
    ) -> Result<(RunRef, LeaseAdmission), ProtectedRefusal> {
        self.launch_renewable(binding, work, None, trust, authorize)
    }

    /// Use the execution generation reserved in the committed replacement receipt.
    pub fn launch_replacement_with_renewal<D: Driver + 'static>(
        &self,
        binding: &mut DriverBinding<'_, D, FileStore>,
        receipt: canaveral_domain::StatelessReplacement,
        trust: &HostRenewalTrust,
        authorize: impl FnOnce(Heartbeat) -> Option<(LeaseAdmission, VerifiedEnvelope)>,
    ) -> Result<(RunRef, LeaseAdmission), ProtectedRefusal> {
        self.launch_renewable(
            binding,
            receipt.work,
            Some(receipt.execution_generation),
            trust,
            authorize,
        )
    }

    fn launch_renewable<D: Driver + 'static>(
        &self,
        binding: &mut DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        generation: Option<Uuid>,
        trust: &HostRenewalTrust,
        authorize: impl FnOnce(Heartbeat) -> Option<(LeaseAdmission, VerifiedEnvelope)>,
    ) -> Result<(RunRef, LeaseAdmission), ProtectedRefusal> {
        let _lock = self.lock_start(work)?;
        let (mut launches, instance) = self.stopped(binding, work, true)?;
        let config = trust.configuration();
        if !self.accepts_work(work) || !self.epoch.admits(config.roster.epoch) {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        if launches.reserved.is_some() || !launches.runs.is_empty() {
            return Err(ProtectedRefusal::AlreadyPlaced);
        }
        binding
            .apply_renewal_configuration(Some(config))
            .map_err(|outcome| ProtectedRefusal::Supervisor(Some(outcome)))?;
        let (reserved, heartbeat) = binding
            .reserve_start_generation(generation)
            .map_err(|outcome| ProtectedRefusal::Supervisor(Some(outcome)))?;
        launches.reserved = Some(ReservedStart {
            heartbeat,
            dispatched: false,
        });
        journal::save(&self.launches_path(work), &launches)
            .map_err(|_| ProtectedRefusal::Storage)?;
        let (admission, envelope) =
            authorize(heartbeat).ok_or(ProtectedRefusal::Supervisor(None))?;
        self.renewal_config(&admission, work, trust)?;
        let Message::Grant(grant) = envelope.message() else {
            return Err(ProtectedRefusal::AdmissionMismatch);
        };
        let target = self.target(work);
        let placement = Self::placement(&admission, work);
        if grant.heartbeat != heartbeat
            || heartbeat.execution.target != target
            || heartbeat.execution.placement != placement
            || admission.execution.execution_generation != heartbeat.execution.generation
            || admission.execution.supervisor_origin != heartbeat.request.origin.supervisor
            || admission.execution.boot_origin != heartbeat.request.origin.boot
            || grant.renewal.index <= admission.admission.index
            || grant.renewal.term < admission.admission.term
            || grant.required_revocation != 0
            || admission.required_revocation != 0
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        launches.reserved = Some(ReservedStart {
            heartbeat,
            dispatched: true,
        });
        journal::save(&self.launches_path(work), &launches)
            .map_err(|_| ProtectedRefusal::Storage)?;
        let started = binding.start_reserved(
            reserved,
            envelope,
            AppliedPlacement { target, placement },
            Admission {
                target,
                placement,
                admitted: true,
                required_revocation: 0,
                applied_revocation: 0,
            },
        );
        let run = self.record_start(work, launches, instance, started)?;
        Ok((run, admission))
    }

    fn stopped<D: Driver + 'static>(
        &self,
        binding: &mut DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        renewable: bool,
    ) -> Result<(Launches, InstanceHandle), ProtectedRefusal> {
        let launches = self.launches(work)?;
        let instance = launches.handle.clone().ok_or(ProtectedRefusal::NotPlaced)?;
        let expected = AppliedPlacement {
            target: self.target(work),
            placement: Placement {
                epoch: self.epoch.get(),
                incarnation: work.node().incarnation,
                generation: work.generation(),
            },
        };
        if !binding.bound_to(&instance, &self.store(work))
            || !binding.matches_placement(expected, renewable)
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        let current = binding.dispatch(Event::Tick).report.inventory.state();
        if current != VmState::Stopped {
            // A live or uncertain run is never booted a second time.
            return Err(ProtectedRefusal::NotRunning(current));
        }
        Ok((launches, instance))
    }

    fn record_start(
        &self,
        work: PermanentWork,
        mut launches: Launches,
        instance: InstanceHandle,
        started: Dispatch,
    ) -> Result<RunRef, ProtectedRefusal> {
        let state = started.report.inventory.state();
        match (state, started.report.inventory.generation()) {
            (VmState::Running, Some(generation)) => {
                let run = RunRef {
                    instance,
                    generation,
                };
                if !launches.runs.contains(&run) {
                    launches.runs.push(run.clone());
                    journal::save(&self.launches_path(work), &launches)
                        .map_err(|_| ProtectedRefusal::Storage)?;
                }
                Ok(run)
            }
            _ => Err(started
                .outcome
                .map_or(ProtectedRefusal::NotRunning(state), |outcome| {
                    ProtectedRefusal::Supervisor(Some(outcome))
                })),
        }
    }

    /// Run on the owning thread after launch, with a fresh, verified control
    /// admission for the live execution. This never starts a VM.
    ///
    /// Dispatch at most one message between ticks. When the transport goes
    /// away, keep supervising until the existing arm expires. Return any
    /// unresolved stop to the owner for further observation and escalation.
    pub fn drive_renewals<D: Driver + 'static>(
        &self,
        binding: &mut DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        admission: &LeaseAdmission,
        trust: &HostRenewalTrust,
        messages: Receiver<SupervisorHeartbeat>,
    ) -> RenewalExit {
        let generation = binding.report().inventory.generation();
        let attachment = self.attach_renewals(binding, work, admission, trust);
        let mut pending = attachment.as_ref().ok().copied().flatten();
        // Refusing a transport must not abandon the VM. Drop the receiver
        // immediately, then keep ticking the binding we actually own.
        let mut inbox = attachment.is_ok().then_some(messages);
        let report = loop {
            let tick = binding.dispatch(Event::Tick);
            let report = tick.report;
            if tick.outcome.is_some()
                || report.inventory.state() != VmState::Running
                || report.inventory.generation() != generation
            {
                break report;
            }
            let Some(arm) = report.inventory.armed() else {
                break report;
            };
            if let Some(receiver) = &mut inbox {
                match receiver.try_recv() {
                    Ok(SupervisorHeartbeat::Activate { handoff, reply }) => {
                        let activated =
                            Self::activate_roster(binding, &handoff, pending, self.epoch).and_then(
                                |()| binding.check_renewal_admission(admission.required_revocation),
                            );
                        if activated.is_ok() {
                            pending = None;
                        } else if pending.is_some() {
                            let _ = binding.apply_renewal_configuration(None);
                        }
                        let _ = reply.send(activated);
                        continue;
                    }
                    Ok(message) => {
                        message.dispatch(&mut binding.renewal_client());
                        continue;
                    }
                    Err(TryRecvError::Disconnected) => inbox = None,
                    Err(TryRecvError::Empty) => {}
                }
            }
            // Limit transport latency and re-sample the suspend-counting
            // driver clock. Wall time alone never determines lease expiry.
            let remaining = arm.deadline.due.0.saturating_sub(report.clock_floor.0);
            std::thread::sleep(Duration::from_nanos(remaining).min(Duration::from_millis(50)));
        };
        let attachment = attachment.and_then(|_| {
            if pending.is_some() {
                Err(ProtectedRefusal::Supervisor(Some(
                    Outcome::WrongRenewalPolicy,
                )))
            } else {
                Ok(())
            }
        });
        RenewalExit { attachment, report }
    }

    fn activate_roster<D: Driver + 'static>(
        binding: &mut DriverBinding<'_, D, FileStore>,
        handoff: &VerifiedRosterHandoff,
        pending: Option<RenewalPolicy>,
        epoch: AuthorityEpoch,
    ) -> Result<(), Outcome> {
        let path = handoff.anchored_path(binding.pinned_renewal_policy(), epoch)?;
        let destination = path
            .last()
            .ok_or(Outcome::WrongRenewalPolicy)?
            .configuration();
        let policy = destination.roster.policy(destination.duration);
        if pending.is_some_and(|expected| {
            policy != expected && policy.roster.index <= expected.roster.index
        }) {
            return Err(Outcome::WrongRenewalPolicy);
        }
        if let [current] = path {
            return binding.apply_renewal_configuration(Some(current.configuration()));
        }
        for pair in path.windows(2) {
            binding
                .activate_renewal_configuration(pair[0].configuration(), pair[1].configuration())?;
        }
        Ok(())
    }

    fn attach_renewals<D: Driver + 'static>(
        &self,
        binding: &mut DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        admission: &LeaseAdmission,
        trust: &HostRenewalTrust,
    ) -> Result<Option<RenewalPolicy>, ProtectedRefusal> {
        let config = trust.configuration();
        self.check_renewal_context(admission, work, config)?;
        if self.owned_run(binding, work, admission)?.inventory.state() != VmState::Running {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        let policy = config.roster.policy(config.duration);
        let wrong_policy = || ProtectedRefusal::Supervisor(Some(Outcome::WrongRenewalPolicy));
        let pinned = binding.pinned_renewal_policy().ok_or_else(wrong_policy)?;
        if pinned.roster.index > policy.roster.index {
            return Err(wrong_policy());
        }
        if admission.roster.index >= policy.roster.index {
            self.renewal_config(admission, work, trust)?;
        }
        if pinned.roster.index < policy.roster.index {
            // The verified checkpoint says where to catch up. Only a signed
            // path from the durable pin may advance it. The owning loop can
            // receive that path while the original watchdog remains armed.
            binding
                .apply_renewal_configuration(None)
                .map_err(|outcome| ProtectedRefusal::Supervisor(Some(outcome)))?;
            return Ok(Some(policy));
        }
        binding
            .apply_renewal_configuration(Some(config))
            .and_then(|()| binding.check_renewal_admission(admission.required_revocation))
            .map(|()| None)
            .map_err(|outcome| {
                // Withdraw the transient input. A conflicting applied roster
                // still disables renewal durably in the supervisor.
                let _ = binding.apply_renewal_configuration(None);
                ProtectedRefusal::Supervisor(Some(outcome))
            })
    }

    fn owned_run<D: Driver + 'static>(
        &self,
        binding: &DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        admission: &LeaseAdmission,
    ) -> Result<Report, ProtectedRefusal> {
        let execution = admission.execution;
        let report = binding.report();
        let launches = self.launches(work)?;
        let instance = launches.handle.ok_or(ProtectedRefusal::NotPlaced)?;
        let run = RunRef {
            instance,
            generation: execution.execution_generation,
        };
        if !binding.bound_to(&run.instance, &self.store(work))
            || launches.runs.last() != Some(&run)
            || report.target != self.target(work)
            || report.placement != Some(Self::placement(admission, work))
            || report.origin.boot != execution.boot_origin
            || report.origin.supervisor != execution.supervisor_origin
            || report.inventory.generation() != Some(run.generation)
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        Ok(report)
    }

    /// Build a terminal report only for an irreversible, generation-matched
    /// halt on the owning thread. The caller supplies the last committed
    /// report for this permit from Control, or None if no report exists.
    /// Ok(None) requires continued supervision. Expiry or a closed mailbox
    /// alone cannot authorize release. Control must still commit the report.
    pub fn confirmed_stop<D: Driver + 'static>(
        &self,
        binding: &DriverBinding<'_, D, FileStore>,
        work: PermanentWork,
        admission: &LeaseAdmission,
        previous: Option<&ReplicaReport>,
    ) -> Result<Option<ReplicaReport>, ProtectedRefusal> {
        if !self.admits(admission, work)
            || previous.is_some_and(|prior| {
                prior.permit_id != work.permit.id
                    || prior.replica != work.replica
                    || prior.generation != work.generation()
            })
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        let report = self.owned_run(binding, work, admission)?;
        if report.inventory.state() != VmState::Stopped
            || report.inventory.last_execution_by().is_none()
            || report.inventory.uncertain().is_some()
            || !report.superseded.is_empty()
        {
            return Ok(None);
        }
        Ok(Some(ReplicaReport {
            permit_id: work.permit.id,
            replica: work.replica,
            generation: work.generation(),
            sequence: previous.map_or(1, |prior| prior.sequence.saturating_add(1)),
            state: ReplicaState::Stopped,
            exits: previous.map_or(1, |prior| {
                if prior.state == ReplicaState::Stopped {
                    prior.exits.max(1)
                } else {
                    prior.exits.saturating_add(1)
                }
            }),
            restarts: previous.map_or(0, |prior| prior.restarts),
            stop_evidence: Some(StopEvidence::ExitConfirmed),
        }))
    }

    /// The runs Compute recorded for `work`.
    pub fn runs(&self, work: PermanentWork) -> Result<Vec<RunRef>, ProtectedRefusal> {
        Ok(self.launches(work)?.runs)
    }

    #[cfg(feature = "testing")]
    fn fixture_instance<'a>(
        &self,
        driver: &'a dyn Driver,
        work: PermanentWork,
    ) -> Result<(Box<dyn Driver + 'a>, InstanceHandle), ProtectedRefusal> {
        let target = self.target(work);
        let owner = self
            .store(work)
            .load()
            .map_err(|_| ProtectedRefusal::Storage)?;
        if !self.accepts_work(work)
            || owner.target != target
            || !self.epoch.admits(owner.placement.epoch)
            || owner.placement.incarnation != work.node().incarnation
            || owner.placement.generation != work.generation()
        {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        let scoped = driver.for_supervisor(&owner.supervisor_token);
        let handle = self
            .launches(work)?
            .handle
            .ok_or(ProtectedRefusal::NotPlaced)?;
        if handle.id != target.workload || handle.installation != target.installation {
            return Err(ProtectedRefusal::AdmissionMismatch);
        }
        Ok((scoped, handle))
    }

    /// Read live driver state without ticking the supervisor or exporting its token.
    #[cfg(feature = "testing")]
    pub fn observe_fixture(
        &self,
        driver: &dyn Driver,
        work: PermanentWork,
    ) -> Result<canaveral_vm::Observation, ProtectedRefusal> {
        let (scoped, handle) = self.fixture_instance(driver, work)?;
        scoped.observe(&handle).map_err(ProtectedRefusal::Driver)
    }

    /// Dispose of a private test instance after the owning binding has exited.
    /// Never turn fixture cleanup into a terminal report or expose the token.
    #[cfg(feature = "testing")]
    pub fn dispose_fixture(
        &self,
        driver: &dyn Driver,
        work: PermanentWork,
    ) -> Result<(), ProtectedRefusal> {
        let (scoped, handle) = self.fixture_instance(driver, work)?;
        let observed = scoped.observe(&handle).map_err(ProtectedRefusal::Driver)?;
        if observed.state != VmState::Stopped {
            // Launch may have succeeded before Compute could journal the run.
            // Stop only the generation observed on this token-scoped instance.
            let run = RunRef {
                instance: handle.clone(),
                generation: observed
                    .generation
                    .ok_or(ProtectedRefusal::AdmissionMismatch)?,
            };
            if scoped.force_stop(&run).map_err(ProtectedRefusal::Driver)?
                != canaveral_vm::StopOutcome::Stopped
            {
                return Err(ProtectedRefusal::Driver(DriverError::OutcomeUnknown(
                    canaveral_vm::ErrorCode::CannotVerifyWorkloadStop,
                )));
            }
        }
        scoped.destroy(&handle).map_err(ProtectedRefusal::Driver)
    }
}

#[cfg(test)]
mod tests {
    mod control;
    mod renewal;
    use super::*;
    use crate::compute::fake::work;
    use canaveral_domain::{LeasePosition, ProtectedExecution, LEASE_EPOCH};
    use canaveral_supervisor::{Admission, Grant, TimingLimits};
    use canaveral_vm::testing::{Injection, MemoryDriver, Operation};
    use canaveral_vm::{
        Architecture, Boot, BootDisk, ErrorCode, Network, Observation, StopOutcome,
    };

    const SECOND: u64 = 1_000_000_000;
    const INSTALLATION: Uuid = Uuid::from_u128(100);
    const HOST: Uuid = Uuid::from_u128(101);
    const BOOT: Uuid = Uuid::from_u128(77);

    struct Rig {
        memory: MemoryDriver,
        host: ProtectedVmHost,
        work: PermanentWork,
        admission: LeaseAdmission,
        directory: tempfile::TempDir,
    }

    fn rig() -> Rig {
        let directory = tempfile::tempdir().unwrap();
        let timing = Timing::new(TimingLimits {
            fast_rate_ppm: 1_000_000,
            max_duration_ns: canaveral_domain::LEASE_DURATION_NS,
            initiation_real_ns: SECOND / 5,
            completion_host_ns: SECOND,
            lost_host_ns: 0,
            timer_quantum_ns: 1,
        })
        .unwrap();
        let host = ProtectedVmHost::new(
            INSTALLATION,
            HOST,
            crate::control_renewal::AuthorityEpoch::BOOTSTRAP,
            directory.path(),
            BOOT,
            timing,
            Duration::from_secs(2),
        )
        .unwrap();
        let work = work(2, 7);
        let position = LeasePosition {
            term: 1,
            index: 1,
            leader: HOST,
        };
        let admission = LeaseAdmission {
            execution: ProtectedExecution {
                installation_id: INSTALLATION,
                workload_id: permanent_assignment(work.object, work.replica),
                node: work.node(),
                generation: work.generation(),
                execution_generation: Uuid::from_u128(8),
                epoch: LEASE_EPOCH,
                boot_origin: BOOT,
                supervisor_origin: 1,
            },
            binding: LeaseBinding::Vm,
            permit_id: work.permit.id,
            admission: position,
            required_revocation: 0,
            roster: position,
            voter_keys_digest: [0; 32],
        };
        Rig {
            memory: MemoryDriver::new(INSTALLATION),
            host,
            work,
            admission,
            directory,
        }
    }

    fn spec() -> VmSpec {
        VmSpec {
            architecture: Architecture::Aarch64,
            vcpus: 1,
            memory_mib: 512,
            disk: BootDisk {
                base: "base.img".into(),
                sha256: [1; 32],
            },
            boot: Boot::Efi,
            network: Network::Isolated,
            serial_log: false,
            agent_channel: true,
            additional_devices: vec![],
        }
    }

    impl Rig {
        /// The placement authority the control client would verify.
        fn authority(&self, request: Request, duration_ns: u64) -> PlacementAuthority {
            let target = self.host.target(self.work);
            let placement = ProtectedVmHost::placement(&self.admission, self.work);
            PlacementAuthority::from_verified(
                Grant {
                    target,
                    placement,
                    request,
                    duration_ns,
                },
                AppliedPlacement { target, placement },
                Admission {
                    target,
                    placement,
                    admitted: true,
                    applied_revocation: 0,
                    required_revocation: 0,
                },
            )
        }

        fn place(&self) {
            self.host
                .place(&self.memory, &self.admission, self.work, &spec())
                .unwrap();
        }

        fn launch(&self) -> RunRef {
            self.place();
            self.supervise(|binding| self.launch_with(binding)).unwrap()
        }

        fn launch_with(
            &self,
            binding: &mut DriverBinding<'_, MemoryDriver, FileStore>,
        ) -> Result<RunRef, ProtectedRefusal> {
            self.host.launch(binding, self.work, |request| {
                Some(self.authority(request, 10 * SECOND))
            })
        }

        fn supervise<T>(
            &self,
            run: impl FnOnce(&mut DriverBinding<'_, MemoryDriver, FileStore>) -> T,
        ) -> T {
            self.host
                .supervise(Arc::new(self.memory.clone()), self.work, run)
                .unwrap()
        }

        fn token(&self) -> SupervisorToken {
            self.host
                .store(self.work)
                .containment()
                .unwrap()
                .supervisor_token
        }

        fn physical(&self, run: &RunRef) -> Observation {
            self.memory
                .scoped(&self.token())
                .observe(&run.instance)
                .unwrap()
        }
    }

    #[cfg(feature = "testing")]
    #[test]
    fn fixture_cleanup_recovers_an_unjournaled_run_only_for_its_placement() {
        let rig = rig();
        let run = rig.launch();
        let mut launches = rig.host.launches(rig.work).unwrap();
        launches.runs.clear();
        journal::save(&rig.host.launches_path(rig.work), &launches).unwrap();
        let mut stale = rig.work;
        stale.permit.generation += 1;
        assert_eq!(
            rig.host.dispose_fixture(&rig.memory, stale),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        let mut other = rig.work;
        other.permit.node.incarnation += 1;
        assert_eq!(
            rig.host.observe_fixture(&rig.memory, other),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        assert_eq!(
            rig.host.observe_fixture(&rig.memory, rig.work).unwrap(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        rig.host.dispose_fixture(&rig.memory, rig.work).unwrap();
        assert!(rig.memory.list().unwrap().is_empty());
        assert!(rig.host.runs(rig.work).unwrap().is_empty());
    }

    #[test]
    fn a_launch_runs_under_the_supervisor_and_refuses_unowned_kills() {
        let rig = rig();
        let run = rig.launch();
        assert_eq!(
            rig.physical(&run),
            Observation::new(VmState::Running, Some(run.generation))
        );
        assert_eq!(rig.host.runs(rig.work).unwrap(), vec![run.clone()]);
        // An unscoped handle cannot stop, start or arm the protected run.
        let refused = DriverError::Refused(ErrorCode::SupervisorTokenRequired);
        assert_eq!(rig.memory.force_stop(&run), Err(refused));
        assert_eq!(rig.memory.start_paused(&run.instance), Err(refused));
        assert_eq!(rig.memory.pause(&run), Err(refused));
        // Another supervisor's token is refused too.
        assert_eq!(
            rig.memory
                .scoped(&SupervisorToken::issue())
                .force_stop(&run),
            Err(DriverError::Refused(ErrorCode::SupervisorTokenMismatch))
        );
        assert_eq!(rig.physical(&run).state, VmState::Running);
    }

    #[test]
    fn an_expired_watchdog_deadline_stops_the_run_and_nothing_resumes_it() {
        let rig = rig();
        rig.place();
        let (run, state) = rig.supervise(|binding| {
            let run = rig.launch_with(binding).unwrap();
            rig.memory.advance(Duration::from_secs(40));
            let tick = binding.dispatch(Event::Tick);
            // A start without fresh placement authority never resumes it.
            let start = binding.dispatch(Event::Start);
            assert_eq!(start.report.inventory.state(), VmState::Stopped);
            (run, tick.report.inventory.state())
        });
        assert_eq!(state, VmState::Stopped);
        assert_eq!(rig.physical(&run).state, VmState::Stopped);
        let scoped = rig.memory.scoped(&rig.token());
        assert_eq!(
            scoped.resume(&run),
            Err(DriverError::Refused(ErrorCode::InstanceIsStopped))
        );
    }

    #[test]
    fn a_host_admits_and_issues_only_in_its_own_epoch() {
        let mut rig = rig();
        let mut admission = rig.admission;
        assert!(rig.host.admits(&admission, rig.work));
        for epoch in [0, 2] {
            admission.execution.epoch = epoch;
            assert!(!rig.host.admits(&admission, rig.work));
        }
        // After recovery the host serves epoch 2 and refuses epoch 1 authority.
        rig.host.epoch = AuthorityEpoch::new(2).unwrap();
        assert!(rig.host.admits(&admission, rig.work));
        admission.execution.epoch = LEASE_EPOCH;
        assert_eq!(
            rig.host.place(&rig.memory, &admission, rig.work, &spec()),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        let control = control::Control::new();
        assert_eq!(
            rig.host
                .prepare_for_renewal(&rig.memory, rig.work, &spec(), &control.trust),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        assert!(rig.host.runs(rig.work).unwrap().is_empty());
    }

    #[test]
    fn a_stale_deadline_epoch_is_refused() {
        let rig = rig();
        let run = rig.launch();
        let scoped = rig.memory.scoped(&rig.token());
        let later = scoped
            .continuous_now()
            .unwrap()
            .checked_add(Duration::from_secs(60))
            .unwrap();
        assert_eq!(
            scoped.arm_deadline(&run, later, LEASE_EPOCH - 1),
            Err(DriverError::Refused(ErrorCode::DeadlineEpochStale))
        );
        assert_eq!(rig.physical(&run).state, VmState::Running);
    }

    #[test]
    fn a_placed_execution_never_boots_twice() {
        let rig = rig();
        rig.place();
        let (run, again) = rig.supervise(|binding| {
            let run = rig.launch_with(binding).unwrap();
            (run, rig.launch_with(binding))
        });
        assert_eq!(
            rig.host
                .place(&rig.memory, &rig.admission, rig.work, &spec()),
            Err(ProtectedRefusal::AlreadyPlaced)
        );
        assert_eq!(again, Err(ProtectedRefusal::NotRunning(VmState::Running)));
        assert_eq!(
            rig.memory.scoped(&rig.token()).start_paused(&run.instance),
            Err(DriverError::Refused(ErrorCode::InstanceAlreadyRunning))
        );
        assert_eq!(rig.host.runs(rig.work).unwrap(), vec![run.clone()]);
        assert_eq!(rig.memory.list().unwrap().len(), 1);
        assert_eq!(rig.physical(&run).generation, Some(run.generation));
    }

    #[test]
    fn a_failed_prepare_leaves_the_execution_placeable() {
        let rig = rig();
        let refused = DriverError::Refused(ErrorCode::UnsupportedOrInvalidVmSpec);
        rig.memory
            .inject(Operation::Prepare, Injection::Before, refused);
        assert_eq!(
            rig.host
                .place(&rig.memory, &rig.admission, rig.work, &spec()),
            Err(ProtectedRefusal::Driver(refused))
        );
        assert!(rig.memory.list().unwrap().is_empty());
        let token = rig.token();
        // The retry resumes the provisioned record and its token.
        rig.place();
        assert_eq!(rig.token(), token);
        let run = rig.supervise(|binding| rig.launch_with(binding)).unwrap();
        assert_eq!(rig.physical(&run).state, VmState::Running);
        assert_eq!(rig.memory.list().unwrap().len(), 1);
        assert_eq!(
            rig.host
                .place(&rig.memory, &rig.admission, rig.work, &spec()),
            Err(ProtectedRefusal::AlreadyPlaced)
        );
    }

    #[test]
    fn an_instance_prepared_but_never_saved_is_adopted() {
        let rig = rig();
        // The instance is prepared, then the call fails as a crash before
        // its handle reached `launches.json` would.
        let lost = DriverError::Refused(ErrorCode::InstanceStopIsInProgress);
        rig.memory
            .inject(Operation::Prepare, Injection::After, lost);
        assert_eq!(
            rig.host
                .place(&rig.memory, &rig.admission, rig.work, &spec()),
            Err(ProtectedRefusal::Driver(lost))
        );
        let orphan = rig.memory.list().unwrap();
        assert_eq!(orphan.len(), 1);
        assert!(rig.host.runs(rig.work).unwrap().is_empty());
        rig.place();
        let run = rig.supervise(|binding| rig.launch_with(binding)).unwrap();
        assert_eq!(run.instance, orphan[0].instance);
        assert_eq!(rig.memory.list().unwrap(), orphan);
        assert_eq!(rig.physical(&run).state, VmState::Running);
    }

    #[test]
    fn a_repeated_stop_of_an_expired_run_stays_stopped() {
        let rig = rig();
        let run = rig.launch();
        rig.memory.advance(Duration::from_secs(40));
        let scoped = rig.memory.scoped(&rig.token());
        assert_eq!(scoped.force_stop(&run), Ok(StopOutcome::Stopped));
        assert_eq!(scoped.force_stop(&run), Ok(StopOutcome::Stopped));
        let states = rig.supervise(|binding| {
            [
                binding.dispatch(Event::Tick).report.inventory.state(),
                binding.dispatch(Event::Tick).report.inventory.state(),
            ]
        });
        assert_eq!(states, [VmState::Stopped, VmState::Stopped]);
        assert_eq!(rig.physical(&run).state, VmState::Stopped);
    }

    #[test]
    fn a_reloaded_supervisor_record_relaunches_only_with_fresh_authority() {
        let rig = rig();
        let run = rig.launch();
        // A restarted supervisor fences the run it recovers from disk.
        let reloaded = rig
            .host
            .spawn(Arc::new(rig.memory.clone()), rig.work, |mut binding| {
                let report = binding.dispatch(Event::Tick).report;
                (report.inventory.state(), report.inventory.generation())
            })
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        assert_eq!(reloaded, (VmState::Stopped, Some(run.generation)));
        assert_eq!(rig.physical(&run).state, VmState::Stopped);
        // A start without fresh authority does nothing; with it, the same
        // instance runs again under a new generation.
        let restarted = rig.supervise(|binding| {
            assert_eq!(
                binding.dispatch(Event::Start).report.inventory.state(),
                VmState::Stopped
            );
            rig.launch_with(binding).unwrap()
        });
        assert_eq!(restarted.instance, run.instance);
        assert_ne!(restarted.generation, run.generation);
        assert_eq!(
            rig.host.runs(rig.work).unwrap(),
            vec![run, restarted.clone()]
        );
        assert_eq!(rig.memory.list().unwrap().len(), 1);
        assert_eq!(rig.physical(&restarted).state, VmState::Running);
    }

    #[test]
    fn a_refused_record_may_only_stop_a_surviving_run() {
        let rig = rig();
        let run = rig.launch();
        // The record still decodes, but its placement receipt is gone.
        let authority = rig.host.directory(rig.work).join("authority.placed");
        std::fs::remove_file(authority).unwrap();
        let (stopped, relaunch) = rig.supervise(|binding| {
            let tick = binding.dispatch(Event::Tick).report.inventory.state();
            (tick, rig.launch_with(binding))
        });
        assert_ne!(stopped, VmState::Running);
        assert!(relaunch.is_err());
        assert_eq!(rig.physical(&run).state, VmState::Stopped);
        assert_eq!(rig.host.runs(rig.work).unwrap(), vec![run]);
    }

    #[test]
    fn an_admission_for_another_execution_is_refused() {
        let rig = rig();
        let mut container = rig.admission;
        container.binding = LeaseBinding::Container {
            work: rig.work,
            launch: canaveral_domain::Fingerprint::of(b"container"),
        };
        let mut permit = rig.admission;
        permit.permit_id += 1;
        let mut boot = rig.admission;
        boot.execution.boot_origin = Uuid::from_u128(78);
        for admission in [container, permit, boot] {
            assert_eq!(
                rig.host.place(&rig.memory, &admission, rig.work, &spec()),
                Err(ProtectedRefusal::AdmissionMismatch)
            );
        }
        assert!(rig.memory.list().unwrap().is_empty());
        assert!(!rig.directory.path().join("compute").exists());
    }
}
