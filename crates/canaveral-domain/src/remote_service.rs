use crate::{NodeActor, Object, PermanentSpec, PermanentWork, ServiceImages, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A control node's suspend-counting boot clock. Only comparable within one boot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementTime {
    pub boot: Uuid,
    pub elapsed_nanos: u64,
}

impl PlacementTime {
    pub(crate) fn elapsed_since(self, before: Self) -> Option<u64> {
        (self.boot == before.boot && !self.boot.is_nil())
            .then(|| self.elapsed_nanos.checked_sub(before.elapsed_nanos))
            .flatten()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteRefusal {
    NoExecutor,
    ExecutorRefused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteResult {
    Accepted,
    Started,
    Probe {
        sample: crate::ServiceProbeReport,
    },
    Exited {
        container: u16,
        exit_status: u32,
    },
    Refused {
        reason: RemoteRefusal,
    },
    /// Stop, destroy and detach of this exact execution were each proven
    /// after it may have started, without a natural exit.
    Absent,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteProgress {
    pub work: PermanentWork,
    pub sequence: Version,
    pub result: RemoteResult,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDispatch {
    pub work: PermanentWork,
    pub assignment_id: Uuid,
    pub spec: PermanentSpec,
    pub images: ServiceImages,
    pub progress: Option<RemoteProgress>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemotePlacement {
    AttestMesh {
        node: NodeActor,
        identity_revision: Version,
        expires_at: u64,
        observed: PlacementTime,
    },
    ResolveImages {
        object: Object,
        generation: Version,
        images: Option<ServiceImages>,
    },
    Reserve {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
        ledger_revision: Version,
    },
    Offer {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
    },
    Report {
        progress: RemoteProgress,
        enrolment_key: String,
    },
    /// Release a cleaned remote replica's reservation: an older generation's,
    /// or one the restart policy leaves unused at this generation. For the highest
    /// retiring slot, finish scale-down once it is unbound. For a deleting
    /// service, the last desired slot then confirms removal.
    Release { object: Object, replica: u16 },
    /// Acknowledge installation of the local routing and containment policy.
    ActivateNetwork {
        project: crate::ProjectScope,
        node: NodeActor,
        generation: Version,
        range_base: std::net::Ipv4Addr,
        range_prefix: u8,
    },
    /// Acknowledge cleanup of a retired address in a still-owned slice.
    ReleaseNetworkAddress {
        project: crate::ProjectScope,
        node: NodeActor,
        generation: Version,
        retirement: Version,
    },
    /// Acknowledge read-back of removal on the exact empty host slice.
    ReleaseNetwork {
        project: crate::ProjectScope,
        node: NodeActor,
        generation: Version,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshPlacementAdmission {
    pub node: NodeActor,
    pub controller: NodeActor,
    pub observed: PlacementTime,
    pub identity_revision: Version,
    pub expires_at: u64,
}
