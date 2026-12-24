use super::{
    ErrorCode, ServiceVolumeAction, ServiceVolumeDriver, ServiceVolumeSlot, ServiceVolumeStep,
    StorageHost, VolumeFault, VolumeHold,
};
use crate::storage_host::{StorageHostError, VolumeCall, VolumeDriver};
use canaveral_domain::{
    volume_consumer_id, volume_engine_id, volume_object, Actor, Applied, Batch, Collection,
    Command, Cursor, Mutation, NodeActor, Object, Outcome, PermanentConfig, PermanentExecution,
    PermanentKind, PermanentManager, PermanentProtection, PermanentResource, PermanentSpec,
    PermanentState, PermanentWork, ProjectScope, Query, QueryKind, ReadResult, ReportPermit, Scope,
    ServiceSpec, StorageResult, Store, StoreError, Versioned, View, Volume, VolumeAccess,
    VolumeCopy, VolumeDispatch, VolumeEngineFloor, VolumeEvent, VolumeExposure, VolumeOperation,
    VolumePlacement, VolumeRequirements, VolumeSpec, VolumeState,
};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const ATTACH: VolumeOperation = VolumeOperation::Attach {
    exposure: VolumeExposure::Path,
};

#[derive(Clone, Copy)]
enum LostReport {
    BeforeCommit,
    AfterCommit,
}

struct Committed {
    copy: VolumeCopy,
    stopped: bool,
    lose: Option<LostReport>,
    revision: u64,
}

struct Fixture {
    work: PermanentWork,
    object: Object,
    committed: Mutex<Committed>,
}

impl Fixture {
    fn new() -> Self {
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        };
        let node = NodeActor {
            node_id: Uuid::from_u128(3),
            incarnation: 2,
        };
        let work = PermanentWork {
            object: Object {
                collection: Collection::Permanent {
                    project,
                    resource_kind: PermanentKind::Service,
                },
                id: Uuid::from_u128(4),
            },
            replica: 0,
            permit: ReportPermit {
                id: 8,
                node,
                generation: 1,
                reservation_revision: Some(2),
                protection: PermanentProtection::Local,
            },
        };
        let copy = VolumeCopy {
            id: Uuid::from_u128(5),
            node,
            reserved_bytes: 4096,
            engine_generation: 1,
            engine_consumer: volume_consumer_id(work),
            provision_started: true,
            provisioned: true,
            ownership_uncertain: false,
            refusal: None,
            stale: false,
            answered_epoch: Some(1),
            observed_bytes: Some(4096),
            observed_sequence: 1,
            epoch: 2,
            attachment: Some(
                serde_json::from_value(serde_json::json!({
                    "work": work,
                    "attached": false,
                    "firstDispatch": null,
                    "refusedWithoutHolder": false,
                    "exposure": null,
                    "held": false
                }))
                .unwrap(),
            ),
            dispatch: None,
        };
        Self {
            work,
            object: volume_object(project, Uuid::from_u128(6)),
            committed: Mutex::new(Committed {
                copy,
                stopped: false,
                lose: None,
                revision: 1,
            }),
        }
    }

    fn slot(&self) -> ServiceVolumeSlot<u64> {
        ServiceVolumeSlot::new(self.work, self.object.id).unwrap()
    }

    fn host(&self, driver: Driver) -> StorageHost<Driver> {
        // The detached-storage composition tests cover opening at a full
        // floor revision. This fixture starts with that port already open.
        let mut host = StorageHost::new(self.work.node(), driver);
        host.open = true;
        host
    }

    fn floor(&self, copy: VolumeCopy) -> VolumeEngineFloor {
        VolumeEngineFloor {
            volume_id: volume_engine_id(self.object),
            copy_id: copy.id,
            generation: copy.engine_generation,
            epoch: copy.epoch,
            deleted: false,
            attach_authorized: copy.attachment.is_some_and(|a| !a.held)
                && copy
                    .dispatch
                    .is_none_or(|dispatch| dispatch.operation != VolumeOperation::Detach),
            answered_epoch: copy.answered_epoch,
        }
    }

    fn lose(&self, when: LostReport) {
        self.committed.lock().unwrap().lose = Some(when);
    }

    fn stop(&self) {
        self.committed.lock().unwrap().stopped = true;
    }

    fn execution(&self, state: &Committed) -> View {
        View::PermanentExecution(Box::new(PermanentExecution {
            resource: PermanentResource {
                id: self.work.object.id,
                project: self.object.collection.project().unwrap(),
                spec: PermanentSpec {
                    schema_version: 1,
                    name: "fixture".into(),
                    workload: PermanentConfig::Service(ServiceSpec {
                        architecture: "aarch64".into(),
                        replicas: 1,
                        containers: vec![],
                    }),
                },
                version: 1,
                generation: 1,
                state: PermanentState::Desired,
                managed_by: PermanentManager::Direct,
                drift: None,
                observed: vec![],
                conditions: vec![],
                replica_steps: vec![],
                ingress_routes: vec![],
            },
            permit: Some(self.work.permit),
            runnable: !state.stopped,
            reservation: None,
            reservation_revision: self.work.permit.reservation_revision,
            protection: self.work.permit.protection,
            runs: vec![],
            restart_blocked: false,
            restart_reserved: false,
            refresh_service_readiness: false,
            retiring_replica: None,
            volumes: VolumeRequirements {
                node: Some(self.work.node()),
                access: if state.copy.attachment.is_some_and(|a| a.attached) {
                    VolumeAccess::Ready
                } else {
                    VolumeAccess::RequiresAttachment
                },
            },
            restart_due: false,
            granted_volumes: state
                .copy
                .attachment
                .filter(|a| a.work == self.work)
                .map(|_| self.object)
                .into_iter()
                .collect(),
        }))
    }
}

impl Store for Fixture {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        let Command::V2(command) = command;
        assert_eq!(command.actor, Actor::Node(self.work.node()));
        let mut state = self.committed.lock().unwrap();
        let reply = match command.mutation {
            Mutation::BeginVolumeOperation {
                object,
                copy_id,
                generation,
                epoch,
                operation,
            } => {
                assert_eq!(
                    (object, copy_id, generation, epoch),
                    (self.object, state.copy.id, 1, state.copy.epoch)
                );
                match operation {
                    ATTACH if state.stopped => {
                        return Ok(Outcome::V1(Applied::Rejected(
                            ErrorCode::PermanentReportStale,
                        )))
                    }
                    VolumeOperation::Detach if !state.stopped => {
                        return Ok(Outcome::V1(Applied::Rejected(ErrorCode::VolumeNotReady)));
                    }
                    ATTACH | VolumeOperation::Detach => {}
                    other => panic!("unexpected operation {other:?}"),
                }
                let dispatch = if let Some(dispatch) = state.copy.dispatch {
                    assert_eq!(dispatch.operation, operation);
                    dispatch
                } else {
                    state.revision += 1;
                    let dispatch = VolumeDispatch {
                        engine_generation: state.copy.engine_generation,
                        engine_consumer: state.copy.engine_consumer,
                        operation_id: state.revision,
                        generation,
                        epoch,
                        consumer: Some(self.work),
                        operation,
                        proof_id: (operation == VolumeOperation::Detach)
                            .then_some(Uuid::from_u128(9)),
                        size_bytes: None,
                    };
                    let attachment = state.copy.attachment.as_mut().unwrap();
                    if operation == ATTACH {
                        attachment.exposure = Some(VolumeExposure::Path);
                        attachment.first_dispatch = Some(dispatch.operation_id);
                    } else {
                        attachment.attached = false;
                    }
                    state.copy.dispatch = Some(dispatch);
                    dispatch
                };
                Applied::VolumeDispatch(dispatch)
            }
            Mutation::ReportVolume { object, report } => {
                assert_eq!(object, self.object);
                let dispatch = state.copy.dispatch.unwrap();
                assert_eq!(report.operation_id, dispatch.operation_id);
                assert_eq!(report.consumer, Some(self.work));
                assert_eq!(report.sequence, state.copy.observed_sequence + 1);
                let loss = state.lose.take();
                if matches!(loss, Some(LostReport::BeforeCommit)) {
                    return Err(StoreError::Unavailable);
                }
                match (dispatch.operation, report.event) {
                    (ATTACH, VolumeEvent::Attached) => {
                        state.copy.attachment.as_mut().unwrap().attached = true;
                        state.copy.answered_epoch = Some(report.epoch);
                    }
                    (ATTACH, VolumeEvent::DetachUnknown) => {
                        state.copy.attachment.as_mut().unwrap().held = true;
                    }
                    (VolumeOperation::Detach, VolumeEvent::Detached { proof_id }) => {
                        assert_eq!(proof_id, dispatch.proof_id);
                        assert!(state.stopped);
                        state.copy.attachment = None;
                    }
                    other => panic!("unexpected report {other:?}"),
                }
                state.copy.dispatch = None;
                state.copy.observed_sequence = report.sequence;
                if matches!(loss, Some(LostReport::AfterCommit)) {
                    return Err(StoreError::Unavailable);
                }
                Applied::Empty
            }
            other => panic!("unexpected mutation {other:?}"),
        };
        Ok(Outcome::V1(reply))
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        assert_eq!(query.actor, Actor::Node(self.work.node()));
        let state = self.committed.lock().unwrap();
        let value = match query.kind {
            QueryKind::VolumeCopy { object } if object == self.object => View::VolumeCopy {
                volume: Box::new(Volume {
                    id: object.id,
                    project: object.collection.project().unwrap(),
                    spec: VolumeSpec {
                        size_bytes: 4096,
                        placement: VolumePlacement::Scheduled,
                    },
                    generation: 1,
                    version: 1,
                    state: VolumeState::Desired,
                    observed: None,
                    conditions: vec![],
                }),
                copy: Some(Box::new(state.copy)),
            },
            QueryKind::VolumeEngineFloor { volume_id }
                if volume_id == volume_engine_id(self.object) =>
            {
                View::VolumeEngineFloor(Some(self.floor(state.copy)))
            }
            QueryKind::PermanentExecution { object, replica }
                if object == self.work.object && replica == self.work.replica =>
            {
                self.execution(&state)
            }
            other => panic!("unexpected query {other:?}"),
        };
        Ok(Ok(Versioned {
            cursor: Cursor::default(),
            value,
        }))
    }

    async fn changes(&self, _: Scope, _: Cursor) -> ReadResult<Batch> {
        unreachable!("no subscription")
    }
}

#[derive(Default)]
struct Effects {
    acquired: usize,
    mounted: usize,
    released: usize,
    mount_error: Option<VolumeFault>,
    mount_missing: bool,
    busy: bool,
}

#[derive(Clone, Default)]
struct Driver(Arc<Mutex<Effects>>);

impl VolumeDriver for Driver {
    fn open(&mut self, _: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
        Ok(())
    }

    fn call(&mut self, _: VolumeCall, _: VolumeEngineFloor) -> Result<VolumeEvent, VolumeFault> {
        unreachable!("attachment effects use the executor port")
    }
}

impl ServiceVolumeDriver for Driver {
    type Holder = u64;
    type Mount = ();

    fn acquire_writer(
        &self,
        _: NodeActor,
        _: PermanentWork,
        _: Object,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<u64, VolumeFault> {
        assert_eq!(copy.dispatch.unwrap().operation, ATTACH);
        assert!(floor.attach_authorized);
        let mut effects = self.0.lock().unwrap();
        if effects.acquired != 0 {
            return Err(VolumeFault::Busy);
        }
        effects.acquired += 1;
        Ok(copy.epoch)
    }

    fn mount_writer(&self, holder: &mut u64, _: &()) -> Result<(), VolumeFault> {
        assert_eq!(*holder, 2);
        let mut effects = self.0.lock().unwrap();
        if let Some(fault) = effects.mount_error.take() {
            return Err(fault);
        }
        effects.mounted += 1;
        Ok(())
    }

    fn verify_mount(&self, _: &u64) -> Result<(), VolumeFault> {
        if self.0.lock().unwrap().mount_missing {
            return Err(VolumeFault::Diverged("fixture mount was lost".into()));
        }
        Ok(())
    }

    fn release_writer(
        &self,
        _: NodeActor,
        holder: &mut u64,
        copy: &VolumeCopy,
        _: VolumeEngineFloor,
    ) -> Result<(), VolumeFault> {
        assert_eq!(*holder, copy.epoch);
        let dispatch = copy.dispatch.unwrap();
        assert_eq!(dispatch.operation, VolumeOperation::Detach);
        assert!(dispatch.proof_id.is_some());
        let mut effects = self.0.lock().unwrap();
        if effects.busy {
            return Err(VolumeFault::Busy);
        }
        effects.released += 1;
        Ok(())
    }
}

#[tokio::test]
async fn lost_attach_and_detach_reports_replay_without_repeating_mount_effects() {
    use ServiceVolumeAction::{Prepare, Release};
    use ServiceVolumeStep::*;
    let f = Fixture::new();
    let driver = Driver::default();
    let mut host = f.host(driver.clone());
    let mut slot = f.slot();
    f.lose(LostReport::BeforeCommit);
    assert!(matches!(
        host.service_volume(&f, &mut slot, Prepare(&())).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    f.lose(LostReport::AfterCommit);
    assert!(matches!(
        host.service_volume(&f, &mut slot, Prepare(&())).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert!(matches!(
        host.service_volume(&f, &mut slot, Prepare(&()))
            .await
            .unwrap(),
        Ready(&2)
    ));
    {
        let effects = driver.0.lock().unwrap();
        assert_eq!((effects.acquired, effects.mounted), (1, 1));
    }

    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Rejected(ErrorCode::VolumeNotReady)
    ));
    assert_eq!(driver.0.lock().unwrap().released, 0);
    f.stop();
    assert!(matches!(
        host.service_volume(&f, &mut slot, Prepare(&()))
            .await
            .unwrap(),
        Held(VolumeHold::Attachment)
    ));
    driver.0.lock().unwrap().busy = true;
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Held(VolumeHold::Fault(VolumeFault::Busy))
    ));
    assert!(f.committed.lock().unwrap().copy.attachment.is_some());

    driver.0.lock().unwrap().busy = false;
    f.lose(LostReport::BeforeCommit);
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Pending
    ));
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Released
    ));
    assert_eq!(driver.0.lock().unwrap().released, 1);
}

#[tokio::test]
async fn a_new_epoch_confirms_only_a_locally_released_writer_of_the_same_copy() {
    use ServiceVolumeAction::{Prepare, Release};
    use ServiceVolumeStep::*;
    let f = Fixture::new();
    let driver = Driver::default();
    let mut host = f.host(driver.clone());
    let mut slot = f.slot();
    assert!(matches!(
        host.service_volume(&f, &mut slot, Prepare(&()))
            .await
            .unwrap(),
        Pending
    ));
    let original = f.committed.lock().unwrap().copy;
    let mut newer = original;
    newer.epoch += 1;
    newer.attachment.as_mut().unwrap().work.permit.id += 1;
    f.committed.lock().unwrap().copy = newer;
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Held(VolumeHold::Stale)
    ));
    assert_eq!(driver.0.lock().unwrap().released, 0);

    f.committed.lock().unwrap().copy = original;
    f.stop();
    f.lose(LostReport::AfterCommit);
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    for changed in [
        VolumeCopy {
            id: Uuid::from_u128(99),
            ..newer
        },
        VolumeCopy {
            engine_generation: newer.engine_generation + 1,
            ..newer
        },
        VolumeCopy {
            attachment: original.attachment,
            ..newer
        },
        VolumeCopy {
            stale: true,
            ..newer
        },
    ] {
        f.committed.lock().unwrap().copy = changed;
        assert!(matches!(
            host.service_volume(&f, &mut slot, Release).await.unwrap(),
            Held(VolumeHold::Stale)
        ));
    }
    f.committed.lock().unwrap().copy = newer;
    assert!(matches!(
        host.service_volume(&f, &mut slot, Prepare(&()))
            .await
            .unwrap(),
        Held(VolumeHold::Stale)
    ));
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Released
    ));
    assert_eq!(driver.0.lock().unwrap().released, 1);
    assert_eq!(f.committed.lock().unwrap().copy, newer);
}

#[tokio::test]
async fn restart_after_lost_attach_report_cannot_remount_or_release_the_writer() {
    for loss in [LostReport::BeforeCommit, LostReport::AfterCommit] {
        confirm_restart_holds_writer(loss).await;
    }
}

async fn confirm_restart_holds_writer(loss: LostReport) {
    use ServiceVolumeAction::{Prepare, Release};
    use ServiceVolumeStep::*;
    let f = Fixture::new();
    let driver = Driver::default();
    {
        let mut host = f.host(driver.clone());
        let mut slot = f.slot();
        f.lose(loss);
        assert!(matches!(
            host.service_volume(&f, &mut slot, Prepare(&())).await,
            Err(StorageHostError::Store(StoreError::Unavailable))
        ));
    }

    let mut host = f.host(driver.clone());
    let mut slot = f.slot();
    let prepare = host
        .service_volume(&f, &mut slot, Prepare(&()))
        .await
        .unwrap();
    assert!(match loss {
        LostReport::BeforeCommit => matches!(prepare, Held(VolumeHold::Fault(VolumeFault::Busy))),
        LostReport::AfterCommit => matches!(prepare, Held(VolumeHold::Attachment)),
    });
    f.stop();
    if matches!(loss, LostReport::BeforeCommit) {
        assert!(matches!(
            host.service_volume(&f, &mut slot, Release).await.unwrap(),
            Pending
        ));
        assert!(f.committed.lock().unwrap().copy.attachment.unwrap().held);
    }
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Held(VolumeHold::Attachment)
    ));
    assert!(f.committed.lock().unwrap().copy.attachment.is_some());
    let effects = driver.0.lock().unwrap();
    assert_eq!(
        (effects.acquired, effects.mounted, effects.released),
        (1, 1, 0)
    );
}

#[tokio::test]
async fn discovery_must_still_match_the_copy_before_requesting_a_mount() {
    let f = Fixture::new();
    let driver = Driver::default();
    let mut host = f.host(driver.clone());
    let copy = f.committed.lock().unwrap().copy;
    let expected = super::ServiceVolumeCopy {
        object: f.object,
        copy_id: copy.id,
        generation: 1,
        epoch: copy.epoch,
    };
    for stale in [
        super::ServiceVolumeCopy {
            copy_id: Uuid::nil(),
            ..expected
        },
        super::ServiceVolumeCopy {
            generation: 2,
            ..expected
        },
        super::ServiceVolumeCopy {
            epoch: copy.epoch + 1,
            ..expected
        },
    ] {
        let mut slot = f.slot();
        slot.expected = Some(stale);
        assert_eq!(
            host.service_volume(&f, &mut slot, ServiceVolumeAction::Prepare(&()))
                .await
                .unwrap(),
            ServiceVolumeStep::Held(VolumeHold::Stale)
        );
    }
    assert_eq!(driver.0.lock().unwrap().acquired, 0);
    assert!(f.committed.lock().unwrap().copy.dispatch.is_none());
}

#[tokio::test]
async fn a_volume_copy_on_another_incarnation_has_no_mount_effect() {
    let f = Fixture::new();
    let driver = Driver::default();
    let mut host = f.host(driver.clone());
    let mut slot = f.slot();
    f.committed.lock().unwrap().copy.node.incarnation += 1;
    assert!(matches!(
        host.service_volume(&f, &mut slot, ServiceVolumeAction::Prepare(&()))
            .await
            .unwrap(),
        ServiceVolumeStep::Held(VolumeHold::Stale)
    ));
    assert_eq!(driver.0.lock().unwrap().acquired, 0);
    assert!(f.committed.lock().unwrap().copy.dispatch.is_none());
}

#[tokio::test]
async fn a_volume_mount_error_keeps_the_writer_until_committed_stop() {
    use ServiceVolumeAction::{Prepare, Release};
    use ServiceVolumeStep::*;
    let f = Fixture::new();
    let driver = Driver::default();
    let mut host = f.host(driver.clone());
    let mut slot = f.slot();
    let space = VolumeFault::Engine("No space left on device".into());
    driver.0.lock().unwrap().mount_error = Some(space.clone());
    assert!(
        matches!(host.service_volume(&f, &mut slot, Prepare(&())).await.unwrap(),
        Held(VolumeHold::Fault(error)) if error == space)
    );
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Pending
    ));
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Rejected(ErrorCode::VolumeNotReady)
    ));
    assert_eq!(driver.0.lock().unwrap().released, 0);
    f.stop();
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Pending
    ));
    assert!(matches!(
        host.service_volume(&f, &mut slot, Release).await.unwrap(),
        Released
    ));
    let effects = driver.0.lock().unwrap();
    assert_eq!(
        (effects.acquired, effects.mounted, effects.released),
        (1, 0, 1)
    );
}

#[tokio::test]
async fn replay_holds_an_unverifiable_mount_without_mounting_again() {
    let f = Fixture::new();
    let driver = Driver::default();
    let mut host = f.host(driver.clone());
    let mut slot = f.slot();
    f.lose(LostReport::BeforeCommit);
    assert!(matches!(
        host.service_volume(&f, &mut slot, ServiceVolumeAction::Prepare(&()))
            .await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    driver.0.lock().unwrap().mount_missing = true;
    assert!(matches!(
        host.service_volume(&f, &mut slot, ServiceVolumeAction::Prepare(&()))
            .await
            .unwrap(),
        ServiceVolumeStep::Held(VolumeHold::Fault(VolumeFault::Diverged(_)))
    ));
    assert_eq!(driver.0.lock().unwrap().mounted, 1);
    let committed = f.committed.lock().unwrap();
    assert!(!committed.copy.attachment.unwrap().attached);
    assert!(committed.copy.dispatch.is_some());
}
