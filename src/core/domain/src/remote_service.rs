use crate::permanent::PermanentSpec;
use canaveral_domain_cluster::{NodeActor, PermanentWork};
use canaveral_domain_container::ServiceImages;
pub use canaveral_domain_container::{PlacementTime, RemoteProgress, RemoteRefusal, RemoteResult};
use canaveral_domain_foundation::{Object, ProjectScope, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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
        project: ProjectScope,
        node: NodeActor,
        generation: Version,
        range_base: std::net::Ipv4Addr,
        range_prefix: u8,
    },
    /// Acknowledge cleanup of a retired address in a still-owned slice.
    ReleaseNetworkAddress {
        project: ProjectScope,
        node: NodeActor,
        generation: Version,
        retirement: Version,
    },
    /// Acknowledge read-back of removal on the exact empty host slice.
    ReleaseNetwork {
        project: ProjectScope,
        node: NodeActor,
        generation: Version,
    },
}
