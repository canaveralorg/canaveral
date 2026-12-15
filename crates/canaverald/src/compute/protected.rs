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
use canaveral_domain::{permanent_assignment, LeaseAdmission, LeaseBinding, PermanentWork};
use canaveral_supervisor::{
    AppliedPlacement, Config, DriverBinding, Event, FileStore, FirstPlacement, Outcome, Placement,
    PlacementAuthority, Request, Store as _, Target, Timing,
};
use canaveral_vm::{Driver, DriverError, InstanceHandle, RunRef, SupervisorToken, VmSpec, VmState};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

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

/// Compute's private record of one protected execution: the prepared
/// instance and every run the supervisor started for it.
#[derive(Default, Deserialize, Serialize)]
struct Launches {
    handle: Option<InstanceHandle>,
    runs: Vec<RunRef>,
}

/// The local supervisor settings of protected VM launches on this host.
pub struct ProtectedVmHost {
    installation: Uuid,
    host: Uuid,
    root: PathBuf,
    boot: Uuid,
    timing: Timing,
    timeout: Duration,
}

impl ProtectedVmHost {
    /// `boot` identifies this host boot's continuous clock, `timing` the
    /// supervisor's limits and `timeout` the bound of each driver call.
    pub fn new(
        installation: Uuid,
        host: Uuid,
        state_root: &Path,
        boot: Uuid,
        timing: Timing,
        timeout: Duration,
    ) -> std::io::Result<Self> {
        Ok(Self {
            installation,
            host,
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

    fn config(&self, work: PermanentWork) -> Config {
        Config {
            target: self.target(work),
            boot: self.boot,
            timing: self.timing,
            protected: true,
            has_other_node: true,
        }
    }

    /// Whether `admission` admits exactly `work` as a protected VM on this
    /// host and boot.
    pub fn admits(&self, admission: &LeaseAdmission, work: PermanentWork) -> bool {
        let execution = admission.execution;
        admission.binding == LeaseBinding::Vm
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
        let issued = SupervisorToken::issue();
        let first = FirstPlacement::from_verified_new_placement(
            AppliedPlacement {
                target,
                placement: Self::placement(admission, work),
            },
            issued,
        );
        let owner = match self.store(work).provision(first) {
            Ok(()) => issued,
            Err(canaveral_supervisor::RecordError::Io(error))
                if error.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                // Provisioned earlier but no instance was saved: resume with
                // the token the record already holds.
                let containment = self
                    .store(work)
                    .containment()
                    .map_err(|_| ProtectedRefusal::Storage)?;
                if containment.target != target {
                    return Err(ProtectedRefusal::Storage);
                }
                containment.supervisor_token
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
        let mut launches = self.launches(work)?;
        let instance = launches.handle.clone().ok_or(ProtectedRefusal::NotPlaced)?;
        let current = binding.dispatch(Event::Tick).report.inventory.state();
        if current != VmState::Stopped {
            // A live or uncertain run is never booted a second time.
            return Err(ProtectedRefusal::NotRunning(current));
        }
        let request = binding
            .record_placement_request()
            .map_err(|outcome| ProtectedRefusal::Supervisor(Some(outcome)))?;
        let authority = authorize(request).ok_or(ProtectedRefusal::Supervisor(None))?;
        match binding.dispatch(Event::Authority(&authority)).outcome {
            Some(Outcome::Accepted(_) | Outcome::Replay(_)) => {}
            outcome => return Err(ProtectedRefusal::Supervisor(outcome)),
        }
        let started = binding.dispatch(Event::Start);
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

    /// The runs Compute recorded for `work`.
    pub fn runs(&self, work: PermanentWork) -> Result<Vec<RunRef>, ProtectedRefusal> {
        Ok(self.launches(work)?.runs)
    }
}

#[cfg(test)]
mod tests {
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
            max_duration_ns: 20 * SECOND,
            initiation_real_ns: SECOND / 5,
            completion_host_ns: SECOND,
            lost_host_ns: 0,
            timer_quantum_ns: 1,
        })
        .unwrap();
        let host = ProtectedVmHost::new(
            INSTALLATION,
            HOST,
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
