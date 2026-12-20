use super::*;
use canaveral_domain::MeshRevocation;
use mesh::tests::{plan_node, Machine};
use std::cell::Cell;

#[test]
fn committed_revocation_reaches_peers_and_a_reachable_stale_peer_expires() {
    let subject = |id| SubjectId {
        installation_id: Uuid::from_u128(1),
        node_id: Uuid::from_u128(id),
        incarnation: 1,
    };
    let old = subject(2);
    let survivor = subject(3);
    let isolated = subject(4);
    let endpoints = ["192.0.2.2:51820", "192.0.2.3:51820", "192.0.2.4:51820"];
    let ([old_addr, survivor_addr, isolated_addr], [old_key, survivor_key, isolated_key]) = (
        endpoints.map(|addr| addr.parse().unwrap()),
        [[2; 32], [3; 32], [4; 32]],
    );
    let mut cluster = Cluster {
        installation_id: old.installation_id,
        revision: 1,
        epoch: EPOCH,
        mesh_revision: 10,
        nodes: vec![
            plan_node(old, old_key, endpoints[0]),
            plan_node(survivor, survivor_key, endpoints[1]),
            plan_node(isolated, isolated_key, endpoints[2]),
        ],
        // The plan uses a committed Raft index for this replicated fixture.
        checkpoint: Some(Checkpoint {
            installation_id: old.installation_id,
            epoch: EPOCH,
            position: Position {
                term: 1,
                index: 1,
                leader: Uuid::from_u128(1),
            },
            predecessor: None,
            voter_sets: vec![[Uuid::from_u128(1)].into()],
            authorities: Default::default(),
            endpoints: Default::default(),
            api_endpoints: Default::default(),
            peers: Default::default(),
            leaf_pins: Default::default(),
            final_disposition: None,
            alternate_leaf_pins: Default::default(),
        }),
        mesh_fences: Default::default(),
    };
    let directory = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let start = Duration::from_secs(3);
    let cutoff = start + canaveral_store::replication::MESH_LEASE_DURATION;
    let clock = Cell::new(start);
    let mut target = Machine::fresh(directory.path(), old, &clock);
    let mut live_peer = Machine::fresh(a.path(), survivor, &clock);
    let mut stale_peer = Machine::fresh(b.path(), isolated, &clock);
    let pending = target.request(old_key, old_addr);
    target
        .receive(issue_mesh(&cluster, old, &pending).unwrap())
        .unwrap();

    let request = live_peer.request(survivor_key, survivor_addr);
    live_peer
        .receive(issue_mesh(&cluster, survivor, &request).unwrap())
        .unwrap();
    assert_eq!(
        live_peer.request(survivor_key, survivor_addr).applied,
        Some(10)
    );
    let request = stale_peer.request(isolated_key, isolated_addr);
    stale_peer
        .receive(issue_mesh(&cluster, isolated, &request).unwrap())
        .unwrap();
    assert!(stale_peer.packet(old.node_id, old_key, 1));

    clock.set(cutoff - Duration::from_nanos(1));
    // The node misses the revocation, with a plan reply already in flight.
    let request = stale_peer.request(isolated_key, isolated_addr);
    let delayed = issue_mesh(&cluster, isolated, &request).unwrap();
    cluster.mesh_revision = 11;
    cluster.mesh_fences.revocations.insert(
        11.into(),
        MeshRevocation {
            target: old.actor(),
            public_key: STANDARD.encode(old_key),
            cleaned: None,
            recovery_incarnation: None,
        },
    );
    let request = live_peer.request(survivor_key, survivor_addr);
    live_peer
        .receive(issue_mesh(&cluster, survivor, &request).unwrap())
        .unwrap();
    assert_eq!(
        live_peer.request(survivor_key, survivor_addr).applied,
        Some(11)
    );
    assert!(!live_peer.packet(old.node_id, old_key, 1));
    assert!(live_peer.packet(isolated.node_id, isolated_key, 1));
    assert!(stale_peer.packet(old.node_id, old_key, 1));
    assert!(matches!(
        issue_mesh(&cluster, old, &target.request(old_key, old_addr)),
        Err(Failure::Api(ErrorCode::InvalidCredentials))
    ));

    clock.set(cutoff);
    assert!(!stale_peer.packet(old.node_id, old_key, 1));
    assert!(!stale_peer.packet(survivor.node_id, survivor_key, 1));
    assert!(matches!(
        stale_peer.receive(delayed),
        Err(mesh::Refusal::RenewalAfterExpiry)
    ));
    let request = stale_peer.request(isolated_key, isolated_addr);
    stale_peer
        .receive(issue_mesh(&cluster, isolated, &request).unwrap())
        .unwrap();
    assert!(!stale_peer.packet(old.node_id, old_key, 1));
    assert!(stale_peer.packet(survivor.node_id, survivor_key, 1));

    let returning = SubjectId {
        incarnation: 2,
        ..old
    };
    let new_key = [5; 32];
    cluster.nodes[0] = plan_node(returning, new_key, endpoints[0]);
    cluster.mesh_revision = 12;
    let request = stale_peer.request(isolated_key, isolated_addr);
    stale_peer
        .receive(issue_mesh(&cluster, isolated, &request).unwrap())
        .unwrap();
    assert!(!stale_peer.packet(returning.node_id, new_key, 2));
    let unchanged = stale_peer.request(isolated_key, isolated_addr);
    assert_eq!(unchanged.floor, Some(11));
    assert_eq!(unchanged.applied, Some(12));
    assert!(matches!(
        mesh::replacement(&cluster.nodes[2], &unchanged),
        Ok(None)
    ));
    cluster
        .mesh_fences
        .revocations
        .get_mut(&11.into())
        .unwrap()
        .cleaned = Some(returning.actor());
    cluster.mesh_revision = 13;
    let request = stale_peer.request(isolated_key, isolated_addr);
    stale_peer
        .receive(issue_mesh(&cluster, isolated, &request).unwrap())
        .unwrap();
    assert!(stale_peer.packet(returning.node_id, new_key, 2));
    assert!(!stale_peer.packet(old.node_id, old_key, 1));
}
