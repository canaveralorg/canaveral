//! The control role's effects on node rows, decided by Cluster.
//!
//! The store runs these inside the apply transaction of a committed control
//! membership change, so every replica must reach the same result from the
//! same rows: they read no clock, network or authorization state.

use crate::persistence::{node_row, Record, RecordKey, Transaction};
use crate::{
    Change, Collection, Node, NodeActor, NodeState, Object, PublicControlCa, Resource,
    StorageResult, StoreError, Subject,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};

/// The version of the control-role effect every replica must provision. It
/// is recorded with each applied membership change, so it changes only with
/// the rules below.
pub const CONTROL_ROLE_EFFECT_VERSION: &str = "canaveral-control-role/2";

/// Whether `node`, the committed row for `peer`, may become a control
/// learner with the CA `ca` and the pinned leaf key `leaf_spki`: an active
/// control node of the same incarnation whose recorded CA, if any, is `ca`
/// and whose enrolment key is the pinned leaf key. A missing row or pin is
/// never eligible.
pub fn eligible_control_learner(
    node: Option<&Node>,
    peer: NodeActor,
    ca: &PublicControlCa,
    leaf_spki: Option<&[u8]>,
) -> bool {
    node.zip(leaf_spki).is_some_and(|(node, leaf_spki)| {
        node.id == peer.node_id
            && node.cluster.incarnation == peer.incarnation
            && node.cluster.state == NodeState::Active
            && node.cluster.roles.control
            && node
                .cluster
                .control_ca
                .as_ref()
                .is_none_or(|recorded| recorded == ca)
            && node.cluster.identity.enrolment_public_key.as_ref()
                == Some(&STANDARD.encode(leaf_spki))
    })
}

/// Projects the loss of control authority of `peer` into its node row: the
/// control role and the recorded CA are cleared and the version is bumped,
/// with the matching change. A row of another incarnation, one without
/// either, a deleted row or no row is left alone.
pub fn remove_control_authority(tx: &mut dyn Transaction, peer: NodeActor) -> StorageResult<()> {
    let Some(mut node) = node_row(tx, peer.node_id)? else {
        return Ok(());
    };
    if node.cluster.incarnation != peer.incarnation
        || (!node.cluster.roles.control && node.cluster.control_ca.is_none())
    {
        return Ok(());
    }
    node.cluster.roles.control = false;
    node.cluster.control_ca = None;
    node.version = node.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    let subject = Subject::Object(Object {
        collection: Collection::Nodes,
        id: peer.node_id,
    });
    let resource = Resource::Node(node);
    tx.put(
        RecordKey::Subject(subject),
        Record::Resource(resource.clone()),
    )?;
    tx.append_change(subject, Change::Upsert { resource })
}

/// Whether a write from `before` to `after` takes control authority away
/// from a node: it leaves the active state, loses the control role, or drops
/// or replaces its recorded CA. Only a committed membership change may do
/// that to a voter or a trusted learner.
pub fn control_authority_lost(before: &Node, after: &Node) -> bool {
    (before.cluster.state == NodeState::Active && after.cluster.state != NodeState::Active)
        || (before.cluster.roles.control && !after.cluster.roles.control)
        || (before.cluster.control_ca.is_some()
            && before.cluster.control_ca != after.cluster.control_ca)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::Reader;
    use crate::store::MemoryTransaction;
    use crate::{Cursor, HostPlatform, NodeInventory};
    use uuid::Uuid;

    fn node(id: Uuid, incarnation: u64) -> Node {
        let mut node = Node {
            id,
            name: "Control node".into(),
            created_at: 1,
            version: 3,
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
        node.cluster.state = NodeState::Active;
        node.cluster.roles.control = true;
        node.cluster.identity.enrolment_public_key = Some(STANDARD.encode([7u8; 4]));
        node
    }

    fn key(id: Uuid) -> RecordKey {
        RecordKey::Subject(Subject::Object(Object {
            collection: Collection::Nodes,
            id,
        }))
    }

    fn actor(id: Uuid, incarnation: u64) -> NodeActor {
        NodeActor {
            node_id: id,
            incarnation,
        }
    }

    #[test]
    fn cluster_control_effect_version_is_pinned() {
        assert_eq!(CONTROL_ROLE_EFFECT_VERSION, "canaveral-control-role/2");
    }

    #[test]
    fn cluster_control_removal_clears_the_role_and_records_the_change() {
        let id = Uuid::from_u128(5);
        let mut tx = MemoryTransaction::default();
        tx.put(key(id), Record::Resource(Resource::Node(node(id, 2))))
            .unwrap();

        remove_control_authority(&mut tx, actor(id, 1)).unwrap();
        assert_eq!(tx.change_rows(Cursor(0), 8).unwrap(), Vec::new());

        remove_control_authority(&mut tx, actor(id, 2)).unwrap();
        let Some(Record::Resource(Resource::Node(after))) = tx.get(&key(id)).unwrap() else {
            panic!("node row missing");
        };
        assert!(!after.cluster.roles.control);
        assert_eq!(after.cluster.control_ca, None);
        assert_eq!(after.version, 4);
        let changes = tx.change_rows(Cursor(0), 8).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].change,
            Change::Upsert {
                resource: Resource::Node(after)
            }
        );

        // Already without authority: nothing more is staged.
        remove_control_authority(&mut tx, actor(id, 2)).unwrap();
        assert_eq!(tx.change_rows(Cursor(0), 8).unwrap().len(), 1);
    }

    #[test]
    fn cluster_control_removal_ignores_absent_and_refuses_corrupt_rows() {
        let id = Uuid::from_u128(6);
        let mut tx = MemoryTransaction::default();
        remove_control_authority(&mut tx, actor(id, 1)).unwrap();
        tx.put(key(id), Record::Tombstone).unwrap();
        remove_control_authority(&mut tx, actor(id, 1)).unwrap();
        tx.put(key(id), Record::Pruned).unwrap();
        tx.put(key(id), Record::ExecutionRevision(1)).unwrap();
        assert_eq!(
            remove_control_authority(&mut tx, actor(id, 1)),
            Err(StoreError::Corrupt)
        );
    }

    fn ca(index: u8) -> PublicControlCa {
        let encoded = match index {
            1 => include_str!("../../tests/fixtures/control-ca-1.b64"),
            _ => include_str!("../../tests/fixtures/control-ca-2.b64"),
        };
        PublicControlCa::from_base64(encoded).unwrap()
    }

    #[test]
    fn cluster_control_learner_needs_an_active_control_row_and_its_pin() {
        let id = Uuid::from_u128(8);
        let pin = [7u8; 4];
        let mut row = node(id, 1);
        let eligible = |row: &Node, peer, ca: &PublicControlCa, pin: Option<&[u8]>| {
            eligible_control_learner(Some(row), peer, ca, pin)
        };
        assert!(eligible(&row, actor(id, 1), &ca(1), Some(&pin)));
        assert!(!eligible_control_learner(
            None,
            actor(id, 1),
            &ca(1),
            Some(&pin)
        ));
        assert!(!eligible(&row, actor(id, 1), &ca(1), None));
        assert!(!eligible(&row, actor(id, 1), &ca(1), Some(&[8; 4])));
        assert!(!eligible(&row, actor(id, 2), &ca(1), Some(&pin)));
        assert!(!eligible(
            &row,
            actor(Uuid::from_u128(9), 1),
            &ca(1),
            Some(&pin)
        ));
        row.cluster.control_ca = Some(ca(1));
        assert!(eligible(&row, actor(id, 1), &ca(1), Some(&pin)));
        assert!(!eligible(&row, actor(id, 1), &ca(2), Some(&pin)));
        row.cluster.roles.control = false;
        assert!(!eligible(&row, actor(id, 1), &ca(1), Some(&pin)));
        row.cluster.roles.control = true;
        row.cluster.state = NodeState::Joining;
        assert!(!eligible(&row, actor(id, 1), &ca(1), Some(&pin)));
    }

    #[test]
    fn cluster_control_authority_loss_covers_state_role_and_ca() {
        let id = Uuid::from_u128(9);
        let before = node(id, 1);
        assert!(!control_authority_lost(&before, &before));
        let mut after = before.clone();
        after.cluster.state = NodeState::Removed;
        assert!(control_authority_lost(&before, &after));
        let mut after = before.clone();
        after.cluster.roles.control = false;
        assert!(control_authority_lost(&before, &after));
        let mut inactive = before.clone();
        inactive.cluster.state = NodeState::Removed;
        inactive.cluster.roles.control = false;
        assert!(!control_authority_lost(&inactive, &inactive));
    }
}
