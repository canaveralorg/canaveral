use super::{
    tests::{cut, interval, ORIGIN, SECOND},
    *,
};
use crate::node_enrolment::control::{
    renewal_replication_tests::{elected, LossVoters, TestVoter, CLUSTER},
    renewal_tests::{
        admit_with_permit, enrol_vm_hosts, ensure_vm_capacity, heartbeat_for, place_host_vm,
    },
};
use canaveral_domain::{ExecutionLossBounds, MeshDrainBounds, Query, QueryKind, Store, View};
use canaveral_store::replication::MemoryNetwork;
use std::sync::{atomic::Ordering, Arc};

mod enablement;

async fn turn_over(
    voters: &[TestVoter],
    stores: &mut [Arc<SqliteStore>],
    network: &MemoryNetwork,
    simulation: &LossVoters,
    previous: usize,
) -> usize {
    cut(network, voters, previous, true);
    let next = elected(voters, stores, Some(previous)).await;
    let placeholder = stores[next].clone();
    let closed = std::mem::replace(&mut stores[previous], placeholder);
    let marker = closed.marker();
    Arc::try_unwrap(closed)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    let mut options = voters[previous]
        .options(
            network,
            &voters[0],
            canaverald::control_features::OrdinaryRenewal::FixedEpoch,
        )
        .await;
    options.gate = Arc::new(simulation.gate(previous));
    stores[previous] = Arc::new(
        SqliteStore::open_replicated(voters[previous].path(), marker, options)
            .await
            .unwrap(),
    );
    cut(network, voters, previous, false);
    next
}

#[tokio::test]
async fn silence_to_replacement_survives_turnover_and_reopen() {
    let _cluster = CLUSTER.lock().await;
    let simulation = LossVoters::with_failover(true);
    let (voters, mut stores, network, checkpoint, operator) = simulation.start().await;
    let initial = elected(&voters, &stores, None).await;
    let store = &stores[initial];
    let authority = store.leader_command_authority().await.unwrap();
    for replica in &stores {
        replica
            .pin_renewal_roster(authority.membership)
            .await
            .unwrap();
    }
    let hosts = enrol_vm_hosts(
        store,
        operator,
        &voters[0].ca,
        voters[0].directory.path(),
        2,
    )
    .await;
    let source = hosts[0].1.subject.actor();
    let destination = hosts[1].1.subject.actor();
    let source_vm = place_host_vm(store, operator, hosts[0].1.subject, 0).await;
    ensure_vm_capacity(store, operator, hosts[1].1.subject).await;
    let mut heartbeat = heartbeat_for(hosts[0].1.subject, &checkpoint);
    let source_execution = Uuid::from_u128(30_000);
    heartbeat.execution.generation = source_execution;
    admit_with_permit(store, hosts[0].1.subject, heartbeat, source_vm.permit.id).await;
    let second_vm = place_host_vm(store, operator, hosts[0].1.subject, 1).await;
    let second_execution = Uuid::from_u128(30_001);
    heartbeat.execution.target.workload = second_vm.workload_id;
    heartbeat.execution.generation = second_execution;
    admit_with_permit(store, hosts[0].1.subject, heartbeat, second_vm.permit.id).await;
    let mut gate = ReplacementObservation::default();
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::LossNotConfirmed
    );
    let voter = NodeActor {
        node_id: store.identity().node_id,
        incarnation: 1,
    };
    assert_eq!(
        store
            .advance_stateless_replacement(voter, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::ControlMember
    );

    // Start the leader's wait while the host is still healthy. No wall
    // clock sample is needed here, the simulation below drives silence.
    assert!(store.failover().await);
    Detector::default()
        .turn_interval(store, &None::<BootClock>, None, true, true)
        .await;
    let source_liveness = || async {
        store
            .loss_detector_state()
            .await
            .unwrap()
            .0
            .iter()
            .find(|host| host.node == source)
            .unwrap()
            .liveness
    };
    let initial_liveness = source_liveness().await;
    assert_eq!(initial_liveness.silent_intervals, 0);
    assert!(!initial_liveness.suspect());

    // Completing a detector interval is best effort. Check the applied
    // observation before advancing simulated time or installing the profile.
    for count in 1_u8..=3 {
        let end = u64::from(count) * 5 * SECOND;
        let silence = interval(store, end - 5 * SECOND).await;
        assert_eq!(silence.authority, authority);
        silence.complete(store, (ORIGIN, Instant(end))).await;
        let observed = source_liveness().await;
        assert_eq!(observed.renewal_revision, initial_liveness.renewal_revision);
        assert_eq!(observed.silent_intervals, count, "silence interval {count}");
        assert_eq!(observed.suspect(), count == 3);
    }
    let profile = LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredLab,
        evidence: "Raft replacement simulation".into(),
        mesh_drain: Some(MeshDrainBounds {
            slow_survivor_ppm: 1_000_000,
            fast_observer_ppm: 1_000_000,
            survivor_clock_loss_ns: 1,
            observer_error_ns: 1,
        }),
        executions: [source_execution, second_execution]
            .into_iter()
            .map(|execution| {
                (
                    execution,
                    ExecutionLossBounds {
                        slow_host_ppm: 1_000_000,
                        fast_controller_ppm: 1_000_000,
                        stop_host_ns: SECOND,
                        lost_host_ns: 0,
                        initiation_real_ns: 0,
                        controller_error_ns: 0,
                    },
                )
            })
            .collect(),
    };
    observe(store, Some(&profile)).await.unwrap();
    let (authority, observations, committed, lab) = observe(store, None).await.unwrap();
    let source_observation = observations
        .iter()
        .find(|host| host.node == source)
        .unwrap();
    assert!(source_observation.liveness.suspect());
    // First loss attempt, one nanosecond before the safety floor. The
    // next attempt must succeed at the floor, without a new 105 s wait.
    simulation.now[initial].store(105 * SECOND, Ordering::Release);
    assert_eq!(
        attempt_loss(
            store,
            authority,
            source_observation,
            committed.as_ref(),
            lab,
            false
        )
        .await,
        LossAttempt::RaftAdmissionRefused
    );
    simulation.now[initial].store(105 * SECOND + 1, Ordering::Release);
    assert_eq!(
        attempt_loss(
            store,
            authority,
            source_observation,
            committed.as_ref(),
            lab,
            false
        )
        .await,
        LossAttempt::Recorded
    );
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::LossNotConfirmed
    );

    // The same writer must wait afresh when asked to confirm an inert record.
    simulation.now[initial].store(200 * SECOND, Ordering::Release);
    assert_eq!(
        attempt_loss(
            store,
            authority,
            source_observation,
            committed.as_ref(),
            lab,
            true
        )
        .await,
        LossAttempt::RaftAdmissionRefused
    );
    simulation.now[initial].store(305 * SECOND - 1, Ordering::Release);
    assert_eq!(
        attempt_loss(
            store,
            authority,
            source_observation,
            committed.as_ref(),
            lab,
            true
        )
        .await,
        LossAttempt::RaftAdmissionRefused
    );
    simulation.now[initial].store(305 * SECOND, Ordering::Release);
    assert_eq!(
        attempt_loss(
            store,
            authority,
            source_observation,
            committed.as_ref(),
            lab,
            true
        )
        .await,
        LossAttempt::Recorded
    );

    let unqualified = LossTimingProfile {
        version: 2,
        provenance: LossTimingProvenance::Unqualified,
        ..profile.clone()
    };
    observe(store, Some(&unqualified)).await.unwrap();
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::UnqualifiedProfile
    );
    let profile = LossTimingProfile {
        version: 3,
        ..profile
    };
    observe(store, Some(&profile)).await.unwrap();

    let fencing = turn_over(&voters, &mut stores, &network, &simulation, initial).await;
    enablement::assert_bootstrap_policy(&stores[fencing], &voters[fencing], false, true).await;
    assert_eq!(
        stores[fencing]
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::Revoked
    );
    assert_eq!(
        stores[fencing]
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::WaitingForMesh
    );
    assert!(stores[fencing]
        .stateless_replacement_receipt(source_execution)
        .await
        .unwrap()
        .is_none());

    let placing = turn_over(&voters, &mut stores, &network, &simulation, fencing).await;
    let store = &stores[placing];
    simulation.now[placing].store(400 * SECOND, Ordering::Release);
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::WaitingForMesh
    );
    simulation.now[placing].store(420 * SECOND + 1, Ordering::Release);
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::WaitingForMesh
    );
    simulation.now[placing].store(420 * SECOND + 2, Ordering::Release);
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut gate)
            .await
            .unwrap(),
        ReplacementStep::Placed
    );
    let receipt = store
        .stateless_replacement_receipt(source_execution)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.work.node(), destination);
    assert_ne!(receipt.execution_generation, source_execution);

    // The old admission is gone and the new permit authorizes the committed generation.
    let old = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: source_execution,
            },
        })
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(old.value, View::LeaseAdmission(None)));
    let mut replacement_heartbeat = heartbeat_for(hosts[1].1.subject, &checkpoint);
    replacement_heartbeat.execution.target.workload = source_vm.workload_id;
    replacement_heartbeat.execution.generation = receipt.execution_generation;
    admit_with_permit(
        store,
        hosts[1].1.subject,
        replacement_heartbeat,
        receipt.work.permit.id,
    )
    .await;

    // Committed read-back survives the next turnover and needs no clock drain.
    let nodes = store.read_control_snapshot().await.unwrap().unwrap().nodes;
    for node in nodes {
        let survivor = NodeActor {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
        };
        if survivor != source {
            assert_eq!(
                store
                    .acknowledge_mesh(survivor, receipt.revocation)
                    .await
                    .unwrap(),
                Applied::Empty.into()
            );
        }
    }
    let final_leader = turn_over(&voters, &mut stores, &network, &simulation, placing).await;
    let store = &stores[final_leader];
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut ReplacementObservation::default())
            .await
            .unwrap(),
        ReplacementStep::Placed
    );
    let second = store
        .stateless_replacement_receipt(second_execution)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.work.node(), destination);
    assert_ne!(second.execution_generation, receipt.execution_generation);
    assert_eq!(second.revocation, receipt.revocation);
    assert_eq!(
        store
            .advance_stateless_replacement(source, &mut ReplacementObservation::default())
            .await
            .unwrap(),
        ReplacementStep::Complete
    );
    assert_eq!(
        store
            .stateless_replacement_receipt(source_execution)
            .await
            .unwrap(),
        Some(receipt)
    );
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
