//! The storage host: the daemon side of one node's local volume copies. It
//! reads the committed copy of a volume, commits each engine step with
//! `BeginVolumeOperation`, runs that dispatch on a [`VolumeDriver`] and
//! commits the engine's answer with `ReportVolume`. Composition chooses the
//! driver: the local volume engine, or a substitute in tests.
//!
//! The host drives detached single-copy work only: Provision, Grow, Observe
//! and Delete. It leaves Attach, Detach and ResolveDetach to the consumer
//! that owns the writer lifecycle. A copy with an attachment grant is held
//! with no engine call. The host allocates only on its own node.

#[cfg(any(test, feature = "testing"))]
pub mod fake;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod local;
pub mod member;
mod service;

pub use service::{ServiceVolumeAction, ServiceVolumeDriver, ServiceVolumeSlot, ServiceVolumeStep};
#[cfg(any(test, target_os = "linux"))]
pub use service::{ServiceVolumeAdmission, ServiceVolumeRuns, ServiceVolumeScan, ServiceVolumeSet};

use canaveral_domain::{
    volume_engine_id, volume_object, Actor, Applied, Command, CommandV2, ErrorCode, Fingerprint,
    LocalVolumeCursor, Mutation, NodeActor, Object, Operation, Outcome, Query, QueryKind, Store,
    StoreError, Version, View, Volume, VolumeDispatch, VolumeEngineFloor, VolumeEngineState,
    VolumeEvent, VolumeOperation, VolumeRefusal, VolumeReport, VolumeState,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Floors read per page; the domain allows up to 200.
const FLOOR_PAGE: u16 = 128;

/// The engine effect of one committed dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum VolumeEffect {
    Provision { size_bytes: u64 },
    Grow { size_bytes: u64 },
    Delete,
    Observe,
}

/// One engine call, taken unchanged from a committed dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeCall {
    /// The node's committed operation sequence.
    pub operation_id: Version,
    /// `volume_engine_id` of the volume object.
    pub volume: Uuid,
    pub copy: Uuid,
    /// The copy's fixed engine generation.
    pub generation: Version,
    pub epoch: Version,
    pub consumer: Uuid,
    pub effect: VolumeEffect,
}

/// Why a driver gave no answer to report. The dispatch stays outstanding
/// and the next step replays it with the same operation ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VolumeFault {
    /// The root is older than committed state. Hold it; never reinitialise.
    Behind,
    /// The engine has an interrupted operation to recover first.
    Busy,
    /// The engine answered for state other than the committed dispatch, or
    /// refused it as stale or conflicting. Nothing is reported.
    Diverged(String),
    /// The driver has not been opened with committed floors.
    Closed,
    /// I/O or another engine failure.
    Engine(String),
}

/// The storage port. A driver performs each mutation at most once per
/// operation ID. Observations sample the current copy. A refusal may require
/// a fresh absence check before an unprovisioned allocation can retire.
pub trait VolumeDriver {
    /// Open the root with every committed floor of this node, read at one
    /// floor revision. Called before the first call and after a fault.
    fn open(&mut self, floors: &[VolumeEngineFloor]) -> Result<(), VolumeFault>;

    /// Run one committed call. `floor` is this volume's current committed
    /// engine floor.
    fn call(
        &mut self,
        call: VolumeCall,
        floor: VolumeEngineFloor,
    ) -> Result<VolumeEvent, VolumeFault>;
}

/// Why the host could not complete a step for this volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VolumeHold {
    /// The copy has attachment work that this step cannot complete.
    Attachment,
    /// The engine's final refusal stands until an operator acts.
    Refused(VolumeRefusal),
    /// The copy is stale after a forced node removal.
    Stale,
    /// The committed floor cannot support the dispatch or its answer.
    Floor,
    /// The driver could not answer. The dispatch stays outstanding.
    Fault(VolumeFault),
}

/// What one step did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StorageStep {
    /// The volume has no copy yet.
    Unallocated,
    /// This host committed the volume's copy on its own node.
    Allocated {
        copy: Uuid,
    },
    /// The planned or committed copy is on another node.
    Elsewhere,
    /// The copy is ready at its desired size.
    Idle,
    /// The volume no longer exists.
    Gone,
    /// The engine ran a committed dispatch and its report committed.
    Reported {
        operation: VolumeOperation,
        event: VolumeEvent,
    },
    Held(VolumeHold),
    /// The domain refused a step, for example an out-of-date dispatch.
    Rejected(ErrorCode),
}

/// One bounded discovery step. A skipped entry still advances the scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StorageScan {
    /// The next call begins another pass.
    End,
    Skipped,
    Rejected(ErrorCode),
    Visited {
        object: Object,
        step: StorageStep,
    },
}

#[derive(Debug)]
pub enum StorageHostError {
    Store(StoreError),
}

impl From<StoreError> for StorageHostError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

type HostResult<T> = Result<T, StorageHostError>;

/// The fields of the committed copy this host reads.
#[derive(Clone, Copy)]
struct Copy {
    id: Uuid,
    node: NodeActor,
    epoch: Version,
    provision_started: bool,
    provisioned: bool,
    answered_epoch: Option<Version>,
    ownership_uncertain: bool,
    refusal: Option<VolumeRefusal>,
    stale: bool,
    observed_bytes: Option<u64>,
    observed_sequence: Version,
    attached: bool,
    dispatch: Option<VolumeDispatch>,
}

/// The next engine step for a copy without an outstanding dispatch.
fn next(volume: &Volume, copy: &Copy) -> Result<Option<VolumeOperation>, VolumeHold> {
    if copy.attached {
        return Err(VolumeHold::Attachment);
    }
    if volume.state == VolumeState::Deleting {
        return Ok(Some(VolumeOperation::Delete));
    }
    if copy.ownership_uncertain || (copy.provisioned && copy.observed_bytes.is_none()) {
        return Ok(Some(VolumeOperation::Observe));
    }
    if let Some(reason) = copy
        .refusal
        .filter(|reason| *reason != VolumeRefusal::Missing)
    {
        return Err(VolumeHold::Refused(reason));
    }
    if !copy.provisioned {
        let retry = copy.refusal == Some(VolumeRefusal::Missing);
        return Ok((!copy.provision_started || retry).then_some(VolumeOperation::Provision));
    }
    Ok(copy
        .observed_bytes
        .is_some_and(|bytes| bytes < volume.spec.size_bytes)
        .then_some(VolumeOperation::Grow))
}

fn effect(dispatch: &VolumeDispatch) -> Option<VolumeEffect> {
    let size = dispatch.size_bytes;
    match dispatch.operation {
        VolumeOperation::Provision => size.map(|size_bytes| VolumeEffect::Provision { size_bytes }),
        VolumeOperation::Grow => size.map(|size_bytes| VolumeEffect::Grow { size_bytes }),
        VolumeOperation::Delete => Some(VolumeEffect::Delete),
        VolumeOperation::Observe => Some(VolumeEffect::Observe),
        VolumeOperation::Attach { .. }
        | VolumeOperation::Detach
        | VolumeOperation::ResolveDetach { .. } => None,
    }
}

fn operation(value: &impl Serialize) -> Operation {
    let bytes = serde_json::to_vec(value).expect("serializable storage step");
    let fingerprint = Fingerprint::of(&bytes);
    Operation {
        id: Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length")),
        fingerprint,
    }
}

/// Drives one node's volume copies through a [`VolumeDriver`].
pub struct StorageHost<D> {
    node: NodeActor,
    driver: D,
    open: bool,
    after: Option<Uuid>,
    allocation: Option<LocalVolumeCursor>,
}

impl<D: VolumeDriver> StorageHost<D> {
    pub(crate) fn new(node: NodeActor, driver: D) -> Self {
        Self {
            node,
            driver,
            open: false,
            after: None,
            allocation: None,
        }
    }

    async fn read(
        &self,
        store: &impl Store,
        kind: QueryKind,
    ) -> HostResult<Result<View, ErrorCode>> {
        VolumeAuthority { node: self.node }.read(store, kind).await
    }

    #[cfg(any(test, target_os = "linux"))]
    async fn propose(
        &self,
        store: &impl Store,
        mutation: Mutation,
        if_match: Option<Version>,
        salt: impl Serialize,
    ) -> HostResult<Applied> {
        VolumeAuthority { node: self.node }
            .propose(store, mutation, if_match, salt)
            .await
    }

    /// Discover a pending local pin when this node also runs control. Keep
    /// this cursor separate from the committed-copy scan: reserving a copy
    /// never calls the driver or changes which copy is recovered next.
    pub async fn allocate_next_local(&mut self, store: &impl Store) -> HostResult<StorageScan> {
        let query = QueryKind::LocalVolumeCandidate {
            cursor: self.allocation,
        };
        let (object, next) = match self.read(store, query).await? {
            Ok(View::LocalVolumeCandidate { object, next }) => (object, next),
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(code) => return Ok(StorageScan::Rejected(code)),
        };
        let step = match (object, next) {
            (None, None) => StorageScan::End,
            (None, Some(_)) => StorageScan::Skipped,
            (
                Some(object),
                Some(LocalVolumeCursor::Volumes {
                    project,
                    after: Some(id),
                }),
            ) if object == volume_object(project, id) => StorageScan::Visited {
                object,
                step: self.allocate(store, object).await?,
            },
            _ => return Err(StoreError::Corrupt.into()),
        };
        self.allocation = next;
        Ok(step)
    }

    /// Commit the volume's copy on this node when placement picks it. The
    /// host never allocates on another node.
    pub async fn allocate(
        &mut self,
        store: &impl Store,
        object: Object,
    ) -> HostResult<StorageStep> {
        VolumeAuthority { node: self.node }
            .allocate(store, object, self.node)
            .await
    }

    /// Read every page of this node's committed floors at one revision.
    async fn floors(
        &self,
        store: &impl Store,
    ) -> HostResult<Result<Vec<VolumeEngineFloor>, ErrorCode>> {
        'scan: loop {
            let mut floors = Vec::new();
            let mut revision = None;
            let mut after = None;
            loop {
                let page = match self
                    .read(
                        store,
                        QueryKind::VolumeEngineFloors {
                            after,
                            limit: FLOOR_PAGE,
                        },
                    )
                    .await?
                {
                    Ok(View::VolumeEngineFloors(page)) => page,
                    Ok(_) => return Err(StoreError::Corrupt.into()),
                    Err(code) => return Ok(Err(code)),
                };
                if revision.is_some_and(|revision| revision != page.revision) {
                    continue 'scan;
                }
                revision = Some(page.revision);
                floors.extend(page.items);
                match page.next_after {
                    Some(next) => after = Some(next),
                    None => return Ok(Ok(floors)),
                }
            }
        }
    }

    /// Validate the private root against all committed floors before reserving
    /// space or issuing a dispatch. A driver fault forces a fresh check.
    pub(crate) async fn prepare(&mut self, store: &impl Store) -> HostResult<Option<StorageStep>> {
        if !self.open {
            let floors = match self.floors(store).await? {
                Ok(floors) => floors,
                Err(code) => return Ok(Some(StorageStep::Rejected(code))),
            };
            if let Err(fault) = self.driver.open(&floors) {
                return Ok(Some(StorageStep::Held(VolumeHold::Fault(fault))));
            }
            self.open = true;
        }
        Ok(None)
    }

    /// Discover a committed copy after startup without a caller-supplied
    /// project or volume ID. The cursor is only a scheduling hint. A restart
    /// begins at the first floor and `step` rechecks ownership and dispatch.
    pub async fn step_next(&mut self, store: &impl Store) -> HostResult<StorageScan> {
        let query = QueryKind::VolumeScan { after: self.after };
        let (object, next_after) = match self.read(store, query).await? {
            Ok(View::VolumeScan { object, next_after }) => (object, next_after),
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(code) => return Ok(StorageScan::Rejected(code)),
        };
        self.after = next_after;
        Ok(match (object, next_after) {
            (None, None) => StorageScan::End,
            (None, Some(_)) => StorageScan::Skipped,
            (Some(object), Some(id)) if volume_engine_id(object) == id => StorageScan::Visited {
                object,
                step: self.step(store, object).await?,
            },
            _ => return Err(StoreError::Corrupt.into()),
        })
    }

    /// Advance one volume by at most one engine call.
    pub async fn step(&mut self, store: &impl Store, object: Object) -> HostResult<StorageStep> {
        let owner = VolumeAuthority { node: self.node };
        let candidate = match owner.detached(store, object).await? {
            Ok(candidate) => candidate,
            Err(step) => return Ok(step),
        };
        // Open before committing a dispatch, so a root that is behind its
        // floors holds the copy without an outstanding dispatch.
        if let Some(held) = self.prepare(store).await? {
            return Ok(held);
        }
        let job = match owner.dispatch(store, candidate).await? {
            Ok(job) => job,
            Err(step) => return Ok(step),
        };
        let event = match self.driver.call(job.call, job.floor) {
            Ok(event) => event,
            Err(fault) => {
                self.open = false;
                return Ok(StorageStep::Held(VolumeHold::Fault(fault)));
            }
        };
        owner.report(store, job, event).await
    }
}

// Store operations always run as the owner of the step. The controller
// chooses and reserves a pin. Only the assigned host can begin or report
// engine work. Neither path takes a writer grant.
struct VolumeAuthority {
    node: NodeActor,
}

struct Detached {
    object: Object,
    volume: Box<Volume>,
    copy: Copy,
}

struct Pending {
    object: Object,
    dispatch: VolumeDispatch,
    sequence: Version,
    call: VolumeCall,
    floor: VolumeEngineFloor,
}

impl VolumeAuthority {
    async fn read(
        &self,
        store: &impl Store,
        kind: QueryKind,
    ) -> HostResult<Result<View, ErrorCode>> {
        Ok(store
            .read(Query {
                actor: Actor::Node(self.node),
                at: 0,
                kind,
            })
            .await?
            .map(|versioned| versioned.value))
    }

    async fn propose(
        &self,
        store: &impl Store,
        mutation: Mutation,
        if_match: Option<Version>,
        salt: impl Serialize,
    ) -> HostResult<Applied> {
        let operation = operation(&(self.node, salt, &mutation));
        let Outcome::V1(applied) = store
            .propose(Command::V2(CommandV2 {
                actor: Actor::Node(self.node),
                at: 0,
                if_match,
                operation: Some(operation),
                mutation,
            }))
            .await?;
        Ok(applied)
    }

    async fn allocate(
        &self,
        store: &impl Store,
        object: Object,
        target: NodeActor,
    ) -> HostResult<StorageStep> {
        let plan = match self.read(store, QueryKind::PlanVolume { object }).await? {
            Ok(View::VolumeAllocation(plan)) => plan,
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(ErrorCode::NotFound) => return Ok(StorageStep::Gone),
            Err(code) => return Ok(StorageStep::Rejected(code)),
        };
        let Some(plan) = plan else {
            return Ok(StorageStep::Unallocated);
        };
        if plan.node != target {
            return Ok(StorageStep::Elsewhere);
        }
        let copy = Uuid::new_v4();
        let mutation = Mutation::AllocateVolume {
            object,
            copy_id: copy,
            node: plan.node,
            expected_ledger: plan.ledger_revision,
        };
        Ok(
            match self
                .propose(store, mutation, Some(plan.volume_version), ())
                .await?
            {
                Applied::Resource(_) => StorageStep::Allocated { copy },
                Applied::Rejected(code) => StorageStep::Rejected(code),
                Applied::PermanentVersionConflict { .. } => {
                    StorageStep::Rejected(ErrorCode::VersionConflict)
                }
                _ => return Err(StoreError::Corrupt.into()),
            },
        )
    }

    async fn detached(
        &self,
        store: &impl Store,
        object: Object,
    ) -> HostResult<Result<Detached, StorageStep>> {
        let (volume, copy) = match self.read(store, QueryKind::VolumeCopy { object }).await? {
            Ok(View::VolumeCopy { volume, copy }) => (volume, copy),
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(ErrorCode::NotFound) => return Ok(Err(StorageStep::Gone)),
            Err(code) => return Ok(Err(StorageStep::Rejected(code))),
        };
        let Some(copy) = copy.map(|copy| Copy {
            id: copy.id,
            node: copy.node,
            epoch: copy.epoch,
            provision_started: copy.provision_started,
            provisioned: copy.provisioned,
            answered_epoch: copy.answered_epoch,
            ownership_uncertain: copy.ownership_uncertain,
            refusal: copy.refusal,
            stale: copy.stale,
            observed_bytes: copy.observed_bytes,
            observed_sequence: copy.observed_sequence,
            attached: copy.attachment.is_some(),
            dispatch: copy.dispatch,
        }) else {
            return Ok(Err(StorageStep::Unallocated));
        };
        if copy.node != self.node {
            return Ok(Err(StorageStep::Elsewhere));
        }
        if copy.stale {
            return Ok(Err(StorageStep::Held(VolumeHold::Stale)));
        }
        // An outstanding observation can coexist with a writer grant.
        // Leave even its replay to the consumer adapter.
        if copy.attached {
            return Ok(Err(StorageStep::Held(VolumeHold::Attachment)));
        }
        if copy.provisioned && copy.answered_epoch.is_none() {
            return Ok(Err(StorageStep::Held(VolumeHold::Floor)));
        }
        Ok(Ok(Detached {
            object,
            volume,
            copy,
        }))
    }

    async fn dispatch(
        &self,
        store: &impl Store,
        candidate: Detached,
    ) -> HostResult<Result<Pending, StorageStep>> {
        let Detached {
            object,
            volume,
            copy,
        } = candidate;
        let dispatch = match copy.dispatch {
            Some(dispatch) => dispatch,
            None => {
                let operation = match next(&volume, &copy) {
                    Ok(Some(operation)) => operation,
                    Ok(None) => return Ok(Err(StorageStep::Idle)),
                    Err(hold) => return Ok(Err(StorageStep::Held(hold))),
                };
                let mutation = Mutation::BeginVolumeOperation {
                    object,
                    copy_id: copy.id,
                    generation: volume.generation,
                    epoch: copy.epoch,
                    operation,
                };
                match self.propose(store, mutation, None, Uuid::new_v4()).await? {
                    Applied::VolumeDispatch(dispatch) => dispatch,
                    Applied::Rejected(code) => return Ok(Err(StorageStep::Rejected(code))),
                    _ => return Err(StoreError::Corrupt.into()),
                }
            }
        };
        let Some(effect) = effect(&dispatch) else {
            return Ok(Err(StorageStep::Held(VolumeHold::Attachment)));
        };
        let volume_id = volume_engine_id(object);
        let floor = match self
            .read(store, QueryKind::VolumeEngineFloor { volume_id })
            .await?
        {
            Ok(View::VolumeEngineFloor(floor)) => floor,
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(code) => return Ok(Err(StorageStep::Rejected(code))),
        };
        let Some(floor) = floor.filter(|floor| {
            floor.copy_id == copy.id
                && floor.generation == dispatch.engine_generation
                && floor.epoch == dispatch.epoch
                && !floor.deleted
        }) else {
            return Ok(Err(StorageStep::Held(VolumeHold::Floor)));
        };
        let call = VolumeCall {
            operation_id: dispatch.operation_id,
            volume: volume_id,
            copy: copy.id,
            generation: dispatch.engine_generation,
            epoch: dispatch.epoch,
            consumer: dispatch.engine_consumer,
            effect,
        };
        Ok(Ok(Pending {
            object,
            dispatch,
            sequence: copy
                .observed_sequence
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?,
            call,
            floor,
        }))
    }

    async fn report(
        &self,
        store: &impl Store,
        job: Pending,
        event: VolumeEvent,
    ) -> HostResult<StorageStep> {
        let Pending {
            object,
            dispatch,
            sequence,
            call,
            floor,
        } = job;
        // A refusal is not proof of deletion. Preserve this dispatch so
        // repeated steps cannot fill the journal with fresh failed deletes.
        if call.effect == VolumeEffect::Delete {
            if let VolumeEvent::Refused { reason } = event {
                return Ok(StorageStep::Held(VolumeHold::Refused(reason)));
            }
        }
        // An observation carries no engine-confirmed epoch. Publishing Ready
        // after an uncertain first provision would allow use of the copy
        // without any floor to reject an older root on the next open.
        if floor.answered_epoch.is_none()
            && matches!(
                event,
                VolumeEvent::Observed {
                    state: VolumeEngineState::Ready,
                    ..
                }
            )
        {
            return Ok(StorageStep::Held(VolumeHold::Floor));
        }
        let report = VolumeReport {
            operation_id: dispatch.operation_id,
            copy_id: call.copy,
            generation: dispatch.generation,
            epoch: dispatch.epoch,
            sequence,
            consumer: dispatch.consumer,
            event,
        };
        Ok(
            match self
                .propose(store, Mutation::ReportVolume { object, report }, None, ())
                .await?
            {
                Applied::Rejected(code) => StorageStep::Rejected(code),
                _ => StorageStep::Reported {
                    operation: dispatch.operation,
                    event,
                },
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{ProjectScope, VolumeExposure, VolumePlacement, VolumeSpec};

    fn volume(state: VolumeState) -> Volume {
        Volume {
            id: Uuid::from_u128(1),
            project: ProjectScope {
                organisation_id: Uuid::from_u128(2),
                project_id: Uuid::from_u128(3),
            },
            spec: VolumeSpec {
                size_bytes: 8192,
                placement: VolumePlacement::Scheduled,
            },
            generation: 2,
            version: 3,
            state,
            observed: None,
            conditions: Vec::new(),
        }
    }

    fn copy() -> Copy {
        Copy {
            id: Uuid::from_u128(4),
            node: NodeActor {
                node_id: Uuid::from_u128(5),
                incarnation: 1,
            },
            epoch: 1,
            provision_started: true,
            provisioned: true,
            answered_epoch: Some(1),
            ownership_uncertain: false,
            refusal: None,
            stale: false,
            observed_bytes: Some(4096),
            observed_sequence: 1,
            attached: false,
            dispatch: None,
        }
    }

    #[test]
    fn the_host_never_chooses_attachment_work_and_holds_final_refusals() {
        let desired = volume(VolumeState::Desired);
        assert_eq!(next(&desired, &copy()), Ok(Some(VolumeOperation::Grow)));
        let attached = Copy {
            attached: true,
            ..copy()
        };
        assert_eq!(next(&desired, &attached), Err(VolumeHold::Attachment));
        assert_eq!(
            next(&volume(VolumeState::Deleting), &attached),
            Err(VolumeHold::Attachment)
        );
        assert_eq!(
            next(&volume(VolumeState::Deleting), &copy()),
            Ok(Some(VolumeOperation::Delete))
        );
        let refused = Copy {
            refusal: Some(VolumeRefusal::Rejected),
            ..copy()
        };
        assert_eq!(
            next(&desired, &refused),
            Err(VolumeHold::Refused(VolumeRefusal::Rejected))
        );
        let absent = Copy {
            provisioned: false,
            observed_bytes: None,
            refusal: Some(VolumeRefusal::Missing),
            ..copy()
        };
        assert_eq!(
            next(&desired, &absent),
            Ok(Some(VolumeOperation::Provision))
        );
        let started = Copy {
            refusal: None,
            ..absent
        };
        assert_eq!(next(&desired, &started), Ok(None));
        let lost = Copy {
            observed_bytes: None,
            ..copy()
        };
        assert_eq!(next(&desired, &lost), Ok(Some(VolumeOperation::Observe)));
        let ready = Copy {
            observed_bytes: Some(8192),
            ..copy()
        };
        assert_eq!(next(&desired, &ready), Ok(None));

        let dispatch = |operation| VolumeDispatch {
            engine_generation: 1,
            engine_consumer: Uuid::from_u128(4),
            operation_id: 7,
            generation: 2,
            epoch: 1,
            consumer: None,
            operation,
            proof_id: None,
            size_bytes: None,
        };
        for operation in [
            VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
            VolumeOperation::Detach,
            VolumeOperation::ResolveDetach {
                proof_id: Uuid::from_u128(8),
            },
            // A sized dispatch without its committed size is not run.
            VolumeOperation::Provision,
        ] {
            assert_eq!(effect(&dispatch(operation)), None);
        }
    }
}
