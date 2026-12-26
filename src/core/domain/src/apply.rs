use crate::{
    operation::{self, route, HttpRoute},
    *,
};
use canaveral_api::OperationId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) mod compose;
pub(crate) mod compute;
mod container;
use storage::database;
mod endpoint_projection;
mod environment;
pub(crate) use environment::memory_assignment_ids;
pub(crate) mod execution;
use identity::lease_key;
pub use identity::lease_key::LeaseCredential;
mod identity;
mod maintenance;
mod mutation;
mod network;
mod permanent;
mod ports;
mod project_endpoints;
mod project_network;
pub(crate) mod scope;
use ports::{CapacityReservations as _, NodeFacts as _};
pub(crate) use scope::{OwnedKey, Owner, OwnerView, Staged};
mod storage;
// Network's handlers keep their `apply::hostname` and `apply::ingress` paths.
pub use maintenance::{
    Maintenance, PruneTarget, ReceiptQueue, PRUNE_LIMIT, RECEIPT_QUOTA, RECEIPT_REPLAY_WINDOW,
};
#[cfg(test)]
use mutation::prepare;
use mutation::{mutation_access, LeaseGeneration, Plan};
// Identity's names stay reachable under `apply` so sibling modules keep compiling
// unchanged.
pub(crate) use endpoint_projection::project_endpoint_aliases;
pub use identity::validate_setup_note;
use identity::{check, check_watch, identify, project_member_name, Identity, Target};

pub fn ingress_limits(reader: &impl Reader) -> StorageResult<IngressLimits> {
    network::limits(reader)
}
use crate::network::{
    disjoint_workload_range, HostProjectNetwork, MeshPlacementAdmission, ProjectNetwork,
    ProjectNetworkSlice, MAX_HOST_PROJECT_NETWORKS,
};
pub(crate) use project_network::{
    committed_host_networks, committed_project_network, host_project_networks,
    project_member_address, routed_project_slices,
};

/// Whether Container has committed `work` for `launch` on `node`. Composition
/// passes Environment's quota fact for the registry gate.
pub(crate) fn committed_container_work(
    reader: &impl Reader,
    node: &Node,
    project: ProjectScope,
    work: PermanentWork,
    launch: Fingerprint,
) -> StorageResult<bool> {
    container::placement::committed_container_work(
        reader,
        &environment::Quota,
        node,
        project,
        work,
        launch,
    )
}

/// Keys define the storage indexes. Scoped IDs are always looked up with their
/// complete collection key. Credential indexes are internal and never enumerated.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum RecordKey {
    HostnameLimits,
    SharedWebListeners(Uuid),
    SharedWebPort(u16),
    HostnameClaim(Object),
    HostnameOrder(Object, Version),
    HostnameCertificate(Object, Version),
    HostnameCertificateMaterial(Object, Version),
    HostnameAcmeAccount(AcmeEnvironment),
    HostnameWrappingKey,
    HostnameOwner(String),
    HostnameEpoch(String),
    HostnameEpochMaintenance,
    HostnameEpochPruneQueue(u64),
    ProjectHostnames(ProjectScope),
    NodeHostnames(NodeActor),
    NodeHostnameRoutes(NodeActor),
    NodeHostnameChallenges(NodeActor),
    HostnameOrders(Option<ProjectScope>),
    IngressLimits,
    IngressAddresses(NodeActor),
    IngressPlatform(NodeActor),
    IngressDelegation(ProjectScope),
    IngressPermission(Object),
    IngressClaim(Object),
    IngressPort(u16),
    IngressProject(ProjectScope),
    IngressNode(NodeActor),
    IngressSequence,
    IngressFence(NodeActor),
    IngressFenceQueue,
    IngressFenceEntry(u64),
    IngressFenceMaintenanceIssue,
    IngressProjectionRevision(NodeActor),
    IngressBudget(ProjectScope),
    IngressObservation(Object, NodeActor),
    IngressReportedStates(NodeActor),
    IngressReportUntil(NodeActor),
    MeshPlacementAdmission(Uuid),
    MeshFences,
    ProjectNetworkSlots,
    ProjectNetwork(ProjectScope),
    ProjectNetworkHost(Uuid),
    ProjectNetworkSequence,
    PinnedServiceImages(Object),
    RemoteProgress(Object, u16),
    CapacityLedger(Uuid),
    AssignmentNode(Uuid),
    EphemeralAssignment(Uuid),
    LeaseCredential(Object),
    EphemeralPolicy(EphemeralScope),
    EphemeralCeiling(Uuid),
    PermanentUsage(EphemeralScope),
    PermanentPermit(Object, u16),
    PermanentPermitSequence,
    PermanentFence(NodeActor),
    PermanentDrain(NodeActor),
    PermanentRuns(Object),
    DatabaseName(ProjectScope, String),
    DatabaseService(Object),
    // Storage's volume keys are sealed: only Storage builds their payloads.
    VolumeCopy(storage::keys::VolumeCopyKey),
    VolumeCopyIdentity(storage::keys::CopyIdentityKey),
    VolumeRecoveryAudit(storage::keys::RecoveryAuditKey),
    VolumeFloorRevision(storage::keys::FloorRevisionKey),
    ExecutionVolumes(storage::keys::ExecutionVolumesKey),
    VolumeConsumerStopped(storage::keys::ConsumerStoppedKey),
    VolumeUsage(storage::keys::VolumeUsageKey),
    VolumeOperationSequence(storage::keys::OperationSequenceKey),
    PermanentRestart(Object, u16),
    ServiceReplicaSpan(Object),
    ServiceHealth(Version),
    ServiceRestartStreak(Object, u16),
    PermanentProtection(Object),
    PermanentExecutionFence(Version),
    AssignmentRevision(Uuid),
    PermanentReservation(Uuid),
    EphemeralUsage(EphemeralScope),
    EphemeralService(EphemeralScope),
    EphemeralQueue,
    EphemeralHistory(ProjectScope),
    EphemeralShapeCount(ProjectScope),
    EphemeralShapeId {
        project: ProjectScope,
        fit: String,
    },
    EphemeralRefusals(ProjectScope),
    /// The last generation a project assigned. Kept after the project is
    /// deleted so a re-created project never reuses a generation.
    EphemeralGeneration(ProjectScope),
    EphemeralHold(Uuid),
    EphemeralTrigger(Object),
    NodeDefaults,
    JoinVerifier(Verifier),
    JoinBinding(Uuid),
    Subject(Subject),
    OrganisationGrant(Uuid, Uuid),
    ProjectGrant(ProjectScope, Uuid),
    Password(Uuid),
    AccountMemberships(Uuid),
    MembershipRevision(Uuid, Uuid),
    OrganisationWatchRevision(Uuid, Uuid),
    ProjectWatchRevision(Uuid, ProjectScope),
    OrganisationRevision(Uuid),
    Session(Verifier),
    SessionId(Uuid, Uuid),
    BootstrapSetup,
    ProjectKey(Verifier),
    Setup(Verifier),
    PendingSetup(Object),
    Receipt(ReceiptKey),
    ReceiptQueue(ReceiptBudget),
    BudgetReceipt(ReceiptBudget, u64),
    Maintenance,
    PruneQueue(u64),
    SchedulerMaintenance,
    SchedulerPruneQueue(u64),
    HostContact(crate::cluster_records::protected::ContactId),
    LeaseAdmission(crate::cluster_records::protected::AdmissionId),
    LeasePermit(crate::cluster_records::protected::PermitId),
    ProtectedHostLiveness(NodeActor),
    InstallationEpoch,
    /// The installation recovery public key (D124), a singleton.
    RecoveryKey,
    LossTimingProfile,
    ProtectedHostLoss(NodeActor),
    StatelessReplacement(Uuid),
    ReplacementGeneration(Version),
    LabLossTiming,
    ProtectedHostFailover,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ReceiptPrincipal {
    Internal,
    Node(NodeActor),
    Join(Verifier),
    Account(Uuid),
    Session(Verifier),
    Setup(Verifier),
    ProjectKey(Verifier),
}

/// Accounting only. Receipt keys never include the budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ReceiptBudget {
    Ordinary(ReceiptPrincipal),
    Scheduler(NodeActor),
    Observation(NodeActor),
    Terminal(NodeActor),
}

/// Terminal commands record a one-time fact: a stop, a fence, a removal, or
/// capacity coming back (an ephemeral destroy or failure, an unassignment, a
/// withdrawn preemption hold). They are admitted whatever any budget holds.
/// Each fact can complete once, so each writes at most one receipt; a
/// redundant or refused one writes none. A fencing hold is terminal only
/// while it newly fences the node: changing a fenced node's drain flag is an
/// ordinary command, since it can repeat.
fn terminal(reader: &impl Reader, mutation: &Mutation) -> StorageResult<bool> {
    Ok(match mutation {
        Mutation::ReportPermanent { report, .. } => report.state == ReplicaState::Stopped,
        // An effect opens a dispatch, and its report consumes that dispatch.
        // Keep detach and delete available when the scheduler queue is full.
        Mutation::BeginVolumeOperation { operation, .. } => *operation != VolumeOperation::Observe,
        Mutation::ReportVolume { report, .. } => {
            !matches!(report.event, VolumeEvent::Observed { .. })
        }
        Mutation::ConfirmIngressWithdrawal { .. }
        | Mutation::Unassign { .. }
        | Mutation::WithdrawUnadmittedVm { .. }
        | Mutation::FinishServiceScaleDown { .. }
        | Mutation::ConfirmPermanentRemoval { .. }
        | Mutation::FencePermanentExecution { .. }
        | Mutation::DestroyEphemeral { .. }
        | Mutation::FailEphemeral { .. }
        | Mutation::CancelEphemeralPreemption { .. } => true,
        Mutation::SetPlacementHold { node, hold, .. } => {
            mutation::newly_fences(reader, *node, hold)?
        }
        _ => false,
    })
}

fn receipt_budget(
    reader: &impl Reader,
    principal: ReceiptPrincipal,
    mutation: &Mutation,
) -> StorageResult<ReceiptBudget> {
    let ReceiptPrincipal::Node(node) = principal else {
        return Ok(ReceiptBudget::Ordinary(principal));
    };
    Ok(match mutation {
        _ if terminal(reader, mutation)? => ReceiptBudget::Terminal(node),
        Mutation::BeginVolumeOperation {
            operation: VolumeOperation::Observe,
            ..
        }
        | Mutation::ReportVolume {
            report:
                VolumeReport {
                    event: VolumeEvent::Observed { .. },
                    ..
                },
            ..
        } => ReceiptBudget::Observation(node),
        Mutation::AllocateVolume { .. }
        | Mutation::GrantVolumeAttachments { .. }
        | Mutation::RefreshPermanentVolumes { .. } => ReceiptBudget::Scheduler(node),
        Mutation::ReportPermanent { .. }
        | Mutation::ReportServiceProbe { .. }
        | Mutation::RefreshServiceReadiness { .. }
        | Mutation::UpdatePermanentRun {
            update: PermanentRunUpdate::Observe(_),
            ..
        } => ReceiptBudget::Observation(node),
        Mutation::Assign { .. }
        | Mutation::AssignPermanent { .. }
        | Mutation::PermitPermanentReport { .. }
        | Mutation::SetPermanentProtection { .. }
        | Mutation::UpdatePermanentRun { .. } => ReceiptBudget::Scheduler(node),
        _ if environment::internal_command(mutation) => ReceiptBudget::Scheduler(node),
        _ => ReceiptBudget::Ordinary(principal),
    })
}

/// Terminal permanent and cluster replies carry their recorded version.
/// The volume exchange replays the dispatch or its bounded volume reply.
fn compact(applied: Applied) -> Applied {
    match applied {
        reply @ Applied::Resource(Resource::Volume(_)) => reply,
        Applied::Resource(resource) => Applied::Recorded {
            version: resource.version(),
        },
        other => other,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptKey {
    pub principal: ReceiptPrincipal,
    pub method: String,
    pub path: String,
    pub operation_id: Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupRecord {
    pub expires_at: Timestamp,
    pub member: Option<Object>,
    pub audit: Option<Object>,
    pub redeemed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Record {
    DatabaseName(Uuid),
    DatabaseServiceCount(u64),
    HostnameLimits(HostnameLimits),
    SharedWebListeners(NodeActor, SharedWebListeners),
    HostnameClaim(Box<HostnameClaim>),
    HostnameOrder(Box<HostnameOrder>),
    HostnameCertificate(HostnameCertificate),
    HostnameCertificateMaterial(Box<HostnameCertificateMaterial>),
    HostnameAcmeAccount(Box<HostnameAcmeAccount>),
    HostnameWrappingKey(HostnameWrappingKeyStatus),
    HostnameOrderTimes(Vec<Timestamp>),
    IngressLimits(IngressLimits),
    IngressBudget(network::IngressBudget),
    IngressObservation {
        observation: IngressObservation,
        until: Timestamp,
    },
    IngressReportedStates(Vec<(Version, IngressRuntimeState)>),
    IngressAddresses(Vec<std::net::IpAddr>),
    IngressDelegation(Vec<IngressPortRange>),
    IngressClaim(Box<IngressClaim>),
    IngressRoutes(Vec<Object>),
    IngressFenceEntry {
        listener: IngressRetirement,
        node: NodeActor,
        deadline: Timestamp,
    },
    IngressPermission,
    MeshPlacementAdmission(MeshPlacementAdmission),
    MeshFences(MeshFences),
    ProjectNetworkSlots(Vec<u8>),
    ProjectNetwork(ProjectNetwork),
    ProjectNetworkHost(Vec<ProjectScope>),
    PinnedServiceImages(PinnedServiceImages),
    RemoteProgress(RemoteProgress),
    CapacityLedger(CapacityLedger),
    AssignmentNode(Uuid),
    EphemeralObject(Object),
    LeaseCredential(LeaseCredential),
    EphemeralPolicy(EphemeralPolicy),
    PermanentUsage(EphemeralCapacity),
    PermanentObject(Object),
    PermanentReservation(PermanentReservation),
    PermanentPermit(ReportPermit),
    PermanentRuns(Vec<PermanentRun>),
    VolumeCopy(Box<VolumeCopy>),
    VolumeCopyOwner(Object),
    VolumeRecoveryAudit(VolumeRecoveryAudit),
    VolumeEngineFloor(VolumeEngineFloor),
    VolumeBytes(u64),
    VolumeObjects(Vec<Object>),
    PermanentRestart(PermanentRestart),
    ServiceReplicaSpan(u16),
    ServiceHealth(Box<container::readiness::Health>),
    ServiceRestartStreak {
        generation: Version,
        count: u32,
    },
    PermanentWork(PermanentWork),
    PermanentCleanupRun {
        run: PermanentRun,
        revision: Version,
        #[serde(default)]
        reported: bool,
    },
    PermanentProtection(PermanentProtection),
    ExecutionRevision(Version),
    EphemeralUsage(EphemeralUsage),
    EphemeralService(environment::Service),
    EphemeralQueue(environment::Queue),
    EphemeralHold(environment::Hold),
    EphemeralHoldRef(environment::HoldRef),
    EphemeralRank(EphemeralScope),
    EphemeralShapeCount(u32),
    EphemeralShapeId(Uuid),
    EphemeralHistory(std::collections::VecDeque<(Uuid, Object)>),
    EphemeralRefusals {
        minute: u64,
        count: u16,
    },
    EphemeralGeneration(u64),
    JoinBinding(Node),
    Resource(Resource),
    Tombstone,
    Pruned,
    ReceiptQueue(maintenance::ReceiptQueue),
    BudgetReceipt {
        at: Timestamp,
        key: ReceiptKey,
    },
    Maintenance(Maintenance),
    PruneEntry {
        at: Timestamp,
        target: PruneTarget,
    },
    Grant(Object),
    Password(PasswordHash),
    AccessRevision(Cursor),
    Memberships(Vec<Object>),
    Session {
        session: Session,
        revoked: bool,
    },
    Setup(SetupRecord),
    PendingSetup(Verifier),
    Receipt {
        at: Timestamp,
        fingerprint: Fingerprint,
        outcome: Outcome,
    },
    HostContact(HostContact),
    LeaseLedger(Box<LeaseLedger>),
    LeaseExecution(Uuid),
    ProtectedHostLiveness(crate::ProtectedHostLiveness),
    InstallationEpoch(u64),
    RecoveryKey(Box<crate::RecoveryKey>),
    LossTimingProfile(Box<crate::LossTimingProfile>),
    ProtectedHostLoss(Box<crate::ProtectedHostLoss>),
    StatelessReplacement(crate::StatelessReplacement),
    LabLossTiming,
    ProtectedHostFailover,
}

/// The caller supplies one transaction/snapshot for the entire call. Results
/// must follow the ordering documented on each method.
pub trait Reader {
    fn get(&self, key: &RecordKey) -> StorageResult<Option<Record>>;

    /// At most `limit` ephemeral lease assignment IDs in ascending UUID order,
    /// strictly after `after` if supplied. This reads only the assignment index.
    fn ephemeral_assignment_ids(
        &self,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<Uuid>>;

    /// Applied roster evidence supplied by the consensus adapter for this
    /// renewal. Standalone callers continue to use the admission's roster.
    fn renewal_roster(&self) -> Option<crate::persistence::RenewalRosterEvidence> {
        None
    }

    /// Whether this incarnation has a current protected admission.
    fn has_active_protected_execution(&self, node: NodeActor) -> StorageResult<bool>;

    /// Rows (including tombstones) in `collection`, in ascending UUID byte
    /// order, strictly after `after` if supplied, with at most `limit` rows.
    fn objects(
        &self,
        collection: Collection,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<(Object, Record)>>;

    /// First index key after the cursor, without decoding its payload.
    fn next_object_id(
        &self,
        collection: Collection,
        after: Option<Uuid>,
    ) -> StorageResult<Option<Uuid>> {
        Ok(self
            .objects(collection, after, 1)?
            .first()
            .map(|(object, _)| object.id))
    }

    /// Exclusive retention floor and latest committed position. Empty is (0,0).
    fn change_bounds(&self) -> StorageResult<(Cursor, Cursor)>;

    /// At most `limit` retained rows strictly after the cursor, ascending.
    fn change_rows(&self, after: Cursor, limit: usize) -> StorageResult<Vec<ChangeRecord>>;
}

impl<T: Reader + ?Sized> Reader for &T {
    fn has_active_protected_execution(&self, node: NodeActor) -> StorageResult<bool> {
        T::has_active_protected_execution(self, node)
    }

    fn get(&self, key: &RecordKey) -> StorageResult<Option<Record>> {
        T::get(self, key)
    }

    fn ephemeral_assignment_ids(
        &self,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<Uuid>> {
        T::ephemeral_assignment_ids(self, after, limit)
    }

    fn renewal_roster(&self) -> Option<crate::persistence::RenewalRosterEvidence> {
        T::renewal_roster(self)
    }

    fn objects(
        &self,
        collection: Collection,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<(Object, Record)>> {
        T::objects(self, collection, after, limit)
    }

    fn next_object_id(
        &self,
        collection: Collection,
        after: Option<Uuid>,
    ) -> StorageResult<Option<Uuid>> {
        T::next_object_id(self, collection, after)
    }

    fn change_bounds(&self) -> StorageResult<(Cursor, Cursor)> {
        T::change_bounds(self)
    }

    fn change_rows(&self, after: Cursor, limit: usize) -> StorageResult<Vec<ChangeRecord>> {
        T::change_rows(self, after, limit)
    }
}

pub trait Transaction: Reader {
    /// Replace a row. Record::Pruned physically removes the exact key.
    /// Record::Tombstone persists a resource ID reservation.
    fn put(&mut self, key: RecordKey, record: Record) -> StorageResult<()>;

    /// Allocate the next position and apply the phase 0 retention bound, in the
    /// same transaction. The first position is 1.
    fn append_change(&mut self, subject: Subject, change: Change) -> StorageResult<()>;
}

#[derive(Clone, Copy)]
enum Failure {
    Rejected(ErrorCode),
    Store(StoreError),
}

impl From<ErrorCode> for Failure {
    fn from(code: ErrorCode) -> Self {
        Self::Rejected(code)
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

type Decision<T> = Result<T, Failure>;

fn read_result<T>(result: Decision<T>) -> ReadResult<T> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(Failure::Rejected(code)) => Ok(Err(code)),
        Err(Failure::Store(error)) => Err(error),
    }
}

fn obj(collection: Collection, id: Uuid) -> Object {
    Object { collection, id }
}

/// Authorisation facts of a Foundation collection. `Collection` lives in
/// `canaveral-domain-foundation`, so the checks are an extension trait.
trait CollectionAccess {
    fn target(self) -> Target;
    fn read_action(self) -> Action;
    fn list_action(self) -> Action;
}

impl CollectionAccess for Collection {
    fn target(self) -> Target {
        if let Some(project) = self.project() {
            Target::Project(project)
        } else if let Some(organisation) = self.organisation() {
            Target::Organisation(organisation)
        } else {
            Target::Installation
        }
    }

    fn read_action(self) -> Action {
        match self {
            Self::Permanent { .. } => return Action::ReadPermanent,
            Self::Volumes { .. } => return Action::ReadVolume,
            Self::Databases { .. } => route(OperationId::GetDatabase),
            Self::LiveVolumes { .. }
            | Self::VolumeReferences { .. }
            | Self::VolumeEngineFloors { .. } => return Action::Internal,
            Self::PermanentLive { .. }
            | Self::PermanentRuns { .. }
            | Self::PermanentReconcile
            | Self::HostnameReconcile => return Action::Internal,
            Self::Ephemeral { .. } => route(OperationId::GetEphemeral),
            Self::EphemeralWaiting
            | Self::EphemeralHoldDeadline
            | Self::EphemeralTerminal
            | Self::EphemeralRank { .. }
            | Self::EphemeralShapes { .. }
            | Self::EphemeralShapeQueue { .. }
            | Self::EphemeralPriority { .. } => return Action::Internal,
            Self::Nodes => route(OperationId::GetNode),
            Self::JoinTokens => route(OperationId::ListJoinTokens),
            Self::Organisations => route(OperationId::GetOrganisation),
            Self::OrganisationMembers { .. } => route(OperationId::GetOrganisationMember),
            Self::Projects { .. } => route(OperationId::GetProject),
            Self::ProjectMembers { .. } => route(OperationId::GetProjectMember),
            Self::ProjectKeys { .. } => route(OperationId::GetProjectKey),
            Self::SetupCredentials { .. } => route(OperationId::GetSetupAudit),
        }
        .action()
    }

    fn list_action(self) -> Action {
        match self {
            Self::Databases { .. } => route(OperationId::ListDatabases),
            Self::Permanent { .. } => return Action::ReadPermanent,
            Self::Volumes { .. } => return Action::ReadVolume,
            Self::LiveVolumes { .. }
            | Self::VolumeReferences { .. }
            | Self::VolumeEngineFloors { .. } => return Action::Internal,
            Self::PermanentLive { .. }
            | Self::PermanentRuns { .. }
            | Self::PermanentReconcile
            | Self::HostnameReconcile => return Action::Internal,
            Self::Ephemeral { .. } => route(OperationId::ListEphemeral),
            Self::EphemeralWaiting
            | Self::EphemeralHoldDeadline
            | Self::EphemeralTerminal
            | Self::EphemeralRank { .. }
            | Self::EphemeralShapes { .. }
            | Self::EphemeralShapeQueue { .. }
            | Self::EphemeralPriority { .. } => return Action::Internal,
            Self::Nodes => route(OperationId::ListNodes),
            Self::JoinTokens => route(OperationId::ListJoinTokens),
            Self::Organisations => route(OperationId::ListOrganisations),
            Self::OrganisationMembers { .. } => route(OperationId::ListOrganisationMembers),
            Self::Projects { .. } => route(OperationId::ListProjects),
            Self::ProjectMembers { .. } => route(OperationId::ListProjectMembers),
            Self::ProjectKeys { .. } => route(OperationId::ListProjectKeys),
            Self::SetupCredentials { .. } => route(OperationId::ListSetupAudit),
        }
        .action()
    }
}

fn object_resource(reader: &impl Reader, object: Object) -> StorageResult<Option<Resource>> {
    resource(reader, Subject::Object(object))
}

fn resource(reader: &impl Reader, subject: Subject) -> StorageResult<Option<Resource>> {
    match reader.get(&RecordKey::Subject(subject))? {
        Some(Record::Resource(value)) => Ok(Some(value)),
        None | Some(Record::Tombstone) => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

fn required(reader: &impl Reader, object: Object) -> Decision<Resource> {
    object_resource(reader, object)?.ok_or(ErrorCode::NotFound.into())
}

fn organisation(reader: &impl Reader, id: Uuid) -> StorageResult<Option<Organisation>> {
    match object_resource(reader, obj(Collection::Organisations, id))? {
        Some(Resource::Organisation(value)) => Ok(Some(value)),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

fn project_object(project: ProjectScope) -> Object {
    obj(
        Collection::Projects {
            organisation_id: project.organisation_id,
        },
        project.project_id,
    )
}

/// Record one custom fixture outcome through the ordinary internal budget.
/// A custom apply hook bypasses the command planner and its receipt queue.
#[cfg(any(test, feature = "testing"))]
pub fn record_fixture_receipt(
    tx: &mut dyn Transaction,
    key: ReceiptKey,
    at: Timestamp,
    fingerprint: Fingerprint,
    outcome: Outcome,
) -> StorageResult<()> {
    let budget = ReceiptBudget::Ordinary(ReceiptPrincipal::Internal);
    if key.principal != ReceiptPrincipal::Internal
        || tx.get(&RecordKey::Receipt(key.clone()))?.is_some()
        || !maintenance::admit(tx, budget, at)?
    {
        return Err(StoreError::Corrupt);
    }
    tx.put(
        RecordKey::Receipt(key.clone()),
        Record::Receipt {
            at,
            fingerprint,
            outcome,
        },
    )?;
    let visit = maintenance::record(tx, key, budget, at)?;
    maintenance::schedule(tx, visit.into_iter().collect(), at)
}

/// Panics if the ephemeral, permanent or receipt state breaks one of its
/// invariants. Test and fixture stores run it after every command they apply.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn assert_invariants(tx: &crate::store::MemoryTransaction, after: &dyn std::fmt::Debug) {
    if let Err(problem) = environment::check_invariants(tx) {
        panic!("ephemeral invariant broken after {after:?}: {problem}");
    }
    if let Err(problem) = permanent::check_invariants(tx) {
        panic!("permanent invariant broken after {after:?}: {problem}");
    }
    if let Err(problem) = maintenance::check_receipts(tx) {
        panic!("receipt invariant broken after {after:?}: {problem}");
    }
}

#[cfg(any(test, feature = "testing"))]
pub(crate) fn advance_fixture_clock(tx: &mut impl Transaction, at: Timestamp) -> StorageResult<()> {
    let at = at.max(maintenance::clock(tx)?.at);
    maintenance::advance(tx, at)?;
    maintain_environment(tx, at)?;
    network::maintain(tx, at)
}

/// Runs Environment's maintenance sweep and hands the lease generations it
/// ended to Identity, which prunes their credentials in the same
/// transaction. Maintenance never starts a generation.
fn maintain_environment(tx: &mut impl Transaction, at: Timestamp) -> StorageResult<()> {
    let mut plan = Plan::new(Applied::Empty);
    for event in environment::maintain(tx, at)? {
        match event {
            LeaseGeneration::Ended { object } => lease_key::remove(&mut plan, object),
            LeaseGeneration::Started { .. } => return Err(StoreError::Corrupt),
        }
    }
    for (key, row) in plan.writes {
        tx.put(key, row)?;
    }
    Ok(())
}

/// Hands the lease generations Environment published in `plan` to Identity,
/// which stages each credential after the handler's own writes, in emission
/// order, for the command's `identity`.
fn hand_lease_generations(plan: &mut Plan, identity: Identity) {
    for event in std::mem::take(&mut plan.lease_generations) {
        match event {
            LeaseGeneration::Started { object, generation } => {
                lease_key::register(plan, object, identity, generation)
            }
            LeaseGeneration::Ended { object } => lease_key::remove(plan, object),
        }
    }
}

/// The rule comes from the log entry, never from a voter's upgrade time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandRules {
    MembersBuild,
    OwnersBuild,
    /// An owner edit that recognizes service volume destinations.
    ServiceEdit,
}

impl CommandRules {
    /// Only edits carry an untyped patch. Creates already have a typed spec.
    pub fn current(Command::V2(command): &Command) -> Self {
        Self::for_mutation(command)
    }

    fn for_mutation(command: &CommandV2) -> Self {
        match command.mutation {
            Mutation::EditPermanent { object, .. }
                if matches!(
                    object.collection,
                    Collection::Permanent {
                        resource_kind: PermanentKind::Service,
                        ..
                    }
                ) =>
            {
                Self::ServiceEdit
            }
            _ => Self::OwnersBuild,
        }
    }

    fn project_rules(self) -> ProjectRules {
        match self {
            Self::MembersBuild => ProjectRules::MembersBuild,
            Self::OwnersBuild | Self::ServiceEdit => ProjectRules::OwnersBuild,
        }
    }
}

pub fn apply(tx: &mut impl Transaction, command: Command) -> StorageResult<Outcome> {
    let rules = CommandRules::current(&command);
    apply_under(tx, command, rules)
}

/// Applies a logged command under the rules it was logged with, so an
/// entry gives the result it was acknowledged with whenever it is replayed.
/// `rules` must come from the log entry alone: every voter has to choose the
/// same one. New proposals use [`CommandRules::current`].
pub fn apply_under(
    tx: &mut impl Transaction,
    Command::V2(mut command): Command,
    rules: CommandRules,
) -> StorageResult<Outcome> {
    let at = maintenance::clock(tx)?.at;
    if let Mutation::AdvanceClock {
        expected_at,
        elapsed_seconds,
    } = command.mutation
    {
        let result = if command.actor != Actor::Internal {
            Applied::Rejected(ErrorCode::Forbidden)
        } else if !(1..=CLOCK_TICK_CAP).contains(&elapsed_seconds) {
            Applied::Rejected(ErrorCode::InvalidRequest)
        } else {
            if at == expected_at
                && tx
                    .get(&RecordKey::Subject(Subject::Installation))?
                    .is_some()
            {
                let next = at.saturating_add(u64::from(elapsed_seconds));
                maintenance::advance(tx, next)?;
                maintain_environment(tx, next)?;
                network::maintain(tx, next)?;
            }
            Applied::Empty
        };
        return Ok(result.into());
    }
    let initialising = matches!(
        (command.actor, &command.mutation),
        (Actor::Internal, Mutation::Initialise { .. })
    ) && tx
        .get(&RecordKey::Subject(Subject::Installation))?
        .is_none();
    if !initialising {
        command.at = at;
    }
    let decision = apply_command(tx, &command, rules);
    match decision {
        Ok(outcome) => Ok(outcome),
        Err(Failure::Rejected(code)) => Ok(Applied::Rejected(code).into()),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// What a command's operation already settled, before any new work.
enum Settled {
    /// The operation committed before: its recorded outcome.
    Replay(Outcome),
    /// New work, authenticated and authorised, with its receipt key.
    New {
        identity: Identity,
        receipt_key: Option<ReceiptKey>,
        binding_replay: Option<Outcome>,
    },
}

/// Authenticates and authorises a command, then resolves its operation
/// receipt. Apply runs this first; a read runs it alone to replay a committed
/// operation while new work is refused, so both resolve a replay the same way.
fn settle(tx: &impl Reader, command: &CommandV2, rules: ProjectRules) -> Decision<Settled> {
    let identity = identity::identify_under(tx, command.actor, command.at, rules)?;
    let access = mutation_access(&command.mutation)?;
    identity::guard(tx, identity, command)?;
    network::guard(tx, identity, &command.mutation)?;
    environment::guard(tx, identity, &command.mutation)?;
    permanent::guard(tx, identity, &command.mutation)?;
    storage::guard(tx, identity, &command.mutation)?;
    let binding_replay = mutation::cluster_guard(tx, identity, command)?;
    if access.method != Some("INTERNAL")
        && !matches!(
            command.mutation,
            Mutation::ReportInventory { .. }
                | Mutation::ConfirmControlSet { .. }
                | Mutation::ObserveHost { .. }
                | Mutation::IssueIngressProjection { .. }
        )
        && !matches!(
            (&command.mutation, identity),
            (Mutation::RotateNodeIdentity { .. }, Identity::Node(_))
        )
    {
        check(tx, identity, access.action, access.target)?;
    }
    let operation = command.operation.as_ref();
    // Observations can use their execution sequence as their replay watermark.
    let observation = matches!(
        command.mutation,
        Mutation::UpdatePermanentRun {
            update: PermanentRunUpdate::Observe(_),
            ..
        } | Mutation::ReportServiceProbe { .. }
    );
    if access.method.is_some() && operation.is_none() && !observation {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let receipt_key = match (access.method, identity, operation) {
        (Some(method), Identity::Person { account, .. }, Some(operation)) => Some(ReceiptKey {
            principal: if let (Mutation::SignOut, Actor::Session(verifier)) =
                (&command.mutation, command.actor)
            {
                ReceiptPrincipal::Session(verifier)
            } else {
                ReceiptPrincipal::Account(account)
            },
            method: method.to_owned(),
            path: access.path,
            operation_id: operation.id,
        }),
        (Some(method), Identity::Setup { verifier, .. }, Some(operation)) => Some(ReceiptKey {
            principal: ReceiptPrincipal::Setup(verifier),
            method: method.to_owned(),
            path: access.path,
            operation_id: operation.id,
        }),
        (Some(method), identity @ (Identity::Node(_) | Identity::Join(_)), Some(operation)) => {
            Some(ReceiptKey {
                principal: match identity {
                    Identity::Node(node) => ReceiptPrincipal::Node(node),
                    Identity::Join(verifier) => ReceiptPrincipal::Join(verifier),
                    _ => return Err(ErrorCode::Unauthenticated.into()),
                },
                method: method.to_owned(),
                path: access.path,
                operation_id: operation.id,
            })
        }
        (Some(method), Identity::Key { .. }, Some(operation)) => {
            let Actor::ProjectKey(verifier) = command.actor else {
                return Err(StoreError::Corrupt.into());
            };
            Some(ReceiptKey {
                principal: ReceiptPrincipal::ProjectKey(verifier),
                method: method.to_owned(),
                path: access.path,
                operation_id: operation.id,
            })
        }
        (Some("INTERNAL"), Identity::Internal, Some(operation)) => Some(ReceiptKey {
            principal: ReceiptPrincipal::Internal,
            method: "INTERNAL".to_owned(),
            path: access.path,
            operation_id: operation.id,
        }),
        _ => None,
    };
    if let Some(key) = &receipt_key {
        if let Some(record) = tx.get(&RecordKey::Receipt(key.clone()))? {
            let Record::Receipt {
                fingerprint,
                outcome,
                ..
            } = record
            else {
                return Err(StoreError::Corrupt.into());
            };
            if Some(fingerprint) == operation.map(|op| op.fingerprint) {
                // A raw lease key cannot be returned twice, so a claim replays
                // against the key it issued instead of its recorded outcome.
                if let (
                    Mutation::IssueLeaseKey {
                        scope,
                        generation,
                        previous,
                        ..
                    },
                    Outcome::V1(Applied::Empty),
                ) = (&command.mutation, &outcome)
                {
                    return lease_key::replay(
                        tx,
                        identity,
                        command.at,
                        *scope,
                        *generation,
                        *previous,
                    )
                    .map(Settled::Replay);
                }
                // A replay returns the recorded outcome unchanged, whatever
                // has happened to the resource since.
                return Ok(Settled::Replay(outcome));
            }
            return Err(ErrorCode::OperationConflict.into());
        }
        if matches!(&binding_replay, Some(Outcome::V1(Applied::Resource(Resource::Node(node))))
            if node.cluster.state == NodeState::Active)
        {
            return Ok(Settled::Replay(
                binding_replay.expect("active enrolment replay"),
            ));
        }
    }
    Ok(Settled::New {
        identity,
        receipt_key,
        binding_replay,
    })
}

/// The committed outcome of `command`'s operation, if it has one. The daemon
/// asks before refusing new work, so a retry of a committed operation still
/// gets its outcome while the work itself would be refused.
fn replay(reader: &impl Reader, command: &CommandV2) -> Decision<Option<Outcome>> {
    Ok(match settle(reader, command, ProjectRules::OwnersBuild)? {
        Settled::Replay(outcome) => Some(outcome),
        Settled::New { .. } => None,
    })
}

fn apply_command(
    tx: &mut impl Transaction,
    command: &CommandV2,
    rules: CommandRules,
) -> Decision<Outcome> {
    let (identity, receipt_key, binding_replay) = match settle(tx, command, rules.project_rules())?
    {
        Settled::Replay(outcome) => return Ok(outcome),
        Settled::New {
            identity,
            receipt_key,
            binding_replay,
        } => (identity, receipt_key, binding_replay),
    };
    let operation = command.operation.as_ref();
    // Receipt accounting follows the command's budget; the receipt key, and
    // so the operation's identity, never includes it.
    let budget = match &receipt_key {
        Some(key) => Some(receipt_budget(tx, key.principal, &command.mutation)?),
        None => None,
    };
    let terminal = terminal(tx, &command.mutation)?;
    // Admission depends only on this budget's own receipts. Terminal budgets
    // have no quota, so cleanup is admitted whatever other traffic has spent.
    if let Some(budget) = budget {
        if !maintenance::admit(tx, budget, command.at)? {
            return Err(ErrorCode::ReceiptQuotaExceeded.into());
        }
    }
    // A lifecycle command's live lookup runs only after its receipt is
    // checked, so a retried command returns its recorded outcome even once
    // the request it named has been forgotten.
    environment::bind(tx, identity, &command.mutation)?;
    let (normalised, expiry) = relative_time(tx, command)?;
    let command = normalised.as_ref().unwrap_or(command);
    let mut plan = match binding_replay {
        Some(Outcome::V1(applied)) => Plan::new(applied),
        None => match mutation::prepare_under(tx, identity, command, rules) {
            Ok(plan) => plan,
            // A stale claim must leave its operation ID available for re-proposal.
            Err(
                error @ Failure::Rejected(
                    ErrorCode::RateLimited
                    | ErrorCode::LeaseKeyClaimRaced
                    | ErrorCode::HostnameVerificationLimited,
                ),
            ) => return Err(error),
            Err(Failure::Rejected(code)) => Plan::new(Applied::Rejected(code)),
            Err(error) => return Err(error),
        },
    };
    hand_lease_generations(&mut plan, identity);
    #[cfg(any(test, feature = "testing"))]
    scope::check_plan(&command.mutation, &plan.writes, &plan.ported);
    let changed = !plan.writes.is_empty() || !plan.events.is_empty();
    let mut applied = plan.outcome;
    // A terminal command records its fact once. A redundant one (the fact is
    // already recorded) or a refused one is answered from the current state
    // and leaves no receipt, so repeating it cannot grow storage.
    let receipted = !terminal || (changed && !matches!(applied, Applied::Rejected(_)));
    if terminal {
        applied = compact(applied);
    }
    if !plan.events.is_empty() {
        let (_, Cursor(latest)) = tx.change_bounds()?;
        latest
            .checked_add(plan.events.len() as u64)
            .ok_or(StoreError::Corrupt)?;
    }
    let mut prune_targets = Vec::new();
    for (key, row) in plan.writes {
        match (&key, &row) {
            (RecordKey::HostnameEpoch(hostname), Record::ExecutionRevision(generation)) => {
                prune_targets.push(PruneTarget::HostnameEpoch {
                    hostname: hostname.clone(),
                    generation: *generation,
                });
            }
            // Identity's setup credentials and sessions expire.
            (key, row) => prune_targets.extend(identity::prune_target(key, row)),
        }
        tx.put(key, row)?;
    }
    // Capture names after the command's writes, including a new or renamed account.
    // Only the outcome and change log carry the projection.
    if let Applied::Resource(value) = &mut applied {
        project_member_name(tx, value).map_err(projection_failure)?;
    }
    if let Some(expires_at) = expiry {
        if !matches!(applied, Applied::Rejected(_)) {
            applied = Applied::Timed {
                outcome: Box::new(applied),
                expires_at,
            };
        }
    }
    let outcome = applied.into();
    for (subject, mut change) in plan.events {
        environment::record_terminal(tx, subject, &change, command.at)?;
        if let Change::Upsert { resource } = &mut change {
            project_member_name(tx, resource).map_err(projection_failure)?;
        }
        tx.append_change(subject, change)?;
    }
    if let (Some(key), Some(operation), Some(budget), true) =
        (receipt_key, operation, budget, receipted)
    {
        tx.put(
            RecordKey::Receipt(key.clone()),
            Record::Receipt {
                at: command.at,
                fingerprint: operation.fingerprint,
                outcome: Outcome::clone(&outcome),
            },
        )?;
        prune_targets.extend(maintenance::record(tx, key, budget, command.at)?);
    }
    maintenance::schedule(tx, prune_targets, command.at)?;
    Ok(outcome)
}

fn relative_time(
    reader: &impl Reader,
    command: &CommandV2,
) -> Decision<(Option<CommandV2>, Option<Timestamp>)> {
    let Mutation::RelativeTime { seconds, mutation } = &command.mutation else {
        return Ok((None, None));
    };
    let mut normalised = command.clone();
    normalised.mutation = *mutation.clone();
    let at = command.at;
    let at_plus = |at: Timestamp, seconds: Option<u32>, default: u64| -> Decision<Timestamp> {
        let duration = seconds.map_or(default, u64::from);
        if duration == 0 {
            return Err(ErrorCode::InvalidRequest.into());
        }
        Ok(issuer_deadline(at, duration).ok_or(ErrorCode::InvalidRequest)?)
    };
    let expiry = match &mut normalised.mutation {
        Mutation::CreateOrganisation {
            setup: Some(grant), ..
        }
        | Mutation::CreateOrganisationMember { setup: grant, .. }
        | Mutation::IssueSetup { setup: grant, .. }
        | Mutation::IssueFirstOwnerSetup { setup: grant, .. } => {
            grant.expires_at = at_plus(at, *seconds, MAX_SETUP_LIFETIME)?;
            grant.expires_at
        }
        Mutation::SignIn { expires_at, .. } if command.actor == Actor::Internal => {
            *expires_at = at_plus(at, *seconds, MAX_SESSION_LIFETIME)?;
            *expires_at
        }
        Mutation::SubmitEphemeral {
            project,
            request_id,
            spec,
        } => {
            spec.queue_deadline =
                environment::relative_queue_deadline(reader, *project, *request_id, at, *seconds)?;
            spec.queue_deadline
        }
        Mutation::RenewEphemeral { deadline, .. } => {
            *deadline = at_plus(at, *seconds, 0)?;
            *deadline
        }
        _ => return Err(ErrorCode::InvalidRequest.into()),
    };
    Ok((Some(normalised), Some(expiry)))
}

fn projection_failure(error: Failure) -> StoreError {
    match error {
        Failure::Store(error) => error,
        Failure::Rejected(_) => StoreError::Corrupt,
    }
}

pub fn read_view(reader: &impl Reader, query: Query) -> ReadResult<Versioned<View>> {
    read_result(read_snapshot(reader, query))
}

fn cluster_nodes(reader: &impl Reader) -> Decision<(Uuid, Vec<Node>)> {
    let Some(Resource::Installation(installation)) = resource(reader, Subject::Installation)?
    else {
        return Err(ErrorCode::NotFound.into());
    };
    let mut nodes = Vec::new();
    let mut after = None;
    loop {
        let rows = reader.objects(Collection::Nodes, after, MAX_PAGE_SIZE.into())?;
        let done = rows.len() < MAX_PAGE_SIZE.into();
        for (object, record) in rows {
            after = Some(object.id);
            if let Record::Resource(Resource::Node(node)) = record {
                nodes.push(node);
            }
        }
        if done {
            break;
        }
    }
    Ok((installation.id, nodes))
}

fn read_snapshot(reader: &impl Reader, query: Query) -> Decision<Versioned<View>> {
    let at = maintenance::clock(reader)?.at;
    let identity = identify(reader, query.actor, at)?;
    let value = match query.kind {
        QueryKind::Hostname(query) => network::read_hostname(reader, identity, query)?,
        QueryKind::Ingress(query) => network::read_ingress(
            reader,
            identity,
            query,
            &endpoint_projection::ComposedEndpoints { reader },
        )?,
        QueryKind::Get(Subject::Installation) => {
            check(
                reader,
                identity,
                route(OperationId::GetInstallation).action(),
                Target::Installation,
            )?;
            View::Resource(resource(reader, Subject::Installation)?.ok_or(ErrorCode::NotFound)?)
        }
        kind @ (QueryKind::Get(Subject::Object(object)) | QueryKind::ServiceOutput(object)) => {
            let action = if matches!(kind, QueryKind::ServiceOutput(_)) {
                Action::ReadServiceOutput
            } else {
                object.collection.read_action()
            };
            check(reader, identity, action, Target::Object(object))?;
            let mut value = required(reader, object)?;
            project_member_name(reader, &mut value).map_err(projection_failure)?;
            if let Resource::Permanent(permanent) = &mut value {
                permanent::project_cluster_vm_wait(reader, object, permanent, query.at)
                    .map_err(projection_failure)?;
                container::placement::project_status(
                    reader,
                    &environment::Quota,
                    &environment::Holds,
                    object,
                    permanent,
                )
                .map_err(projection_failure)?;
                network::project_status(
                    reader,
                    object,
                    permanent,
                    &endpoint_projection::ComposedEndpoints { reader },
                )
                .map_err(projection_failure)?;
            }
            View::Resource(value)
        }
        QueryKind::Get(Subject::Account(_)) => return Err(ErrorCode::NotFound.into()),
        QueryKind::List {
            collection,
            after,
            limit,
        } => View::Page(list(reader, identity, collection, after, limit, at)?),
        kind @ (QueryKind::GrantCandidates { .. }
        | QueryKind::LeaseKeyPrevious { .. }
        | QueryKind::Me
        | QueryKind::CheckSetup
        | QueryKind::Login { .. }
        | QueryKind::Session) => identity::read(reader, identity, query.actor, kind)?,
        QueryKind::LocalNode { node_id } => {
            check(reader, identity, Action::Internal, Target::Public)?;
            View::Resource(required(reader, obj(Collection::Nodes, node_id))?)
        }
        QueryKind::HostContact { node } => {
            check(reader, identity, Action::Internal, Target::Public)?;
            View::HostContact(crate::cluster_records::host_contact::read(
                &scope::OwnerView::reader(reader),
                node,
            )?)
        }
        QueryKind::LeaseAdmission {
            execution_generation,
        } => {
            check(reader, identity, Action::Internal, Target::Public)?;
            View::LeaseAdmission(lease_admission(reader, execution_generation)?)
        }
        QueryKind::ContainerFenceFloor {
            node,
            ref executions,
        } => {
            check(reader, identity, Action::Internal, Target::Public)?;
            if executions.len() > 1024 {
                return Err(ErrorCode::InvalidRequest.into());
            }
            View::ContainerFenceFloor(crate::cluster_records::protected::container_fence_floor(
                reader, node, executions,
            )?)
        }
        QueryKind::ExplainPlacement(request) => {
            check(
                reader,
                identity,
                route(OperationId::ExplainPlacement).action(),
                Target::Installation,
            )?;
            request.validate()?;
            View::Placement(placement_explanation(
                reader,
                &environment::Holds,
                &request,
                at,
                None,
            )?)
        }
        QueryKind::ServicePlacement {
            object,
            replica,
            time,
        } => container::placement::placement(
            reader,
            &environment::Quota,
            &environment::Holds,
            identity,
            object,
            replica,
            time,
        )?,
        QueryKind::RemoteDispatch {
            after,
            ref enrolment_key,
            controller,
            time,
        } => container::placement::dispatch(
            reader,
            &environment::Quota,
            identity,
            after,
            enrolment_key,
            controller,
            time,
        )?,
        QueryKind::RemoteVolumeWork {
            after,
            ref enrolment_key,
            controller,
            time,
        } => container::placement::volume_work(
            reader,
            &environment::Quota,
            identity,
            after,
            enrolment_key,
            controller,
            time,
        )?,
        QueryKind::ClusterVmWithdrawal { work } => {
            let Identity::Node(host) = identity else {
                return Err(ErrorCode::Unauthenticated.into());
            };
            if host != work.node() {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            View::ClusterVmWithdrawal(permanent::cluster_vm_withdrawn(reader, work)?)
        }
        QueryKind::ClusterVmOffers { after } => {
            permanent::cluster_vm_offer(reader, identity, after)?
        }
        QueryKind::PlanClusterVm {
            object,
            generation,
            observed_at,
        } => {
            scheduler_control(reader, identity)?;
            let vm = permanent::row(reader, object)?;
            if vm.generation != generation {
                return Err(ErrorCode::PermanentPlacementStale.into());
            }
            View::PlacementDecision(permanent::plan_cluster_vm(
                reader,
                object,
                &vm,
                observed_at,
            )?)
        }
        QueryKind::PlanPlacement {
            workload_id,
            request,
        } => {
            scheduler_control(reader, identity)?;
            request.validate()?;
            let decision = match reader.get(&RecordKey::AssignmentNode(workload_id))? {
                Some(Record::AssignmentNode(_)) => {
                    PlacementDecision::blocked(ErrorCode::AssignmentAlreadyReserved)
                }
                None => {
                    placement_explanation(
                        reader,
                        &environment::Holds,
                        &request,
                        at,
                        Some(workload_id),
                    )?
                    .decision
                }
                _ => return Err(StoreError::Corrupt.into()),
            };
            View::PlacementDecision(decision)
        }
        QueryKind::AssignmentNode { workload_id } => {
            scheduler_control(reader, identity)?;
            let target = match reader.get(&RecordKey::AssignmentNode(workload_id))? {
                Some(Record::AssignmentNode(node_id)) => {
                    let Resource::Node(node) = required(reader, obj(Collection::Nodes, node_id))?
                    else {
                        return Err(StoreError::Corrupt.into());
                    };
                    Some(NodeActor {
                        node_id,
                        incarnation: node.cluster.incarnation,
                    })
                }
                None => None,
                _ => return Err(StoreError::Corrupt.into()),
            };
            View::AssignmentNode(target)
        }
        QueryKind::PermanentReconcile { after, limit } => {
            scheduler_control(reader, identity)?;
            let limit = page_size(limit)?;
            let rows = reader.objects(Collection::PermanentReconcile, after, limit)?;
            let mut items = Vec::with_capacity(rows.len());
            let mut next_after = None;
            for (index, record) in rows {
                let Record::PermanentObject(object) = record else {
                    return Err(StoreError::Corrupt.into());
                };
                let value = permanent::row(reader, object)?;
                items.push(PermanentReconcileItem {
                    object,
                    replicas: value.spec.replica_count(),
                    retiring: permanent::retiring_replica(reader, object, &value)?,
                });
                next_after = Some(index.id);
            }
            View::PermanentReconcile { items, next_after }
        }
        QueryKind::PermanentRunScan { after } => {
            let Identity::Node(node) = identity else {
                return Err(ErrorCode::Unauthenticated.into());
            };
            mutation::cluster_view::node_at(reader, node)?;
            let entry = reader
                .objects(Collection::PermanentRuns { node }, after, 1)?
                .pop();
            match entry {
                Some((index, record)) => {
                    let work = match record {
                        Record::PermanentWork(work) => work,
                        Record::PermanentCleanupRun { run, .. } => run.work,
                        _ => return Err(StoreError::Corrupt.into()),
                    };
                    View::PermanentRunScan {
                        work: Some(work),
                        next_after: Some(index.id),
                    }
                }
                None => View::PermanentRunScan {
                    work: None,
                    next_after: None,
                },
            }
        }
        QueryKind::PermanentCleanupRun { work } => {
            permanent::cleanup_run_view(reader, identity, work)?
        }
        QueryKind::PermanentScanAfter { after, runs } => {
            let collection = if runs {
                let Identity::Node(node) = identity else {
                    return Err(ErrorCode::Unauthenticated.into());
                };
                mutation::cluster_view::node_at(reader, node)?;
                Collection::PermanentRuns { node }
            } else {
                scheduler_control(reader, identity)?;
                Collection::PermanentReconcile
            };
            View::PermanentScanAfter(reader.next_object_id(collection, after)?)
        }
        QueryKind::ProjectEndpoints { consumer } => {
            // Composition authorises the consumer and supplies the ready
            // replicas; Network addresses them in its committed network.
            let project = endpoint_projection::consumer_project(reader, identity, consumer)?;
            project_endpoints::read(
                reader,
                project,
                (
                    consumer.node(),
                    permanent_assignment(consumer.object, consumer.replica),
                ),
                |assignments, clock| {
                    endpoint_projection::project_candidates(
                        reader,
                        consumer.object.collection,
                        assignments,
                        clock,
                    )
                },
            )?
        }
        QueryKind::ServiceEndpoints {
            object,
            consumer,
            after,
            limit,
        } => container::readiness::endpoints(reader, identity, object, consumer, after, limit)?,
        QueryKind::PermanentExecution { object, replica } => View::PermanentExecution(Box::new(
            permanent::execution(reader, identity, object, replica)?,
        )),
        QueryKind::LocalCluster => {
            check(reader, identity, Action::Internal, Target::Public)?;
            let (installation_id, nodes) = cluster_nodes(reader)?;
            View::LocalCluster {
                installation_id,
                nodes,
            }
        }
        QueryKind::JoinMaterial => {
            check(
                reader,
                identity,
                route(OperationId::GetJoinMaterial).action(),
                Target::Installation,
            )?;
            let (installation_id, nodes) = cluster_nodes(reader)?;
            View::JoinMaterial(JoinMaterial::from_nodes(installation_id, &nodes))
        }
        QueryKind::NodeUsage { node_id } => {
            let object = obj(Collection::Nodes, node_id);
            check(
                reader,
                identity,
                route(OperationId::GetNodeUsage).action(),
                Target::Object(object),
            )?;
            let Resource::Node(node) = required(reader, object)? else {
                return Err(StoreError::Corrupt.into());
            };
            View::NodeUsage(
                mutation::cluster_view::ledger(&OwnerView::reader(reader), node_id)?
                    .usage_summary(node.cluster.budgets),
            )
        }
        QueryKind::Clock => {
            if !matches!(identity, Identity::Internal) {
                return Err(ErrorCode::Forbidden.into());
            }
            View::Clock(at)
        }
        QueryKind::EphemeralCeiling { organisation_id } => {
            check(
                reader,
                identity,
                route(OperationId::GetOrganisationEphemeralCeiling).action(),
                Target::Organisation(organisation_id),
            )?;
            View::EphemeralPolicy(environment::ceiling(reader, organisation_id)?)
        }
        QueryKind::BulkLease {
            control,
            target,
            verifier,
        } => {
            if !matches!(identity, Identity::Internal) {
                return Err(ErrorCode::NotFound.into());
            }
            View::BulkLease(lease_key::check_bulk(
                reader, at, control, target, verifier,
            )?)
        }
        QueryKind::LeaseTarget { scope, verifier }
        | QueryKind::LifecycleLeaseTarget { scope, verifier } => {
            if !matches!(identity, Identity::Internal) {
                return Err(ErrorCode::NotFound.into());
            }
            let lifecycle = matches!(query.kind, QueryKind::LifecycleLeaseTarget { .. });
            View::LeaseTarget(lease_key::check_key(
                reader, at, scope, verifier, lifecycle,
            )?)
        }
        QueryKind::EphemeralPolicy(scope) => environment::read_policy(reader, identity, scope)?,
        QueryKind::EphemeralQueue => {
            check(
                reader,
                identity,
                route(OperationId::GetEphemeralQueue).action(),
                Target::Installation,
            )?;
            View::EphemeralQueue(EphemeralQueueSummary {
                waiting: environment::waiting(reader)?,
            })
        }
        QueryKind::ExplainEphemeral {
            project,
            request_id,
        } => environment::explain(reader, identity, at, project, request_id)?,
        QueryKind::PlanEphemeralAdmission => {
            scheduler_control(reader, identity)?;
            View::EphemeralAdmission(environment::choose(reader, at)?)
        }
        QueryKind::ScanEphemeralExpiry(cursor) => {
            scheduler_control(reader, identity)?;
            View::EphemeralExpiry(environment::scan_expiry(reader, at, cursor)?)
        }
        QueryKind::RecoveryKey => {
            check(
                reader,
                identity,
                route(OperationId::GetRecoveryKey).action(),
                Target::Installation,
            )?;
            View::RecoveryKey(
                mutation::recovery_key::current(reader)?
                    .ok_or(ErrorCode::NotFound)?
                    .status(),
            )
        }
        QueryKind::NodeDefaults => {
            check(
                reader,
                identity,
                route(OperationId::GetNodeDefaults).action(),
                Target::Installation,
            )?;
            View::Resource(Resource::NodeDefaults(mutation::node_defaults(reader)?))
        }
        QueryKind::CapacityLedger { node } => {
            check(reader, identity, Action::Internal, Target::Public)?;
            mutation::cluster_view::node_at(reader, node)?;
            View::CapacityLedger(mutation::cluster_view::ledger(
                &OwnerView::reader(reader),
                node.node_id,
            )?)
        }
        QueryKind::LocalInstallationStatus { setup } => {
            check(reader, identity, Action::Internal, Target::Public)?;
            let Some(Resource::Installation(installation)) =
                resource(reader, Subject::Installation)?
            else {
                return Err(ErrorCode::NotFound.into());
            };
            let setup_active = if let Some(verifier) = setup {
                identity::bootstrap_setup_active(reader, verifier, at)?
            } else {
                false
            };
            View::LocalInstallationStatus {
                name: installation.name,
                setup_active,
            }
        }
        QueryKind::LocalVolumeCandidate { cursor } => {
            storage::local_candidate(reader, identity, cursor)?
        }
        QueryKind::EnrolledVolumeCandidate {
            host,
            ref enrolment_key,
            organisation_id,
            time,
            cursor,
        } => container::placement::enrolled_volume_candidate(
            reader,
            identity,
            host,
            enrolment_key,
            organisation_id,
            time,
            cursor,
        )?,
        QueryKind::PlanVolume { object } => storage::plan_volume(reader, identity, object)?,
        QueryKind::VolumeRecovery { object } => storage::recovery(reader, identity, object)?,
        QueryKind::VolumeCopy { object } => storage::copy_view(reader, identity, object)?,
        QueryKind::VolumeScan { after } => storage::volume_scan(reader, identity, after)?,
        QueryKind::VolumeEngineFloor { volume_id } => {
            storage::engine_floor(reader, identity, volume_id)?
        }
        QueryKind::VolumeEngineFloors { after, limit } => {
            storage::engine_floors(reader, identity, after, limit)?
        }
        QueryKind::WatchCheckpoint(scope) => {
            View::WatchCheckpoint(check_watch(reader, identity, scope)?)
        }
        QueryKind::Replay(command) => {
            // The query's actor must be the command's: a caller can replay
            // only its own operations. Apply judges a command at the
            // committed clock, and so does this lookup.
            if command.actor != query.actor {
                return Err(ErrorCode::Forbidden.into());
            }
            let mut command = *command;
            command.at = at;
            View::Replay(replay(reader, &command)?)
        }
    };
    Ok(Versioned {
        cursor: reader.change_bounds()?.1,
        value,
    })
}

fn page_size(limit: u16) -> Decision<usize> {
    if (1..=MAX_PAGE_SIZE).contains(&limit) {
        Ok(usize::from(limit))
    } else {
        Err(ErrorCode::InvalidRequest.into())
    }
}

fn scheduler_control(reader: &impl Reader, identity: Identity) -> Decision<()> {
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let source = ports::ClusterFacts::new(reader).current(actor)?;
    if source.state != NodeState::Active || !source.control {
        return Err(ErrorCode::Forbidden.into());
    }
    Ok(())
}

fn placement_explanation(
    reader: &impl Reader,
    holds: &impl mutation::PlacementHolds,
    request: &PlacementRequest,
    at: Timestamp,
    workload: Option<Uuid>,
) -> Decision<PlacementExplanation> {
    let mut nodes = Vec::new();
    let mut after = None;
    loop {
        let page = reader.objects(Collection::Nodes, after, 128)?;
        if page.is_empty() {
            break;
        }
        for (object, record) in page {
            after = Some(object.id);
            let Record::Resource(Resource::Node(node)) = record else {
                if record == Record::Tombstone {
                    continue;
                }
                return Err(StoreError::Corrupt.into());
            };
            if let Some(workload) = workload {
                if !holds.allows(reader, node.id, at, workload, request)? {
                    continue;
                }
            }
            let actor = NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            };
            if crate::protected_host_suspect(reader, actor)? {
                nodes.push(crate::cluster::NodePlacementExplanation {
                    node: actor,
                    decision: PlacementDecision::blocked(ErrorCode::NodeNotActive),
                });
                continue;
            }
            let ledger = ports::ClusterReservations::new(reader, at)
                .ledger(node.id)?
                .ledger;
            nodes.push(crate::cluster::explain_node(
                request,
                PlacementNode {
                    node: &node,
                    ledger: &ledger,
                },
            ));
        }
    }
    Ok(PlacementExplanation {
        decision: crate::cluster::summarize(nodes.iter().copied()),
        nodes,
    })
}

fn list(
    reader: &impl Reader,
    identity: Identity,
    collection: Collection,
    after: Option<Uuid>,
    limit: u16,
    at: Timestamp,
) -> Decision<Page> {
    let limit = page_size(limit)?;
    check(
        reader,
        identity,
        collection.list_action(),
        collection.target(),
    )?;
    if let Some(project) = collection.project() {
        required(reader, project_object(project))?;
    } else if let Some(org) = collection.organisation() {
        required(reader, obj(Collection::Organisations, org))?;
    }

    let watch = match collection {
        Collection::Nodes => Some(WatchScope::Installation),
        Collection::JoinTokens
        | Collection::EphemeralWaiting
        | Collection::EphemeralHoldDeadline
        | Collection::EphemeralTerminal
        | Collection::Ephemeral { .. }
        | Collection::EphemeralRank { .. }
        | Collection::EphemeralShapes { .. }
        | Collection::EphemeralShapeQueue { .. }
        | Collection::EphemeralPriority { .. } => None,
        Collection::Organisations
            if matches!(identity, Identity::Person { operator: true, .. }) =>
        {
            Some(WatchScope::Installation)
        }
        Collection::Organisations => None,
        Collection::OrganisationMembers { organisation_id }
        | Collection::Projects { organisation_id }
        | Collection::SetupCredentials { organisation_id } => {
            Some(WatchScope::Organisation { organisation_id })
        }
        Collection::LiveVolumes { .. }
        | Collection::VolumeReferences { .. }
        | Collection::PermanentLive { .. }
        | Collection::VolumeEngineFloors { .. }
        | Collection::PermanentReconcile
        | Collection::HostnameReconcile
        | Collection::PermanentRuns { .. } => None,
        Collection::Volumes { project }
        | Collection::Databases { project }
        | Collection::Permanent { project, .. }
        | Collection::ProjectMembers { project }
        | Collection::ProjectKeys { project } => Some(WatchScope::Project { project }),
    }
    .map(|scope| check_watch(reader, identity, scope).map(|grant| (scope, grant)))
    .transpose()?;
    let mut items = Vec::new();
    let mut last = None;
    let scan_collection = match collection {
        Collection::Volumes { project } => Collection::LiveVolumes { project },
        Collection::Permanent {
            project,
            resource_kind: kind,
        } => Collection::PermanentLive {
            project,
            resource_kind: kind,
        },
        _ => collection,
    };
    let mut scan_after = after;
    loop {
        let rows = reader.objects(scan_collection, scan_after, MAX_PAGE_SIZE.into())?;
        let done = rows.len() < MAX_PAGE_SIZE.into();
        for (object, row) in rows {
            scan_after = Some(object.id);
            let Record::Resource(mut value) = row else {
                continue;
            };
            if matches!(
                collection,
                Collection::Organisations | Collection::Projects { .. }
            ) {
                match check(
                    reader,
                    identity,
                    collection.read_action(),
                    Target::Object(object),
                ) {
                    Ok(()) => {}
                    Err(Failure::Rejected(_)) => continue,
                    Err(error) => return Err(error),
                }
            }
            if items.len() == limit {
                return Ok(Page {
                    items,
                    next_after: last,
                    watch,
                });
            }
            last = Some(object.id);
            project_member_name(reader, &mut value).map_err(projection_failure)?;
            if let Resource::Permanent(permanent) = &mut value {
                permanent::strip_retired_conditions(permanent);
            }
            if let Resource::JoinToken(token) = &mut value {
                if token.state == JoinTokenState::Available && at >= token.expires_at {
                    token.state = JoinTokenState::Expired;
                }
            }
            items.push(value);
        }
        if done {
            return Ok(Page {
                items,
                next_after: None,
                watch,
            });
        }
    }
}

pub fn scan_changes(reader: &impl Reader, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
    read_result(change_snapshot(reader, scope, cursor))
}

fn change_snapshot(reader: &impl Reader, scope: Scope, mut cursor: Cursor) -> Decision<Batch> {
    let identity = identify(reader, scope.actor, maintenance::clock(reader)?.at)?;
    if check_watch(reader, identity, scope.watch)? != scope.grant {
        return Err(ErrorCode::Forbidden.into());
    }
    let limit = page_size(scope.limit)?;
    let (floor, high_water) = reader.change_bounds()?;
    if cursor < floor
        || cursor < scope.grant.membership_revision
        || cursor < scope.grant.scope_revision
        || cursor < scope.grant.organisation_revision
        || cursor > high_water
    {
        return Err(ErrorCode::CursorExpired.into());
    }
    let mut records = Vec::new();
    while cursor < high_water {
        let rows = reader.change_rows(cursor, MAX_PAGE_SIZE.into())?;
        if rows.is_empty() {
            return Err(StoreError::Corrupt.into());
        }
        for mut record in rows {
            if matches!(record.change, Change::OwnerSetupCompleted { .. })
                && scope.watch != WatchScope::Installation
            {
                cursor = record.cursor;
                continue;
            }
            if let Some((action, target)) = watch_target(scope.watch, record.subject) {
                match check(reader, identity, action, target) {
                    Ok(()) if records.len() == limit => {
                        return Ok(Batch {
                            records,
                            cursor,
                            more: true,
                        })
                    }
                    Ok(()) => {
                        if let Change::OwnerSetupCompleted { organisation } = record.change {
                            record.change = Change::Upsert {
                                resource: Resource::Organisation(organisation),
                            };
                        }
                        if let Change::Upsert { resource } = &mut record.change {
                            project_member_name(reader, resource).map_err(projection_failure)?;
                        }
                        cursor = record.cursor;
                        records.push(record);
                        continue;
                    }
                    Err(Failure::Rejected(_)) => {}
                    Err(error) => return Err(error),
                }
            }
            cursor = record.cursor;
        }
    }
    Ok(Batch {
        records,
        cursor,
        more: false,
    })
}

fn watch_target(watch: WatchScope, subject: Subject) -> Option<(Action, Target)> {
    match (watch, subject) {
        (WatchScope::Installation, Subject::Installation) => Some((
            route(OperationId::GetInstallation).action(),
            Target::Installation,
        )),
        (_, Subject::Installation | Subject::Account(_)) => None,
        (watch, Subject::Object(object)) => {
            let target = Target::Object(object);
            let (org, project) = target.scopes();
            let matches_scope = match watch {
                WatchScope::Installation => matches!(
                    object.collection,
                    Collection::Nodes | Collection::Organisations
                ),
                WatchScope::Organisation { organisation_id } => org == Some(organisation_id),
                WatchScope::Project { project: requested } => project == Some(requested),
            };
            matches_scope.then_some((object.collection.read_action(), target))
        }
    }
}

#[cfg(test)]
mod cluster_tests;
