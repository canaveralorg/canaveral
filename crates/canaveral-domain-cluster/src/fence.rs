//! What a committed fence proves, as Cluster returns it to composition.

use crate::{NodeActor, Version};
use uuid::Uuid;

/// Evidence that a committed fencing hold excluded one node incarnation from
/// placement.
///
/// A committed fenced hold is the control plane's confirmation that the old
/// node is excluded; removal alone carries no such proof. Cluster released
/// every reservation the node held, in ledger order, and wrote the ledger at
/// `ledger_revision`. Composition fans the fence out to the other owners from
/// this value. Failover exclusion evidence (storage and network proof that a
/// failed node can no longer serve) is deferred: this records a committed
/// fence and nothing more.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeExclusion {
    pub node: NodeActor,
    pub ledger_revision: Version,
    pub released: Vec<Uuid>,
}
