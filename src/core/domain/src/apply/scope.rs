//! Record ownership: which owner may write each [`RecordKey`] and which owner
//! handles each [`Mutation`].
//!
//! These matches encode the "Replicated records" and "Dispatch index" tables
//! of `docs/ownership.md` and change together with them. Both are
//! exhaustive with no catch-all arm, so a new key or mutation does not compile
//! until it is classified.
//!
//! In test builds every prepared plan is checked against them: a handler that
//! stages another owner's key fails unless [`LEGACY_FOREIGN_WRITES`] lists the
//! write. Each row names the issue whose extraction removes it, or marks a
//! composition arm that coordinates several owners on purpose.

// Release builds compile the tables but only test builds check plans.
#![cfg_attr(not(any(test, feature = "testing")), allow(dead_code))]

use crate::{Collection, Cursor, Mutation, Object, PermanentKind, StorageResult, Subject};

use super::{Reader, Record, RecordKey};

/// A typed key that one owner alone may write, with the value it holds.
pub(crate) trait OwnedKey {
    const OWNER: Owner;
    type Value;
    fn record_key(&self) -> RecordKey;
    fn decode(record: Record) -> StorageResult<Self::Value>;
    fn encode(value: Self::Value) -> Record;
}

/// One write an owner's port staged. It can only be built from an owned key
/// and its typed value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Staged {
    key: RecordKey,
    record: Record,
}

impl Staged {
    pub(crate) fn new<K: OwnedKey>(key: K, value: K::Value) -> Self {
        let key = key.record_key();
        debug_assert_eq!(K::OWNER, key_owner(&key), "{key:?} names the wrong owner");
        Self {
            key,
            record: K::encode(value),
        }
    }

    pub(super) fn into_write(self) -> (RecordKey, Record) {
        (self.key, self.record)
    }
}

/// An owner's typed read view of one transaction: the committed rows with
/// the plan's staged writes laid over them, like `Plan::get`.
#[derive(Clone, Copy)]
pub(crate) struct OwnerView<'a> {
    reader: &'a dyn Reader,
    staged: &'a [(RecordKey, Record)],
}

impl<'a> OwnerView<'a> {
    pub(crate) fn new(reader: &'a dyn Reader, staged: &'a [(RecordKey, Record)]) -> Self {
        Self { reader, staged }
    }

    /// A view with nothing staged, for queries and committed-state checks.
    pub(crate) fn reader(reader: &'a dyn Reader) -> Self {
        Self::new(reader, &[])
    }

    /// The committed rows underneath, for reads of keys the owner does not
    /// type yet.
    pub(crate) fn committed(&self) -> &'a dyn Reader {
        self.reader
    }

    /// The last staged write wins; a staged prune reads as absent.
    pub(crate) fn get<K: OwnedKey>(&self, key: &K) -> StorageResult<Option<K::Value>> {
        let key = key.record_key();
        let row = match self.staged.iter().rev().find(|(staged, _)| *staged == key) {
            Some((_, Record::Pruned)) => None,
            Some((_, row)) => Some(row.clone()),
            None => self.reader.get(&key)?,
        };
        row.map(K::decode).transpose()
    }

    /// Whether any row is held under the key, without decoding it.
    pub(crate) fn contains<K: OwnedKey>(&self, key: &K) -> StorageResult<bool> {
        let key = key.record_key();
        Ok(
            match self.staged.iter().rev().find(|(staged, _)| *staged == key) {
                Some((_, row)) => *row != Record::Pruned,
                None => self.reader.get(&key)?.is_some(),
            },
        )
    }

    /// The transaction's revision, so facts read here are bound to it. No
    /// converted port binds a fact to it yet.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn revision(&self) -> StorageResult<Cursor> {
        Ok(self.reader.change_bounds()?.1)
    }
}

/// The owners of replicated records and the handlers that stage them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Owner {
    Foundation,
    Identity,
    Cluster,
    Environment,
    Compute,
    Container,
    Storage,
    Network,
    /// The execution owner by kind, for keys and handlers that carry no
    /// permanent kind, until CVRL-97 and CVRL-98 split them.
    Execution,
    /// A handler that coordinates several owners. Never a key owner.
    Composition,
}

/// Why a handler may stage a key that another owner writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Reason {
    /// An adapter for an unconverted handler; the issue removes the row.
    Legacy(&'static str),
    /// A composition arm that stages several owners' changes on purpose.
    Composed,
}

/// One permitted foreign write: `handler` may stage the `variant` key (its
/// serde `kind` tag), which `key` owns.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct ForeignWrite {
    pub handler: Owner,
    pub key: Owner,
    pub variant: &'static str,
    pub reason: Reason,
}

const fn row(handler: Owner, key: Owner, variant: &'static str, reason: Reason) -> ForeignWrite {
    ForeignWrite {
        handler,
        key,
        variant,
        reason,
    }
}

use Owner::{
    Cluster as C, Composition as Co, Compute as Cm, Container as Ct, Environment as E,
    Execution as X, Foundation as F, Identity as I, Network as N, Storage as S,
};
use Reason::{Composed, Legacy};

/// The foreign writes that unconverted handlers still stage, sorted by
/// handler, key owner and variant. Shrink it; never grow it without a reason.
#[rustfmt::skip]
pub(crate) const LEGACY_FOREIGN_WRITES: &[ForeignWrite] = &[
    row(C, E, "ephemeral_assignment", Legacy("CVRL-95")),
    row(C, E, "ephemeral_hold", Legacy("CVRL-95")),
    row(C, E, "ephemeral_usage", Legacy("CVRL-95")),
    row(C, E, "subject", Legacy("CVRL-95")),
    row(C, Cm, "subject", Legacy("CVRL-95")),
    row(C, Ct, "subject", Legacy("CVRL-95")),
    row(C, N, "ingress_fence", Legacy("CVRL-95")),
    row(C, N, "ingress_fence_entry", Legacy("CVRL-95")),
    row(C, N, "ingress_fence_queue", Legacy("CVRL-95")),
    row(C, N, "permanent_restart", Legacy("CVRL-95")),
    row(C, N, "subject", Legacy("CVRL-95")),
    row(C, X, "subject", Legacy("CVRL-95")),
    row(E, C, "assignment_node", Legacy("CVRL-101")),
    row(E, C, "assignment_revision", Legacy("CVRL-101")),
    row(E, C, "capacity_ledger", Legacy("CVRL-101")),
    row(E, C, "permanent_reservation", Legacy("CVRL-101")),
    row(E, C, "subject", Legacy("CVRL-101")),
    row(Cm, C, "permanent_execution_fence", Legacy("CVRL-97")),
    row(Cm, C, "permanent_permit", Legacy("CVRL-97")),
    row(Cm, C, "permanent_usage", Legacy("CVRL-97")),
    row(Ct, C, "assignment_node", Legacy("CVRL-98")),
    row(Ct, C, "assignment_revision", Legacy("CVRL-98")),
    row(Ct, C, "capacity_ledger", Legacy("CVRL-98")),
    row(Ct, C, "permanent_execution_fence", Legacy("CVRL-98")),
    row(Ct, C, "permanent_permit", Legacy("CVRL-98")),
    row(Ct, C, "permanent_permit_sequence", Legacy("CVRL-98")),
    row(Ct, C, "permanent_reservation", Legacy("CVRL-98")),
    row(Ct, C, "permanent_usage", Legacy("CVRL-98")),
    row(Ct, C, "subject", Legacy("CVRL-98")),
    row(S, C, "capacity_ledger", Legacy("CVRL-96")),
    row(S, C, "subject", Legacy("CVRL-96")),
    row(S, Cm, "subject", Legacy("CVRL-96")),
    row(S, Ct, "subject", Legacy("CVRL-96")),
    row(N, C, "capacity_ledger", Legacy("CVRL-99")),
    row(N, C, "permanent_execution_fence", Legacy("CVRL-99")),
    row(N, C, "permanent_permit", Legacy("CVRL-99")),
    row(N, C, "permanent_usage", Legacy("CVRL-99")),
    row(N, C, "subject", Legacy("CVRL-99")),
    row(Co, F, "lab_loss_timing", Composed),
    row(Co, F, "maintenance", Composed),
    row(Co, F, "protected_host_failover", Composed),
    row(Co, I, "subject", Composed),
    row(Co, C, "subject", Composed),
    row(Co, E, "ephemeral_history", Composed),
    row(Co, E, "ephemeral_policy", Composed),
    row(Co, E, "ephemeral_refusals", Composed),
    row(Co, E, "ephemeral_service", Composed),
    row(Co, E, "ephemeral_usage", Composed),
    row(Co, E, "subject", Composed),
    row(Co, N, "ingress_budget", Composed),
    row(Co, N, "ingress_delegation", Composed),
    row(Co, N, "ingress_permission", Composed),
];

/// The owner that may write `key`.
pub(crate) fn key_owner(key: &RecordKey) -> Owner {
    use RecordKey as K;
    match key {
        K::HostnameLimits
        | K::SharedWebListeners(_)
        | K::SharedWebPort(_)
        | K::HostnameClaim(_)
        | K::HostnameOrder(..)
        | K::HostnameCertificate(..)
        | K::HostnameCertificateMaterial(..)
        | K::HostnameAcmeAccount(_)
        | K::HostnameWrappingKey
        | K::HostnameOwner(_)
        | K::HostnameEpoch(_)
        | K::HostnameEpochMaintenance
        | K::HostnameEpochPruneQueue(_)
        | K::ProjectHostnames(_)
        | K::NodeHostnames(_)
        | K::NodeHostnameRoutes(_)
        | K::NodeHostnameChallenges(_)
        | K::HostnameOrders(_)
        | K::IngressLimits
        | K::IngressAddresses(_)
        | K::IngressPlatform(_)
        | K::IngressDelegation(_)
        | K::IngressPermission(_)
        | K::IngressClaim(_)
        | K::IngressPort(_)
        | K::IngressProject(_)
        | K::IngressNode(_)
        | K::IngressSequence
        | K::IngressFence(_)
        | K::IngressFenceQueue
        | K::IngressFenceEntry(_)
        | K::IngressFenceMaintenanceIssue
        | K::IngressProjectionRevision(_)
        | K::IngressBudget(_)
        | K::IngressObservation(..)
        | K::IngressReportedStates(_)
        | K::IngressReportUntil(_)
        | K::MeshPlacementAdmission(_)
        | K::ProjectNetworkSlots
        | K::ProjectNetwork(_)
        | K::ProjectNetworkHost(_)
        | K::ProjectNetworkSequence => Owner::Network,
        K::DatabaseName(..)
        | K::DatabaseService(_)
        | K::PinnedServiceImages(_)
        | K::VolumeCopy(_)
        | K::VolumeCopyIdentity(_)
        | K::VolumeRecoveryAudit { .. }
        | K::VolumeFloorRevision(_)
        | K::ExecutionVolumes(_)
        | K::VolumeConsumerStopped(_)
        | K::VolumeUsage(_)
        | K::VolumeOperationSequence(_) => Owner::Storage,
        K::RemoteProgress(..) | K::ServiceHealth(_) => Owner::Container,
        K::CapacityLedger(_)
        | K::AssignmentNode(_)
        | K::PermanentUsage(_)
        | K::PermanentPermit(..)
        | K::PermanentPermitSequence
        | K::PermanentFence(_)
        | K::MeshFences
        | K::PermanentDrain(_)
        | K::PermanentExecutionFence(_)
        | K::AssignmentRevision(_)
        | K::PermanentReservation(_)
        | K::NodeDefaults
        | K::JoinVerifier(_)
        | K::JoinBinding(_)
        | K::HostContact(_)
        | K::LeaseAdmission(_)
        | K::LeasePermit(_)
        | K::ProtectedHostLiveness(_)
        | K::InstallationEpoch
        | K::RecoveryKey
        | K::LossTimingProfile
        | K::ProtectedHostLoss(_)
        | K::StatelessReplacement(_)
        | K::ReplacementGeneration(_) => Owner::Cluster,
        K::EphemeralAssignment(_)
        | K::EphemeralPolicy(_)
        | K::EphemeralCeiling(_)
        | K::EphemeralUsage(_)
        | K::EphemeralService(_)
        | K::EphemeralQueue
        | K::EphemeralHistory(_)
        | K::EphemeralShapeCount(_)
        | K::EphemeralShapeId { .. }
        | K::EphemeralRefusals(_)
        | K::EphemeralGeneration(_)
        | K::EphemeralHold(_)
        | K::EphemeralTrigger(_) => Owner::Environment,
        K::PermanentRuns(object)
        | K::PermanentRestart(object, _)
        | K::PermanentProtection(object)
        | K::ServiceReplicaSpan(object)
        | K::ServiceRestartStreak(object, _) => object_owner(object),
        K::LeaseCredential(_)
        | K::OrganisationGrant(..)
        | K::ProjectGrant(..)
        | K::Password(_)
        | K::AccountMemberships(_)
        | K::MembershipRevision(..)
        | K::OrganisationWatchRevision(..)
        | K::ProjectWatchRevision(..)
        | K::OrganisationRevision(_)
        | K::Session(_)
        | K::SessionId(..)
        | K::BootstrapSetup
        | K::ProjectKey(_)
        | K::Setup(_)
        | K::PendingSetup(_) => Owner::Identity,
        K::Subject(subject) => subject_owner(subject),
        K::Receipt(_)
        | K::ReceiptQueue(_)
        | K::BudgetReceipt(..)
        | K::Maintenance
        | K::LabLossTiming
        | K::ProtectedHostFailover
        | K::PruneQueue(_)
        | K::SchedulerMaintenance
        | K::SchedulerPruneQueue(_) => Owner::Foundation,
    }
}

fn subject_owner(subject: &Subject) -> Owner {
    match subject {
        Subject::Installation => Owner::Cluster,
        Subject::Account(_) => Owner::Identity,
        Subject::Object(object) => object_owner(object),
    }
}

fn kind_owner(kind: PermanentKind) -> Owner {
    match kind {
        PermanentKind::Vm => Owner::Compute,
        PermanentKind::Service => Owner::Container,
        PermanentKind::Route => Owner::Network,
    }
}

/// The owner of an object's rows, by its collection. Permanent objects
/// resolve by kind; the shared execution indexes stay with Execution.
fn object_owner(object: &Object) -> Owner {
    match object.collection {
        Collection::Nodes | Collection::JoinTokens => Owner::Cluster,
        Collection::Permanent { resource_kind, .. }
        | Collection::PermanentLive { resource_kind, .. } => kind_owner(resource_kind),
        Collection::PermanentReconcile | Collection::PermanentRuns { .. } => Owner::Execution,
        Collection::Databases { .. }
        | Collection::Volumes { .. }
        | Collection::LiveVolumes { .. }
        | Collection::VolumeReferences { .. }
        | Collection::VolumeEngineFloors { .. } => Owner::Storage,
        Collection::HostnameReconcile => Owner::Network,
        Collection::Ephemeral { .. }
        | Collection::EphemeralWaiting
        | Collection::EphemeralTerminal
        | Collection::EphemeralHoldDeadline
        | Collection::EphemeralRank { .. }
        | Collection::EphemeralShapes { .. }
        | Collection::EphemeralShapeQueue { .. }
        | Collection::EphemeralPriority { .. } => Owner::Environment,
        Collection::Organisations
        | Collection::OrganisationMembers { .. }
        | Collection::Projects { .. }
        | Collection::ProjectMembers { .. }
        | Collection::ProjectKeys { .. }
        | Collection::SetupCredentials { .. } => Owner::Identity,
    }
}

/// The by-kind owner of a command that names a permanent object.
fn by_kind(object: &Object) -> Owner {
    match object.collection {
        Collection::Permanent { resource_kind, .. }
        | Collection::PermanentLive { resource_kind, .. } => kind_owner(resource_kind),
        _ => Owner::Execution,
    }
}

/// The owner whose handler prepares `mutation`, following the dispatch in
/// `apply::mutation::prepare` and the dispatch index.
pub(crate) fn handler_owner(mutation: &Mutation) -> Owner {
    use Mutation as M;
    match mutation {
        M::SetHostnameLimits { .. }
        | M::SetSharedWebListeners { .. }
        | M::ClaimHostname { .. }
        | M::VerifyHostname { .. }
        | M::RefreshHostnameProof { .. }
        | M::WithdrawHostname { .. }
        | M::AuthorizeHostnameServing { .. }
        | M::ObserveHostnameNode { .. }
        | M::CheckHostnameWrappingKey { .. }
        | M::UpdateHostnameAcmeAccount { .. }
        | M::BeginHostnameOrder { .. }
        | M::UpdateHostnameOrder { .. }
        | M::FinishHostnameOrder { .. }
        | M::IssueIngressProjection { .. }
        | M::SetIngressLimits { .. }
        | M::SetIngressAddresses { .. }
        | M::SetIngressDelegation { .. }
        | M::SetIngressPermission { .. }
        | M::PublishIngress { .. }
        | M::WithdrawIngress { .. }
        | M::ConfirmIngressWithdrawal { .. } => Owner::Network,
        M::RemotePlacement { .. } => Owner::Container,
        M::CreateDatabase { .. }
        | M::BindDatabase { .. }
        | M::CreateVolume { .. }
        | M::GrowVolume { .. }
        | M::DeleteVolume { .. }
        | M::AllocateVolume { .. }
        | M::GrantVolumeAttachments { .. }
        | M::RefreshPermanentVolumes { .. }
        | M::BeginVolumeOperation { .. }
        | M::ReportVolume { .. }
        | M::DiscardVolumeCopy { .. }
        | M::ClearVolumeHold { .. } => Owner::Storage,
        M::CreatePermanent { object, .. }
        | M::CreateClusterVm { object, .. }
        | M::EditPermanent { object, .. }
        | M::DeletePermanent { object }
        | M::ManagePermanent { object, .. }
        | M::ReportPermanent { object, .. }
        | M::SetPermanentProtection { object, .. }
        | M::ConfirmPermanentRemoval { object } => by_kind(object),
        M::UpdatePermanentRun { work, .. } => by_kind(&work.object),
        M::ReportServiceProbe { .. }
        | M::RefreshServiceReadiness { .. }
        | M::FinishServiceScaleDown { .. } => Owner::Container,
        M::RelativeTime { .. } => Owner::Foundation,
        M::AdvanceClock { .. } => Owner::Environment,
        // Initialise stages the installation, the first node, the receipt
        // clock and the operator's bootstrap setup together.
        M::Initialise { .. } => Owner::Composition,
        M::PermitPermanentReport { .. }
        | M::FencePermanentExecution { .. }
        | M::ObserveHost { .. }
        | M::ReportInventory { .. }
        | M::ConfigureNode { .. }
        | M::SetNodeDefaults { .. }
        | M::CreateJoinToken { .. }
        | M::RevokeJoinToken { .. }
        | M::EnrolNode { .. }
        | M::ActivateNode { .. }
        | M::PublishControlCa { .. }
        | M::ReplaceNodeEnrolmentKey { .. }
        | M::ConfirmControlSet { .. }
        | M::RemoveNode { .. }
        | M::RotateNodeIdentity { .. }
        | M::AssignPermanent { .. }
        | M::WithdrawUnadmittedVm { .. }
        | M::Assign { .. }
        | M::SetPlacementHold { .. }
        | M::SetNodeDraining { .. }
        | M::Unassign { .. }
        | M::EditInstallation { .. }
        | M::RegisterRecoveryKey { .. }
        | M::RotateRecoveryKey { .. }
        | M::EditNode { .. }
        | M::AdmitProtectedExecution { .. }
        | M::RenewProtectedExecution { .. }
        | M::ObserveProtectedHostSilence { .. }
        | M::SetLossTimingProfile { .. }
        | M::DeclareProtectedHostLost { .. }
        | M::RetireProtectedExecution { .. } => Owner::Cluster,
        // The tenant composition forgets Network permissions of a demoted or
        // removed member and every owner's rows of a deleted project.
        M::EditProjectMember { .. } | M::Delete { .. } => Owner::Composition,
        M::CreateOrganisation { .. }
        | M::EditOrganisation { .. }
        | M::CreateOrganisationMember { .. }
        | M::EditOrganisationMember { .. }
        | M::IssueSetup { .. }
        | M::IssueFirstOwnerSetup { .. }
        | M::CreateProject { .. }
        | M::EditProject { .. }
        | M::CreateProjectMember { .. }
        | M::CreateProjectKey { .. }
        | M::EditMe { .. }
        | M::RedeemSetup { .. }
        | M::AcceptSetup { .. }
        | M::SignIn { .. }
        | M::SignOut
        | M::RefreshOperatorSetup { .. }
        | M::IssueLeaseKey { .. } => Owner::Identity,
        M::SetEphemeralCeiling { .. }
        | M::SetEphemeralPolicy { .. }
        | M::SubmitEphemeral { .. }
        | M::CancelEphemeral { .. }
        | M::AdmitEphemeral { .. }
        | M::ReadyEphemeral { .. }
        | M::RenewEphemeral { .. }
        | M::ReleaseEphemeral { .. }
        | M::ExpireEphemeral { .. }
        | M::NoticeEphemeralPreemption { .. }
        | M::CancelEphemeralPreemption { .. }
        | M::FinishEphemeralPreemption { .. }
        | M::FailEphemeral { .. }
        | M::DestroyEphemeral { .. } => Owner::Environment,
    }
}

/// Whether a `handler` may stage a key owned by `key` without an inventory
/// row. Execution stays compatible with the three kinds until the split.
fn compatible(handler: Owner, key: Owner) -> bool {
    handler == key || matches!((handler, key), (X, Cm | Ct | N) | (Cm | Ct | N, X))
}

/// The serde `kind` tag of a key: a stable name without a second match.
#[cfg(any(test, feature = "testing"))]
fn variant(key: &RecordKey) -> String {
    serde_json::to_value(key)
        .ok()
        .and_then(|value| value.get("kind")?.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Panics when a plan stages a key that the handler's owner may not write
/// and that [`LEGACY_FOREIGN_WRITES`] does not list.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn check_plan(
    mutation: &Mutation,
    writes: &[(RecordKey, super::Record)],
    ported: &[RecordKey],
) {
    check_writes(
        handler_owner(mutation),
        writes,
        ported,
        LEGACY_FOREIGN_WRITES,
    );
}

#[cfg(any(test, feature = "testing"))]
fn check_writes(
    handler: Owner,
    writes: &[(RecordKey, super::Record)],
    ported: &[RecordKey],
    inventory: &[ForeignWrite],
) {
    for (key, _) in writes {
        let owner = key_owner(key);
        // A typed port certifies its own keys.
        if compatible(handler, owner) || ported.contains(key) {
            continue;
        }
        let variant = variant(key);
        if !inventory
            .iter()
            .any(|row| row.handler == handler && row.key == owner && row.variant == variant)
        {
            panic!(
                "foreign write: the {handler:?} handler staged the {owner:?} key \
                 {variant:?} without a LEGACY_FOREIGN_WRITES row"
            );
        }
    }
}

/// A fault for tests: the command with an armed operation ID is rejected
/// with `InvalidRequest` once its owner's port has staged more than the armed
/// number of writes, so a test can prove that a rejection after an early
/// staged change commits nothing. It is keyed by operation, not by thread,
/// because a durable store applies on its own worker thread and tests run
/// side by side. `canaveral_domain::testing::fail_stage_after` arms it.
#[cfg(any(test, feature = "testing"))]
pub(crate) use stage_fault::{
    arm as arm_stage_fault, disarm as disarm_stage_fault, tripped as stage_fault_tripped,
};

#[cfg(any(test, feature = "testing"))]
mod stage_fault {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, MutexGuard};
    use uuid::Uuid;

    static ARMED: Mutex<BTreeMap<Uuid, usize>> = Mutex::new(BTreeMap::new());

    fn armed() -> MutexGuard<'static, BTreeMap<Uuid, usize>> {
        ARMED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn arm(operation: Uuid, after: usize) {
        armed().insert(operation, after);
    }

    pub(crate) fn disarm(operation: Uuid) {
        armed().remove(&operation);
    }

    /// Whether a plan that staged `staged` writes for `operation` fails.
    pub(crate) fn tripped(operation: Option<Uuid>, staged: usize) -> bool {
        operation
            .and_then(|operation| armed().get(&operation).copied())
            .is_some_and(|after| staged > after)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Record;
    use super::*;
    use crate::{EphemeralScope, NodeActor, ProjectScope};
    use uuid::Uuid;

    const PROJECT: ProjectScope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };

    fn object(collection: Collection) -> Object {
        Object {
            collection,
            id: Uuid::from_u128(3),
        }
    }

    fn permanent(kind: PermanentKind) -> Object {
        object(Collection::Permanent {
            project: PROJECT,
            resource_kind: kind,
        })
    }

    fn subject(collection: Collection) -> RecordKey {
        RecordKey::Subject(Subject::Object(object(collection)))
    }

    #[test]
    fn key_owner_classifies_one_key_per_owner() {
        let node = NodeActor {
            node_id: Uuid::from_u128(4),
            incarnation: 1,
        };
        let scope = EphemeralScope::Project { project: PROJECT };
        assert_eq!(key_owner(&RecordKey::Maintenance), Owner::Foundation);
        assert_eq!(key_owner(&RecordKey::BootstrapSetup), Owner::Identity);
        assert_eq!(
            key_owner(&crate::cluster_records::protected::records::testing::permit_key(1)),
            Owner::Cluster
        );
        assert_eq!(
            key_owner(&RecordKey::EphemeralUsage(scope)),
            Owner::Environment
        );
        assert_eq!(
            key_owner(&crate::apply::storage::keys::testing::usage(scope)),
            Owner::Storage
        );
        assert_eq!(key_owner(&RecordKey::IngressFence(node)), Owner::Network);
        assert_eq!(key_owner(&RecordKey::ServiceHealth(1)), Owner::Container);
        assert_eq!(
            key_owner(&RecordKey::PermanentRuns(permanent(PermanentKind::Vm))),
            Owner::Compute
        );
    }

    #[test]
    fn key_owner_resolves_subjects_by_collection_and_kind() {
        assert_eq!(
            key_owner(&RecordKey::Subject(Subject::Installation)),
            Owner::Cluster
        );
        assert_eq!(
            key_owner(&RecordKey::Subject(Subject::Account(Uuid::from_u128(5)))),
            Owner::Identity
        );
        assert_eq!(key_owner(&subject(Collection::Nodes)), Owner::Cluster);
        assert_eq!(
            key_owner(&subject(Collection::Projects {
                organisation_id: PROJECT.organisation_id
            })),
            Owner::Identity
        );
        assert_eq!(
            key_owner(&subject(Collection::Volumes { project: PROJECT })),
            Owner::Storage
        );
        assert_eq!(
            key_owner(&subject(Collection::EphemeralWaiting)),
            Owner::Environment
        );
        assert_eq!(
            key_owner(&subject(Collection::HostnameReconcile)),
            Owner::Network
        );
        assert_eq!(
            key_owner(&subject(Collection::PermanentReconcile)),
            Owner::Execution
        );
        for (kind, owner) in [
            (PermanentKind::Vm, Owner::Compute),
            (PermanentKind::Service, Owner::Container),
            (PermanentKind::Route, Owner::Network),
        ] {
            assert_eq!(
                key_owner(&RecordKey::Subject(Subject::Object(permanent(kind)))),
                owner
            );
            assert_eq!(
                key_owner(&subject(Collection::PermanentLive {
                    project: PROJECT,
                    resource_kind: kind,
                })),
                owner
            );
            assert_eq!(
                key_owner(&RecordKey::PermanentRestart(permanent(kind), 0)),
                owner
            );
        }
    }

    #[test]
    fn handler_owner_classifies_one_mutation_per_family() {
        let service = permanent(PermanentKind::Service);
        assert_eq!(
            handler_owner(&Mutation::WithdrawHostname {
                route: permanent(PermanentKind::Route)
            }),
            Owner::Network
        );
        assert_eq!(
            handler_owner(&Mutation::DeleteVolume {
                object: object(Collection::Volumes { project: PROJECT })
            }),
            Owner::Storage
        );
        assert_eq!(
            handler_owner(&Mutation::DeletePermanent { object: service }),
            Owner::Container
        );
        assert_eq!(
            handler_owner(&Mutation::DeletePermanent {
                object: permanent(PermanentKind::Vm)
            }),
            Owner::Compute
        );
        assert_eq!(
            handler_owner(&Mutation::ConfirmPermanentRemoval {
                object: object(Collection::PermanentReconcile)
            }),
            Owner::Execution
        );
        assert_eq!(
            handler_owner(&Mutation::RetireProtectedExecution {
                execution_generation: Uuid::from_u128(6)
            }),
            Owner::Cluster
        );
        assert_eq!(handler_owner(&Mutation::SignOut), Owner::Identity);
        assert_eq!(
            handler_owner(&Mutation::Delete {
                object: object(Collection::Projects {
                    organisation_id: PROJECT.organisation_id
                })
            }),
            Owner::Composition
        );
        assert_eq!(
            handler_owner(&Mutation::CancelEphemeral {
                project: PROJECT,
                request_id: Uuid::from_u128(6),
                generation: 1,
            }),
            Owner::Environment
        );
    }

    #[test]
    fn the_inventory_is_sorted_without_duplicates() {
        for pair in LEGACY_FOREIGN_WRITES.windows(2) {
            let key = |row: &ForeignWrite| (row.handler, row.key, row.variant);
            assert!(
                key(&pair[0]) < key(&pair[1]),
                "unsorted or duplicate rows: {:?} then {:?}",
                pair[0],
                pair[1]
            );
        }
        for row in LEGACY_FOREIGN_WRITES {
            assert!(!compatible(row.handler, row.key), "needless row: {row:?}");
            assert_ne!(row.key, Owner::Composition, "composition owns no keys");
        }
    }

    #[test]
    fn check_plan_accepts_compatible_writes() {
        check_plan(
            &Mutation::DeletePermanent {
                object: permanent(PermanentKind::Service),
            },
            &[
                (RecordKey::ServiceHealth(1), Record::Pruned),
                (subject(Collection::PermanentReconcile), Record::Pruned),
            ],
            &[],
        );
    }

    #[test]
    fn check_plan_accepts_a_listed_foreign_write() {
        let key = RecordKey::Password(Uuid::from_u128(7));
        assert_eq!(variant(&key), "password");
        check_writes(
            Owner::Network,
            &[(key, Record::Pruned)],
            &[],
            &[row(
                Owner::Network,
                Owner::Identity,
                "password",
                Legacy("CVRL-94"),
            )],
        );
    }

    #[test]
    #[should_panic(expected = "the Network handler staged the Identity key \"password\"")]
    fn check_plan_rejects_an_unlisted_foreign_write() {
        check_plan(
            &Mutation::WithdrawHostname {
                route: permanent(PermanentKind::Route),
            },
            &[(RecordKey::Password(Uuid::from_u128(9)), Record::Pruned)],
            &[],
        );
    }

    #[test]
    fn check_plan_accepts_a_write_staged_through_a_port() {
        let key =
            crate::cluster_records::protected::records::testing::admission_key(Uuid::from_u128(10));
        let service = permanent(PermanentKind::Service);
        check_plan(
            &Mutation::DeletePermanent { object: service },
            &[(key.clone(), Record::Pruned)],
            &[key],
        );
    }

    /// The acceptance tests for the converted protected-execution slice,
    /// against the memory backend. canaveral-store repeats them on SQLite.
    mod protected_execution {
        use crate::apply::cluster_tests::{fixture, AT, HOST};
        use crate::cluster_records::protected::records::testing::{admission_key, contact_key};
        use crate::store::MemoryTransaction;
        use crate::testing::compute::{vm_object, VmExecutionPlan};
        use crate::testing::{fail_stage_after, ProtectedSequence};
        use crate::{
            Applied, Command, ErrorCode, LeasePosition, NodeActor, Outcome, ProjectScope, Reader,
            Record,
        };
        use uuid::Uuid;

        const CONTROL: NodeActor = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };

        fn apply(tx: &mut MemoryTransaction, command: Command) -> Applied {
            let Outcome::V1(applied) = crate::apply::apply(tx, command).unwrap();
            applied
        }

        /// A VM the fixture host holds a permit for, and one protected
        /// execution of it, all through real apply.
        fn placed() -> (MemoryTransaction, ProtectedSequence) {
            let (mut tx, operator) = fixture();
            let plan = VmExecutionPlan {
                object: vm_object(
                    ProjectScope {
                        organisation_id: Uuid::from_u128(95),
                        project_id: Uuid::from_u128(96),
                    },
                    Uuid::from_u128(91),
                ),
                owner: operator,
                controller: CONTROL,
                node: HOST,
                architecture: "aarch64".into(),
                at: AT,
            };
            let step = |tx: &mut MemoryTransaction, command| {
                let applied = apply(tx, command);
                assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
                applied
            };
            for command in plan.tenant() {
                step(&mut tx, command);
            }
            step(&mut tx, plan.create());
            let revision = crate::apply::mutation::cluster_view::ledger(
                &crate::apply::OwnerView::reader(&tx),
                HOST.node_id,
            )
            .unwrap()
            .revision;
            step(&mut tx, plan.assign(revision));
            let Applied::PermanentPermit(permit) = step(&mut tx, plan.permit()) else {
                panic!("no VM permit");
            };
            let sequence = ProtectedSequence::new(
                Uuid::from_u128(90),
                &plan.placed(permit),
                Uuid::from_u128(92),
                LeasePosition {
                    term: 1,
                    index: 51,
                    leader: CONTROL.node_id,
                },
            );
            (tx, sequence)
        }

        fn operation(value: u128) -> Uuid {
            Uuid::from_u128(0x5c0e_0000 + value)
        }

        #[test]
        fn rejection_after_early_stage_commits_nothing() {
            let (mut tx, sequence) = placed();
            let before = tx.clone();
            // An admission stages the permit binding, then the ledger: fail
            // the second stage.
            {
                let _fault = fail_stage_after(operation(1), 1);
                assert_eq!(
                    apply(&mut tx, sequence.admit(AT, operation(1))),
                    Applied::Rejected(ErrorCode::InvalidRequest)
                );
            }
            assert_eq!(tx.domain_rows(), before.domain_rows());
            assert_eq!(tx.change_bounds(), before.change_bounds());
            // Protected-execution commands keep no receipt, so nothing at all
            // was written, the permit binding included.
            assert_eq!(tx.rows(), before.rows());
            // With room for both stages the same command commits both.
            {
                let _fault = fail_stage_after(operation(1), 2);
                assert_eq!(
                    apply(&mut tx, sequence.admit(AT, operation(1))),
                    Applied::Empty
                );
            }
            let admitted = tx.clone();
            assert!(admitted
                .get(&admission_key(sequence.execution_generation()))
                .unwrap()
                .is_some());
            // A renewal stages the ledger, then the host contact.
            {
                let _fault = fail_stage_after(operation(2), 1);
                assert_eq!(
                    apply(&mut tx, sequence.renew(AT, operation(2))),
                    Applied::Rejected(ErrorCode::InvalidRequest)
                );
            }
            assert_eq!(tx.rows(), admitted.rows());
            assert_eq!(tx.change_bounds(), admitted.change_bounds());
            assert_eq!(tx.get(&contact_key(HOST.node_id)).unwrap(), None);
            // The guard disarmed the fault when it dropped.
            assert_eq!(
                apply(&mut tx, sequence.renew(AT, operation(2))),
                Applied::Empty
            );
        }

        #[test]
        fn duplicate_protected_commands_never_apply_twice() {
            let (mut tx, sequence) = placed();
            let ledger = |tx: &MemoryTransaction| {
                let Some(Record::LeaseLedger(ledger)) = tx
                    .get(&admission_key(sequence.execution_generation()))
                    .unwrap()
                else {
                    panic!("no ledger");
                };
                ledger
            };
            for (command, first, repeat) in [
                (
                    sequence.admit(AT, operation(3)),
                    Applied::Empty,
                    Applied::Empty,
                ),
                (
                    sequence.renew(AT, operation(4)),
                    Applied::Empty,
                    Applied::Rejected(ErrorCode::AlreadyExists),
                ),
                (
                    sequence.retire(AT, operation(5)),
                    Applied::Empty,
                    Applied::Empty,
                ),
            ] {
                assert_eq!(apply(&mut tx, command.clone()), first, "{command:?}");
                let once = tx.clone();
                assert_eq!(apply(&mut tx, command.clone()), repeat, "{command:?}");
                assert_eq!(tx.domain_rows(), once.domain_rows(), "{command:?}");
                assert_eq!(tx.change_bounds(), once.change_bounds(), "{command:?}");
            }
            let ledger = ledger(&tx);
            assert!(ledger.retired());
            assert!(ledger.renewed());
        }
    }
}
