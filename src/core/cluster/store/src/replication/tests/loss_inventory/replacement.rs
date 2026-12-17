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
    // Seed a completed closing loss to exercise deliberately invalid Replace entries.
    for replica in 0..3 {
        group.applied(replica, loss.index).await;
        let request = seed_loss(group.node(replica), target, source).await;
        group
            .node(replica)
            .database
            .run(move |handle| {
                let tx = handle
                    .connection
                    .transaction()
                    .map_err(crate::database::sql_error)?;
                let mut rows = crate::records::Rows::new(&tx, None);
                assert_eq!(
                    record_protected_host_loss(&mut rows, &request, loss)?,
                    Applied::Empty.into()
                );
                tx.commit().map_err(crate::database::sql_error)
            })
            .await
            .unwrap();
    }
    let revoke = MeshFenceCommand::RevokeLost { target, loss };
    assert_eq!(
        apply_without_failover(store, revoke.clone()).await,
        Applied::Rejected(canaveral_domain::ErrorCode::Forbidden).into()
    );
    assert!(store
        .mesh_exclusion(target, || None)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        store.write_mesh_fence(revoke).await.unwrap(),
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
        request
    };
    let submit = |loss, revocation, mesh| async move {
        store
            .write_mesh_fence(replace(loss, revocation, mesh))
            .await
            .unwrap()
    };
    let ack = || serde_json::json!("Acknowledged");
    let before = execution(store, vm.work()).await;
    let before_cluster = store.read_control_snapshot().await.unwrap().unwrap();
    assert_eq!(
        submit(loss, revocation, ack()).await,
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
    assert_eq!(
        apply_without_failover(store, replace(loss, revocation, ack())).await,
        Applied::Rejected(canaveral_domain::ErrorCode::Forbidden).into()
    );
    assert!(store
        .stateless_replacement_receipt(source)
        .await
        .unwrap()
        .is_none());
    let outcome = submit(loss, revocation, ack()).await;
    let Outcome::V1(Applied::StatelessReplacement(receipt)) = outcome else {
        panic!("replacement refused: {outcome:?}");
    };
    assert_eq!(receipt.work.node(), destination);
    assert_eq!(submit(loss, revocation, ack()).await, outcome);
    for (other_loss, other_revocation) in [
        (position(loss.index - 1), revocation),
        (loss, revocation + 1),
    ] {
        assert_eq!(
            submit(other_loss, other_revocation, ack()).await,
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
    // The compacted image preserves the cutoff and the exact operation receipt.
    let image = snapshot::build(&store.database).await.unwrap();
    let replica = group.node(1);
    snapshot::install(&replica.database, image.meta, image.snapshot)
        .await
        .unwrap();
    assert!(replica.protected_host_failover().await.unwrap());
    assert_eq!(
        replica.recorded_protected_host_loss(target).await.unwrap(),
        store.recorded_protected_host_loss(target).await.unwrap()
    );
    assert_eq!(
        replica.stateless_replacement_receipt(source).await.unwrap(),
        Some(receipt)
    );
    group.close().await;
}

// Deliberately present a closing loss without its required bootstrap marker.
async fn apply_without_failover(store: &SqliteStore, command: MeshFenceCommand) -> Outcome {
    store
        .database
        .run(move |handle| {
            let tx = handle
                .connection
                .transaction()
                .map_err(crate::database::sql_error)?;
            let prior = crate::raft::last_applied(&tx)?.unwrap();
            let position = crate::raft::LogId::new(*prior.committed_leader_id(), prior.index + 1);
            let mut rows = crate::records::Rows::new(&tx, None);
            rows.put(RecordKey::ProtectedHostFailover, Record::Pruned)?;
            let outcome = crate::replication::mesh_fencing::apply(&tx, rows, position, command)?;
            tx.rollback().map_err(crate::database::sql_error)?;
            Ok(outcome)
        })
        .await
        .unwrap()
}

async fn seed_loss(
    store: &SqliteStore,
    target: canaveral_domain::NodeActor,
    source: Uuid,
) -> Command {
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

    let expected = ProtectedHostLiveness {
        renewal_revision: 0,
        silent_intervals: 3,
    };
    store
        .database
        .run(move |handle| {
            let tx = handle
                .connection
                .transaction()
                .map_err(crate::database::sql_error)?;
            let mut rows = crate::records::Rows::new(&tx, None);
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
            tx.commit().map_err(crate::database::sql_error)
        })
        .await
        .unwrap();
    let mutation = Mutation::DeclareProtectedHostLost {
        node: target,
        execution: source,
        expected,
        profile_version: 1,
        close_authority: true,
    };
    Command::V2(canaveral_domain::CommandV2 {
        actor: Actor::Internal,
        at: 0,
        if_match: None,
        operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
        mutation,
    })
}

#[tokio::test(start_paused = true)]
async fn committed_joint_loss_closes_authority_with_mixed_local_settings() {
    use crate::raft::{Backend, Entry, LogId, Payload};
    use openraft::storage::{IOFlushed, RaftLogStorage, RaftStateMachine};

    let group = Group::start_group(review_seed(553), 3, GateMode::Test, true).await;
    let leader = group.node(0);
    let [vm, ..] = host::placed(leader).await;
    let stable = leader.leader_command_authority().await.unwrap().membership;
    let source = Uuid::from_u128(91_007);
    let sequence = ProtectedSequence::new(
        leader.identity().installation_id,
        &vm,
        source,
        LeasePosition {
            index: stable.index,
            term: stable.term,
            leader: stable.leader,
        },
    );
    assert_eq!(
        leader
            .propose(sequence.admit(10, Uuid::from_u128(91_008)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    for (index, gate) in group.gates.iter().enumerate() {
        *gate.seal_key.lock().unwrap() = Some(control_fixture_keys()[index].clone());
    }
    let change = MembershipIntent {
        operation_id: Uuid::from_u128(91_009),
        expected_revision: stable,
        change: MembershipChange::Transition {
            voters: [group.id(0), group.id(1)].into(),
            departing: [(group.id(2), DepartingVoter::RetainLearner { keep_ca: true })].into(),
        },
    };
    leader.prepare_membership(change.clone()).await.unwrap();
    assert!(matches!(
        leader.apply_membership(change.operation_id, stable).await,
        Err(MembershipError::CheckpointRequired(_))
    ));
    let authority = leader.leader_command_authority().await.unwrap();
    assert_eq!(leader.view().await.unwrap().committed.voter_sets.len(), 2);

    let mut closures = Vec::new();
    for replica in [1, 2] {
        group.applied(replica, authority.membership.index).await;
        let follower = group.node(replica);
        let command = seed_loss(follower, vm.node, source).await;
        let mut backend = Backend(follower.database.clone());
        let index = authority.membership.index;
        let joint = backend.try_get_log_entries(index..=index).await.unwrap()[0].log_id;
        let intent_id = LogId::new(*joint.committed_leader_id(), index + 1);
        assert_eq!(
            (authority.term, authority.leader.node_id),
            (
                intent_id.committed_leader_id().term,
                intent_id.committed_leader_id().node_id
            )
        );
        let request = Box::new(LeaderCommand { authority, command });
        let intent = Entry {
            log_id: intent_id,
            payload: Payload::Normal(Prepared::LeaderIntent(request.clone())),
        };
        let confirmation = Entry {
            log_id: LogId::new(*intent_id.committed_leader_id(), intent_id.index + 1),
            payload: Payload::Normal(Prepared::LeaderConfirmation {
                intent: LogPosition::from_log_id(&intent_id),
                request,
            }),
        };
        if replica == 2 {
            // The local setting must affect neither follower acceptance nor
            // apply of the same closing loss.
            *group.gates[replica].seal_key.lock().unwrap() = None;
        }
        backend
            .append(vec![intent.clone()], IOFlushed::noop())
            .await
            .unwrap();
        backend
            .apply(futures_util::stream::iter([Ok((intent, None))]))
            .await
            .unwrap();
        backend
            .append(vec![confirmation.clone()], IOFlushed::noop())
            .await
            .unwrap();
        backend
            .apply(futures_util::stream::iter([Ok((confirmation, None))]))
            .await
            .unwrap();
        closures.push(
            follower
                .recorded_protected_host_loss(vm.node)
                .await
                .unwrap(),
        );
    }
    assert!(closures[0]
        .as_ref()
        .is_some_and(|loss| loss.closes_authority()));
    assert_eq!(closures[0], closures[1]);

    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn legacy_initialise_entry_and_reopened_store_default_failover_off() {
    use crate::raft::{Backend, Entry, Payload};
    use openraft::storage::RaftLogReader;

    let mut group = Group::start(review_seed(554), 1).await;
    let store = group.node(0);
    let mut backend = Backend(store.database.clone());
    let first_boot = backend.try_get_log_entries(..).await.unwrap()
        .into_iter()
        .find(|entry| matches!(&entry.payload,
            Payload::Normal(Prepared::Command { command, .. })
                if matches!(command.as_ref(), Command::V2(body) if matches!(body.mutation, Mutation::Initialise { .. }))
        )).expect("committed bootstrap is in the unpurged log");
    let bytes = crate::database::encode(&first_boot).unwrap();
    // The pre-field wire shape has no protectedHostFailover key.
    let wire = String::from_utf8_lossy(&bytes);
    assert!(!wire.contains("protected_host_failover"));
    assert!(!wire.contains("protectedHostFailover"));
    let decoded: Entry = crate::database::decode(&bytes).unwrap();
    let Payload::Normal(Prepared::Command { command, .. }) = decoded.payload else {
        panic!("legacy bootstrap did not decode as a command");
    };
    assert!(matches!(*command, Command::V2(body)
        if matches!(body.mutation, Mutation::Initialise { protected_host_failover: false, .. })));
    drop(backend);

    group.stop(0).await;
    group.restart(0).await;
    assert!(!group.node(0).protected_host_failover().await.unwrap());
    group.close().await;
}
