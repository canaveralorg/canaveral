//! The stable error codes of the API. `tests/contract.rs` compares the list
//! with `ErrorCode` in `api/openapi.yaml`.

use std::fmt;

macro_rules! codes {
    ($($name:ident => $code:literal,)+) => {
        /// A stable API error code.
        #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        #[non_exhaustive]
        pub enum ErrorCode {
            $(
                #[doc = concat!("`", $code, "`")]
                $name,
            )+
            /// A code that this version of the SDK does not know.
            Unknown(String),
        }

        impl ErrorCode {
            /// Every code this version of the SDK knows.
            pub const KNOWN: &'static [Self] = &[$(Self::$name,)+];

            /// The code as the API spells it.
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$name => $code,)+
                    Self::Unknown(code) => code,
                }
            }
        }

        impl From<&str> for ErrorCode {
            fn from(code: &str) -> Self {
                match code {
                    $($code => Self::$name,)+
                    _ => Self::Unknown(code.to_owned()),
                }
            }
        }
    };
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}

codes! {
    AlreadyExists => "already_exists",
    ArchitectureMismatch => "architecture_mismatch",
    AssignmentAlreadyReserved => "assignment_already_reserved",
    BudgetCpuExceeded => "budget_cpu_exceeded",
    BudgetDiskExceeded => "budget_disk_exceeded",
    BudgetGpuMemoryExceeded => "budget_gpu_memory_exceeded",
    BudgetMemoryExceeded => "budget_memory_exceeded",
    Cancelled => "cancelled",
    CapabilityBusy => "capability_busy",
    CapabilityChannelLost => "capability_channel_lost",
    CapabilityLeaseEnded => "capability_lease_ended",
    CapabilityNotFound => "capability_not_found",
    CapabilityPublishUncertain => "capability_publish_uncertain",
    CapabilityRemote => "capability_remote",
    CapabilityUnavailable => "capability_unavailable",
    CapabilityUnsupported => "capability_unsupported",
    CertificateChangeForbidden => "certificate_change_forbidden",
    Conflict => "conflict",
    ControlCheckpointRequired => "control_checkpoint_required",
    ControlLeaderAddressUnavailable => "control_leader_address_unavailable",
    ControlLeaderRequired => "control_leader_required",
    ControlLeafKeyInactive => "control_leaf_key_inactive",
    ControlMembershipRequired => "control_membership_required",
    ControlQuorumUnavailable => "control_quorum_unavailable",
    CursorExpired => "cursor_expired",
    DeadlineExceeded => "deadline_exceeded",
    DisplaySizeExceeded => "display_size_exceeded",
    EnrolmentUnavailable => "enrolment_unavailable",
    EphemeralAdmissionChanged => "ephemeral_admission_changed",
    EphemeralClockUnavailable => "ephemeral_clock_unavailable",
    EphemeralIntentConflict => "ephemeral_intent_conflict",
    EphemeralPolicyDenied => "ephemeral_policy_denied",
    EphemeralQuota => "ephemeral_quota",
    EphemeralTransition => "ephemeral_transition",
    EphemeralUnsatisfiable => "ephemeral_unsatisfiable",
    FailoverReserveOccupied => "failover_reserve_occupied",
    FirstOwnerSetupComplete => "first_owner_setup_complete",
    Forbidden => "forbidden",
    HostProjectNetworkLimit => "host_project_network_limit",
    HostnameAlreadyClaimed => "hostname_already_claimed",
    HostnameConnectionLimit => "hostname_connection_limit",
    HostnameInstallationOrderLimit => "hostname_installation_order_limit",
    HostnameInvalid => "hostname_invalid",
    HostnameLimit => "hostname_limit",
    HostnameOrderNotDue => "hostname_order_not_due",
    HostnameOrderPending => "hostname_order_pending",
    HostnameOrderTransition => "hostname_order_transition",
    HostnameProjectOrderLimit => "hostname_project_order_limit",
    HostnameProofStale => "hostname_proof_stale",
    HostnameReserved => "hostname_reserved",
    HostnameUnavailable => "hostname_unavailable",
    HostnameVerificationLimited => "hostname_verification_limited",
    HostnameWrappingKeyUnavailable => "hostname_wrapping_key_unavailable",
    IngressAddressDenied => "ingress_address_denied",
    IngressAlreadyPublished => "ingress_already_published",
    IngressAttachmentUnavailable => "ingress_attachment_unavailable",
    IngressClaimStale => "ingress_claim_stale",
    IngressInvalid => "ingress_invalid",
    IngressListenerLimit => "ingress_listener_limit",
    IngressLoopbackAddress => "ingress_loopback_address",
    IngressMeshAddress => "ingress_mesh_address",
    IngressNodeUnavailable => "ingress_node_unavailable",
    IngressPlatformUnavailable => "ingress_platform_unavailable",
    IngressPortNotDelegated => "ingress_port_not_delegated",
    IngressPortTaken => "ingress_port_taken",
    IngressProjectAddress => "ingress_project_address",
    IngressRefreshRateTooLow => "ingress_refresh_rate_too_low",
    IngressRouteLimit => "ingress_route_limit",
    IngressWildcardAddress => "ingress_wildcard_address",
    IngressWithdrawalPending => "ingress_withdrawal_pending",
    InsufficientCpu => "insufficient_cpu",
    InsufficientDisk => "insufficient_disk",
    InsufficientFailoverReserve => "insufficient_failover_reserve",
    InsufficientGpuMemory => "insufficient_gpu_memory",
    InsufficientMemory => "insufficient_memory",
    IntegrityMismatch => "integrity_mismatch",
    Internal => "internal",
    InvalidCredentials => "invalid_credentials",
    InvalidFailoverReserve => "invalid_failover_reserve",
    InvalidPath => "invalid_path",
    InvalidRequest => "invalid_request",
    Io => "io",
    LastControlNode => "last_control_node",
    LastOwner => "last_owner",
    LeaseKeyAlreadyIssued => "lease_key_already_issued",
    LeaseKeyClaimRaced => "lease_key_claim_raced",
    LimitExceeded => "limit_exceeded",
    LossRetentionFull => "loss_retention_full",
    MacosGuestLimit => "macos_guest_limit",
    MembershipFanoutExceeded => "membership_fanout_exceeded",
    MethodNotAllowed => "method_not_allowed",
    NoEligibleNode => "no_eligible_node",
    NoRole => "no_role",
    NodeAffinityMismatch => "node_affinity_mismatch",
    NodeDraining => "node_draining",
    NodeExcluded => "node_excluded",
    NodeFenced => "node_fenced",
    NodeHasDirectReservations => "node_has_direct_reservations",
    NodeHasReservations => "node_has_reservations",
    NodeIdentityInUse => "node_identity_in_use",
    NodeNotActive => "node_not_active",
    NodeOverCommitted => "node_over_committed",
    NodeTenancyMismatch => "node_tenancy_mismatch",
    NotFound => "not_found",
    OperationConflict => "operation_conflict",
    OriginRejected => "origin_rejected",
    ParentNotEmpty => "parent_not_empty",
    PayloadTooLarge => "payload_too_large",
    PermanentBusy => "permanent_busy",
    PermanentManagementConflict => "permanent_management_conflict",
    PermanentPlacementStale => "permanent_placement_stale",
    PermanentQuota => "permanent_quota",
    PermanentReportAuthority => "permanent_report_authority",
    PermanentReportStale => "permanent_report_stale",
    PermissionDenied => "permission_denied",
    PlatformMismatch => "platform_mismatch",
    PreconditionRequired => "precondition_required",
    PreemptionRequired => "preemption_required",
    ProjectHostAddressesExhausted => "project_host_addresses_exhausted",
    ProjectHostSlicesExhausted => "project_host_slices_exhausted",
    ProjectNetworkCleanupPending => "project_network_cleanup_pending",
    ProjectNetworkPoolExhausted => "project_network_pool_exhausted",
    RateLimited => "rate_limited",
    ReceiptQuotaExceeded => "receipt_quota_exceeded",
    RequestTimeout => "request_timeout",
    ReservationLimitExceeded => "reservation_limit_exceeded",
    RoleHasReservations => "role_has_reservations",
    ServiceClockUnavailable => "service_clock_unavailable",
    SharedWebListenerInUse => "shared_web_listener_in_use",
    SharedWebListenerRequired => "shared_web_listener_required",
    SshHostKeyChanged => "ssh_host_key_changed",
    StaleIncarnation => "stale_incarnation",
    Unauthenticated => "unauthenticated",
    Unavailable => "unavailable",
    UnsupportedMediaType => "unsupported_media_type",
    UntrustedCertificateIssuer => "untrusted_certificate_issuer",
    UpgradeRequired => "upgrade_required",
    VersionConflict => "version_conflict",
    VolumeContribution => "volume_contribution",
    VolumeDetachHeld => "volume_detach_held",
    VolumeNotReady => "volume_not_ready",
    VolumeQuota => "volume_quota",
    VolumeReferenced => "volume_referenced",
    VolumeReportAuthority => "volume_report_authority",
    VolumeReportStale => "volume_report_stale",
    VolumeShrink => "volume_shrink",
    VolumeSizeInvalid => "volume_size_invalid",
    VolumeTopologyUnsupported => "volume_topology_unsupported",
    VolumeWriterBusy => "volume_writer_busy",
    VoterRequired => "voter_required",
}
