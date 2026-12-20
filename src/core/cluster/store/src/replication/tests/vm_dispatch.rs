use super::*;
use crate::{
    raft::{Backend, LogId, Prepared},
    tests::{command, operator},
};
use canaveral_domain::{
    testing::compute::{vm_object, VmExecutionPlan},
    Applied, Command, ErrorCode, Mutation, NodeActor, ProjectScope,
};

pub(in crate::replication) fn clustered_create(leader: PeerIdentity) -> Command {
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(60_001),
        project_id: Uuid::from_u128(60_002),
    };
    let node = NodeActor {
        node_id: leader.node_id,
        incarnation: leader.incarnation,
    };
    let Command::V2(mut body) = (VmExecutionPlan {
        object: vm_object(project, Uuid::from_u128(60_003)),
        owner: operator(),
        controller: node,
        node,
        architecture: "aarch64".into(),
        at: 10,
    })
    .create();
    let Mutation::CreatePermanent {
        object,
        spec,
        manager,
    } = body.mutation
    else {
        unreachable!();
    };
    body.mutation = Mutation::CreateClusterVm {
        object,
        spec,
        manager,
    };
    Command::V2(body)
}

/// The operator drain for planned VM moves postdates rc.1: a legacy peer
/// must never receive it, so it waits for the same committed VM dispatch
/// support as the other new protected VM commands.
pub(in crate::replication) fn operator_drain(leader: PeerIdentity) -> Command {
    command(
        operator(),
        60_004,
        Some(1),
        Mutation::SetNodeDraining {
            node: NodeActor {
                node_id: leader.node_id,
                incarnation: leader.incarnation,
            },
            draining: true,
        },
    )
}

#[test]
fn the_operator_drain_is_a_gated_vm_dispatch_entry() {
    let peer = PeerIdentity {
        installation_id: Uuid::from_u128(1),
        node_id: Uuid::from_u128(2),
        incarnation: 1,
        epoch: 1,
    };
    let drain = operator_drain(peer);
    assert!(super::super::vm_dispatch::new_command(&drain));
    assert!(super::super::wire::Request::Propose(drain.clone()).requires_vm_dispatch());
    assert!(super::super::vm_dispatch::dispatch_command(
        &Prepared::local(drain)
    ));
}

#[tokio::test(start_paused = true)]
async fn all_voters_must_upgrade_before_a_new_entry_can_be_emitted() {
    let mut group = Group::start_config_in(
        review_seed(601),
        3,
        3,
        GateMode::Default,
        false,
        true,
        tempfile::tempdir().unwrap(),
    )
    .await;
    let store = group.node(0);
    group.network.set_legacy_vm_peer(group.id(2), true);
    assert!(!store.enable_vm_dispatch().await.unwrap());
    assert!(!store.vm_dispatch_enabled().await.unwrap());

    let new = clustered_create(group.identities[0]);
    assert!(store.propose(new.clone()).await.is_err());
    assert!(store
        .propose(operator_drain(group.identities[0]))
        .await
        .is_err());
    let mut log = Backend(store.database.clone());
    assert!(!log
        .try_get_log_entries(..)
        .await
        .unwrap()
        .iter()
        .any(|entry| { super::super::vm_dispatch::new_payload(&entry.payload) }));

    group.network.set_legacy_vm_peer(group.id(2), false);
    assert!(store.enable_vm_dispatch().await.unwrap());
    assert!(store.enable_vm_dispatch().await.unwrap());
    // The test intentionally omits the project. This command now reaches
    // domain apply rather than being refused before appending.
    assert!(matches!(
        store.propose(new).await.unwrap(),
        Outcome::V1(Applied::Rejected(_))
    ));
    assert_eq!(
        log.try_get_log_entries(..)
            .await
            .unwrap()
            .iter()
            .filter(|entry| {
                matches!(
                    entry.payload,
                    crate::raft::Payload::Normal(Prepared::VmDispatchSupport(_))
                )
            })
            .count(),
        1
    );
    group.converge(0).await;
    let restored_dir = tempfile::tempdir().unwrap();
    let restored = crate::database::Database::open(
        restored_dir.path().join("activated-snapshot.db"),
        crate::OpenMode::EmptyMember(group.node(2).marker()),
        true,
    )
    .unwrap();
    let image = snapshot::build(&store.database).await.unwrap();
    snapshot::install(&restored, image.meta, image.snapshot)
        .await
        .unwrap();
    assert!(restored
        .snapshot(|rows| Ok(rows.control_state()?.vm_dispatch.is_some()))
        .await
        .unwrap());
    restored.close().await.unwrap();
    group.stop(0).await;
    let successor = group.leader(0).await;
    assert!(group.node(successor).vm_dispatch_enabled().await.unwrap());
    group.restart(0).await;
    group.converge(successor).await;
    assert!(group.node(0).vm_dispatch_enabled().await.unwrap());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn an_old_learner_cannot_enter_the_voter_set_after_activation() {
    let group = Group::start_config_in(
        review_seed(602),
        4,
        3,
        GateMode::Default,
        false,
        true,
        tempfile::tempdir().unwrap(),
    )
    .await;
    let store = group.node(0);
    group.network.set_legacy_vm_peer(group.id(3), true);
    assert!(store.enable_vm_dispatch().await.unwrap());
    let revision = group.revision(0).await;
    let target = group.ids(&[0, 1, 2, 3]);
    let lane = store.replication.as_ref().unwrap();
    let (membership, _) = lane.memberships(true).await.unwrap();
    let proposed = crate::raft::Voters::new(
        vec![target.clone()],
        membership
            .nodes()
            .map(|(id, member)| (*id, member.clone()))
            .collect::<BTreeMap<_, _>>(),
    )
    .unwrap();
    assert_eq!(
        lane.check_dispatch_voters(proposed).await,
        Err(MembershipError::PolicyRefused)
    );
    assert_eq!(
        store.transition(vec![target.clone()], revision).await,
        Err(MembershipError::PolicyRefused)
    );
    assert_eq!(group.revision(0).await, revision);

    group.network.set_legacy_vm_peer(group.id(3), false);
    let promoted = store.transition(vec![target], revision).await.unwrap();
    group.applied(3, promoted.index).await;
    group.converge(0).await;
    assert!(group.node(3).vm_dispatch_enabled().await.unwrap());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn certification_apply_checks_the_exact_authority_and_committed_voters() {
    use super::super::vm_dispatch::{apply, Certification};

    let group = Group::start_config_in(
        review_seed(603),
        3,
        3,
        GateMode::Default,
        false,
        true,
        tempfile::tempdir().unwrap(),
    )
    .await;
    let store = group.node(0);
    let authority = store.leader_command_authority().await.unwrap();
    let marker = store.marker();
    let peers = group.identities.clone();
    store
        .database
        .run(move |handle| {
            let tx = handle
                .connection
                .transaction()
                .map_err(crate::database::sql_error)?;
            let prior = crate::raft::last_applied(&tx)?.unwrap();
            let correct = LogId::new(*prior.committed_leader_id(), prior.index + 1);
            let other_leader = Vote::new_committed(authority.term, peers[1].node_id)
                .leader_id()
                .to_committed();
            let wrong_position = LogId::new(other_leader, correct.index);
            let wrong_term = LogId::new(
                Vote::new_committed(authority.term + 1, authority.leader.node_id)
                    .leader_id()
                    .to_committed(),
                correct.index,
            );
            let mut wrong_member = peers.clone();
            wrong_member[2].incarnation += 1;
            let mut old = authority;
            old.membership.index -= 1;
            for (position, authority, presented) in [
                (correct, authority, peers[0..2].to_vec()),
                (wrong_position, authority, peers.clone()),
                (wrong_term, authority, peers.clone()),
                (correct, old, peers.clone()),
                (correct, authority, wrong_member),
            ] {
                assert_eq!(
                    apply(
                        &tx,
                        marker,
                        position,
                        Certification {
                            authority,
                            peers: presented
                        }
                    )?,
                    Applied::Rejected(ErrorCode::PreconditionRequired).into()
                );
            }
            assert_eq!(
                apply(&tx, marker, correct, Certification { authority, peers })?,
                Applied::Empty.into()
            );
            tx.rollback().map_err(crate::database::sql_error)
        })
        .await
        .unwrap();
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn failover_off_keeps_the_activation_out_of_the_log() {
    let group = Group::start(review_seed(604), 1).await;
    let store = group.node(0);
    assert!(!store.enable_vm_dispatch().await.unwrap());
    assert!(!store.vm_dispatch_enabled().await.unwrap());
    assert!(store
        .propose(clustered_create(group.identities[0]))
        .await
        .is_err());
    let mut log = Backend(store.database.clone());
    assert!(!log
        .try_get_log_entries(..)
        .await
        .unwrap()
        .iter()
        .any(|entry| { super::super::vm_dispatch::new_payload(&entry.payload) }));
    group.close().await;
}
