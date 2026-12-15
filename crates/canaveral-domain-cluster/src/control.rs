//! The control role's rules over node rows, decided by Cluster: who may become
//! a control learner and which writes take control authority away. They read
//! no clock, network or authorization state. The record effect of losing the
//! role lives in `cluster_records::control`.

use crate::{Node, NodeActor, NodeState, PublicControlCa};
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

    use crate::{HostPlatform, NodeInventory};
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

    fn ca(index: u8) -> PublicControlCa {
        let encoded = match index {
            1 => include_str!("../tests/fixtures/control-ca-1.b64"),
            _ => include_str!("../tests/fixtures/control-ca-2.b64"),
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
