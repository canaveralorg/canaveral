use super::*;
use canaveral_domain::{EphemeralLease, EphemeralSpec, NetworkAccess, Resources};
use canaveral_vm::{
    testing::{Injection, MemoryDriver, Operation},
    BootDisk, ErrorCode, Limits,
};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct FakeProvider {
    engine: MemoryDriver,
    kvm: bool,
    preparation: Arc<Mutex<Option<(VmSpec, u64, SupervisorToken)>>>,
}

impl Provider for FakeProvider {
    fn probe(&self) -> canaveral_vm::Result<Probe> {
        let mut probe = self.engine.probe()?;
        probe.accelerator_present = self.kvm;
        probe.architectures = vec![Architecture::Aarch64];
        probe.limits = Limits {
            vcpus: 4,
            memory_mib: 2048,
        };
        Ok(probe)
    }

    fn now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        self.engine.continuous_now()
    }

    fn scoped(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_> {
        self.engine.for_supervisor(owner)
    }

    fn prepare(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
        spec: &VmSpec,
        disk_bytes: u64,
    ) -> canaveral_vm::Result<InstanceHandle> {
        let prepared = self.engine.scoped(owner).prepare(id, spec)?;
        *self.preparation.lock().unwrap() = Some((spec.clone(), disk_bytes, *owner));
        Ok(prepared.instance)
    }

    fn start_paused(
        &self,
        instance: &InstanceHandle,
        owner: &SupervisorToken,
        due: ContinuousInstant,
    ) -> canaveral_vm::Result<RunRef> {
        let driver = self.engine.scoped(owner);
        let result = driver.start_paused(instance);
        // Model the initial timer already installed when the launch reply is lost.
        let observed = driver.observe(instance)?;
        if let (VmState::Paused, Some(generation)) = (observed.state, observed.generation) {
            driver.arm_deadline(
                &RunRef {
                    instance: instance.clone(),
                    generation,
                },
                due,
                0,
            )?;
        }
        result
    }

    fn recover_for_cleanup(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
    ) -> canaveral_vm::Result<Option<InstanceHandle>> {
        let live = self
            .engine
            .list()?
            .into_iter()
            .find(|p| p.instance.id == id);
        let pending = self
            .engine
            .pending_removals()?
            .into_iter()
            .find(|handle| handle.id == id);
        if live.is_some() || pending.is_some() {
            if self
                .preparation
                .lock()
                .unwrap()
                .as_ref()
                .map(|(_, _, issued)| issued)
                != Some(owner)
            {
                return Err(DriverError::Refused(ErrorCode::SupervisorTokenMismatch));
            }
            if let Some(pending) = pending {
                self.engine.scoped(owner).destroy(&pending)?;
            }
        }
        Ok(live.map(|p| p.instance))
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    provider: FakeProvider,
    request: EphemeralRequest,
}

impl Fixture {
    fn new() -> Self {
        let node = NodeActor {
            node_id: Uuid::new_v4(),
            incarnation: 2,
        };
        Self {
            directory: tempfile::tempdir().unwrap(),
            provider: FakeProvider {
                engine: MemoryDriver::new(Uuid::new_v4()),
                kvm: true,
                preparation: Default::default(),
            },
            request: EphemeralRequest {
                id: Uuid::new_v4(),
                generation: 1,
                project: ProjectScope {
                    organisation_id: Uuid::new_v4(),
                    project_id: Uuid::new_v4(),
                },
                spec: EphemeralSpec {
                    kind: EphemeralKind::LinuxSandbox,
                    architecture: "aarch64".into(),
                    workload_kind: WorkloadKind::General,
                    image: "alpine/dev".into(),
                    image_source: ImageSource::Installation,
                    resources: Resources {
                        cpu_millicores: 2000,
                        memory_bytes: 256 * MIB,
                        disk_bytes: 64 * MIB,
                        gpu_memory_bytes: 0,
                    },
                    duration_seconds: 10,
                    access: Default::default(),
                    priority: 1,
                    preemptible: true,
                    queue_deadline: 100,
                },
                created_at: 1,
                sequence: 1,
                submitted_turn: 1,
                version: 3,
                state: EphemeralState::Admitted,
                refusal: None,
                lease: Some(EphemeralLease {
                    id: Uuid::new_v4(),
                    node,
                    admitted_at: 10,
                    deadline: 20,
                    max_deadline: 100,
                    notice_deadline: None,
                    notice_from: None,
                    notice_hold: None,
                    ended_as: None,
                    fenced: false,
                }),
            },
        }
    }

    fn runtime(&self) -> LinuxMicroVm {
        LinuxMicroVm::new(
            self.directory.path().join("leases"),
            self.request.lease.unwrap().node,
            vec![InstallationImage {
                project: self.request.project,
                name: self.request.spec.image.clone(),
                architecture: Architecture::Aarch64,
                media: ResolvedBoot {
                    disk: BootDisk {
                        base: "/images/raw".into(),
                        sha256: [1; 32],
                    },
                    boot: Boot::Kernel {
                        kernel: "/images/kernel".into(),
                        initrd: None,
                        command_line: "quiet".into(),
                    },
                },
            }],
            Box::new(self.provider.clone()),
        )
        .unwrap()
    }

    fn instance(&self) -> InstanceHandle {
        self.provider.engine.list().unwrap().remove(0).instance
    }

    fn observe(&self) -> canaveral_vm::Observation {
        let owner = self
            .provider
            .preparation
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .2;
        self.provider
            .engine
            .scoped(&owner)
            .observe(&self.instance())
            .unwrap()
    }

    fn expire(&mut self) {
        self.request.version += 1;
        self.request.state = EphemeralState::Expired;
    }
}

fn apply(
    runtime: &LinuxMicroVm,
    request: &EphemeralRequest,
    at: Timestamp,
) -> Result<LeaseProgress, LeaseError> {
    runtime.reconcile(request, at, runtime.clock_sample()?)
}

#[test]
fn validates_project_image_resources_and_kvm_before_provisioning() {
    let mut fx = Fixture::new();
    fx.provider.kvm = false;
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 10),
        Err(LeaseError::EngineUnavailable)
    ));
    fx.provider.kvm = true;
    let runtime = fx.runtime();
    let mut request = fx.request.clone();
    request.project.organisation_id = Uuid::new_v4();
    assert!(matches!(
        runtime.host_spec(&request),
        Err(LeaseError::Media(MediaRefusal::ImageMissing))
    ));
    request = fx.request.clone();
    request.spec.image = "/etc/passwd".into();
    assert!(matches!(
        runtime.host_spec(&request),
        Err(LeaseError::Media(MediaRefusal::ImageMissing))
    ));
    request = fx.request.clone();
    request.spec.access.insert(NetworkAccess::Internet);
    assert!(matches!(
        runtime.host_spec(&request),
        Err(LeaseError::Media(MediaRefusal::InvalidShape))
    ));
    request = fx.request.clone();
    request.spec.resources.cpu_millicores = 1999;
    assert!(matches!(
        runtime.host_spec(&request),
        Err(LeaseError::Media(MediaRefusal::InvalidShape))
    ));
    request.spec.resources.cpu_millicores = 5000;
    assert!(matches!(
        runtime.host_spec(&request),
        Err(LeaseError::Media(MediaRefusal::InvalidShape))
    ));
    request = fx.request.clone();
    request.lease.as_mut().unwrap().node.incarnation += 1;
    assert!(matches!(
        apply(&runtime, &request, 10),
        Err(LeaseError::WrongAssignment)
    ));
    let unavailable = DriverError::Failed(ErrorCode::ScriptedFailure);
    fx.provider
        .engine
        .inject(Operation::Prepare, Injection::Before, unavailable);
    assert!(
        matches!(apply(&runtime, &fx.request, 10), Err(LeaseError::Driver(error)) if error == unavailable)
    );
    assert!(fx.provider.preparation.lock().unwrap().is_none());
    drop(runtime);
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 10),
        Ok(LeaseProgress::Ready { .. })
    ));
    let preparation = fx.provider.preparation.lock().unwrap();
    let (spec, bytes, _) = preparation.as_ref().unwrap();
    assert_eq!((spec.vcpus, spec.memory_mib, *bytes), (2, 256, 64 * MIB));
    assert_eq!(spec.network, Network::None);
    assert!(!spec.agent_channel);
}

#[test]
fn retry_refuses_saved_network_attachments_and_allows_cleanup() {
    for network in [
        Network::Isolated,
        Network::NamedAttachment("fixture".into()),
    ] {
        let mut fx = Fixture::new();
        let unavailable = DriverError::Failed(ErrorCode::ScriptedFailure);
        fx.provider
            .engine
            .inject(Operation::Prepare, Injection::Before, unavailable);
        let runtime = fx.runtime();
        assert!(
            matches!(apply(&runtime, &fx.request, 10), Err(LeaseError::Driver(error)) if error == unavailable)
        );
        let path = runtime
            .root
            .join(format!("{}.json", fx.request.lease.unwrap().id));
        let mut record = journal::read::<Record>(&path).unwrap().unwrap();
        assert!(matches!(record.phase, Phase::Preparing));
        let spec = record.host_spec.as_mut().unwrap();
        assert_eq!(spec.network, Network::None);
        spec.network = network;
        journal::save(&path, &record).unwrap();
        drop(runtime);

        let runtime = fx.runtime();
        assert!(matches!(
            apply(&runtime, &fx.request, 10),
            Err(LeaseError::State(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
        assert!(fx.provider.preparation.lock().unwrap().is_none());
        assert!(fx.provider.engine.list().unwrap().is_empty());

        fx.expire();
        assert_eq!(
            apply(&runtime, &fx.request, 20).unwrap(),
            LeaseProgress::Removed
        );
        let record = journal::read::<Record>(&path).unwrap().unwrap();
        assert!(matches!(record.phase, Phase::Removed));
    }
}

#[test]
fn restart_adopts_one_run_and_watchdog_enforces_the_committed_deadline() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    assert!(matches!(
        apply(&runtime, &fx.request, 10),
        Ok(LeaseProgress::Ready { .. })
    ));
    let running = fx.observe();
    assert_eq!(running.state, VmState::Running);
    drop(runtime);
    fx.request.state = EphemeralState::Ready;
    fx.request.version += 1;
    fx.provider.engine.advance(Duration::from_secs(8));
    let runtime = fx.runtime();
    assert!(matches!(
        apply(&runtime, &fx.request, 18),
        Ok(LeaseProgress::Ready { .. })
    ));
    assert_eq!(fx.observe(), running);
    drop(runtime);
    fx.provider.engine.advance(Duration::from_secs(2));
    assert_eq!(fx.observe().state, VmState::Stopped);
    fx.expire();
    let runtime = fx.runtime();
    assert_eq!(
        apply(&runtime, &fx.request, 20).unwrap(),
        LeaseProgress::Removed
    );
    assert!(fx.provider.engine.list().unwrap().is_empty());
    assert_eq!(
        apply(&runtime, &fx.request, 21).unwrap(),
        LeaseProgress::Removed
    );
}

#[test]
fn renewal_changes_the_watchdog_deadline_and_a_stale_lease_cannot_release_it() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    apply(&runtime, &fx.request, 10).unwrap();
    let mut stale = fx.request.clone();
    fx.provider.engine.advance(Duration::from_secs(5));
    fx.request.state = EphemeralState::Ready;
    fx.request.version += 1;
    fx.request.lease.as_mut().unwrap().deadline = 25;
    assert!(matches!(
        apply(&runtime, &fx.request, 15),
        Ok(LeaseProgress::Ready { .. })
    ));
    stale.state = EphemeralState::Released;
    assert!(matches!(
        apply(&runtime, &stale, 16),
        Err(LeaseError::StaleRequest)
    ));
    fx.provider.engine.advance(Duration::from_secs(5));
    assert_eq!(fx.observe().state, VmState::Running);
    fx.request.version += 1;
    fx.request.state = EphemeralState::Released;
    fx.provider.engine.interrupt_destroy();
    assert!(matches!(
        apply(&runtime, &fx.request, 20),
        Err(LeaseError::Driver(DriverError::OutcomeUnknown(_)))
    ));
    assert_eq!(fx.provider.engine.pending_removals().unwrap().len(), 1);
    drop(runtime);
    assert_eq!(
        apply(&fx.runtime(), &fx.request, 20).unwrap(),
        LeaseProgress::Removed
    );
    assert!(fx.provider.engine.pending_removals().unwrap().is_empty());
}

#[test]
fn restart_recovers_paused_start_and_lost_resume_reply_without_repeating_either() {
    let fx = Fixture::new();
    let unknown = DriverError::OutcomeUnknown(ErrorCode::InterruptedLaunch);
    fx.provider
        .engine
        .inject(Operation::StartPaused, Injection::After, unknown);
    assert!(
        matches!(apply(&fx.runtime(), &fx.request, 10), Err(LeaseError::Driver(error)) if error == unknown)
    );
    let paused = fx.observe();
    assert_eq!(paused.state, VmState::Paused);
    fx.provider
        .engine
        .inject(Operation::Resume, Injection::After, unknown);
    assert!(
        matches!(apply(&fx.runtime(), &fx.request, 10), Err(LeaseError::Driver(error)) if error == unknown)
    );
    assert_eq!(fx.observe().state, VmState::Running);
    fx.provider
        .engine
        .inject(Operation::StartPaused, Injection::Before, unknown);
    fx.provider
        .engine
        .inject(Operation::Resume, Injection::Before, unknown);
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 10),
        Ok(LeaseProgress::Ready { .. })
    ));
    assert_eq!(fx.observe().generation, paused.generation);
}

#[test]
fn release_never_claims_an_unrelated_instance_or_cleans_an_unknown_stop() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    let id = fx.request.lease.unwrap().id;
    let host = runtime.host_spec(&fx.request).unwrap();
    let foreign = fx.provider.engine.prepare(id, &host).unwrap().instance;
    fx.request.state = EphemeralState::Released;
    assert!(matches!(
        apply(&runtime, &fx.request, 10),
        Err(LeaseError::Driver(DriverError::Refused(
            ErrorCode::SupervisorTokenMismatch
        )))
    ));
    assert_eq!(fx.instance(), foreign);

    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    apply(&runtime, &fx.request, 10).unwrap();
    fx.request.version += 1;
    fx.request.state = EphemeralState::Released;
    let unknown = DriverError::OutcomeUnknown(ErrorCode::CannotVerifyWorkloadStop);
    fx.provider
        .engine
        .inject(Operation::ForceStop, Injection::Before, unknown);
    assert!(
        matches!(apply(&runtime, &fx.request, 11), Err(LeaseError::Driver(error)) if error == unknown)
    );
    assert_eq!(fx.observe().state, VmState::Running);
    assert_eq!(
        apply(&runtime, &fx.request, 11).unwrap(),
        LeaseProgress::Removed
    );
}

#[test]
fn watchdog_expires_a_paused_launch_with_a_lost_reply() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    let unknown = DriverError::OutcomeUnknown(ErrorCode::InterruptedLaunch);
    fx.provider
        .engine
        .inject(Operation::StartPaused, Injection::After, unknown);
    let sampled = runtime.clock_sample().unwrap();
    // Time spent obtaining the committed record counts toward the deadline.
    fx.provider.engine.advance(Duration::from_secs(3));
    assert!(matches!(
        runtime.reconcile(&fx.request, 10, sampled),
        Err(LeaseError::Driver(error)) if error == unknown
    ));
    assert_eq!(fx.observe().state, VmState::Paused);
    drop(runtime);
    fx.provider.engine.advance(Duration::from_secs(7));
    assert_eq!(fx.observe().state, VmState::Stopped);
    fx.expire();
    assert_eq!(
        apply(&fx.runtime(), &fx.request, 20).unwrap(),
        LeaseProgress::Removed
    );
    assert!(fx.provider.engine.list().unwrap().is_empty());
}
