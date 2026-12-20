use super::*;
use crate::node_enrolment::control::{
    renewal_replication_tests::{elected, LossVoters, CLUSTER},
    renewal_tests::enrol_renewal_hosts,
};
use canaveral_domain::{
    Bucket, ErrorCode, ExecutionLossBounds, HostRole, PlacementDecision, PlacementRequest, Query,
    QueryKind, Resources, Store, View, WorkloadKind,
};
use std::sync::{atomic::Ordering, Arc};
use std::time::Duration;

use super::tests::{cut, interval, ORIGIN, SECOND};

async fn suspect(store: &SqliteStore) -> ProtectedHostObservation {
    for tick in [0, 5, 10] {
        interval(store, tick * SECOND)
            .await
            .complete(store, (ORIGIN, Instant((tick + 5) * SECOND)))
            .await;
    }
    let (mut hosts, ..) = store.loss_detector_state().await.unwrap();
    let host = hosts.pop().unwrap();
    assert!(host.liveness.suspect());
    host
}

async fn wait_for<T>(mut sample: impl AsyncFnMut() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(8), async {
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        loop {
            poll.tick().await;
            if let Some(value) = sample().await {
                return value;
            }
        }
    })
    .await
    .expect("replicated condition did not settle")
}

#[tokio::test]
async fn timed_loss_refuses_missing_bounds_and_waits_out_pins_and_turnover() {
    let _cluster = CLUSTER.lock().await;
    let simulation = LossVoters::new();
    let (voters, stores, network, checkpoint, operator) = simulation.start().await;
    let old = elected(&voters, &stores, None).await;
    let writer = &stores[old];
    let authority = writer.leader_command_authority().await.unwrap();
    for store in &stores {
        store
            .pin_renewal_roster(authority.membership)
            .await
            .unwrap();
    }
    let hosts = enrol_renewal_hosts(
        writer,
        operator,
        &voters[0].ca,
        voters[0].directory.path(),
        &checkpoint,
        1,
    )
    .await;
    let heartbeat = hosts[0].2;
    let host = suspect(writer).await;
    let View::Placement(placement) = writer
        .read(Query {
            actor: operator,
            at: 0,
            kind: QueryKind::ExplainPlacement(PlacementRequest {
                architecture: String::from("aarch64"),
                role: HostRole::Vm,
                bucket: Bucket::Permanent,
                resources: Resources {
                    cpu_millicores: 1,
                    ..Resources::default()
                },
                organisation_id: None,
                workload_kind: WorkloadKind::General,
                preemptible: false,
                failover: false,
                required_node: Some(host.node.node_id),
                excluded_nodes: Default::default(),
            }),
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("no placement explanation");
    };
    assert!(placement.nodes.iter().any(|entry| {
        entry.node == host.node
            && entry.decision == PlacementDecision::blocked(ErrorCode::NodeNotActive)
    }));
    assert_eq!(
        attempt_loss(writer, authority, &host, None, true, false).await,
        LossAttempt::NoQualifiedTimingProfile
    );

    let mut profile = LossTimingProfile {
        mesh_drain: None,
        version: 1,
        provenance: LossTimingProvenance::MeasuredLab,
        evidence: "synthetic lab bounds for the Raft fixture".into(),
        executions: [(
            Uuid::from_u128(31_000),
            ExecutionLossBounds {
                slow_host_ppm: 1_000_000,
                fast_controller_ppm: 1_000_000,
                stop_host_ns: SECOND,
                lost_host_ns: 0,
                initiation_real_ns: 0,
                controller_error_ns: 0,
            },
        )]
        .into_iter()
        .collect(),
    };
    observe(writer, Some(&profile)).await.unwrap();
    let (mut rows, committed, lab) = writer.loss_detector_state().await.unwrap();
    assert_eq!(
        attempt_loss(
            writer,
            authority,
            &rows.pop().unwrap(),
            committed.as_ref(),
            lab,
            false,
        )
        .await,
        LossAttempt::MissingExecutionBounds
    );

    profile.version = 2;
    profile.executions = [(host.execution, profile.executions.pop_first().unwrap().1)]
        .into_iter()
        .collect();
    observe(writer, Some(&profile)).await.unwrap();
    let (mut rows, committed, lab) = writer.loss_detector_state().await.unwrap();
    let host = rows.pop().unwrap();
    assert!(lab);
    assert_eq!(committed.as_ref(), Some(&profile));
    assert_eq!(
        attempt_loss(writer, authority, &host, Some(&profile), false, false).await,
        LossAttempt::LabProfileOutsideLab
    );

    // This first qualified proposal installs the leader's own clock anchor.
    assert_eq!(
        attempt_loss(writer, authority, &host, Some(&profile), true, false).await,
        LossAttempt::RaftAdmissionRefused
    );
    assert_eq!(writer.oldest_historical_loss_pin().await.unwrap(), None);

    let View::LeaseAdmission(Some(admission)) = writer
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: host.execution,
            },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("no admitted host execution");
    };
    let roster = canaverald::control_renewal::roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let renewal =
        crate::node_enrolment::renewal::prepare(heartbeat, &roster, admission, authority).unwrap();
    simulation.now[old].store(40 * SECOND, Ordering::Release);
    assert_eq!(
        writer
            .propose_leader_command(authority, renewal)
            .await
            .unwrap()
            .outcome,
        Outcome::V1(Applied::Empty)
    );
    let host = suspect(writer).await;
    // The installation wait elapsed. This execution's later grant still drains.
    simulation.now[old].store(105 * SECOND + 1, Ordering::Release);
    assert_eq!(
        attempt_loss(writer, authority, &host, Some(&profile), true, false).await,
        LossAttempt::RaftAdmissionRefused
    );
    assert_eq!(writer.oldest_historical_loss_pin().await.unwrap(), None);
    assert!(writer
        .recorded_protected_host_loss(host.node)
        .await
        .unwrap()
        .is_none());

    // The qualified physical bound is 91 seconds (90-second lease + one-second
    // stop tail). At 100 seconds since the latest grant only the floor can refuse.
    simulation.now[old].store(140 * SECOND, Ordering::Release);
    assert_eq!(
        attempt_loss(writer, authority, &host, Some(&profile), lab, false).await,
        LossAttempt::RaftAdmissionRefused,
        "the 105-second policy floor still applies after the physical bound"
    );
    assert_eq!(writer.oldest_historical_loss_pin().await.unwrap(), None);
    assert!(writer
        .recorded_protected_host_loss(host.node)
        .await
        .unwrap()
        .is_none());

    simulation.now[old].store(145 * SECOND, Ordering::Release);
    for (index, deferred) in simulation.defer_confirmation.iter().enumerate() {
        deferred.store(index != old, Ordering::Release);
    }
    let proposal = loss_command(&host, profile.version, false);
    let mut conflicting = proposal.clone();
    let Command::V2(ref mut body) = conflicting;
    let Mutation::DeclareProtectedHostLost { ref mut node, .. } = body.mutation else {
        unreachable!();
    };
    node.node_id = Uuid::from_u128(350_001);
    assert_eq!(
        writer.lookup_loss_outcome(conflicting).await.unwrap(),
        Some(Outcome::V1(Applied::Rejected(ErrorCode::OperationConflict)))
    );
    let submitted = tokio::spawn({
        let writer = writer.clone();
        let proposal = proposal.clone();
        async move { writer.propose_leader_command(authority, proposal).await }
    });
    let pinned = wait_for(async || writer.oldest_historical_loss_pin().await.unwrap()).await;
    assert_eq!(writer.historical_loss_pins(pinned).await.unwrap().len(), 1);
    assert!(writer
        .recorded_protected_host_loss(host.node)
        .await
        .unwrap()
        .is_none());
    cut(&network, &voters, old, true);

    // The first confirmation exists only on the writer. A successor must
    // resolve that suffix, preserve suspect, and install its own full wait.
    let new = elected(&voters, &stores, Some(old)).await;
    let successor = &stores[new];
    for deferred in &simulation.defer_confirmation {
        deferred.store(false, Ordering::Release);
    }
    let (authority, mut rows, committed, lab) = observe(successor, None).await.unwrap();
    let host = rows.pop().unwrap();
    assert!(host.liveness.suspect());
    assert_eq!(loss_command(&host, profile.version, false), proposal);
    assert_eq!(
        successor
            .lookup_loss_outcome(proposal.clone())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        attempt_loss(successor, authority, &host, committed.as_ref(), lab, false).await,
        LossAttempt::RaftAdmissionRefused
    );

    cut(&network, &voters, old, false);
    wait_for(async || {
        writer
            .oldest_historical_loss_pin()
            .await
            .unwrap()
            .is_none()
            .then_some(())
    })
    .await;
    assert!(submitted.await.unwrap().is_err());

    simulation.now[new].store(105 * SECOND + 1, Ordering::Release);
    assert_eq!(
        attempt_loss(successor, authority, &host, committed.as_ref(), lab, false).await,
        LossAttempt::Recorded
    );
    let decision = successor
        .recorded_protected_host_loss(host.node)
        .await
        .unwrap()
        .unwrap();
    assert!(decision.confirmation.index > pinned);
    assert_eq!(decision.provenance, LossTimingProvenance::MeasuredLab);
    assert_eq!(decision.evidence, profile.evidence);
    wait_for(async || {
        let applied = stores[old]
            .health()
            .await
            .unwrap()
            .last_applied
            .unwrap_or(0);
        (applied >= decision.confirmation.index).then_some(())
    })
    .await;

    cut(&network, &voters, new, true);
    let final_leader = elected(&voters, &stores, Some(new)).await;
    let store = &stores[final_leader];
    assert_eq!(
        store.lookup_loss_outcome(proposal).await.unwrap(),
        Some(Outcome::V1(Applied::Empty))
    );
    assert_eq!(
        store.recorded_protected_host_loss(host.node).await.unwrap(),
        Some(decision)
    );
    assert_eq!(
        store
            .advance_stateless_replacement(host.node, &mut ReplacementObservation::default())
            .await
            .unwrap(),
        ReplacementStep::Disabled
    );
    // The loss record has no workload or authority effects.
    assert!(matches!(
        store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::LeaseAdmission {
                    execution_generation: host.execution
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value,
        View::LeaseAdmission(Some(_))
    ));

    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
