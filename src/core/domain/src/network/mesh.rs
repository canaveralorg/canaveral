//! Mesh placement admission: the short-lived grant by which a control node
//! attests that a host's mesh endpoint is reachable, so Container may place
//! work on it. Network owns the record; Container reads it.

use crate::{NodeActor, PlacementTime, Version};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshPlacementAdmission {
    pub node: NodeActor,
    pub controller: NodeActor,
    pub observed: PlacementTime,
    pub identity_revision: Version,
    pub expires_at: u64,
}
