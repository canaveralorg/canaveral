use super::{loss_inventory::placed_group, mesh_fencing::enrol_host, *};
use crate::{
    raft::{self, Backend, Payload},
    records::Rows,
    replication::maintenance::{apply, OfferRequest},
};
use canaveral_domain::{
    persistence::{Record, RecordKey, Transaction},
    Applied, Collection, ErrorCode, NodeState, Object, Resource, Subject, LEASE_DURATION_NS,
    MAX_MAINTENANCE_DURATION_NS,
};

async fn fixture() -> (
    Group,
    LeaderCommandAuthority,
    MaintenanceProposal,
    Vec<Uuid>,
) {
    let (group, authority, first, second, _) = placed_group().await;
    let leader = group.node(0);
    let other = enrol_host(leader, 83, 1, "maintenance-host-key").await;
    for (number, run) in [(60101, first), (60102, second)] {
        let receipt = leader
            .propose_leader_command(authority, run.renew(10, Uuid::from_u128(number)))
            .await
            .unwrap();
        assert_eq!(receipt.outcome, Applied::Empty.into());
    }
    let through = leader.health().await.unwrap().last_applied.unwrap();
    for index in 1..3 {
        group.applied(index, through).await;
    }
    (
        group,
        authority,
        MaintenanceProposal {
            hosts: vec![
                MaintenanceHostRequests {
                    host: first.admission.execution.node,
                    challenges: vec![Uuid::from_u128(61001), Uuid::from_u128(61002)],
                },
                MaintenanceHostRequests {
                    host: other,
                    challenges: vec![Uuid::from_u128(61003)],
                },
            ],
            duration_ns: 2 * LEASE_DURATION_NS,
        },
        vec![first.execution_generation(), second.execution_generation()],
    )
}

async fn grants(
    store: &SqliteStore,
    generations: &[Uuid],
) -> Vec<(LogPosition, canaveral_domain::LeaseRenewal, u64)> {
    let generations = generations.to_vec();
    store
        .database
        .run(move |handle| {
            generations
                .into_iter()
                .map(|id| Ok(renewal::protected_grant(&handle.connection, id)?.unwrap()))
                .collect()
        })
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn legacy_voter_blocks_offer_submission_before_append() {
    let (group, authority, proposal, _) = fixture().await;
    let leader = group.node(0);
    group.network.set_legacy_vm_peer(group.id(2), true);
    assert!(!leader.enable_vm_dispatch().await.unwrap());
    let before = leader.raft.metrics().borrow_watched().last_log_index;
    assert!(leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .is_err());
    assert_eq!(
        leader.raft.metrics().borrow_watched().last_log_index,
        before
    );
    assert_eq!(leader.applied_maintenance_offer().await.unwrap(), None);

    group.network.set_legacy_vm_peer(group.id(2), false);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let offer = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    group.applied(2, offer.position.index).await;
    assert_eq!(
        group.node(2).applied_maintenance_offer().await.unwrap(),
        Some(offer)
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn offer_apply_rejects_stale_membership_and_ineligible_hosts() {
    let (group, authority, mut proposal, _) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    proposal
        .hosts
        .sort_unstable_by_key(|requests| requests.host.node_id);
    let marker = leader.marker();
    leader
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().unwrap();
            let last = raft::last_applied(&tx)?.unwrap();
            let position = raft::LogId::new(*last.committed_leader_id(), last.index + 1);
            let apply_offer = |authority, proposal| {
                apply(
                    &tx,
                    Rows::new(&tx, None),
                    marker,
                    position,
                    OfferRequest {
                        authority,
                        proposal,
                    },
                )
            };
            let host_id = proposal.hosts[0].host.node_id;
            let mut rows = Rows::new(&tx, None);
            let host = rows.node(host_id)?.unwrap();
            let mut inactive = host.clone();
            inactive.cluster.state = NodeState::Joining;
            let mut control_only = host.clone();
            control_only.cluster.roles.control = true;
            control_only.cluster.roles.host.clear();
            let rejected = Applied::Rejected(ErrorCode::PreconditionRequired).into();
            assert_eq!(
                apply_offer(
                    LeaderCommandAuthority {
                        membership: Revision {
                            index: authority.membership.index - 1,
                            ..authority.membership
                        },
                        ..authority
                    },
                    proposal.clone()
                )?,
                rejected
            );
            let key = RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Nodes,
                id: host_id,
            }));
            for ineligible in [inactive, control_only] {
                rows.put(key.clone(), Record::Resource(Resource::Node(ineligible)))?;
                assert_eq!(apply_offer(authority, proposal.clone())?, rejected);
                assert!(control_state(&tx)?.maintenance_offer.is_none());
            }
            rows.put(key, Record::Resource(Resource::Node(host)))?;
            assert_eq!(apply_offer(authority, proposal)?, Applied::Empty.into());
            Ok(())
        })
        .await
        .unwrap();
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn uncommitted_offer_disappears_on_leader_stop_without_changing_grants() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let before = grants(group.node(1), &generations).await;
    let cutoff = group.node(1).renewal_cutoff().await.unwrap();
    let leader = group.node(0);
    let original_cutoff = leader.renewal_cutoff().await.unwrap();
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let index = leader
        .raft
        .metrics()
        .borrow_watched()
        .last_log_index
        .unwrap()
        + 1;
    for peer in 1..3 {
        group.applied(peer, index - 1).await;
        group.network.cut(group.id(0), group.id(peer), true);
    }
    let (result, ()) = tokio::join!(
        leader.commit_maintenance_offer(authority, proposal),
        async {
            leader
                .raft
                .wait(Some(TEST_TIMEOUT))
                .metrics(|m| m.last_log_index == Some(index), "uncommitted offer")
                .await
                .unwrap();
            assert_eq!(leader.applied_maintenance_offer().await.unwrap(), None);
            assert_eq!(grants(leader, &generations).await, before);
        }
    );
    assert!(result.is_err());
    group.stop(0).await;
    group.gates[1]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(0).await, 1);
    assert_eq!(
        group.node(1).applied_maintenance_offer().await.unwrap(),
        None
    );
    assert_eq!(group.node(1).renewal_cutoff().await.unwrap(), cutoff);
    assert_eq!(grants(group.node(1), &generations).await, before);
    group.gates[0]
        .postpone_campaign
        .store(true, Ordering::Release);
    for peer in 1..3 {
        group.network.cut(group.id(0), group.id(peer), false);
    }
    group.restart(0).await;
    group.applied(0, index).await;
    let reopened = group.node(0);
    let entries = Backend(reopened.database.clone())
        .try_get_log_entries(index..=index)
        .await
        .unwrap();
    let [entry] = entries.as_slice() else {
        panic!("missing replacement entry at {index}")
    };
    assert!(matches!(entry.payload, Payload::Blank));
    let replacement = LogPosition::from_log_id(&entry.log_id);
    assert_eq!(replacement.leader, group.id(1));
    assert!(replacement.term > authority.term);
    assert_eq!(reopened.applied_maintenance_offer().await.unwrap(), None);
    assert_eq!(reopened.renewal_cutoff().await.unwrap(), original_cutoff);
    assert_eq!(grants(reopened, &generations).await, before);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn committed_offer_survives_restart_and_snapshot_without_changing_grants() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let before = grants(leader, &generations).await;
    let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
    let mut invalid = proposal.clone();
    invalid.duration_ns = MAX_MAINTENANCE_DURATION_NS + 1;
    assert_eq!(
        leader
            .commit_maintenance_offer(authority, invalid)
            .await
            .unwrap(),
        None
    );
    let mut invalid = proposal.clone();
    invalid.hosts[0].challenges = vec![Uuid::nil()];
    assert_eq!(
        leader
            .commit_maintenance_offer(authority, invalid)
            .await
            .unwrap(),
        None
    );
    let prior = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    let mut proposal = proposal;
    proposal.duration_ns = MAX_MAINTENANCE_DURATION_NS;
    let offer = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        leader.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );
    assert_eq!(offer.proposal.hosts.len(), 2);
    assert_eq!(grants(leader, &generations).await, before);
    assert_eq!(leader.renewal_cutoff().await.unwrap(), Some(cutoff));
    let mut stale_hosts = proposal.clone();
    stale_hosts.hosts[0].host.incarnation += 1;
    assert_eq!(
        leader
            .commit_maintenance_offer(authority, stale_hosts)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        leader.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );

    publish_and_purge(leader, offer.position.index).await;
    let image = snapshot::build(&leader.database).await.unwrap();
    group.applied(1, offer.position.index).await;
    group.stop(0).await;
    group.restart(0).await;
    let reopened = group.node(0);
    assert_eq!(
        reopened.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );
    assert_eq!(grants(reopened, &generations).await, before);
    assert_eq!(reopened.renewal_cutoff().await.unwrap(), Some(cutoff));

    // Install on an isolated receiver so that only the image can supply
    // the offer. Its state starts with no copy of the Raft offer.
    let marker = StoreMarker {
        node_id: Uuid::from_u128(83_000),
        ..group.marker(2)
    };
    let peer = PeerIdentity::from_marker(marker, 1);
    let mut options = ReplicationOptions::new(group.network.attach(peer).unwrap());
    options.seed_peers.push(group.peer(0));
    options.gate = Arc::new(TestGate::default());
    let directory = tempfile::tempdir().unwrap();
    let receiver =
        SqliteStore::create_replicated_learner(directory.path().join("state.db"), marker, options)
            .await
            .unwrap();
    assert_eq!(receiver.applied_maintenance_offer().await.unwrap(), None);
    snapshot::install(&receiver.database, image.meta, image.snapshot)
        .await
        .unwrap();
    assert_eq!(
        receiver.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );
    assert_eq!(
        receiver
            .database
            .run(|handle| {
                Ok(crate::replication::control_state(&handle.connection)?.prior_maintenance_offers)
            })
            .await
            .unwrap(),
        vec![prior]
    );
    assert_eq!(grants(&receiver, &generations).await, before);
    receiver.shutdown().await.unwrap();

    assert_eq!(group.leader(1).await, 0);
    let reelect = reopened.leader_command_authority().await.unwrap();
    assert!(reelect.term > authority.term);
    assert!(reopened
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .is_err());
    let replacement = reopened
        .commit_maintenance_offer(reelect, proposal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replacement.proposal, offer.proposal);
    assert!(replacement.position.index > offer.position.index);
    assert_eq!(grants(reopened, &generations).await, before);
    group.close().await;
}
