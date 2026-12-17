use super::*;
use crate::{
    replication::mesh_fencing::MeshFenceCommand,
    tests::{command, operator},
};
use canaveral_domain::{
    persistence::{record_protected_host_loss, Record, RecordKey, Transaction},
    ExecutionLossBounds, LossTimingProfile, LossTimingProvenance, MeshDrainBounds, Mutation,
    NodeBudgets, ProtectedHostLiveness, Resources,
};

#[tokio::test(start_paused = true)]
async fn replacement_apply_checks_mesh_proof_receipt_and_destination_generation() {
    let (group, authority) = make_loss_group(review_seed(551), tempfile::tempdir().unwrap()).await;
    let store = group.node(0);
    let [vm, ..] = host::placed(store).await;
    let destination =
        super::super::mesh_fencing::enrol_host(store, 91, 1, "replacement-survivor").await;
    let snapshot = store.read_control_snapshot().await.unwrap().unwrap();
    let node = snapshot
        .nodes
        .iter()
        .find(|node| node.id == destination.node_id)
        .unwrap();
    assert!(matches!(
        store
            .propose(command(
                operator(),
                91_001,
                Some(node.version),
                Mutation::ConfigureNode {
                    node: destination,
                    name: None,
                    roles: None,
                    tenancy: None,
                    budgets: Some(NodeBudgets {
                        permanent: Resources {
                            cpu_millicores: 100,
                            ..Resources::default()
                        },
                        ..NodeBudgets::default()
                    }),
                }
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Resource(_))
    ));

    let position = |index| LeasePosition {
        index,
        leader: authority.leader.node_id,
        term: authority.term,
    };
    let source = Uuid::from_u128(91_002);
    let sequence = ProtectedSequence::new(
        store.identity().installation_id,
        &vm,
        source,
        LeasePosition {
            index: authority.membership.index,
            leader: authority.membership.leader,
            term: authority.membership.term,
        },
    );
    assert_eq!(
        store
            .propose(sequence.admit(10, Uuid::from_u128(91_003)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let target = vm.node;
    let loss = position(store.health().await.unwrap().last_applied.unwrap());
    let profile = LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredNative,
        evidence: "Raft apply fixture".into(),
        executions: [(
            source,
            ExecutionLossBounds {
                slow_host_ppm: 1_000_000,
                fast_controller_ppm: 1_000_000,
                stop_host_ns: 1,
                lost_host_ns: 1,
                initiation_real_ns: 1,
                controller_error_ns: 1,
            },
        )]
        .into_iter()
        .collect(),
        mesh_drain: Some(MeshDrainBounds {
            slow_survivor_ppm: 1_000_000,
            fast_observer_ppm: 1_000_000,
            survivor_clock_loss_ns: 1,
            observer_error_ns: 1,
        }),
    };
    // The daemon turnover tests cover committing a timed loss. Seed its
    // applied prefix here to exercise deliberately invalid Replace entries.
    for replica in 0..3 {
        group.applied(replica, loss.index).await;
        let profile = profile.clone();
        group
            .node(replica)
            .database
            .run(move |handle| {
                let tx = handle
                    .connection
                    .transaction()
                    .map_err(crate::database::sql_error)?;
                let mut rows = crate::records::Rows::new(&tx, None);
                let expected = ProtectedHostLiveness {
                    renewal_revision: 0,
                    silent_intervals: 3,
                };
                rows.put(
                    RecordKey::ProtectedHostFailover,
                    Record::ProtectedHostFailover,
                )?;
                rows.put(
                    RecordKey::ProtectedHostLiveness(target),
                    Record::ProtectedHostLiveness(expected),
                )?;
                rows.put(
                    RecordKey::LossTimingProfile,
                    Record::LossTimingProfile(Box::new(profile)),
                )?;
                let mutation = Mutation::DeclareProtectedHostLost {
                    node: target,
                    execution: source,
                    expected,
                    profile_version: 1,
                    close_authority: true,
                };
                let request = Command::V2(canaveral_domain::CommandV2 {
                    actor: Actor::Internal,
                    at: 0,
                    if_match: None,
                    operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
                    mutation,
                });
                assert_eq!(
                    record_protected_host_loss(&mut rows, &request, loss)?,
                    Applied::Empty.into()
                );
                tx.commit().map_err(crate::database::sql_error)
            })
            .await
            .unwrap();
    }
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        Applied::Empty.into()
    );
    let revocation = store
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let replace = |loss, revocation, mesh| {
        let request: MeshFenceCommand = serde_json::from_value(serde_json::json!({
            "Replace": { "authority": authority, "target": target, "loss": loss,
                         "revocation": revocation, "profile_version": 1, "source": source, "mesh": mesh }
        })).unwrap();
        async move { store.write_mesh_fence(request).await.unwrap() }
    };
    let ack = || serde_json::json!("Acknowledged");
    let before = execution(store, vm.work()).await;
    let before_cluster = store.read_control_snapshot().await.unwrap().unwrap();
    assert_eq!(
        replace(loss, revocation, ack()).await,
        Applied::Rejected(canaveral_domain::ErrorCode::VersionConflict).into()
    );
    assert_eq!(execution(store, vm.work()).await, before);
    let after_cluster = store.read_control_snapshot().await.unwrap().unwrap();
    assert_eq!(after_cluster.nodes, before_cluster.nodes);
    assert_eq!(after_cluster.cursor, before_cluster.cursor);
    assert!(store
        .stateless_replacement_receipt(source)
        .await
        .unwrap()
        .is_none());
    for node in snapshot
        .nodes
        .iter()
        .filter(|node| node.id != target.node_id)
    {
        let survivor = canaveral_domain::NodeActor {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
        };
        assert_eq!(
            store.acknowledge_mesh(survivor, revocation).await.unwrap(),
            Applied::Empty.into()
        );
    }
    let outcome = replace(loss, revocation, ack()).await;
    let Outcome::V1(Applied::StatelessReplacement(receipt)) = outcome else {
        panic!("replacement refused: {outcome:?}");
    };
    assert_eq!(receipt.work.node(), destination);
    assert_eq!(replace(loss, revocation, ack()).await, outcome);
    for (other_loss, other_revocation) in [
        (position(loss.index - 1), revocation),
        (loss, revocation + 1),
    ] {
        assert_eq!(
            replace(other_loss, other_revocation, ack()).await,
            Applied::Rejected(canaveral_domain::ErrorCode::OperationConflict).into()
        );
    }
    assert_eq!(
        store.stateless_replacement_receipt(source).await.unwrap(),
        Some(receipt)
    );

    let mut admission = sequence.admission;
    admission.permit_id = receipt.work.permit.id;
    admission.execution.node = destination;
    admission.execution.execution_generation = Uuid::from_u128(91_004);
    let admit = |admission, id| {
        command(
            Actor::Internal,
            id,
            None,
            Mutation::AdmitProtectedExecution { admission },
        )
    };
    assert_eq!(
        store.propose(admit(admission, 91_005)).await.unwrap(),
        Applied::Rejected(canaveral_domain::ErrorCode::InvalidRequest).into()
    );
    admission.execution.execution_generation = receipt.execution_generation;
    assert_eq!(
        store.propose(admit(admission, 91_006)).await.unwrap(),
        Applied::Empty.into()
    );
    group.close().await;
}
