use super::{control_ca, fresh_leaf_pin, test_node_key, EligibleControlFixture, Group};
use crate::{
    replication::{
        control::eligible_admission, MembershipChange, MembershipIntent, MeshDrainBounds, Peer,
        PeerIdentity, RenewalInstant, MESH_LEASE_DURATION,
    },
    tests::{command, initialise, operator},
    SqliteStore,
};
use canaveral_domain::{
    persistence::{Record, RecordKey, Transaction},
    Actor, Applied, Command, ControlCaIssuer, ErrorCode, HostRole, MeshFences, MeshReadBack,
    MeshRevocation, Mutation, NodeActor, NodeRoles, Resource, Store,
};
use uuid::Uuid;

pub(super) async fn enrol_host(
    store: &SqliteStore,
    id: u64,
    incarnation: u64,
    key: &str,
) -> NodeActor {
    let node = NodeActor {
        node_id: Uuid::from_u128(u128::from(id)),
        incarnation,
    };
    let operation = (id * 10 + incarnation) * 10;
    let token_id = Uuid::from_u128(u128::from(operation));
    let verifier =
        serde_json::from_value(serde_json::to_value([token_id.into_bytes(); 2].concat()).unwrap())
            .unwrap();
    let controller = NodeActor {
        node_id: store.identity().node_id,
        incarnation: 1,
    };
    let authority = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .nodes
        .into_iter()
        .find(|node| node.id == controller.node_id)
        .unwrap()
        .cluster
        .control_ca
        .unwrap_or_else(|| control_ca(0));
    let outcome = store
        .propose(command(
            Actor::Node(controller),
            operation + 3,
            None,
            Mutation::PublishControlCa {
                node: controller,
                ca: authority.clone(),
                enrolment_public_key: None,
            },
        ))
        .await
        .unwrap();
    assert!(
        !matches!(outcome, canaveral_domain::Outcome::V1(Applied::Rejected(_))),
        "{outcome:?}"
    );
    assert!(matches!(
        store
            .propose(command(
                operator(),
                operation,
                None,
                Mutation::CreateJoinToken {
                    id: token_id,
                    verifier,
                    ttl_seconds: Some(60),
                    name: None,
                    roles: Some(NodeRoles {
                        control: false,
                        host: [HostRole::Vm].into()
                    }),
                }
            ))
            .await
            .unwrap(),
        canaveral_domain::Outcome::V1(Applied::Resource(Resource::JoinToken(_)))
    ));
    let Command::V2(initial) = initialise(store.identity());
    let Mutation::Initialise { inventory, .. } = initial.mutation else {
        unreachable!();
    };
    assert!(matches!(
        store
            .propose(command(
                Actor::Join(verifier),
                operation + 1,
                None,
                Mutation::EnrolNode {
                    node_id: node.node_id,
                    previous_incarnation: incarnation
                        .checked_sub(1)
                        .filter(|previous| *previous != 0),
                    name: format!("Host {id}"),
                    inventory,
                    mesh_public_key: key.into(),
                    enrolment_public_key: None,
                    endpoints: Vec::new(),
                }
            ))
            .await
            .unwrap(),
        canaveral_domain::Outcome::V1(Applied::Resource(Resource::Node(_)))
    ));
    assert!(matches!(
        store
            .propose(command(
                Actor::Node(controller),
                operation + 2,
                None,
                Mutation::ActivateNode {
                    node,
                    certificate_fingerprint: format!("leaf-{operation}"),
                    certificate_issuer: ControlCaIssuer {
                        node_id: controller.node_id,
                        ca_fingerprint: authority.fingerprint().to_owned(),
                    },
                    control_ca: None,
                },
            ))
            .await
            .unwrap(),
        canaveral_domain::Outcome::V1(Applied::Resource(Resource::Node(_)))
    ));
    node
}

fn sample(elapsed_nanos: u64) -> Option<RenewalInstant> {
    Some(RenewalInstant {
        origin: Uuid::from_u128(1),
        elapsed_nanos,
    })
}

async fn remove_host(store: &SqliteStore, target: NodeActor) {
    assert_eq!(
        store
            .propose(command(
                operator(),
                40_000 + target.node_id.as_u128() as u64,
                Some(2),
                Mutation::RemoveNode {
                    node: target,
                    force: false
                },
            ))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
}

#[tokio::test(start_paused = true)]
async fn revoked_host_cannot_admit_as_learner() {
    let group = Group::start(404, 1).await;
    let store = group.node(0);
    let target = enrol_host(store, 75, 1, "learner-retired-key").await;
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        Applied::Empty.into()
    );
    let marker = store.marker();
    let revision = store.view().await.unwrap().committed.revision.unwrap();
    let ca = control_ca(1);
    let intent = MembershipIntent {
        operation_id: Uuid::from_u128(4_040),
        expected_revision: revision,
        change: MembershipChange::AddLearner {
            peer: Peer {
                identity: PeerIdentity::from_marker(
                    crate::StoreMarker {
                        node_id: target.node_id,
                        ..marker
                    },
                    target.incarnation,
                ),
                addresses: Vec::new(),
            },
            ca: ca.clone(),
            leaf_spki: Some(fresh_leaf_pin()),
            endpoints: Vec::new(),
        },
    };
    let allowed = store
        .database
        .run(move |handle| {
            let tx = handle
                .connection
                .transaction()
                .map_err(crate::database::sql_error)?;
            let mut rows = crate::records::Rows::new(&tx, None);
            let mut node = rows.node(target.node_id)?.unwrap();
            // Make the revoked host otherwise eligible under the normal learner policy.
            node.cluster.roles.control = true;
            node.cluster.control_ca = Some(ca);
            rows.put(
                test_node_key(node.id),
                Record::Resource(Resource::Node(node)),
            )?;
            eligible_admission(&tx, marker, &intent, Some(&EligibleControlFixture))
        })
        .await
        .unwrap();
    assert!(!allowed, "the revoked host passed learner admission");
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn read_back_of_old_incarnation_leaves_successor_pending() {
    let group = Group::start(405, 1).await;
    let store = group.node(0);
    let target = enrol_host(store, 76, 1, "target-key").await;
    let old = enrol_host(store, 77, 1, "old-survivor-key").await;
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        Applied::Empty.into()
    );
    let revision = store
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .unwrap()
        .revision;
    assert_eq!(
        store.acknowledge_mesh(old, revision).await.unwrap(),
        Applied::Empty.into()
    );
    assert!(!store
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .unwrap()
        .pending
        .contains(&old));
    remove_host(store, old).await;
    let successor = enrol_host(store, 77, 2, "new-survivor-key").await;
    assert!(store
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .unwrap()
        .pending
        .contains(&successor));
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn voter_identity_write_cannot_reuse_a_revoked_key() {
    let group = Group::start(406, 1).await;
    let store = group.node(0);
    let retired_key = "retired-host-key";
    let target = enrol_host(store, 78, 1, retired_key).await;
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        Applied::Empty.into()
    );
    remove_host(store, target).await;
    let voter = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .nodes
        .into_iter()
        .find(|node| node.id == store.identity().node_id)
        .unwrap();
    let mut identity = voter.cluster.identity.clone();
    identity.mesh_public_key = retired_key.into();
    let outcome = store
        .propose(command(
            operator(),
            4_060,
            Some(voter.version),
            Mutation::RotateNodeIdentity {
                node: NodeActor {
                    node_id: voter.id,
                    incarnation: voter.cluster.incarnation,
                },
                identity,
            },
        ))
        .await
        .unwrap();
    assert_eq!(outcome, Applied::Rejected(ErrorCode::Forbidden).into());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn older_survivor_incarnation_requires_a_drain_after_all_current_read_backs() {
    let group = Group::start(407, 1).await;
    let store = group.node(0);
    let target = enrol_host(store, 79, 1, "target-key").await;
    let old = enrol_host(store, 80, 1, "old-survivor-key").await;
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        Applied::Empty.into()
    );
    remove_host(store, old).await;
    let successor = enrol_host(store, 80, 2, "new-survivor-key").await;
    let revision = store
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .unwrap()
        .revision;
    for survivor in [
        successor,
        NodeActor {
            node_id: store.identity().node_id,
            incarnation: 1,
        },
    ] {
        assert_eq!(
            store.acknowledge_mesh(survivor, revision).await.unwrap(),
            Applied::Empty.into()
        );
    }
    let exclusion = store
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .unwrap();
    assert!(exclusion.pending.is_empty());
    assert!(
        !exclusion.all_acknowledged(),
        "the earlier survivor incarnation may still forward"
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn mesh_fence_capacity_preserves_tombstones_and_existing_read_back() {
    let group = Group::start(408, 1).await;
    let store = group.node(0);
    let target = enrol_host(store, 81, 1, "target-key").await;
    let current = enrol_host(store, 82, 1, "current-key").await;
    let voter = NodeActor {
        node_id: store.identity().node_id,
        incarnation: 1,
    };
    let revocations = (1..=MeshFences::MAX_REVOCATIONS as u64)
        .map(|index| {
            (
                index.into(),
                MeshRevocation {
                    target: NodeActor {
                        node_id: Uuid::from_u128(10_000 + u128::from(index)),
                        incarnation: 1,
                    },
                    public_key: format!("retired-key-{index}"),
                    cleaned: None,
                    recovery_incarnation: None,
                },
            )
        })
        .collect();
    let read_back = (1..MeshFences::MAX_READ_BACK as u128)
        .map(|index| {
            (
                Uuid::from_u128(20_000 + index),
                MeshReadBack {
                    incarnation: 1,
                    through: 1,
                },
            )
        })
        .chain([(
            current.node_id,
            MeshReadBack {
                incarnation: 1,
                through: 1,
            },
        )])
        .collect();
    let full = MeshFences {
        revocations,
        read_back,
    };
    let seeded = full.clone();
    store
        .database
        .run(move |handle| {
            crate::records::Rows::new(&handle.connection, None)
                .put(RecordKey::MeshFences, Record::MeshFences(seeded))
        })
        .await
        .unwrap();
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        Applied::Rejected(ErrorCode::MeshFenceCapacity).into()
    );
    assert_eq!(
        store.acknowledge_mesh(voter, 2).await.unwrap(),
        Applied::Rejected(ErrorCode::MeshFenceCapacity).into()
    );
    assert_eq!(
        store.acknowledge_mesh(current, 2).await.unwrap(),
        Applied::Empty.into()
    );
    let fences = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .mesh_fences;
    assert_eq!(fences.revocations, full.revocations);
    assert_eq!(fences.read_back.len(), MeshFences::MAX_READ_BACK);
    assert!(fences.acknowledged(current, 2));
    assert!(!fences.acknowledged(voter, 2));
    assert!(!fences.allows(full.revocations[&1.into()].target, "retired-key-1"));
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn mesh_fence_survives_election_and_waits_for_ack_or_deadline() {
    let mut group = Group::start(402, 3).await;
    let leader = group.node(0);
    let voter = NodeActor {
        node_id: group.id(0),
        incarnation: 1,
    };
    let target = enrol_host(leader, 72, 1, "target-key").await;
    let survivor = enrol_host(leader, 73, 1, "survivor-key").await;
    assert_eq!(
        leader.revoke_mesh(voter).await.unwrap(),
        Applied::Rejected(ErrorCode::Forbidden).into()
    );
    assert!(leader
        .mesh_exclusion(voter, || sample(1))
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        leader.revoke_mesh(target).await.unwrap(),
        Applied::Empty.into()
    );
    let before = leader
        .mesh_exclusion(target, || sample(1))
        .await
        .unwrap()
        .unwrap();
    assert!(!before.all_acknowledged());
    let revision = before.revision;

    // The survivor's controller forwards authenticated read-back to the leader.
    assert_eq!(
        group
            .node(1)
            .acknowledge_mesh(survivor, revision)
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let after_ack = leader
        .mesh_exclusion(target, || sample(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_ack.pending, [voter]);

    group.stop(0).await;
    let successor = group.leader(0).await;
    let store = group.node(successor);
    let bound = MESH_LEASE_DURATION.as_nanos() as u64 + 2;
    let bounds = MeshDrainBounds {
        slow_survivor_ppm: 1_000_000,
        fast_observer_ppm: 1_000_000,
        survivor_clock_loss_ns: 1,
        observer_error_ns: 1,
    };
    let early = store
        .mesh_exclusion(target, || sample(bound))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(early.pending, [voter]);
    assert!(!early.confirmed_since(&before, bounds));
    let restarted = store
        .mesh_exclusion(target, || {
            Some(RenewalInstant {
                origin: Uuid::from_u128(2),
                elapsed_nanos: bound + 1,
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(!restarted.confirmed_since(&before, bounds));
    let expired = store
        .mesh_exclusion(target, || sample(bound + 1))
        .await
        .unwrap()
        .unwrap();
    assert!(expired.confirmed_since(&before, bounds));
    group.restart(0).await;
    group.converge(successor).await;
    assert_eq!(
        group
            .node(0)
            .acknowledge_mesh(voter, revision)
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    assert!(group
        .node(successor)
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .unwrap()
        .all_acknowledged());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn mesh_fence_requires_cleanup_of_a_new_incarnation_and_key() {
    let group = Group::start(403, 1).await;
    assert_ordinary_reenrolment(group.node(0)).await;
    group.close().await;
}

pub(crate) async fn assert_ordinary_reenrolment(store: &SqliteStore) {
    let target = enrol_host(store, 74, 1, "retired-key").await;
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        Applied::Empty.into()
    );
    assert_eq!(
        store
            .propose(command(
                operator(),
                4_032,
                Some(2),
                Mutation::RemoveNode {
                    node: target,
                    force: false,
                }
            ))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let successor = enrol_host(store, 74, 2, "fresh-key").await;
    let fences = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .mesh_fences;
    assert!(!fences.allows(target, "retired-key"));
    assert!(!fences.allows(successor, "fresh-key"));
    assert_eq!(
        store
            .confirm_mesh_cleanup(target, successor, "retired-key".into())
            .await
            .unwrap(),
        Applied::Rejected(ErrorCode::Forbidden).into()
    );
    assert_eq!(
        store
            .confirm_mesh_cleanup(target, successor, "fresh-key".into())
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let fences = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .mesh_fences;
    assert!(fences.allows(successor, "fresh-key"));
    assert!(!fences.allows(successor, "retired-key"));
    assert!(!fences.allows(target, "fresh-key"));
}

#[test]
fn mesh_drain_rejects_each_zero_allowance() {
    let bounds = MeshDrainBounds {
        slow_survivor_ppm: 1_000_000,
        fast_observer_ppm: 1_000_000,
        survivor_clock_loss_ns: 1,
        observer_error_ns: 1,
    };
    let grant = MESH_LEASE_DURATION.as_nanos() as u64;
    assert_eq!(bounds.wait_ns(grant), Some(grant + 2));
    assert_eq!(
        MeshDrainBounds {
            survivor_clock_loss_ns: 0,
            ..bounds
        }
        .wait_ns(grant),
        None
    );
    assert_eq!(
        MeshDrainBounds {
            observer_error_ns: 0,
            ..bounds
        }
        .wait_ns(grant),
        None
    );
}

#[tokio::test(start_paused = true)]
async fn mesh_revocation_refuses_a_raft_learner() {
    let group = Group::start(409, 1).await;
    let store = group.node(0);
    let learner = enrol_host(store, 83, 1, "learner-mesh-key").await;
    store
        .raft
        .add_learner(
            learner.node_id,
            crate::raft::Member::new(learner.node_id),
            false,
        )
        .await
        .unwrap();
    let membership = store.view().await.unwrap().committed;
    assert!(membership.peers.contains_key(&learner.node_id));
    assert!(membership
        .voter_sets
        .iter()
        .all(|voters| !voters.contains(&learner.node_id)));
    assert_eq!(
        store.revoke_mesh(learner).await.unwrap(),
        Applied::Rejected(ErrorCode::Forbidden).into()
    );
    assert!(store
        .mesh_exclusion(learner, || None)
        .await
        .unwrap()
        .is_none());
    group.close().await;
}
