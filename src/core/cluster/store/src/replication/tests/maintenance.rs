use super::{loss_inventory::placed_group, mesh_fencing::enrol_host, *};
use canaveral_domain::{Applied, NodeActor, LEASE_DURATION_NS};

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
            hosts: vec![first.admission.execution.node, other],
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
async fn uncommitted_offer_disappears_on_leader_stop_without_changing_grants() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let before = grants(group.node(1), &generations).await;
    let cutoff = group.node(1).renewal_cutoff().await.unwrap();
    let leader = group.node(0);
    let index = leader
        .raft
        .metrics()
        .borrow_watched()
        .last_log_index
        .unwrap()
        + 1;
    for peer in 1..3 {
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
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn committed_offer_survives_restart_and_snapshot_without_changing_grants() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let leader = group.node(0);
    let before = grants(leader, &generations).await;
    let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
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
    stale_hosts.hosts[0] = NodeActor {
        incarnation: stale_hosts.hosts[0].incarnation + 1,
        ..stale_hosts.hosts[0]
    };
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
