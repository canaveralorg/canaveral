//! The control role's effect on a node row, decided by Cluster.
//!
//! The store runs it inside the apply transaction of a committed control
//! membership change, so every replica must reach the same result from the
//! same rows: it reads no clock, network or authorization state.

use crate::persistence::{node_row, Record, RecordKey, Transaction};
use crate::{Change, Collection, NodeActor, Object, Resource, StorageResult, StoreError, Subject};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::Reader;
    use crate::store::MemoryTransaction;
    use crate::{Cursor, HostPlatform, Node, NodeInventory, NodeState};
    use base64::{engine::general_purpose::STANDARD, Engine as _};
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
}
