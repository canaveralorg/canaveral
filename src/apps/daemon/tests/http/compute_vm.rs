//! The Compute VM workload driver under the local reconciler, over the
//! in-memory VM driver and the Compute port fakes.

use super::reconcile_cases::ReconcileFixture;
use super::*;
use canaveral_vm::{
    self as vm,
    testing::{Injection, LaunchCut, MemoryDriver, Operation as VmOperation, RecoveryCut},
    Driver as _,
};
use canaverald::{
    compute::{
        fake::{FakeAttachments as VmAttachmentsFake, FakeMedia},
        VmWorkloadDriver,
    },
    reconcile::{ReconcileStep, Reconciler},
    workload_host::{
        DriverOperation, DriverState, DriverStep, Execution, OperationStatus, WorkloadDriver,
    },
};

type VmDriver = VmWorkloadDriver<MemoryDriver, FakeMedia, VmAttachmentsFake>;

struct Host {
    f: ReconcileFixture,
    memory: MemoryDriver,
    media: FakeMedia,
    attachments: VmAttachmentsFake,
    state: tempfile::TempDir,
}

impl Host {
    async fn build(cpu: u64) -> Self {
        let f = ReconcileFixture::build(true, cpu).await;
        let media = FakeMedia::default();
        media.insert(
            f.object.collection.project().unwrap(),
            ImageRef { id: id(990) },
        );
        Self {
            f,
            // The fixture's installation.
            memory: MemoryDriver::new(id(100)),
            media,
            attachments: VmAttachmentsFake::default(),
            state: tempfile::tempdir().unwrap(),
        }
    }

    /// A fresh driver over the same engine and Compute state, as after a
    /// daemon restart.
    fn driver(&self) -> VmDriver {
        VmWorkloadDriver::new(
            id(100),
            self.state.path(),
            self.memory.clone(),
            self.media.clone(),
            self.attachments.clone(),
        )
    }

    fn controller(&self) -> Reconciler<VmDriver> {
        canaverald::compose::vm_reconciler(
            self.f.node,
            self.f.directory.path().join("journal"),
            self.driver(),
        )
    }

    async fn grant(&self, controller: &mut Reconciler<VmDriver>) -> Execution {
        for _ in 0..15 {
            if let Some(permit) = self.f.view().await.unwrap().permit {
                return Execution {
                    object: self.f.object,
                    replica: 0,
                    permit,
                };
            }
            let step = controller.step(&self.f.store).await.unwrap();
            assert!(
                !matches!(step, ReconcileStep::PlacementBlocked(_)),
                "{step:?}"
            );
        }
        panic!("no grant");
    }

    async fn passes(&self, controller: &mut Reconciler<VmDriver>, count: usize) {
        for _ in 0..count {
            controller.step(&self.f.store).await.unwrap();
        }
    }

    /// Step until `done` holds, at most `limit` times.
    async fn until(
        &self,
        controller: &mut Reconciler<VmDriver>,
        limit: usize,
        done: impl Fn(&Self) -> bool,
    ) {
        for _ in 0..limit {
            if done(self) {
                return;
            }
            controller.step(&self.f.store).await.unwrap();
        }
        assert!(done(self), "condition not reached in {limit} steps");
    }

    /// Every instance the engine holds for this installation.
    fn instances(&self) -> Vec<vm::Prepared> {
        self.memory.list().unwrap()
    }

    /// The engine's view of the only instance.
    fn physical(&self) -> vm::Observation {
        let [instance] = &self.instances()[..] else {
            panic!("expected one instance: {:?}", self.instances());
        };
        self.memory.observe(&instance.instance).unwrap()
    }

    fn handle(&self) -> vm::InstanceHandle {
        self.instances()[0].instance.clone()
    }

    async fn state(&self) -> Option<ReplicaState> {
        self.f
            .view()
            .await
            .unwrap()
            .resource
            .observed
            .first()
            .map(|report| report.state)
    }

    async fn ready(&self) -> Execution {
        self.f.create(permanent_spec(PermanentKind::Vm)).await;
        let mut controller = self.controller();
        let grant = self.grant(&mut controller).await;
        self.passes(&mut controller, 12).await;
        assert_eq!(self.state().await, Some(ReplicaState::Ready));
        assert_eq!(self.physical().state, vm::VmState::Running);
        grant
    }

    async fn clock(&self) -> u64 {
        let View::Clock(at) = self.f.read(QueryKind::Clock).await.unwrap() else {
            panic!("no clock");
        };
        at
    }
}

fn operation(execution: Execution, step: DriverStep) -> DriverOperation {
    DriverOperation {
        execution,
        step,
        id: Uuid::new_v4(),
        restart_container: None,
    }
}

#[tokio::test]
async fn an_uncertain_start_holds_until_a_fresh_observation_resolves_it() {
    let h = Host::build(100).await;
    h.f.create(permanent_spec(PermanentKind::Vm)).await;
    let mut controller = h.controller();
    let grant = h.grant(&mut controller).await;
    // The start applies, but its reply is lost.
    h.memory.inject(
        VmOperation::Start,
        Injection::After,
        vm::DriverError::OutcomeUnknown(vm::ErrorCode::ScriptedFailure),
    );
    h.until(&mut controller, 12, |h| {
        h.instances().len() == 1 && h.physical().state == vm::VmState::Running
    })
    .await;
    // The next observation cannot reach the engine either.
    h.memory.inject(
        VmOperation::Observe,
        Injection::Before,
        vm::DriverError::OutcomeUnknown(vm::ErrorCode::InstanceLockUnavailable),
    );
    let mut held = None;
    for _ in 0..6 {
        controller.step(&h.f.store).await.unwrap();
        held = controller.hold(&h.f.store, grant).await.unwrap();
        if held.is_some() {
            break;
        }
    }
    assert_eq!(
        held.map(|operation| operation.step),
        Some(DriverStep::Start)
    );
    assert_eq!(h.state().await, Some(ReplicaState::Uncertain));

    // A fresh observation proves the start applied; it is never retried.
    let generation = h.physical().generation;
    h.passes(&mut controller, 12).await;
    assert_eq!(controller.hold(&h.f.store, grant).await.unwrap(), None);
    assert_eq!(h.state().await, Some(ReplicaState::Ready));
    assert_eq!(h.physical().generation, generation);
    assert_eq!(h.instances().len(), 1);
}

#[tokio::test]
async fn a_stale_permit_never_boots_a_second_instance() {
    let mut h = Host::build(100).await;
    let first = h.ready().await;
    let old = h.handle();
    h.f.delete().await;
    let mut controller = h.controller();
    h.passes(&mut controller, 24).await;
    assert!(h.f.view().await.is_none());
    assert!(h.instances().is_empty());

    // Another VM of the project runs under a new permit and instance.
    h.f.object.id = id(4001);
    h.f.create(permanent_spec(PermanentKind::Vm)).await;
    let second = h.grant(&mut controller).await;
    h.passes(&mut controller, 12).await;
    assert_ne!(second.permit, first.permit);
    assert_eq!(h.state().await, Some(ReplicaState::Ready));
    let [instance] = &h.instances()[..] else {
        panic!("one instance expected");
    };
    assert_ne!(instance.instance.id, old.id);

    // A delayed effect of the old permit is refused and boots nothing.
    let mut driver = h.driver();
    assert!(driver
        .start(operation(first, DriverStep::Start))
        .await
        .is_err());
    let spec = permanent_spec(PermanentKind::Vm);
    assert!(driver
        .create(operation(first, DriverStep::Create), &spec)
        .await
        .is_err());
    assert_eq!(h.instances().len(), 1);
    let observed = driver.observe(first, None).await.unwrap();
    assert_eq!(observed.state, DriverState::Absent);
    assert_eq!(h.state().await, Some(ReplicaState::Ready));
    // A run reference the engine did not start is stale.
    let stale = vm::RunRef {
        instance: instance.instance.clone(),
        generation: Uuid::new_v4(),
    };
    assert_eq!(
        h.memory.force_stop(&stale),
        Err(vm::DriverError::Refused(vm::ErrorCode::StaleRun))
    );
}

#[tokio::test]
async fn a_confirmed_exit_restarts_the_same_instance_with_a_new_run() {
    let h = Host::build(100).await;
    let grant = h.ready().await;
    let handle = h.handle();
    let first = h.physical().generation.unwrap();
    h.memory.interrupt_recovery(&handle, RecoveryCut::GuestExit);
    let mut controller = h.controller();
    h.passes(&mut controller, 8).await;
    let exit = h.f.view().await.unwrap().runs[0].exit.unwrap();
    assert_eq!(exit.count, 1);
    assert!(exit.restart);
    // The exit was acknowledged before it was reported.
    assert_eq!(
        h.physical(),
        vm::Observation::new(vm::VmState::Stopped, Some(first))
    );
    testing::tick_to(&h.f.store, exit.observed_at + 2).await;
    h.passes(&mut controller, 16).await;
    assert_eq!(h.state().await, Some(ReplicaState::Ready));
    assert_eq!(h.f.view().await.unwrap().permit, Some(grant.permit));
    let second = h.physical();
    assert_eq!(second.state, vm::VmState::Running);
    assert_ne!(second.generation, Some(first));
    assert_eq!(h.instances().len(), 1);
    let observed = h.driver().observe(grant, None).await.unwrap();
    assert_eq!((observed.exits, observed.restarts), (1, 1));
    // The first run's reference no longer reaches the instance.
    assert_eq!(
        h.memory.force_stop(&vm::RunRef {
            instance: handle,
            generation: first,
        }),
        Err(vm::DriverError::Refused(vm::ErrorCode::StaleRun))
    );
}

#[tokio::test]
async fn a_repeated_stop_succeeds_only_on_a_confirmed_stop() {
    let h = Host::build(100).await;
    let grant = h.ready().await;
    let mut driver = h.driver();
    let stop = operation(grant, DriverStep::Stop);
    driver.stop(stop).await.unwrap();
    // A replay of the same ID is the same stop.
    driver.stop(stop).await.unwrap();
    // Another stop of the stopped run is confirmed by a fresh observation.
    driver
        .stop(operation(grant, DriverStep::Stop))
        .await
        .unwrap();
    let observed = driver.observe(grant, Some(stop)).await.unwrap();
    assert_eq!(observed.state, DriverState::Stopped);
    assert_eq!(observed.pending, OperationStatus::Applied);
    assert_eq!(h.physical().state, vm::VmState::Stopped);

    // A stop whose engine call fails is not applied and is never retried
    // under its ID.
    let start = operation(grant, DriverStep::Start);
    driver.start(start).await.unwrap();
    h.memory.inject(
        VmOperation::ForceStop,
        Injection::Before,
        vm::DriverError::Failed(vm::ErrorCode::ScriptedFailure),
    );
    let failed = operation(grant, DriverStep::Stop);
    assert!(driver.stop(failed).await.is_err());
    let observed = driver.observe(grant, Some(failed)).await.unwrap();
    assert_eq!(observed.state, DriverState::Running { ready: true });
    assert_eq!(observed.pending, OperationStatus::NotApplied);
    assert!(driver.stop(failed).await.is_err());
    assert_eq!(h.physical().state, vm::VmState::Running);
}

#[tokio::test]
async fn an_interrupted_launch_holds_until_recovery_reports_its_exit() {
    let h = Host::build(100).await;
    h.f.create(permanent_spec(PermanentKind::Vm)).await;
    let mut controller = h.controller();
    let grant = h.grant(&mut controller).await;
    h.memory.interrupt_launch(LaunchCut::AfterIntent);
    h.until(&mut controller, 12, |h| {
        h.instances().len() == 1 && h.physical().state == vm::VmState::LaunchUnknown
    })
    .await;
    let mut held = None;
    for _ in 0..8 {
        controller.step(&h.f.store).await.unwrap();
        held = controller.hold(&h.f.store, grant).await.unwrap();
        if held.is_some() {
            break;
        }
    }
    assert_eq!(
        held.map(|operation| operation.step),
        Some(DriverStep::Start)
    );

    // A restarted daemon reloads the journal and keeps the hold.
    let mut restarted = h.controller();
    h.passes(&mut restarted, 4).await;
    assert_eq!(restarted.hold(&h.f.store, grant).await.unwrap(), held);
    assert_eq!(h.instances().len(), 1);

    // The engine's recovery finds that the guest exited.
    h.memory
        .interrupt_recovery(&h.handle(), RecoveryCut::GuestExit);
    h.passes(&mut restarted, 8).await;
    let exit = h.f.view().await.unwrap().runs[0].exit;
    assert_eq!(exit.map(|exit| exit.count), Some(1));
    assert_eq!(restarted.hold(&h.f.store, grant).await.unwrap(), None);
    testing::tick_to(&h.f.store, h.clock().await + 2).await;
    h.passes(&mut restarted, 16).await;
    assert_eq!(h.state().await, Some(ReplicaState::Ready));
    assert_eq!(h.instances().len(), 1);
}

#[tokio::test]
async fn a_daemon_restart_reloads_the_journal_without_a_second_prepare() {
    let h = Host::build(100).await;
    let grant = h.ready().await;
    let handle = h.handle();
    let generation = h.physical().generation;
    let before = h.driver().observe(grant, None).await.unwrap().sequence;
    let mut restarted = h.controller();
    h.passes(&mut restarted, 8).await;
    assert_eq!(h.state().await, Some(ReplicaState::Ready));
    assert_eq!(h.handle(), handle);
    assert_eq!(h.physical().generation, generation);
    let after = h.driver().observe(grant, None).await.unwrap().sequence;
    assert!(after > before + 1, "{before} then {after}");

    h.f.delete().await;
    h.passes(&mut h.controller(), 24).await;
    assert!(h.f.view().await.is_none());
    assert!(h.instances().is_empty());
    assert_eq!(h.media.released(), vec![grant]);
}

#[tokio::test]
async fn an_interrupted_destroy_is_finished_through_pending_removals() {
    let h = Host::build(100).await;
    let grant = h.ready().await;
    h.memory.interrupt_destroy();
    h.f.delete().await;
    let mut controller = h.controller();
    h.until(&mut controller, 24, |h| {
        !h.memory.pending_removals().unwrap().is_empty()
    })
    .await;
    assert!(h.instances().is_empty());
    let observed = h.driver().observe(grant, None).await.unwrap();
    assert_eq!(observed.state, DriverState::Stopped);
    h.passes(&mut controller, 16).await;
    assert!(h.f.view().await.is_none());
    assert!(h.memory.pending_removals().unwrap().is_empty());
    assert!(h.media.released().contains(&grant));
}
