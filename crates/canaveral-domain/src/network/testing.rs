//! Network contract fixtures: project networks with slices and members, and
//! endpoint candidates, built without committed records.

use super::EndpointCandidate;
use crate::{NodeActor, Version};
use canaveral_domain_network::project::{ProjectNetwork, Slice};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Builds a [`ProjectNetwork`] slice by slice.
pub struct NetworkBuilder {
    network: ProjectNetwork,
}

impl NetworkBuilder {
    /// An empty network in project slot `slot` of the cluster pool.
    pub fn new(slot: u8) -> Self {
        Self {
            network: ProjectNetwork {
                slot,
                slices: BTreeMap::new(),
            },
        }
    }

    /// A routed slice for the incarnation `node` in host slot `host_slot`.
    pub fn slice(mut self, host_slot: u8, node: NodeActor, generation: Version) -> Self {
        self.network.slices.insert(
            host_slot,
            Slice {
                node,
                generation,
                members: BTreeMap::new(),
                routed: true,
                retired: BTreeMap::new(),
            },
        );
        self
    }

    /// Marks the slice of `node` as not routed.
    pub fn unrouted(mut self, node: NodeActor) -> Self {
        for slice in self.network.slices.values_mut() {
            if slice.node == node {
                slice.routed = false;
            }
        }
        self
    }

    /// A member `assignment` at address offset `offset` in the slice of the
    /// exact incarnation `node`. Panics when the slice is missing.
    pub fn member(mut self, node: NodeActor, assignment: Uuid, offset: u8) -> Self {
        let slice = self
            .network
            .slices
            .values_mut()
            .find(|slice| slice.node == node)
            .expect("member of a missing slice");
        slice.members.insert(assignment, offset);
        self
    }

    pub fn build(self) -> ProjectNetwork {
        self.network
    }
}

/// A candidate for replica `replica` of `service_id` on `node`, with a
/// nonzero permit and deadline derived from the replica.
pub fn candidate(
    node: NodeActor,
    assignment: Uuid,
    service_id: Uuid,
    replica: u16,
) -> EndpointCandidate {
    EndpointCandidate {
        node,
        assignment,
        service_id,
        replica,
        permit: 10 + u64::from(replica),
        valid_until: 100 + u64::from(replica),
    }
}
