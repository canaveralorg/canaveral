//! Network's project endpoint read: the committed project network, the
//! consumer's own address, the assignments that are not ingress sources and
//! the snapshot built from the candidates composition supplies. Readiness,
//! reservations and host eligibility are judged in
//! `apply::endpoint_projection`, never here.

use crate::apply::{
    committed_project_network, maintenance, Decision, Reader, Record, RecordKey, View,
};
use crate::network::EndpointCandidate;
use crate::{
    ErrorCode, NodeActor, ProjectScope, StorageResult, StoreError, Timestamp,
    MAX_INGRESS_ROUTES_PER_PROJECT,
};
use std::collections::BTreeSet;
use uuid::Uuid;

/// The project endpoint snapshot of `project` for the consumer reservation
/// `consumer` (its node and assignment), which composition has already
/// authorised. `candidates` receives the network's assignments that are not
/// ingress sources and the committed clock, and returns the ready replicas
/// behind them.
pub(super) fn read(
    reader: &impl Reader,
    project: ProjectScope,
    consumer: (NodeActor, Uuid),
    candidates: impl FnOnce(&[(NodeActor, Uuid)], Timestamp) -> Decision<Vec<EndpointCandidate>>,
) -> Decision<View> {
    let network = committed_project_network(reader, project)?.ok_or(ErrorCode::NotFound)?;
    // Before the assignments are read, so a corrupt row never turns a
    // consumer outside the network into `Corrupt`.
    if network.consumer_address(consumer.0, consumer.1).is_none() {
        return Err(ErrorCode::NotFound.into());
    }
    let clock = maintenance::clock(reader)?.at;
    let ingress = ingress_sources(reader, project)?;
    let assignments = network
        .assignments()
        .filter(|source| !ingress.contains(source))
        .collect::<Vec<_>>();
    let candidates = candidates(&assignments, clock)?;
    Ok(View::ProjectEndpoints(crate::network::endpoint_snapshot(
        &network,
        project,
        reader.change_bounds()?.1,
        clock,
        candidates,
    )?))
}

/// The node and assignment of every ingress attachment of `project` that is
/// not withdrawn. Withdrawing an attachment releases its network member.
fn ingress_sources(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<BTreeSet<(NodeActor, Uuid)>> {
    let objects = match reader.get(&RecordKey::IngressProject(project))? {
        None => return Ok(BTreeSet::new()),
        Some(Record::IngressRoutes(objects))
            if objects.len() <= usize::from(MAX_INGRESS_ROUTES_PER_PROJECT) =>
        {
            objects
        }
        _ => return Err(StoreError::Corrupt),
    };
    let mut sources = BTreeSet::new();
    for object in objects {
        let Some(Record::IngressClaim(claim)) = reader.get(&RecordKey::IngressClaim(object))?
        else {
            return Err(StoreError::Corrupt);
        };
        sources.extend(
            claim
                .attachments
                .into_iter()
                .filter(|attachment| !attachment.withdrawn)
                .map(|attachment| (attachment.node, attachment.assignment_id)),
        );
    }
    Ok(sources)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::*;
    use crate::network::testing::{candidate, NetworkBuilder};
    use crate::store::MemoryTransaction;
    use std::cell::RefCell;

    const HOST: NodeActor = NodeActor {
        node_id: Uuid::from_u128(0x10),
        incarnation: 1,
    };
    const CONSUMER: Uuid = Uuid::from_u128(0x100);
    const SERVER: Uuid = Uuid::from_u128(0x101);
    const LIVE_SOURCE: Uuid = Uuid::from_u128(0x102);
    const WITHDRAWN_SOURCE: Uuid = Uuid::from_u128(0x103);

    fn project() -> ProjectScope {
        ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        }
    }

    fn attachment(assignment_id: Uuid, address: &str, withdrawn: bool) -> IngressAttachment {
        IngressAttachment {
            node: HOST,
            addresses: vec!["192.0.2.1".parse().unwrap()],
            assignment_id,
            address: address.parse().unwrap(),
            slice_generation: 1,
            grant_deadline: None,
            withdrawal_requested: withdrawn,
            withdrawn,
        }
    }

    /// The live ingress source is never offered as an endpoint, and a
    /// withdrawn one, whose member withdrawal released, never appears.
    #[test]
    fn ingress_sources_never_appear_as_endpoints() {
        let mut tx = MemoryTransaction::default();
        let network = NetworkBuilder::new(0)
            .slice(0, HOST, 1)
            .member(HOST, CONSUMER, 2)
            .member(HOST, SERVER, 3)
            .member(HOST, LIVE_SOURCE, 4)
            .build();
        tx.put(
            RecordKey::ProjectNetwork(project()),
            Record::ProjectNetwork(network),
        )
        .unwrap();
        let route = obj(
            Collection::Permanent {
                project: project(),
                resource_kind: PermanentKind::Route,
            },
            Uuid::from_u128(0x200),
        );
        tx.put(
            RecordKey::IngressProject(project()),
            Record::IngressRoutes(vec![route]),
        )
        .unwrap();
        tx.put(
            RecordKey::IngressClaim(route),
            Record::IngressClaim(Box::new(IngressClaim {
                route,
                route_generation: 1,
                generation: 1,
                port: 9000,
                withdrawal_reason: None,
                attachments: vec![
                    attachment(LIVE_SOURCE, "10.128.0.4", false),
                    attachment(WITHDRAWN_SOURCE, "10.128.0.5", true),
                ],
            })),
        )
        .unwrap();
        let offered = RefCell::new(Vec::new());
        let View::ProjectEndpoints(snapshot) = read(&tx, project(), (HOST, CONSUMER), |rows, _| {
            offered.borrow_mut().extend_from_slice(rows);
            Ok(rows
                .iter()
                .enumerate()
                .map(|(replica, &(node, assignment))| {
                    candidate(node, assignment, Uuid::from_u128(7), replica as u16)
                })
                .collect())
        })
        .ok()
        .unwrap() else {
            panic!("expected a project endpoint view");
        };
        assert_eq!(offered.into_inner(), [(HOST, CONSUMER), (HOST, SERVER)]);
        let addresses = snapshot
            .endpoints
            .iter()
            .map(|row| row.address.to_string())
            .collect::<Vec<_>>();
        assert_eq!(addresses, ["10.128.0.2", "10.128.0.3"]);

        // A consumer outside the network is NotFound before any candidate
        // is asked for.
        let other = NodeActor {
            incarnation: 2,
            ..HOST
        };
        assert!(matches!(
            read(&tx, project(), (other, CONSUMER), |_, _| unreachable!()),
            Err(Failure::Rejected(ErrorCode::NotFound))
        ));
    }
}
