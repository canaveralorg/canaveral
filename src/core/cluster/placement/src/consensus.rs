//! Which node writes the replication membership must make, decided by
//! Cluster.
//!
//! A node that is a member of the replication group is bound to one
//! incarnation. An ordinary command may not move that node to another
//! incarnation, remove it, or delete its row: only a committed membership
//! change may. The store applies this to every node row a command writes,
//! together with [`control_authority_lost`](super::control_authority_lost)
//! for voters and trusted learners.

use crate::{Node, NodeState};

/// Whether a command writing the row of a replication member, whose
/// committed incarnation is `member_incarnation`, from `before` to `after`
/// needs a membership change instead. `after` is `None` when the write
/// deletes the row; `before` is `None` when the row did not exist.
pub fn member_write_needs_membership(
    member_incarnation: u64,
    before: Option<&Node>,
    after: Option<&Node>,
) -> bool {
    let Some(after) = after else {
        return true;
    };
    after.cluster.incarnation != member_incarnation
        || before.is_some_and(|before| {
            before.cluster.incarnation != after.cluster.incarnation
                || (before.cluster.state != NodeState::Removed
                    && after.cluster.state == NodeState::Removed)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HostPlatform, NodeInventory};
    use uuid::Uuid;

    fn node(incarnation: u64, state: NodeState) -> Node {
        let mut node = Node {
            id: Uuid::from_u128(3),
            name: "Member".into(),
            created_at: 1,
            version: 1,
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 1,
                memory_bytes: 4096,
                gpu_memory_bytes: None,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
                reported_at: 1,
            },
            cluster: Box::default(),
        };
        node.cluster.incarnation = incarnation;
        node.cluster.state = state;
        node
    }

    #[test]
    fn cluster_consensus_member_writes_keep_the_incarnation_and_the_row() {
        let active = node(2, NodeState::Active);
        assert!(!member_write_needs_membership(
            2,
            Some(&active),
            Some(&active)
        ));
        assert!(!member_write_needs_membership(2, None, Some(&active)));
        // Deleting the row, a different incarnation, or removal needs a
        // membership change.
        assert!(member_write_needs_membership(2, Some(&active), None));
        assert!(member_write_needs_membership(
            3,
            Some(&active),
            Some(&active)
        ));
        let next = node(3, NodeState::Active);
        assert!(member_write_needs_membership(3, Some(&active), Some(&next)));
        let removed = node(2, NodeState::Removed);
        assert!(member_write_needs_membership(
            2,
            Some(&active),
            Some(&removed)
        ));
        assert!(!member_write_needs_membership(
            2,
            Some(&removed),
            Some(&removed)
        ));
        assert!(!member_write_needs_membership(2, None, Some(&removed)));
    }
}
