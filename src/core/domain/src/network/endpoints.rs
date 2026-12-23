//! Network's endpoint contract: the inputs composition hands Network and the
//! project endpoint snapshot Network builds from them.
//!
//! Network never judges readiness. Composition binds Container's ready
//! replicas and Cluster's node facts into [`EndpointCandidate`] values; this
//! module only addresses them inside the committed project network and
//! orders the result.

use super::{ProjectNetwork, ProjectNetworkSlice};
use crate::{Cursor, NodeActor, ProjectScope, StoreError, Timestamp, Version};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use uuid::Uuid;

/// One endpoint per usable address in the routed project's host slices.
pub const MAX_PROJECT_ENDPOINTS: usize = super::HOST_SLOTS as usize
    * (super::ENDPOINT_OFFSETS.end - super::ENDPOINT_OFFSETS.start) as usize;

/// Unique readable service labels for an authorized snapshot.
pub type ProjectEndpointAliases = BTreeMap<String, Uuid>;

/// Bounded host discovery view, one row per ready replica regardless of port count.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectEndpointSnapshot {
    pub version: u8,
    pub project: ProjectScope,
    pub revision: Cursor,
    pub clock: Timestamp,
    pub slices: Vec<ProjectNetworkSlice>,
    pub endpoints: Vec<ProjectEndpoint>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectEndpoint {
    pub service_id: Uuid,
    pub replica: u16,
    pub permit: Version,
    pub address: Ipv4Addr,
    pub valid_until: Timestamp,
}

/// One ready replica as Network receives it: the exact host incarnation and
/// network assignment it serves from, the permit it runs under and how long
/// its readiness holds. Composition has already checked readiness, host
/// eligibility and the reservation behind the assignment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndpointCandidate {
    pub node: NodeActor,
    pub assignment: Uuid,
    pub service_id: Uuid,
    pub replica: u16,
    pub permit: Version,
    pub valid_until: Timestamp,
}

/// The project endpoint snapshot (version 1) of `network` for `candidates`.
///
/// Every candidate must hold an address in the committed network under its
/// exact host incarnation; a candidate without one is `Corrupt`, because
/// composition derives candidates from the network's own assignments. Rows
/// are ordered by service and replica, and only nonempty slices are listed.
pub(crate) fn endpoint_snapshot(
    network: &ProjectNetwork,
    project: ProjectScope,
    revision: Cursor,
    clock: Timestamp,
    candidates: impl IntoIterator<Item = EndpointCandidate>,
) -> Result<ProjectEndpointSnapshot, StoreError> {
    let mut endpoints = candidates
        .into_iter()
        .map(|candidate| {
            let address = network
                .address(candidate.node, candidate.assignment)
                .ok_or(StoreError::Corrupt)?;
            Ok(ProjectEndpoint {
                service_id: candidate.service_id,
                replica: candidate.replica,
                permit: candidate.permit,
                address,
                valid_until: candidate.valid_until,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    endpoints.sort_unstable_by_key(|row| (row.service_id, row.replica));
    Ok(ProjectEndpointSnapshot {
        version: 1,
        project,
        revision,
        clock,
        slices: network.slices().filter(|slice| !slice.empty).collect(),
        endpoints,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::testing::{candidate, NetworkBuilder};

    fn actor(id: u128, incarnation: u64) -> NodeActor {
        NodeActor {
            node_id: Uuid::from_u128(id),
            incarnation,
        }
    }

    fn project() -> ProjectScope {
        ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        }
    }

    fn network() -> ProjectNetwork {
        NetworkBuilder::new(0)
            .slice(0, actor(10, 1), 1)
            .member(actor(10, 1), Uuid::from_u128(100), 2)
            .member(actor(10, 1), Uuid::from_u128(101), 3)
            .slice(1, actor(11, 4), 2)
            .member(actor(11, 4), Uuid::from_u128(110), 2)
            .slice(2, actor(12, 1), 3)
            .build()
    }

    #[test]
    fn a_candidate_on_a_slice_of_another_incarnation_is_corrupt() {
        let stale = candidate(actor(11, 3), Uuid::from_u128(110), Uuid::from_u128(7), 0);
        assert_eq!(
            endpoint_snapshot(&network(), project(), Cursor(9), 50, [stale]),
            Err(StoreError::Corrupt)
        );
        let unknown = candidate(actor(10, 1), Uuid::from_u128(199), Uuid::from_u128(7), 0);
        assert_eq!(
            endpoint_snapshot(&network(), project(), Cursor(9), 50, [unknown]),
            Err(StoreError::Corrupt)
        );
    }

    #[test]
    fn shuffled_candidates_give_byte_identical_snapshots() {
        let rows = [
            candidate(actor(10, 1), Uuid::from_u128(100), Uuid::from_u128(8), 1),
            candidate(actor(11, 4), Uuid::from_u128(110), Uuid::from_u128(7), 0),
            candidate(actor(10, 1), Uuid::from_u128(101), Uuid::from_u128(8), 0),
        ];
        let mut reversed = rows;
        reversed.reverse();
        let first = endpoint_snapshot(&network(), project(), Cursor(9), 50, rows).unwrap();
        let second = endpoint_snapshot(&network(), project(), Cursor(9), 50, reversed).unwrap();
        assert_eq!(
            serde_json::to_vec(&first).unwrap(),
            serde_json::to_vec(&second).unwrap()
        );
        assert_eq!(
            first
                .endpoints
                .iter()
                .map(|row| (row.service_id.as_u128(), row.replica))
                .collect::<Vec<_>>(),
            [(7, 0), (8, 0), (8, 1)]
        );
        assert_eq!(first.version, 1);
        assert_eq!(
            first.endpoints[0].address,
            network()
                .address(actor(11, 4), Uuid::from_u128(110))
                .unwrap()
        );
    }

    #[test]
    fn empty_slices_are_omitted() {
        let snapshot = endpoint_snapshot(&network(), project(), Cursor(9), 50, []).unwrap();
        assert_eq!(
            snapshot
                .slices
                .iter()
                .map(|slice| slice.node)
                .collect::<Vec<_>>(),
            [actor(10, 1), actor(11, 4)]
        );
        assert!(snapshot.endpoints.is_empty());
    }

    #[test]
    fn a_consumer_outside_the_network_has_no_address() {
        let network = network();
        assert!(network
            .consumer_address(actor(10, 1), Uuid::from_u128(100))
            .is_some());
        assert_eq!(
            network.consumer_address(actor(10, 2), Uuid::from_u128(100)),
            None
        );
        assert_eq!(
            network.consumer_address(actor(13, 1), Uuid::from_u128(100)),
            None
        );
        assert_eq!(
            network.consumer_address(actor(10, 1), Uuid::from_u128(110)),
            None
        );
    }
}
