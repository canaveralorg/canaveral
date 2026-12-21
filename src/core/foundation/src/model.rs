use crate::{NodeActor, PermanentKind};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type Timestamp = u64;

/// Maximum elapsed seconds represented by one committed clock tick.
pub const CLOCK_TICK_CAP: u8 = 5;

/// The clock may charge one in-flight tick and one accumulating interval
/// measured before issuance. Allow for both at every relative deadline.
pub const fn issuer_deadline(at: Timestamp, duration: u64) -> Option<Timestamp> {
    match at.checked_add(duration) {
        Some(nominal) => nominal.checked_add(2 * CLOCK_TICK_CAP as u64),
        None => None,
    }
}
pub type Version = u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectScope {
    pub organisation_id: Uuid,
    pub project_id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Collection {
    Nodes,
    JoinTokens,
    Permanent {
        project: ProjectScope,
        resource_kind: PermanentKind,
    },
    Volumes {
        project: ProjectScope,
    },
    Databases {
        project: ProjectScope,
    },
    LiveVolumes {
        project: ProjectScope,
    },
    VolumeReferences {
        project: ProjectScope,
        volume_id: Uuid,
    },
    VolumeEngineFloors {
        node_id: Uuid,
    },
    PermanentReconcile,
    HostnameReconcile,
    PermanentRuns {
        node: NodeActor,
    },
    PermanentLive {
        project: ProjectScope,
        resource_kind: PermanentKind,
    },
    Ephemeral {
        project: ProjectScope,
    },
    EphemeralWaiting,
    EphemeralTerminal,
    EphemeralHoldDeadline,
    EphemeralRank {
        organisation_id: Option<Uuid>,
    },
    EphemeralShapes {
        project: ProjectScope,
    },
    EphemeralShapeQueue {
        project: ProjectScope,
        shape: Uuid,
    },
    EphemeralPriority {
        project: ProjectScope,
        priority: u8,
    },
    Organisations,
    OrganisationMembers {
        organisation_id: Uuid,
    },
    Projects {
        organisation_id: Uuid,
    },
    ProjectMembers {
        project: ProjectScope,
    },
    ProjectKeys {
        project: ProjectScope,
    },
    SetupCredentials {
        organisation_id: Uuid,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Object {
    pub collection: Collection,
    pub id: Uuid,
}

impl Collection {
    pub fn organisation(self) -> Option<Uuid> {
        match self {
            Self::Nodes
            | Self::VolumeEngineFloors { .. }
            | Self::PermanentReconcile
            | Self::HostnameReconcile
            | Self::PermanentRuns { .. }
            | Self::Organisations
            | Self::JoinTokens
            | Self::EphemeralWaiting
            | Self::EphemeralHoldDeadline
            | Self::EphemeralTerminal
            | Self::EphemeralRank { .. }
            | Self::EphemeralShapes { .. }
            | Self::EphemeralShapeQueue { .. }
            | Self::EphemeralPriority { .. } => None,
            Self::OrganisationMembers { organisation_id }
            | Self::Projects { organisation_id }
            | Self::SetupCredentials { organisation_id } => Some(organisation_id),
            Self::ProjectMembers { project }
            | Self::ProjectKeys { project }
            | Self::Permanent { project, .. }
            | Self::PermanentLive { project, .. }
            | Self::Volumes { project }
            | Self::Databases { project }
            | Self::LiveVolumes { project }
            | Self::VolumeReferences { project, .. }
            | Self::Ephemeral { project } => Some(project.organisation_id),
        }
    }

    pub fn project(self) -> Option<ProjectScope> {
        match self {
            Self::ProjectMembers { project }
            | Self::ProjectKeys { project }
            | Self::Permanent { project, .. }
            | Self::PermanentLive { project, .. }
            | Self::Volumes { project }
            | Self::Databases { project }
            | Self::LiveVolumes { project }
            | Self::VolumeReferences { project, .. }
            | Self::Ephemeral { project } => Some(project),
            _ => None,
        }
    }
}

macro_rules! errors {
    ($($name:ident => ($code:literal, $status:literal, $title:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
        pub enum ErrorCode { $( #[serde(rename = $code)] $name, )+ }
        impl ErrorCode {
            pub const ALL: &'static [Self] = &[$(Self::$name,)+];
            pub const fn code(self) -> &'static str { match self { $(Self::$name => $code,)+ } }
            pub const fn status(self) -> u16 { match self { $(Self::$name => $status,)+ } }
            pub const fn title(self) -> &'static str { match self { $(Self::$name => $title,)+ } }
        }
    };
}

errors! {
    VolumeSizeInvalid => ("volume_size_invalid", 400, "Invalid logical volume size"),
    VolumeShrink => ("volume_shrink", 409, "A volume cannot shrink"),
    VolumeTopologyUnsupported => ("volume_topology_unsupported", 409, "Volume placement class is unsupported"),
    VolumeQuota => ("volume_quota", 409, "Volume logical quota exceeded"),
    VolumeContribution => ("volume_contribution", 409, "Node volume contribution exceeded"),
    VolumeReferenced => ("volume_referenced", 409, "Volume is referenced by a workload"),
    VolumeNotReady => ("volume_not_ready", 409, "A required volume is unready"),
    VolumeWriterBusy => ("volume_writer_busy", 409, "The volume already has a writer"),
    VolumeDetachHeld => ("volume_detach_held", 409, "Volume detach is unconfirmed"),
    VolumeReportStale => ("volume_report_stale", 409, "Stale volume report"),
    VolumeReportAuthority => ("volume_report_authority", 403, "Volume report authority refused"),
    InvalidRequest => ("invalid_request", 400, "Invalid request"),
    Unauthenticated => ("unauthenticated", 401, "Authentication required"),
    InvalidCredentials => ("invalid_credentials", 401, "Invalid credentials"),
    Forbidden => ("forbidden", 403, "Forbidden"),
    OriginRejected => ("origin_rejected", 403, "Origin rejected"),
    NotFound => ("not_found", 404, "Not found"),
    MethodNotAllowed => ("method_not_allowed", 405, "Method not allowed"),
    RequestTimeout => ("request_timeout", 408, "Request timeout"),
    OperationConflict => ("operation_conflict", 409, "Operation ID already used for different intent"),
    ControlMembershipRequired => ("control_membership_required", 409, "Change control authority through membership"),
    ControlCheckpointRequired => ("control_checkpoint_required", 409, "Archive the required control checkpoint before applying"),
    ControlLeafKeyInactive => ("control_leaf_key_inactive", 409, "The replacement control key is inactive"),
    AlreadyExists => ("already_exists", 409, "Resource already exists"),
    FirstOwnerSetupComplete => ("first_owner_setup_complete", 409, "First owner setup is complete"),
    ParentNotEmpty => ("parent_not_empty", 409, "Parent has remaining children"),
    MembershipFanoutExceeded => ("membership_fanout_exceeded", 409, "Too many member rows to rename in one operation"),
    LastOwner => ("last_owner", 409, "At least one owner is required"),
    CursorExpired => ("cursor_expired", 410, "Cursor expired"),
    VersionConflict => ("version_conflict", 412, "Resource version changed"),
    PayloadTooLarge => ("payload_too_large", 413, "Request body too large"),
    UnsupportedMediaType => ("unsupported_media_type", 415, "Unsupported media type"),
    UpgradeRequired => ("upgrade_required", 426, "WebSocket upgrade required"),
    PreconditionRequired => ("precondition_required", 428, "If-Match required"),
    ReceiptQuotaExceeded => ("receipt_quota_exceeded", 429, "Operation receipt quota reached"),
    RateLimited => ("rate_limited", 429, "Too many requests"),
    CertificateChangeForbidden => ("certificate_change_forbidden", 403, "Certificate changes require a control node"),
    RecoveryKeySignatureInvalid => ("recovery_key_signature_invalid", 403, "Recovery key signature does not verify"),
    RecoveryKeyNonceUsed => ("recovery_key_nonce_used", 409, "Recovery key rotation nonce already used"),
    UntrustedCertificateIssuer => ("untrusted_certificate_issuer", 409, "Issuing control node CA is not in the trust bundle"),
    NodeIdentityInUse => ("node_identity_in_use", 409, "Public identity already used by another node"),
    RoleHasReservations => ("role_has_reservations", 409, "Host role still has reservations"),
    ReservationLimitExceeded => ("reservation_limit_exceeded", 409, "Node reservation limit reached"),
    AssignmentAlreadyReserved => ("assignment_already_reserved", 409, "Assignment is reserved on another node"),
    StaleIncarnation => ("stale_incarnation", 409, "Node incarnation changed"),
    LastControlNode => ("last_control_node", 409, "At least one control node is required"),
    NodeHasReservations => ("node_has_reservations", 409, "Node still has reservations"),
    NodeHasDirectReservations => ("node_has_direct_reservations", 409, "Node still runs containers outside an organisation VM"),
    NodeNotActive => ("node_not_active", 409, "Node is not active"),
    NoRole => ("no_role", 409, "Node lacks the requested role"),
    ArchitectureMismatch => ("architecture_mismatch", 409, "Node architecture does not match"),
    InsufficientCpu => ("insufficient_cpu", 409, "Insufficient CPU"),
    InsufficientMemory => ("insufficient_memory", 409, "Insufficient memory"),
    InsufficientDisk => ("insufficient_disk", 409, "Insufficient disk"),
    InsufficientGpuMemory => ("insufficient_gpu_memory", 409, "Insufficient GPU memory"),
    NoEligibleNode => ("no_eligible_node", 409, "No node is available for placement"),
    NodeAffinityMismatch => ("node_affinity_mismatch", 409, "Node does not match required affinity"),
    NodeExcluded => ("node_excluded", 409, "Node is excluded from placement"),
    NodeFenced => ("node_fenced", 409, "Node is fenced"),
    NodeOverCommitted => ("node_over_committed", 409, "Node usage exceeds current capacity or budgets"),
    NodeTenancyMismatch => ("node_tenancy_mismatch", 409, "Node does not serve this organisation or workload kind"),
    PlatformMismatch => ("platform_mismatch", 409, "Node platform does not support this workload"),
    MacosGuestLimit => ("macos_guest_limit", 409, "Mac already has two macOS guests reserved"),
    PreemptionRequired => ("preemption_required", 409, "Placement requires preempting ephemeral reservations"),
    NodeDraining => ("node_draining", 409, "Node is draining"),
    InsufficientFailoverReserve => ("insufficient_failover_reserve", 409, "Insufficient failover reserve"),
    FailoverReserveOccupied => ("failover_reserve_occupied", 409, "Non-preemptible usage would occupy the failover reserve"),
    BudgetCpuExceeded => ("budget_cpu_exceeded", 422, "Budget and headroom exceed node CPU"),
    BudgetMemoryExceeded => ("budget_memory_exceeded", 422, "Budget and headroom exceed node memory"),
    BudgetDiskExceeded => ("budget_disk_exceeded", 422, "Budget and headroom exceed node disk"),
    BudgetGpuMemoryExceeded => ("budget_gpu_memory_exceeded", 422, "Budget and headroom exceed node GPU memory"),
    InvalidFailoverReserve => ("invalid_failover_reserve", 422, "Failover reserve exceeds the ephemeral budget"),
    PermanentQuota => ("permanent_quota", 409, "Permanent capacity exceeds policy"),
    PermanentBusy => ("permanent_busy", 409, "Outstanding execution must be cleared first"),
    PermanentManagementConflict => ("permanent_management_conflict", 409, "Resource management must be resolved first"),
    PermanentReportAuthority => ("permanent_report_authority", 409, "Node has no current observation authority"),
    PermanentReportStale => ("permanent_report_stale", 409, "Observation is outside the current generation or order"),
    PermanentPlacementStale => ("permanent_placement_stale", 409, "Placement no longer matches the live slot, generation or spec"),
    ServiceClockUnavailable => ("service_clock_unavailable", 503, "Service clock unavailable"),
    EphemeralIntentConflict => ("ephemeral_intent_conflict", 409, "Request ID already has a different intent"),
    EphemeralTransition => ("ephemeral_transition", 409, "Request or lease transition is invalid"),
    EphemeralQuota => ("ephemeral_quota", 409, "Ephemeral quota exceeded"),
    EphemeralClockUnavailable => ("ephemeral_clock_unavailable", 503, "Ephemeral clock unavailable"),
    EphemeralPolicyDenied => ("ephemeral_policy_denied", 409, "Request is outside ephemeral policy"),
    EphemeralUnsatisfiable => ("ephemeral_unsatisfiable", 409, "No configured node can fit an empty placement"),
    EphemeralAdmissionChanged => ("ephemeral_admission_changed", 409, "Fair admission candidate or revision changed"),
    LeaseKeyClaimRaced => ("lease_key_claim_raced", 503, "Lease key claim raced with another proposal"),
    LeaseKeyAlreadyIssued => ("lease_key_already_issued", 409, "Lease key already issued"),
    CapabilityNotFound => ("capability_not_found", 404, "Capability resource not found"),
    CapabilityUnsupported => ("capability_unsupported", 422, "Capability operation unsupported"),
    CapabilityUnavailable => ("capability_unavailable", 503, "Target capability session unavailable"),
    CapabilityRemote => ("capability_remote", 503, "Target is on another node"),
    CapabilityBusy => ("capability_busy", 429, "Target capability session at capacity"),
    CapabilityLeaseEnded => ("capability_lease_ended", 410, "Capability lease ended"),
    CapabilityChannelLost => ("capability_channel_lost", 503, "Target capability channel lost"),
    CapabilityPublishUncertain => ("capability_publish_uncertain", 503, "Capability upload publication is uncertain"),
    CapabilityInvalidPath => ("invalid_path", 400, "Invalid capability path"),
    CapabilityPermissionDenied => ("permission_denied", 403, "Capability permission denied"),
    CapabilityConflict => ("conflict", 409, "Capability state conflict"),
    CapabilityLimitExceeded => ("limit_exceeded", 422, "Capability limit exceeded"),
    CapabilityDisplaySizeExceeded => ("display_size_exceeded", 422, "Display dimensions exceed the view limit"),
    CapabilityIntegrityMismatch => ("integrity_mismatch", 422, "Capability transfer integrity mismatch"),
    CapabilityCancelled => ("cancelled", 409, "Capability operation cancelled"),
    CapabilityDeadlineExceeded => ("deadline_exceeded", 504, "Capability deadline exceeded"),
    CapabilityIo => ("io", 502, "Target capability I/O failed"),
    CapabilitySshHostKeyChanged => ("ssh_host_key_changed", 502, "SSH host key changed"),
    IngressRefreshRateTooLow => ("ingress_refresh_rate_too_low", 400, "Ingress requires at least four refreshes per node per five seconds"),
    IngressAlreadyPublished => ("ingress_already_published", 409, "The route already has a TCP publication"),
    IngressInvalid => ("ingress_invalid", 400, "Invalid TCP publication"),
    IngressWildcardAddress => ("ingress_wildcard_address", 400, "A wildcard cannot be a listener address"),
    IngressLoopbackAddress => ("ingress_loopback_address", 400, "A loopback address cannot be a listener address"),
    IngressMeshAddress => ("ingress_mesh_address", 400, "A mesh address cannot be a listener address"),
    IngressProjectAddress => ("ingress_project_address", 400, "A project address cannot be a listener address"),
    IngressAddressDenied => ("ingress_address_denied", 400, "Listener address is not allowed"),
    IngressPortNotDelegated => ("ingress_port_not_delegated", 403, "Port is outside the project delegation"),
    IngressPortTaken => ("ingress_port_taken", 409, "Port is already reserved"),
    IngressRouteLimit => ("ingress_route_limit", 409, "Project publication limit reached"),
    IngressListenerLimit => ("ingress_listener_limit", 409, "Ingress node listener limit reached"),
    HostProjectNetworkLimit => ("host_project_network_limit", 409, "The node has reached its project slice limit"),
    ProjectHostAddressesExhausted => ("project_host_addresses_exhausted", 409, "The project slice has no free addresses"),
    ProjectHostSlicesExhausted => ("project_host_slices_exhausted", 409, "The project has no free host slices"),
    ProjectNetworkPoolExhausted => ("project_network_pool_exhausted", 409, "The installation has no free project networks"),
    ProjectNetworkCleanupPending => ("project_network_cleanup_pending", 409, "Project network cleanup is still pending"),
    IngressAttachmentUnavailable => ("ingress_attachment_unavailable", 409, "Ingress attachment could not be reserved"),
    IngressPlatformUnavailable => ("ingress_platform_unavailable", 409, "The ingress node has no live forwarding platform"),
    IngressNodeUnavailable => ("ingress_node_unavailable", 409, "Ingress node is unavailable"),
    IngressWithdrawalPending => ("ingress_withdrawal_pending", 409, "Listener withdrawal has not been proved"),
    HostnameInvalid => ("hostname_invalid", 400, "Invalid ingress hostname or web listener configuration"),
    HostnameReserved => ("hostname_reserved", 400, "The hostname belongs to a reserved DNS zone"),
    HostnameVerificationLimited => ("hostname_verification_limited", 429, "Hostname verification is temporarily rate limited"),
    HostnameAlreadyClaimed => ("hostname_already_claimed", 409, "The route or project already has a claim for this hostname"),
    HostnameUnavailable => ("hostname_unavailable", 409, "The hostname is unavailable"),
    HostnameProofStale => ("hostname_proof_stale", 409, "Fresh DNS proof for this hostname generation is required"),
    HostnameLimit => ("hostname_limit", 409, "Project hostname limit reached"),
    HostnameConnectionLimit => ("hostname_connection_limit", 409, "Hostname connection limit exceeds the project or node connection limit"),
    HostnameProjectOrderLimit => ("hostname_project_order_limit", 409, "Project hostname order limit reached"),
    HostnameInstallationOrderLimit => ("hostname_installation_order_limit", 409, "Installation hostname order limit reached"),
    HostnameOrderNotDue => ("hostname_order_not_due", 409, "Hostname certificate order is not due"),
    HostnameOrderTransition => ("hostname_order_transition", 409, "Hostname certificate order cannot apply this transition"),
    HostnameOrderPending => ("hostname_order_pending", 409, "A hostname order attempt is unresolved"),
    HostnameWrappingKeyUnavailable => ("hostname_wrapping_key_unavailable", 503, "Hostname wrapping key is unavailable"),
    SharedWebListenerRequired => ("shared_web_listener_required", 409, "The node needs a shared HTTPS listener reservation"),
    SharedWebListenerInUse => ("shared_web_listener_in_use", 409, "The shared web listener reservation is in use"),
    IngressClaimStale => ("ingress_claim_stale", 409, "Publication generation changed"),
    Internal => ("internal", 500, "Internal error"),
    Unavailable => ("unavailable", 503, "Store unavailable"),
    VoterRequired => ("voter_required", 503, "Send the request to a control voter"),
    MeshFenceCapacity => ("mesh_fence_capacity", 503, "Mesh fencing capacity reached"),
    LossRetentionFull => ("loss_retention_full", 503, "Loss retention limit reached"),
    ControlQuorumUnavailable => ("control_quorum_unavailable", 503, "Control quorum unavailable"),
    ControlLeaderRequired => ("control_leader_required", 503, "Retry on the control leader"),
    ControlLeaderAddressUnavailable => ("control_leader_address_unavailable", 503, "Control leader address unavailable"),
    EnrolmentUnavailable => ("enrolment_unavailable", 503, "No advertised enrolment endpoint"),
}

/// Safe RFC 9457 body. Adapters return the same representation for all 404s.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Problem {
    #[serde(rename = "type")]
    pub type_uri: String,
    pub title: &'static str,
    pub status: u16,
    pub code: ErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<&'static str>,
}

impl From<ErrorCode> for Problem {
    fn from(code: ErrorCode) -> Self {
        Self {
            type_uri: format!("urn:canaveral:problem:{}", code.code()),
            title: code.title(),
            status: code.status(),
            code,
            field: match code {
                ErrorCode::BudgetCpuExceeded
                | ErrorCode::BudgetMemoryExceeded
                | ErrorCode::BudgetDiskExceeded
                | ErrorCode::BudgetGpuMemoryExceeded => Some("/budgets"),
                ErrorCode::InvalidFailoverReserve => Some("/budgets/failoverReserve"),
                _ => None,
            },
        }
    }
}
