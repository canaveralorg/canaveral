use crate::{
    Bucket, EphemeralCapacity, ErrorCode, HostPlatform, HostRole, Node, NodeTenancy, Object,
    PlacementRequest, ProjectScope, Resources, ServiceSpec, Version, VmSpec, WorkloadKind,
};
pub use canaveral_domain_foundation::PermanentKind;
// Cluster's execution-permit contract, at its pre-move paths.
pub use crate::cluster::{
    PermanentExit, PermanentHold, PermanentObservation, PermanentObservationState,
    PermanentProtection, PermanentReservation, PermanentResolution, PermanentRun,
    PermanentRunUpdate, ReportPermit,
};
use canaveral_domain_foundation::label;
pub use canaveral_domain_foundation::{ImageRef, PermanentState, SecretRef, VolumeRef};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PermanentManager {
    #[default]
    Direct,
    Stack {
        id: Uuid,
    },
    Gitops {
        id: Uuid,
    },
    Terraform {
        id: Uuid,
    },
}

impl PermanentManager {
    pub(crate) fn enabled(self) -> bool {
        matches!(self, Self::Direct) || matches!(self, Self::Stack { id } if !id.is_nil())
    }
}

pub use crate::network::route::{RouteAudience, RouteBackend, RouteListener, RouteSpec};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "config", rename_all = "snake_case")]
pub enum PermanentConfig {
    Vm(VmSpec),
    Service(ServiceSpec),
    Route(RouteSpec),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentSpec {
    pub schema_version: u16,
    pub name: String,
    pub workload: PermanentConfig,
}

#[derive(Clone, Copy, Debug, Ord, PartialOrd, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentConditionType {
    ReferenceUnresolved,
    VolumeNotReady,
    VolumeWriterBusy,
    VolumeDetachHeld,
    PublicationPending,
    ReadinessPending,
    NotReady,
    HostUncertain,
    ManagementDrift,
    DeletionPending,
    ScalingDown,
    /// Derived when a service is read; never stored.
    PlacementBlocked,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentCondition {
    #[serde(rename = "type")]
    pub kind: PermanentConditionType,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

impl PermanentConditionType {
    pub fn condition(self) -> PermanentCondition {
        let reason = match self {
            Self::ReferenceUnresolved => "registry_resolution_unconfirmed",
            Self::VolumeNotReady => "volume_not_ready",
            Self::VolumeWriterBusy => "volume_writer_busy",
            Self::VolumeDetachHeld => "volume_detach_held",
            Self::PublicationPending => "ingress_pending",
            Self::ReadinessPending => "observation_pending",
            Self::NotReady => "replica_unready",
            Self::HostUncertain => "execution_unconfirmed",
            Self::ManagementDrift => "manager_changed",
            Self::DeletionPending => "removal_unconfirmed",
            Self::ScalingDown => "replica_retirement_pending",
            Self::PlacementBlocked => PlacementBlockReason::NoEligibleHost.reason(),
        };
        PermanentCondition {
            kind: self,
            reason: reason.into(),
            message: None,
            choices: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplicaState {
    Starting,
    Ready,
    NotReady,
    Stopped,
    Uncertain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopEvidence {
    ExitConfirmed,
    AbsenceConfirmed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicaReport {
    pub permit_id: Version,
    pub replica: u16,
    pub generation: Version,
    pub sequence: Version,
    pub state: ReplicaState,
    pub exits: u32,
    pub restarts: u32,
    pub stop_evidence: Option<StopEvidence>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentResource {
    pub id: Uuid,
    pub project: ProjectScope,
    pub spec: PermanentSpec,
    pub version: Version,
    pub generation: Version,
    pub state: PermanentState,
    pub managed_by: PermanentManager,
    pub drift: Option<PermanentManager>,
    pub observed: Vec<ReplicaReport>,
    pub conditions: Vec<PermanentCondition>,
    /// Derived from committed state when a service is read, one entry per
    /// desired replica slot. Never stored: publishing clears it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replica_steps: Vec<ReplicaSteps>,
    /// Derived publication state on single-resource reads only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ingress_routes: Vec<crate::IngressStatus>,
}

/// The public steps of one service replica slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicaSteps {
    pub replica: u16,
    pub remote_placement: RemotePlacementStep,
}

/// Where control stands in placing one replica slot on a host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RemotePlacementStep {
    /// No refusal is committed: control has not reserved a host yet.
    Pending,
    /// The slot holds a reservation for the current generation.
    Placed {
        node_id: Uuid,
    },
    Blocked {
        reason: PlacementBlockReason,
    },
}

/// Why no host can take a replica. Host reasons are declared in order of
/// progress towards placement: when hosts refuse for different reasons the
/// status shows the greatest. Service reasons apply before any host is
/// considered.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementBlockReason {
    NoEligibleHost,
    TenancyNotDedicated,
    PlatformUnsupported,
    RoleMissing,
    HostJoining,
    HostRemoved,
    HostFenced,
    HostDraining,
    HostNotEnrolled,
    MeshAdmissionMissing,
    ProjectNetworkPoolExhausted,
    ProjectHostSlicesExhausted,
    ProjectHostAddressesExhausted,
    HostProjectNetworkLimit,
    ProjectNetworkCleanupPending,
    VolumeHostMismatch,
    CapacityHeld,
    ArchitectureMismatch,
    InsufficientBudget,
    ImageSourceNotAllowed,
    ImagesUnresolved,
    VolumeUnavailable,
}

impl PlacementBlockReason {
    pub const ALL: [Self; 22] = [
        Self::NoEligibleHost,
        Self::TenancyNotDedicated,
        Self::PlatformUnsupported,
        Self::RoleMissing,
        Self::HostJoining,
        Self::HostRemoved,
        Self::HostFenced,
        Self::HostDraining,
        Self::HostNotEnrolled,
        Self::MeshAdmissionMissing,
        Self::ProjectNetworkPoolExhausted,
        Self::ProjectHostSlicesExhausted,
        Self::ProjectHostAddressesExhausted,
        Self::HostProjectNetworkLimit,
        Self::ProjectNetworkCleanupPending,
        Self::VolumeHostMismatch,
        Self::CapacityHeld,
        Self::ArchitectureMismatch,
        Self::InsufficientBudget,
        Self::ImageSourceNotAllowed,
        Self::ImagesUnresolved,
        Self::VolumeUnavailable,
    ];

    pub const fn reason(self) -> &'static str {
        match self {
            Self::NoEligibleHost => "no_eligible_host",
            Self::TenancyNotDedicated => "tenancy_not_dedicated",
            Self::PlatformUnsupported => "platform_unsupported",
            Self::RoleMissing => "role_missing",
            Self::HostJoining => "host_joining",
            Self::HostRemoved => "host_removed",
            Self::HostFenced => "host_fenced",
            Self::HostDraining => "host_draining",
            Self::HostNotEnrolled => "host_not_enrolled",
            Self::MeshAdmissionMissing => "mesh_admission_missing",
            Self::VolumeHostMismatch => "volume_host_mismatch",
            Self::CapacityHeld => "capacity_held",
            Self::ProjectNetworkPoolExhausted => "project_network_pool_exhausted",
            Self::ProjectHostSlicesExhausted => "project_host_slices_exhausted",
            Self::ProjectHostAddressesExhausted => "project_host_addresses_exhausted",
            Self::HostProjectNetworkLimit => "host_project_network_limit",
            Self::ProjectNetworkCleanupPending => "project_network_cleanup_pending",
            Self::ArchitectureMismatch => "architecture_mismatch",
            Self::InsufficientBudget => "insufficient_budget",
            Self::ImageSourceNotAllowed => "image_source_not_allowed",
            Self::ImagesUnresolved => "images_unresolved",
            Self::VolumeUnavailable => "volume_unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PermanentReconcileItem {
    pub object: Object,
    pub replicas: u16,
    pub retiring: Option<u16>,
}

/// The permanent replica slot a placement is for. A permanent `Assign` names
/// it so that apply can refuse a placement computed before the resource was
/// edited, deleted or removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentSlot {
    pub object: Object,
    pub replica: u16,
    pub generation: Version,
}

/// An enrolled VM host's committed launch inputs read together.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterVmOffer {
    pub work: crate::PermanentWork,
    pub spec: VmSpec,
    pub replacement: Option<Uuid>,
}

/// Linearizable view for a scheduler or the node holding this execution grant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PermanentExecution {
    pub resource: PermanentResource,
    pub permit: Option<ReportPermit>,
    pub runnable: bool,
    pub reservation: Option<PermanentReservation>,
    pub reservation_revision: Option<Version>,
    pub protection: PermanentProtection,
    pub runs: Vec<PermanentRun>,
    pub restart_blocked: bool,
    pub restart_reserved: bool,
    pub refresh_service_readiness: bool,
    pub retiring_replica: Option<u16>,
    pub volumes: crate::VolumeRequirements,
    /// Outstanding grants for the service permit held by the querying node.
    /// These can outlive the desired spec that named them. In-process only.
    pub granted_volumes: Vec<Object>,
    /// The current permit's virtual machine run has a restart-eligible exit
    /// whose back-off has passed at the committed clock. An in-process view
    /// only: it is never serialized. Always false for services and routes.
    pub restart_due: bool,
}

impl PermanentSpec {
    /// The stateless shape accepted by the cluster VM lane.
    pub fn cluster_vm(&self) -> bool {
        matches!(&self.workload, PermanentConfig::Vm(vm)
            if matches!(vm.boot, crate::VmBoot::Linux { .. })
                && vm.volumes.is_empty()
                && vm.secrets.is_empty()
                && vm.resources.gpu_memory_bytes == 0)
    }

    pub fn volume_ids(&self) -> BTreeSet<Uuid> {
        match &self.workload {
            PermanentConfig::Vm(vm) => canaveral_domain_compute::vm_volume_ids(vm),
            PermanentConfig::Service(service) => service
                .containers
                .iter()
                .flat_map(|container| &container.volumes)
                .map(|volume| volume.id)
                .collect(),
            PermanentConfig::Route(_) => BTreeSet::new(),
        }
    }

    pub fn kind(&self) -> PermanentKind {
        match self.workload {
            PermanentConfig::Vm(_) => PermanentKind::Vm,
            PermanentConfig::Service(_) => PermanentKind::Service,
            PermanentConfig::Route(_) => PermanentKind::Route,
        }
    }

    pub fn replica_count(&self) -> u16 {
        match &self.workload {
            PermanentConfig::Service(service) => service.replicas,
            _ => 1,
        }
    }

    pub(crate) fn with_replica_count(&self, replicas: u16) -> Self {
        let mut spec = self.clone();
        if let PermanentConfig::Service(service) = &mut spec.workload {
            service.replicas = replicas;
        }
        spec
    }

    pub(crate) fn replica_resources(&self) -> Resources {
        match &self.workload {
            PermanentConfig::Vm(vm) => vm.resources,
            PermanentConfig::Service(service) => service
                .containers
                .iter()
                .fold(Resources::default(), |total, container| {
                    total.add(container.resources)
                }),
            PermanentConfig::Route(_) => Resources::default(),
        }
    }

    pub(crate) fn charge(&self) -> EphemeralCapacity {
        let count = u32::from(self.replica_count());
        let resources = (0..count).fold(Resources::default(), |total, _| {
            total.add(self.replica_resources())
        });
        EphemeralCapacity { count, resources }
    }

    pub(crate) fn placement_shape(&self) -> Option<(&str, HostRole, WorkloadKind, Resources)> {
        let (architecture, role, kind) = match &self.workload {
            PermanentConfig::Vm(vm) => (
                vm.architecture.as_str(),
                HostRole::Vm,
                canaveral_domain_compute::vm_workload_kind(&vm.boot),
            ),
            PermanentConfig::Service(service) => (
                service.architecture.as_str(),
                HostRole::Container,
                WorkloadKind::General,
            ),
            PermanentConfig::Route(_) => return None,
        };
        Some((architecture, role, kind, self.replica_resources()))
    }

    /// Reject unknown write fields while allowing response readers to ignore
    /// additive fields. Deserialize validates the types of known fields.
    pub fn decode_write(value: serde_json::Value) -> Result<Self, ErrorCode> {
        fn known_fields(input: &serde_json::Value, typed: &serde_json::Value) -> bool {
            match (input, typed) {
                (serde_json::Value::Object(input), serde_json::Value::Object(typed)) => {
                    input.iter().all(|(key, value)| {
                        typed
                            .get(key)
                            .is_some_and(|typed| known_fields(value, typed))
                    })
                }
                (serde_json::Value::Array(input), serde_json::Value::Array(typed)) => input
                    .iter()
                    .zip(typed)
                    .all(|(value, typed)| known_fields(value, typed)),
                _ => true,
            }
        }
        let spec: Self =
            serde_json::from_value(value.clone()).map_err(|_| ErrorCode::InvalidRequest)?;
        let typed = serde_json::to_value(&spec).map_err(|_| ErrorCode::Internal)?;
        if !known_fields(&value, &typed) {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(spec)
    }

    /// Build one placement per whole replica for this candidate node.
    /// A Linux runtime VM is needed on Macs and on shared Linux nodes.
    pub fn placement_for(&self, project: ProjectScope, node: &Node) -> Option<PlacementRequest> {
        let mut resources = self.replica_resources();
        let (architecture, role, workload_kind) = match &self.workload {
            PermanentConfig::Vm(vm) => (
                &vm.architecture,
                HostRole::Vm,
                canaveral_domain_compute::vm_workload_kind(&vm.boot),
            ),
            PermanentConfig::Service(service) => {
                if node.inventory.platform == HostPlatform::Macos
                    || node.cluster.tenancy == NodeTenancy::Shared
                {
                    // Provisional node-ledger overhead. Tenant quota uses declared resources.
                    resources = resources.add(Resources {
                        cpu_millicores: 100,
                        memory_bytes: 128 << 20,
                        disk_bytes: 0,
                        gpu_memory_bytes: 0,
                    });
                    (
                        &service.architecture,
                        HostRole::Container,
                        WorkloadKind::IsolatedService,
                    )
                } else {
                    (
                        &service.architecture,
                        HostRole::Container,
                        WorkloadKind::General,
                    )
                }
            }
            PermanentConfig::Route(_) => return None,
        };
        Some(PlacementRequest {
            architecture: architecture.clone(),
            role,
            bucket: Bucket::Permanent,
            resources,
            organisation_id: Some(project.organisation_id),
            workload_kind,
            preemptible: false,
            failover: false,
            required_node: Some(node.id),
            excluded_nodes: BTreeSet::new(),
        })
    }

    pub(crate) fn validate(&self) -> Result<(), ErrorCode> {
        if self.schema_version != 1 || !label(&self.name) {
            return Err(ErrorCode::InvalidRequest);
        }
        let resources = self.replica_resources();
        let valid = match &self.workload {
            PermanentConfig::Vm(vm) => canaveral_domain_compute::vm_valid(vm),
            PermanentConfig::Service(service) => service.valid_workload()?,
            PermanentConfig::Route(route) => route.validate()?,
        };
        if !valid
            || resources != resources.min_wire_limit()
            || self.charge().resources != self.charge().resources.min_wire_limit()
            || (self.kind() != PermanentKind::Route && resources == Resources::default())
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

/// Apply a JSON merge patch (RFC 7396) to `value`. An edit's patch is merged
/// into the stored spec this way, both when it is applied and when it is
/// checked before proposal.
pub(crate) fn merge_patch(value: &mut serde_json::Value, patch: &serde_json::Value) {
    let Some(fields) = patch.as_object() else {
        *value = patch.clone();
        return;
    };
    if !value.is_object() {
        *value = serde_json::json!({});
    }
    let target = value.as_object_mut().expect("merge target object");
    for (name, value) in fields {
        if value.is_null() {
            target.remove(name);
        } else {
            merge_patch(target.entry(name).or_insert(serde_json::Value::Null), value);
        }
    }
}

/// Whether `workload_id` has the shape of a permanent slot identity.
pub(crate) fn is_permanent_slot(workload_id: Uuid) -> bool {
    workload_id.get_version_num() == 8
}
