use crate::{
    Account, Actor, ControlCaIssuer, EphemeralAdmission, EphemeralPolicy, EphemeralPreemption,
    EphemeralRequest, EphemeralScope, EphemeralSpec, JoinToken, KeyAction, LeaseScope, NodeActor,
    NodeBudgets, NodeCluster, NodeDefaults, NodeRoles, NodeTenancy, Organisation,
    OrganisationMember, OrganisationRole, OrganisationState, PasswordHash, PermanentManager,
    PermanentResource, PermanentSpec, PlacementHold, PlacementRequest, Project, ProjectKey,
    ProjectMember, ProjectRole, PublicControlCa, PublicNodeIdentity, ReplicaReport, Session,
    SetupAudit, SetupGrant, Verifier,
};
pub use canaveral_domain_foundation::{
    issuer_deadline, Collection, ErrorCode, Fingerprint, Object, Problem, ProjectScope, Timestamp,
    Version, CLOCK_TICK_CAP,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostPlatform {
    Macos,
    Linux,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInventory {
    pub platform: HostPlatform,
    pub architecture: String,
    pub logical_cpus: u32,
    pub memory_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory_bytes: Option<u64>,
    pub reported_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskInventory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtualisation: Option<VirtualisationInventory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<NodeHealth>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskInventory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualisationInventory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kvm: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple_virtualization: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_uefi: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_vtpm: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeHealth {
    pub healthy: bool,
    pub reported_at: Timestamp,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installation {
    pub id: Uuid,
    pub name: String,
    pub created_at: Timestamp,
    pub version: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub id: Uuid,
    pub name: String,
    pub created_at: Timestamp,
    pub version: Version,
    pub inventory: NodeInventory,
    #[serde(default)]
    pub cluster: Box<NodeCluster>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Resource {
    Installation(Installation),
    Node(Node),
    NodeDefaults(NodeDefaults),
    JoinToken(JoinToken),
    Ephemeral(Box<EphemeralRequest>),
    Permanent(Box<PermanentResource>),
    Volume(Box<crate::Volume>),
    Organisation(Organisation),
    OrganisationMember(OrganisationMember),
    Project(Project),
    ProjectMember(ProjectMember),
    ProjectKey(ProjectKey),
    SetupAudit(SetupAudit),
    Account(Account),
}

impl Resource {
    pub fn version(&self) -> Version {
        match self {
            Self::Installation(value) => value.version,
            Self::Node(value) => value.version,
            Self::NodeDefaults(value) => value.version,
            Self::JoinToken(value) => value.version,
            Self::Permanent(value) => value.version,
            Self::Volume(value) => value.version,
            Self::Ephemeral(value) => value.version,
            Self::Organisation(value) => value.version,
            Self::OrganisationMember(value) => value.version,
            Self::Project(value) => value.version,
            Self::ProjectMember(value) => value.version,
            Self::ProjectKey(value) => value.version,
            Self::SetupAudit(value) => value.version,
            Self::Account(value) => value.version,
        }
    }

    pub(crate) fn set_version(&mut self, version: Version) {
        match self {
            Self::Installation(value) => value.version = version,
            Self::Node(value) => value.version = version,
            Self::NodeDefaults(value) => value.version = version,
            Self::JoinToken(value) => value.version = version,
            Self::Permanent(value) => value.version = version,
            Self::Volume(value) => value.version = version,
            Self::Ephemeral(value) => value.version = version,
            Self::Organisation(value) => value.version = version,
            Self::OrganisationMember(value) => value.version = version,
            Self::Project(value) => value.version = version,
            Self::ProjectMember(value) => value.version = version,
            Self::ProjectKey(value) => value.version = version,
            Self::SetupAudit(value) => value.version = version,
            Self::Account(value) => value.version = version,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Mutation {
    SetHostnameLimits {
        limits: crate::HostnameLimits,
    },
    SetSharedWebListeners {
        node_id: Uuid,
        listeners: crate::SharedWebListeners,
    },
    ClaimHostname {
        route: Object,
        route_generation: Version,
        nodes: Vec<Uuid>,
    },
    VerifyHostname {
        route: Object,
        verification: Option<crate::HostnameVerification>,
        ownership_epoch: Version,
    },
    RefreshHostnameProof {
        route: Object,
        verification: crate::HostnameVerification,
        ownership_epoch: Version,
    },
    WithdrawHostname {
        route: Object,
    },
    AuthorizeHostnameServing {
        route: Object,
        generation: Version,
        node: NodeActor,
        deadline: Timestamp,
    },
    ObserveHostnameNode {
        route: Object,
        generation: Version,
        node: NodeActor,
        identity_revision: Option<Version>,
        withdrawn: bool,
    },
    CheckHostnameWrappingKey {
        check: crate::HostnameWrappingKeyCheck,
    },
    UpdateHostnameAcmeAccount {
        environment: crate::AcmeEnvironment,
        expected_revision: Version,
        update: crate::HostnameAcmeAccountUpdate,
    },
    BeginHostnameOrder {
        route: Object,
        generation: Version,
        attempt_id: Uuid,
    },
    UpdateHostnameOrder {
        route: Object,
        generation: Version,
        attempt_id: Uuid,
        expected_revision: Version,
        update: crate::HostnameOrderUpdate,
    },
    FinishHostnameOrder {
        route: Object,
        generation: Version,
        attempt_id: Uuid,
    },
    IssueIngressProjection {
        node: NodeActor,
        identity_revision: Version,
        observations: crate::IngressObservations,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        challenge_ack: Option<Version>,
    },
    SetIngressLimits {
        limits: crate::IngressLimits,
    },
    SetIngressAddresses {
        node_id: Uuid,
        addresses: Vec<std::net::IpAddr>,
    },
    SetIngressDelegation {
        project: ProjectScope,
        ranges: Vec<crate::IngressPortRange>,
    },
    SetIngressPermission {
        member: Object,
        allowed: bool,
    },
    PublishIngress {
        route: Object,
        binds: Vec<crate::IngressBind>,
        route_generation: Version,
    },
    WithdrawIngress {
        route: Object,
    },
    /// A node reports a durable retirement floor after closing the listener
    /// and all its streams. Control may instead apply a confirmed fence.
    ConfirmIngressWithdrawal {
        route: Object,
        node: NodeActor,
        identity_revision: Option<Version>,
        generation: Version,
    },
    RemotePlacement {
        controller: NodeActor,
        time: crate::PlacementTime,
        action: Box<crate::RemotePlacement>,
    },
    CreateVolume {
        object: Object,
        spec: crate::VolumeSpec,
    },
    GrowVolume {
        object: Object,
        size_bytes: u64,
    },
    DeleteVolume {
        object: Object,
    },
    AllocateVolume {
        object: Object,
        copy_id: Uuid,
        node: NodeActor,
        expected_ledger: Version,
    },
    GrantVolumeAttachments {
        work: crate::PermanentWork,
    },
    RefreshPermanentVolumes {
        object: Object,
        replica: u16,
    },
    BeginVolumeOperation {
        object: Object,
        copy_id: Uuid,
        generation: Version,
        epoch: Version,
        operation: crate::VolumeOperation,
    },
    ReportVolume {
        object: Object,
        report: crate::VolumeReport,
    },
    DiscardVolumeCopy {
        object: Object,
        copy_id: Uuid,
        epoch: Version,
    },
    ClearVolumeHold {
        object: Object,
        copy_id: Uuid,
        epoch: Version,
    },

    CreatePermanent {
        object: Object,
        spec: Box<PermanentSpec>,
        manager: PermanentManager,
    },
    EditPermanent {
        object: Object,
        patch: serde_json::Value,
        manager: PermanentManager,
    },
    DeletePermanent {
        object: Object,
    },
    ManagePermanent {
        object: Object,
        manager: PermanentManager,
    },
    PermitPermanentReport {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
    },
    ReportPermanent {
        object: Object,
        report: ReplicaReport,
    },
    SetPermanentProtection {
        object: Object,
        protection: crate::PermanentProtection,
    },
    UpdatePermanentRun {
        work: crate::PermanentWork,
        update: crate::PermanentRunUpdate,
    },
    FencePermanentExecution {
        object: Object,
        replica: u16,
        permit_id: Version,
    },
    ReportServiceProbe {
        work: crate::PermanentWork,
        report: crate::ServiceProbeReport,
    },
    RefreshServiceReadiness {
        work: crate::PermanentWork,
    },
    FinishServiceScaleDown {
        object: Object,
        replica: u16,
    },
    ConfirmPermanentRemoval {
        object: Object,
    },
    RelativeTime {
        seconds: Option<u32>,
        mutation: Box<Mutation>,
    },
    AdvanceClock {
        expected_at: Timestamp,
        elapsed_seconds: u8,
    },
    Initialise {
        installation_id: Uuid,
        node_id: Uuid,
        installation_name: String,
        node_name: String,
        inventory: NodeInventory,
        operator_setup: SetupGrant,
    },
    RefreshOperatorSetup {
        setup: SetupGrant,
    },
    ObserveHost {
        node: NodeActor,
        received_at: Timestamp,
        previous_revision: Version,
        inventory: NodeInventory,
    },
    ReportInventory {
        node_id: Uuid,
        incarnation: u64,
        inventory: NodeInventory,
    },
    ConfigureNode {
        node: NodeActor,
        name: Option<String>,
        roles: Option<NodeRoles>,
        budgets: Option<NodeBudgets>,
        tenancy: Option<NodeTenancy>,
    },
    SetNodeDefaults {
        roles: NodeRoles,
        budgets: NodeBudgets,
    },
    CreateJoinToken {
        id: Uuid,
        verifier: Verifier,
        ttl_seconds: Option<u32>,
        name: Option<String>,
        roles: Option<NodeRoles>,
    },
    RevokeJoinToken {
        id: Uuid,
    },
    EnrolNode {
        node_id: Uuid,
        previous_incarnation: Option<u64>,
        name: String,
        inventory: NodeInventory,
        mesh_public_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enrolment_public_key: Option<String>,
        endpoints: Vec<String>,
    },
    ActivateNode {
        node: NodeActor,
        certificate_fingerprint: String,
        certificate_issuer: ControlCaIssuer,
        control_ca: Option<PublicControlCa>,
    },
    PublishControlCa {
        node: NodeActor,
        ca: PublicControlCa,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enrolment_public_key: Option<String>,
    },
    ReplaceNodeEnrolmentKey {
        node: NodeActor,
        previous_key: String,
        replacement_key: String,
    },
    ConfirmControlSet {
        node: NodeActor,
        confirmation: crate::ControlSetConfirmation,
    },
    RemoveNode {
        node: NodeActor,
        force: bool,
    },
    RotateNodeIdentity {
        node: NodeActor,
        identity: PublicNodeIdentity,
    },
    AssignPermanent {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
        expected_revision: Version,
    },
    Assign {
        node: NodeActor,
        expected_revision: Version,
        workload_id: Uuid,
        request: PlacementRequest,
        /// The permanent slot this placement is for. Required exactly when
        /// `workload_id` is a permanent slot identity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<crate::PermanentSlot>,
    },
    SetPlacementHold {
        node: NodeActor,
        expected_revision: Version,
        hold: PlacementHold,
    },
    Unassign {
        node: NodeActor,
        expected_revision: Version,
        workload_id: Uuid,
    },
    EditInstallation {
        name: String,
    },
    EditNode {
        node_id: Uuid,
        incarnation: u64,
        name: String,
    },
    CreateOrganisation {
        organisation_id: Uuid,
        name: String,
        first_owner_id: Uuid,
        setup: Option<SetupGrant>,
    },
    EditOrganisation {
        organisation_id: Uuid,
        state: OrganisationState,
    },
    CreateOrganisationMember {
        organisation_id: Uuid,
        member_id: Uuid,
        role: OrganisationRole,
        setup: SetupGrant,
    },
    EditOrganisationMember {
        organisation_id: Uuid,
        member_id: Uuid,
        role: OrganisationRole,
    },
    IssueSetup {
        organisation_id: Uuid,
        member_id: Uuid,
        setup: SetupGrant,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    IssueFirstOwnerSetup {
        organisation_id: Uuid,
        setup: SetupGrant,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    CreateProject {
        project: ProjectScope,
        name: String,
        first_owner_id: Uuid,
    },
    EditProject {
        project: ProjectScope,
        name: String,
    },
    CreateProjectMember {
        project: ProjectScope,
        member_id: Uuid,
        organisation_member_id: Uuid,
        role: ProjectRole,
    },
    EditProjectMember {
        project: ProjectScope,
        member_id: Uuid,
        role: ProjectRole,
    },
    CreateProjectKey {
        project: ProjectScope,
        key_id: Uuid,
        name: String,
        actions: Vec<KeyAction>,
        verifier: Verifier,
    },
    Delete {
        object: Object,
    },
    EditMe {
        display_name: String,
    },
    RedeemSetup {
        account_id: Uuid,
        display_name: String,
        password: PasswordHash,
    },
    AcceptSetup {
        verifier: Verifier,
    },
    SignIn {
        account_id: Uuid,
        checked_version: Version,
        session_id: Uuid,
        verifier: Verifier,
        expires_at: Timestamp,
    },
    SignOut,
    SetEphemeralCeiling {
        organisation_id: Uuid,
        policy: EphemeralPolicy,
    },
    SetEphemeralPolicy {
        scope: EphemeralScope,
        policy: EphemeralPolicy,
    },
    SubmitEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        spec: EphemeralSpec,
    },
    CancelEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    AdmitEphemeral {
        expected: EphemeralAdmission,
        lease_id: Uuid,
    },
    ReadyEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
    },
    RenewEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        deadline: Timestamp,
    },
    ReleaseEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    /// Claims the lease key of `scope`. Like the other client lifecycle
    /// commands it names the request generation it acts on.
    IssueLeaseKey {
        scope: LeaseScope,
        generation: u64,
        previous: Option<Fingerprint>,
        verifier: Verifier,
    },
    ExpireEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    NoticeEphemeralPreemption {
        trigger: EphemeralPreemption,
    },
    /// Withdraws the failover hold `hold_id` on `node`. A hold that has
    /// already gone leaves the node alone, even if a later hold for the same
    /// workload stands there.
    CancelEphemeralPreemption {
        node: NodeActor,
        workload_id: Uuid,
        hold_id: Uuid,
    },
    /// Ends the lease under the notice that hold `hold_id` issued, and only
    /// while that notice is still the current one.
    FinishEphemeralPreemption {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
        hold_id: Uuid,
    },
    FailEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
    },
    DestroyEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
    },
    AdmitProtectedExecution {
        admission: crate::LeaseAdmission,
    },
    RenewProtectedExecution {
        renewal: crate::LeaseRenewal,
        committing_term: u64,
    },
    RetireProtectedExecution {
        execution_generation: Uuid,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub id: Uuid,
    pub fingerprint: Fingerprint,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandV2 {
    pub actor: Actor,
    pub at: Timestamp,
    pub operation: Option<Operation>,
    pub if_match: Option<Version>,
    pub mutation: Mutation,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "version", content = "command")]
pub enum Command {
    #[serde(rename = "2")]
    V2(CommandV2),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Applied {
    IngressProjection(Box<crate::IngressProjection>),
    IngressStatus(crate::IngressStatus),
    HostnameStatus(Box<crate::HostnameStatus>),
    Resource(Resource),
    Session(Session),
    /// The hold a preemption command took or found for its trigger, or none
    /// when the trigger fits without one or no node can be freed for it.
    EphemeralHold(Option<crate::EphemeralHoldGrant>),
    PermanentPermit(crate::ReportPermit),
    VolumeDispatch(crate::VolumeDispatch),
    PermanentReceipt {
        version: Version,
    },
    PermanentVersionConflict {
        version: Version,
    },
    /// A terminal command's fixed-size outcome: the version of the resource
    /// its write produced, or the current version when the fact was already
    /// recorded.
    Recorded {
        version: Version,
    },
    Timed {
        outcome: Box<Applied>,
        expires_at: Timestamp,
    },
    EphemeralPolicyChanged {
        waiting: u32,
        held: u32,
    },
    Empty,
    Rejected(#[serde(with = "applied_error")] ErrorCode),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "version", content = "outcome")]
pub enum Outcome {
    #[serde(rename = "1")]
    V1(Applied),
}

// Admission errors raised before append are API responses, not Raft outcomes.
mod applied_error {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::ErrorCode;

    pub(super) fn serialize<S: Serializer>(
        code: &ErrorCode,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if *code == ErrorCode::LossRetentionFull {
            return Err(serde::ser::Error::custom(
                "loss retention refusal is not an applied outcome",
            ));
        }
        code.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ErrorCode, D::Error> {
        let code = ErrorCode::deserialize(deserializer)?;
        if code == ErrorCode::LossRetentionFull {
            return Err(serde::de::Error::custom(
                "loss retention refusal is not an applied outcome",
            ));
        }
        Ok(code)
    }
}
