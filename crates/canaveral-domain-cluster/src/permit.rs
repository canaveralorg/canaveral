//! Cluster's execution-permit contract: the permit a node holds to run one
//! replica of a permanent workload, the work it names and the stable slot
//! identity a reservation is taken under.

use crate::{Fingerprint, NodeActor, Object, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentProtection {
    #[default]
    Local,
    FailoverProtected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentWork {
    pub object: Object,
    pub replica: u16,
    pub permit: ReportPermit,
}

impl PermanentWork {
    pub fn node(self) -> NodeActor {
        self.permit.node
    }
    pub fn generation(self) -> Version {
        self.permit.generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportPermit {
    pub id: Version,
    pub reservation_revision: Option<Version>,
    pub protection: PermanentProtection,
    pub node: NodeActor,
    pub generation: Version,
}

/// Stable reservation identity for one project resource and replica slot.
/// The reconciler reuses the slot across desired generations. The ID is a
/// version 8 UUID, so apply can recognise a slot identity and refuse an
/// `Assign` that reserves one without naming its live slot.
pub fn permanent_assignment(object: Object, replica: u16) -> Uuid {
    // All fields in Object and the slot are infallibly JSON serializable.
    let bytes = serde_json::to_vec(&("permanent-replica-v1", object, replica))
        .expect("reservation identity");
    uuid::Builder::from_custom_bytes(
        Fingerprint::of(&bytes).bytes()[..16]
            .try_into()
            .expect("fixed length"),
    )
    .into_uuid()
}
