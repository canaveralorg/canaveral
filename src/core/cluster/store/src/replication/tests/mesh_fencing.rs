use super::{control_ca, Group};
use crate::{
    replication::{MeshDrainBounds, RenewalInstant, MESH_LEASE_DURATION},
    tests::{command, initialise, operator},
    SqliteStore,
};
use canaveral_domain::{
    Actor, Applied, Command, ControlCaIssuer, ErrorCode, HostRole, Mutation, NodeActor, NodeRoles,
    Resource, Store,
};
use uuid::Uuid;

async fn enrol_host(store: &SqliteStore, id: u64, incarnation: u64, key: &str) -> NodeActor {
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
    let bound = MESH_LEASE_DURATION.as_nanos() as u64;
    let bounds = MeshDrainBounds {
        slow_survivor_ppm: 1_000_000,
        fast_observer_ppm: 1_000_000,
        survivor_clock_loss_ns: 0,
        observer_error_ns: 0,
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
    let store = group.node(0);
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
    group.close().await;
}
