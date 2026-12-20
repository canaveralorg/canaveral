use super::*;
use canaveral_domain::{
    testing::ProtectedSequence, Actor, Applied, LeasePosition, Query, QueryKind, View,
    LEASE_DURATION_NS,
};
mod host;
mod promises;
mod replacement;
mod replay;

pub(super) fn timing(stop_host_ns: u64) -> LossTiming {
    LossTiming {
        slow_host_ppm: 1_000_000,
        fast_controller_ppm: 1_000_000,
        stop_host_ns,
        lost_host_ns: 0,
        initiation_real_ns: 0,
        controller_error_ns: 0,
        minimum_wait_ns: 0,
    }
}

#[test]
fn loss_wait_rounds_once_and_rejects_unqualified_limits() {
    let limits = LossTiming {
        slow_host_ppm: 800_000,
        fast_controller_ppm: 1_200_000,
        lost_host_ns: 2,
        initiation_real_ns: 1,
        controller_error_ns: 7,
        minimum_wait_ns: 0,
        ..timing(1)
    };
    // 1.5 * (90_000_000_000 + 3) + 1.2 + 7
    assert_eq!(limits.wait_ns(), Some(135_000_000_013));
    for invalid in [
        timing(0),
        timing(u64::MAX),
        LossTiming {
            slow_host_ppm: 0,
            ..limits
        },
        LossTiming {
            slow_host_ppm: 1_000_001,
            ..limits
        },
        LossTiming {
            fast_controller_ppm: 999_999,
            ..limits
        },
        LossTiming {
            controller_error_ns: u64::MAX,
            ..limits
        },
    ] {
        assert_eq!(invalid.wait_ns(), None);
    }
}

pub(super) async fn refused(store: &SqliteStore, authority: LeaderCommandAuthority) {
    let before = store.health().await.unwrap().last_applied;
    assert!(store
        .propose_leader_command(authority, leader_test_command())
        .await
        .is_err());
    assert_eq!(store.health().await.unwrap().last_applied, before);
    assert_eq!(store.oldest_historical_loss_pin().await.unwrap(), None);
    assert_eq!(
        store
            .lookup_loss_outcome(leader_test_command())
            .await
            .unwrap(),
        None
    );
}

pub(super) async fn placed_group() -> (
    Group,
    LeaderCommandAuthority,
    ProtectedSequence,
    ProtectedSequence,
    canaveral_domain::PermanentWork,
) {
    let (group, authority) = make_loss_group(review_seed(327), tempfile::tempdir().unwrap()).await;
    let leader = group.node(0);
    let [first, second, ordinary] = host::placed(leader).await;
    assert_eq!(first.node, second.node);
    assert_eq!(first.node, ordinary.node);
    for replica in &group.gates {
        *replica.loss_subject.lock().unwrap() = Some(LossSubject {
            node_id: first.node.node_id,
            incarnation: first.node.incarnation,
        });
        replica.record_loss_evidence.store(true, Ordering::Release);
    }
    let position = LeasePosition {
        term: authority.membership.term,
        index: authority.membership.index,
        leader: authority.membership.leader,
    };
    let sequence = |vm, id| {
        ProtectedSequence::new(
            leader.identity().installation_id,
            vm,
            Uuid::from_u128(id),
            position,
        )
    };
    let short = sequence(&first, 60001);
    let long = sequence(&second, 60002);
    for run in [short, long] {
        let admit = run.admit(
            10,
            Uuid::from_u128(run.execution_generation().as_u128() + 10),
        );
        assert_eq!(leader.propose(admit).await.unwrap(), Applied::Empty.into());
    }
    (group, authority, short, long, ordinary.work())
}

async fn execution(store: &SqliteStore, work: canaveral_domain::PermanentWork) -> View {
    store
        .read(Query {
            actor: Actor::Node(work.node()),
            at: 10,
            kind: QueryKind::PermanentExecution {
                object: work.object,
                replica: work.replica,
            },
        })
        .await
        .unwrap()
        .unwrap()
        .value
}

#[tokio::test(start_paused = true)]
async fn loss_checks_every_protected_admission_on_one_host() {
    let (group, authority, short, long, ordinary) = placed_group().await;
    let leader = group.node(0);
    let before = execution(leader, ordinary).await;
    assert!(
        matches!(&before, View::PermanentExecution(vm) if vm.runnable && vm.permit == Some(ordinary.permit))
    );
    let gate = &group.gates[0];
    let a = (short.admission, timing(2));
    // The earlier grant has the later deadline, even after the second grant.
    let b = (long.admission, timing(27));
    *gate.protected_bounds.lock().unwrap() = vec![a, b];
    refused(leader, authority).await;
    let other = ProtectedSequence::new(
        leader.identity().installation_id,
        &crate::tests::placed_vm(leader, 41).await,
        Uuid::from_u128(60005),
        short.admission.roster,
    );
    assert_ne!(
        other.admission.execution.node,
        short.admission.execution.node
    );
    assert_eq!(
        leader
            .propose(other.admit(10, Uuid::from_u128(60015)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    // This unrelated grant moves the replica-wide floor two ticks before
    // the target's deadline, without starting either target clock again.
    for (time, run) in [(20, long), (40, short), (40 + LEASE_DURATION_NS + 5, other)] {
        loss_clock(gate, 100, time);
        let renewal = run.renew(
            10,
            Uuid::from_u128(run.execution_generation().as_u128() + 20),
        );
        let grant = leader
            .propose_leader_command(authority, renewal)
            .await
            .unwrap();
        assert_eq!(grant.outcome, Applied::Empty.into());
        let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
        assert_eq!(cutoff.through, grant.applied);
        assert_eq!(cutoff.at.elapsed_nanos, time);
    }
    let last = leader.renewal_cutoff().await.unwrap();
    loss_clock(gate, 100, 40 + LEASE_DURATION_NS + 6);
    refused(leader, authority).await;
    loss_clock(gate, 100, 40 + LEASE_DURATION_NS + 7);
    let mut stale = long.admission;
    stale.execution.supervisor_origin += 1;
    for incomplete in [vec![a], vec![b], vec![a, a], vec![a, (stale, b.1)]] {
        *gate.protected_bounds.lock().unwrap() = incomplete;
        refused(leader, authority).await;
    }
    *gate.protected_bounds.lock().unwrap() = vec![b, a];
    // Both limits passed at intent. Remove one before confirmation.
    let lane = leader.replication.as_ref().unwrap();
    let pause = Pause::default();
    *lane.pause_leader_confirmation.lock().unwrap() = Some(pause.clone());
    let (denied, ()) = tokio::join!(
        leader.propose_leader_command(authority, leader_test_command()),
        async {
            tokio::time::timeout(TEST_TIMEOUT, pause.entered.notified())
                .await
                .unwrap();
            *gate.protected_bounds.lock().unwrap() = vec![a];
            pause.resume.notify_one();
        }
    );
    assert!(denied.is_err());
    assert_eq!(leader.oldest_historical_loss_pin().await.unwrap(), None);
    assert_eq!(
        leader
            .lookup_loss_outcome(leader_test_command())
            .await
            .unwrap(),
        None
    );
    *gate.protected_bounds.lock().unwrap() = vec![a, b];
    let receipt = leader
        .propose_leader_command(authority, leader_test_command())
        .await
        .unwrap();
    assert!(matches!(receipt.outcome, Outcome::V1(Applied::Session(_))));
    assert_eq!(
        leader
            .lookup_loss_outcome(leader_test_command())
            .await
            .unwrap(),
        Some(receipt.outcome)
    );
    assert_eq!(leader.renewal_cutoff().await.unwrap(), last);
    assert_eq!(execution(leader, ordinary).await, before);
    for i in 0..3 {
        group.applied(i, receipt.applied.index).await;
        for run in [short, long] {
            let item = group
                .node(i)
                .read(Query {
                    actor: Actor::Internal,
                    at: 10,
                    kind: QueryKind::LeaseAdmission {
                        execution_generation: run.execution_generation(),
                    },
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.value, View::LeaseAdmission(Some(run.admission)));
        }
        assert_eq!(
            group.node(i).oldest_historical_loss_pin().await.unwrap(),
            None
        );
    }
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn loss_after_writer_restart_requires_a_full_wait_for_the_same_admissions() {
    for missing_sample in [false, true] {
        restart_wait(missing_sample).await;
    }
}

async fn restart_wait(missing_sample: bool) {
    let (mut group, first, short, long, _) = placed_group().await;
    *group.gates[0].protected_bounds.lock().unwrap() =
        vec![(short.admission, timing(2)), (long.admission, timing(7))];
    refused(group.node(0), first).await;
    let granted = 30 + LEASE_DURATION_NS + 7;
    loss_clock(&group.gates[0], 100, granted);
    let mut grant = group
        .node(0)
        .propose_leader_command(first, long.renew(10, Uuid::from_u128(60022)))
        .await
        .unwrap();
    assert_eq!(grant.outcome, Applied::Empty.into());
    if missing_sample {
        // A subsequent grant may apply without a usable local sample.
        // Its missing cutoff must not erase the preceding high-water mark.
        *group.gates[0].renewal_instant.lock().unwrap() = None;
        grant = group
            .node(0)
            .propose_leader_command(first, short.renew(10, Uuid::from_u128(60021)))
            .await
            .unwrap();
        assert_eq!(grant.outcome, Applied::Empty.into());
        assert_eq!(group.node(0).renewal_cutoff().await.unwrap(), None);
    }
    for follower in [1, 2] {
        group.applied(follower, grant.applied.index).await;
    }

    // The writer loses the temporary samples. Even on this same clock
    // origin, time before recovery cannot pay for the new installation.
    group.stop(0).await;
    loss_clock(&group.gates[0], 100, 30);
    group.restart(0).await;
    assert_eq!(group.leader(1).await, 0);
    let leader = group.node(0);
    let second = leader.leader_command_authority().await.unwrap();
    assert!(second.term > first.term);
    assert_eq!(leader.renewal_cutoff().await.unwrap(), None);
    refused(leader, second).await;
    // The apparent elapsed time since restart is a whole wait, but
    // catching up to the durable floor cannot count as elapsed time.
    let installed = granted;
    loss_clock(&group.gates[0], 100, installed);
    let floor = leader.renewal_cutoff().await.unwrap().unwrap();
    assert_eq!(floor.at.elapsed_nanos, granted);
    assert_eq!(floor.through, grant.applied);
    refused(leader, second).await;
    loss_clock(&group.gates[0], 100, installed + LEASE_DURATION_NS + 6);
    refused(leader, second).await;
    loss_clock(&group.gates[0], 100, installed + LEASE_DURATION_NS + 7);
    let receipt = leader
        .propose_leader_command(second, leader_test_command())
        .await
        .unwrap();
    assert!(matches!(receipt.outcome, Outcome::V1(Applied::Session(_))));
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn loss_flush_rechecks_the_bounds_after_confirmation_preflight() {
    let (group, authority, short, long, _) = placed_group().await;
    let leader = group.node(0);
    let gate = &group.gates[0];
    *gate.protected_bounds.lock().unwrap() =
        vec![(short.admission, timing(2)), (long.admission, timing(7))];
    refused(leader, authority).await;
    let original = leader.health().await.unwrap().last_applied.unwrap();
    loss_clock(gate, 100, 10 + LEASE_DURATION_NS + 7);
    gate.withdraw_bound_after_preflight
        .store(true, Ordering::Release);
    assert!(leader
        .propose_leader_command(authority, leader_test_command())
        .await
        .is_err());
    // The intent applied, but OpenRaft must stop on the failed durable write.
    leader
        .raft
        .wait(Some(TEST_TIMEOUT))
        .metrics(
            |metrics| metrics.running_state.is_err() || metrics.state == ServerState::Shutdown,
            "timing withdrawn after confirmation preflight",
        )
        .await
        .unwrap();
    assert!(!gate.withdraw_bound_after_preflight.load(Ordering::Acquire));
    assert!(leader.gate_faulted());
    assert_eq!(
        leader.health().await.unwrap().last_applied,
        Some(original + 1)
    );
    assert_eq!(leader.oldest_historical_loss_pin().await.unwrap(), None);
    // The failed writer cannot serve a ReadIndex. Inspect the durable rows.
    let gate = gate.clone();
    assert_eq!(
        leader
            .database
            .snapshot(move |rows| gate.lookup_loss_outcome(&leader_test_command(), rows))
            .await
            .unwrap(),
        None
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn snapshot_refuses_a_protected_grant_without_its_inventory() {
    let (group, authority, _, long, _) = placed_group().await;
    let leader = group.node(0);
    let request = long.renew(10, Uuid::from_u128(60022));
    let grant = leader
        .propose_leader_command(authority, request.clone())
        .await
        .unwrap();
    assert_eq!(grant.outcome, Applied::Empty.into());
    let directory = tempfile::tempdir().unwrap();
    let marker = StoreMarker {
        node_id: Uuid::from_u128(60040),
        ..leader.marker()
    };
    let peer = PeerIdentity::from_marker(marker, 1);
    let mut options = ReplicationOptions::new(group.network.attach(peer).unwrap());
    options.seed_peers.push(group.peer(0));
    options.gate = Arc::new(TestGate::default());
    let receiver =
        SqliteStore::create_replicated_learner(directory.path().join("store.db"), marker, options)
            .await
            .unwrap();
    let image = snapshot::build(&leader.database).await.unwrap();
    snapshot::install(&receiver.database, image.meta, image.snapshot)
        .await
        .unwrap();

    // Build a correctly framed image with both sides of the index absent.
    // The active grant in the snapshot header is independent evidence.
    leader
        .database
        .run(|handle| {
            let changed = handle
                .connection
                .execute(
                    "DELETE FROM records WHERE json_extract(CAST(key AS TEXT), '$.kind')
                     IN ('lease_admission', 'lease_permit')",
                    [],
                )
                .map_err(crate::database::sql_error)?;
            assert_eq!(changed, 4);
            Ok(())
        })
        .await
        .unwrap();
    let image = snapshot::build(&leader.database).await.unwrap();
    assert!(
        snapshot::install(&receiver.database, image.meta, image.snapshot)
            .await
            .is_err()
    );
    assert_eq!(
        receiver
            .lookup_renewal_confirmation(authority.term, &request)
            .await
            .unwrap()
            .applied,
        grant.applied
    );
    receiver
        .database
        .snapshot(move |rows| {
            canaveral_domain::persistence::check_inventory_grant(rows, &long.renewal, 1)
        })
        .await
        .unwrap();
    receiver.shutdown().await.unwrap();
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn loss_keeps_the_retired_grant_tail_and_the_unrenewed_admission() {
    let (group, authority, short, long, _) = placed_group().await;
    let leader = group.node(0);
    let gate = &group.gates[0];
    let a = (short.admission, timing(2));
    let b = (long.admission, timing(7));
    *gate.protected_bounds.lock().unwrap() = vec![a, b];
    refused(leader, authority).await;
    loss_clock(gate, 100, 30);
    let renew = long.renew(10, Uuid::from_u128(60022));
    let grant = leader
        .propose_leader_command(authority, renew.clone())
        .await
        .unwrap();
    assert_eq!(grant.outcome, Applied::Empty.into());
    assert_eq!(
        leader
            .propose(long.retire(10, Uuid::from_u128(60032)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    assert!(matches!(
        leader
            .lookup_renewal_confirmation(authority.term, &renew)
            .await,
        Err(RenewalError::ConfirmationUnavailable)
    ));
    assert_eq!(
        leader.renewal_cutoff().await.unwrap().unwrap().through,
        grant.applied
    );
    loss_clock(gate, 100, 30 + LEASE_DURATION_NS + 6);
    refused(leader, authority).await;
    loss_clock(gate, 100, 30 + LEASE_DURATION_NS + 7);
    for incomplete in [vec![a], vec![b]] {
        *gate.protected_bounds.lock().unwrap() = incomplete;
        refused(leader, authority).await;
    }
    *gate.protected_bounds.lock().unwrap() = vec![a, b];
    let receipt = leader
        .propose_leader_command(authority, leader_test_command())
        .await
        .unwrap();
    assert!(matches!(receipt.outcome, Outcome::V1(Applied::Session(_))));
    group.close().await;
}
