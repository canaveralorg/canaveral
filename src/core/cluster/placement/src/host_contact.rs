use crate::{NodeActor, Timestamp, Version};
use serde::{Deserialize, Serialize};

/// The applied revision belongs to one enrolled incarnation. The timestamp is
/// assigned by the receiving controller and limits updates. It grants no lease.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostContact {
    pub node: NodeActor,
    pub revision: Version,
    pub last_report_at: Option<Timestamp>,
}
