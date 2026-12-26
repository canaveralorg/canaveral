#![forbid(unsafe_code)]

//! Phase 0 types and deterministic state machine.

mod apply;
#[cfg(doctest)]
mod boundary_fixtures;
mod cluster_records;
mod container;
mod mesh_authority;
mod model;
pub mod network;
mod operation;
mod permanent;
pub mod persistence;
mod recovery_approval;
mod recovery_key;
mod remote_service;
mod store;
mod wire;

pub use apply::{
    apply, apply_under, ingress_limits, read_view, scan_changes, validate_setup_note, CommandRules,
    LeaseCredential, Maintenance, ReceiptQueue, PRUNE_LIMIT, RECEIPT_QUOTA, RECEIPT_REPLAY_WINDOW,
};
// The record layout is public only as `canaveral_domain::persistence::*`.
// Domain modules keep their crate-root paths.
pub(crate) use apply::{Reader, Record, RecordKey, Transaction};
pub(crate) use canaveral_domain_cluster::*;
// Cluster's crate, at the module path domain code names it by.
pub(crate) use canaveral_domain_cluster as cluster;
pub use canaveral_domain_compute::{VmBoot, VmSpec};
pub(crate) use canaveral_domain_environment::*;
pub(crate) use canaveral_domain_network::{hostname::*, hostname_order::*, ingress::*};
pub(crate) use canaveral_domain_storage::*;
pub(crate) use cluster_records::*;
pub(crate) use container::*;
pub(crate) use store::*;
pub use wire::{WatchMessage, WatchRefusal};
// The coordinator surface. Owner items stay reachable at the crate root through
// the crate-private globs above; only the items named below are public, at the
// `canaveral_domain::X` paths callers already use.
pub use apply::compose::StatelessReplacement;
pub use canaveral_domain_cluster::{
    control_authority_lost, eligible_control_learner, member_write_needs_membership,
    permanent_assignment, valid_mesh_endpoint, Bucket, CapacityLedger, ControlCaIssuer,
    ControlSetConfirmation, DiskInventory, HostPlatform, HostRole, Installation, JoinMaterial,
    JoinToken, JoinTokenState, LeaseAdmission, LeaseBinding, LeasePosition, LeaseRenewal, Node,
    NodeActor, NodeBudgets, NodeCluster, NodeDefaults, NodeHealth, NodeInventory, NodeRoles,
    NodeState, NodeTenancy, PermanentProtection, PermanentWork, PlacementDecision, PlacementHold,
    PlacementRequest, ProtectedExecution, PublicControlCa, PublicNodeIdentity, ReportPermit,
    ReservationRequest, Resources, VirtualisationInventory, WorkloadKind,
    CONTROL_ROLE_EFFECT_VERSION, INITIAL_EPOCH, LEASE_DURATION_NS, LEASE_EPOCH, MAX_API_INTEGER,
    MAX_MAINTENANCE_DURATION_NS, MAX_NODE_RESERVATIONS, MESH_ENDPOINT_PREFIX,
};
pub use canaveral_domain_environment::{
    BulkLeaseRefusal, EphemeralAdmission, EphemeralHoldGrant, EphemeralKind, EphemeralLease,
    EphemeralNotice, EphemeralPolicy, EphemeralPreemption, EphemeralRequest, EphemeralScope,
    EphemeralSpec, EphemeralState, ImageSource, LeaseScope, LeaseTarget, NetworkAccess,
};
pub use canaveral_domain_identity::{
    authorise, authorise_under, operator_decision, Account, Action, Actor, CredentialKind,
    KeyAction, Organisation, OrganisationMember, OrganisationProjection, OrganisationRole,
    OrganisationState, OwnerSetup, PasswordHash, Principal, Project, ProjectKey, ProjectMember,
    ProjectRole, ProjectRules, Session, SetupAudit, SetupGrant, Verifier, Visibility,
    MAX_PASSWORD_BYTES, MAX_SESSION_LIFETIME, MAX_SETUP_LIFETIME, OPERATOR_ORGANISATION_FIELDS,
};
pub use canaveral_domain_network::{
    canonical_hostname, projected_hostname, replay_canonical_hostname, AcmeEnvironment,
    HostnameAcmeAccount, HostnameAcmeAccountUpdate, HostnameCertificate,
    HostnameCertificateLifetime, HostnameCertificateMaterial, HostnameCertificateState,
    HostnameCertificateStatus, HostnameChallengeGrant, HostnameChallengeResponse, HostnameClaim,
    HostnameHttpGrant, HostnameHttpsGrant, HostnameLimits, HostnameOrder, HostnameOrderFailure,
    HostnameOrderState, HostnameOrderUpdate, HostnameProofResult, HostnameQuery, HostnameState,
    HostnameStatus, HostnameVerification, HostnameWrappingKeyCheck, HostnameWrappingKeyIssue,
    HostnameWrappingKeyStatus, IngressBackend, IngressBind, IngressLimits, IngressObservations,
    IngressPortRange, IngressPreparation, IngressProjection, IngressPublication, IngressQuery,
    IngressReason, IngressRetirement, IngressRuntimeState, IngressState, IngressStatus,
    SharedWebListeners, WrappedHostnameKey, HOSTNAME_CHALLENGE_FRESH_SECONDS,
    HOSTNAME_FAILED_PROOF_INTERVAL, HOSTNAME_ORDER_RETRY_SECONDS, HOSTNAME_PROOF_MAX_AGE,
    INGRESS_ACK_BUDGET_MILLIS, INGRESS_ACTIVATION_MARGIN_SECONDS, INGRESS_FASTEST_REFRESH_MILLIS,
    INGRESS_GRANT_SECONDS, INGRESS_PROJECTION_VERSION, INGRESS_REFRESH_WINDOW_MILLIS,
    MAX_HOSTNAME_CHAIN_BYTES, MAX_HOSTNAME_ORDERS_PER_DAY, MAX_HOSTNAME_PRIVATE_KEY_BYTES,
    MAX_INGRESS_BINDS, MAX_INGRESS_LISTENERS_PER_NODE,
};
pub use canaveral_domain_storage::{
    database_object, volume_consumer_id, volume_detach_proof_id, volume_engine_id, volume_object,
    Database, DatabaseEngine, DatabaseSpec, Volume, VolumeAccess, VolumeCondition, VolumeCopy,
    VolumeDispatch, VolumeEngineFloor, VolumeEngineState, VolumeEvent, VolumeExposure,
    VolumeObservation, VolumeOperation, VolumePlacement, VolumeRecoveryAction, VolumeRefusal,
    VolumeReport, VolumeRequirements, VolumeSpec, VolumeState,
};
pub use cluster_records::{
    check_lease_renewal, control_relay_allows, loss_detector_operation, may_retire_vm,
    relay_authority, remove_control_authority, retired_container_execution, terminal_remote_work,
    ExecutionLossBounds, LossTimingProfile, LossTimingProvenance, MeshDrainBounds,
    ProtectedHostLiveness, ProtectedHostLoss, RelayAuthority,
};
pub use container::{
    absolute_guest_path, container_launch_digest, plan_visit, process_arguments_valid,
    process_items_valid, service_volume_destination_valid, slot_withdrawing, HealthCheck,
    RegistryBlob, RegistryImageDescriptor, RegistryPlatform, RegistryRepository, RestartPolicy,
    ServiceContainer, ServiceEndpoint, ServiceEndpointCursor, ServiceEndpointPage, ServiceImages,
    ServicePort, ServiceProbeReport, ServiceSpec, ServiceVolumeRef, VisitAction, VisitPlacement,
    MAX_SERVICE_CONTAINERS, MAX_SERVICE_REPLICAS, SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS,
    SERVICE_OBSERVATION_STALE_SECONDS,
};
pub use mesh_authority::{MeshFences, MeshReadBack, MeshRevision, MeshRevocation};
pub use model::{
    issuer_deadline, Applied, Collection, Command, CommandV2, ErrorCode, Fingerprint, Mutation,
    Object, Operation, Outcome, Problem, ProjectScope, Resource, Timestamp, Version,
    CLOCK_TICK_CAP,
};
pub use permanent::{
    ClusterVmOffer, ImageRef, PermanentCondition, PermanentConditionType, PermanentConfig,
    PermanentExecution, PermanentExit, PermanentHold, PermanentKind, PermanentManager,
    PermanentObservation, PermanentObservationState, PermanentReconcileItem, PermanentReservation,
    PermanentResolution, PermanentResource, PermanentRun, PermanentRunUpdate, PermanentSlot,
    PermanentSpec, PermanentState, PlacementBlockReason, RemotePlacementStep, ReplicaReport,
    ReplicaState, ReplicaSteps, RouteAudience, RouteBackend, RouteListener, RouteSpec, SecretRef,
    StopEvidence, VolumeRef,
};
pub use recovery_approval::{
    approval_message, verify_approval, ApprovalFormatError, ApprovalWindow, RecoveryApproval,
    RecoveryLogPosition, SignedRecoveryApproval, MAX_RECOVERY_APPROVAL_BYTES,
    MAX_RECOVERY_APPROVAL_LIFETIME_SECS, RECOVERY_APPROVAL_CLOCK_SKEW_SECS,
    RECOVERY_APPROVAL_CONTEXT,
};
pub use recovery_key::{
    recovery_key_fingerprint, rotation_message, valid_recovery_public_key, verify_rotation,
    RecoveryKey, RecoveryKeyStatus, MAX_RECOVERY_ROTATIONS, RECOVERY_ROTATION_CONTEXT,
};
pub use remote_service::{
    PlacementTime, RemoteDispatch, RemotePlacement, RemoteProgress, RemoteRefusal, RemoteResult,
    RemoteVolumeWork, ServiceVolumeCopy,
};
pub use store::LocalVolumeCursor;
pub use store::{
    Batch, Change, ChangeRecord, Cursor, EphemeralExpiryCursor, EphemeralExpiryPage,
    EphemeralExpiryTarget, GrantCandidate, Me, MemoryStore, Query, QueryKind, ReadResult, Scope,
    StorageResult, Store, StoreError, Subject, Versioned, View, WatchGrant, WatchScope,
    DEFAULT_PAGE_SIZE, PHASE_ZERO_CHANGE_RETENTION,
};

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub mod container_output;
