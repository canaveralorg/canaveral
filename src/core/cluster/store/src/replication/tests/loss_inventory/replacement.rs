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
    replacement_applies_with_committed_placement_class(false).await;
}

#[tokio::test(start_paused = true)]
async fn cluster_vm_replacement_skips_a_stale_candidate_and_dual_role_destination() {
    replacement_applies_with_committed_placement_class(true).await;
}

async fn replacement_applies_with_committed_placement_class(clustered: bool) {
    use canaveral_domain::{HostRole, NodeRoles};

    let (group, authority) = make_loss_group(
        review_seed(551 + u64::from(clustered)),
        tempfile::tempdir().unwrap(),
    )
    .await;
    let store = group.node(0);
    let [vm, ..] = if clustered {
        host::placed_cluster(store).await
    } else {
        host::placed(store).await
    };
    let dual_role =
        super::super::mesh_fencing::enrol_host(store, 90, 1, "replacement-dual-role").await;
    let host_only =
        super::super::mesh_fencing::enrol_host(store, 91, 1, "replacement-survivor").await;
    let destination = if clustered { host_only } else { dual_role };
    let snapshot = store.read_control_snapshot().await.unwrap().unwrap();
    for candidate in [dual_role, host_only] {
        let node = snapshot
            .nodes
            .iter()
            .find(|node| node.id == candidate.node_id)
            .unwrap();
        assert!(matches!(
            store
                .propose(command(
                    operator(),
                    91_001 + u64::from(candidate == dual_role),
                    Some(node.version),
                    Mutation::ConfigureNode {
                        node: candidate,
                        name: None,
                        roles: Some(NodeRoles {
                            control: candidate == dual_role,
                            host: [HostRole::Vm].into()
                        }),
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
    }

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
    assert!(store.enable_vm_dispatch().await.unwrap());

    let release_current: MeshFenceCommand = serde_json::from_value(serde_json::json!({
        "ReleaseLostVm": { "authority": authority, "target": target, "loss": loss,
            "revocation": revocation, "profile_version": 1, "source": source, "mesh": ack() }
    }))
    .unwrap();
    assert_eq!(
        store
            .write_mesh_fence(release_current.clone())
            .await
            .unwrap(),
        Applied::Rejected(canaveral_domain::ErrorCode::PermanentPlacementStale).into()
    );
    let outcome = if clustered {
        // Put an otherwise valid lease pair before the real source in the
        // admission key scan. Its workload has no reservation to release.
        let mut stale = sequence.admission;
        stale.execution.execution_generation = Uuid::from_u128(1);
        stale.execution.workload_id = Uuid::from_u128(2);
        stale.permit_id = vm.permit.id + 100_000;
        let stale_generation = stale.execution.execution_generation;
        assert!(stale_generation < source);
        store
            .database
            .run(move |handle| {
                let tx = handle
                    .connection
                    .transaction()
                    .map_err(crate::database::sql_error)?;
                let mut rows = crate::records::Rows::new(&tx, None);
                let ledger = serde_json::from_value(serde_json::json!({
                    "kind": "lease_admission", "value": stale_generation,
                }))
                .unwrap();
                let permit = serde_json::from_value(serde_json::json!({
                    "kind": "lease_permit", "value": stale.permit_id,
                }))
                .unwrap();
                let record = serde_json::from_value(serde_json::json!({
                    "kind": "lease_ledger",
                    "value": {"admission": stale, "retired": false, "last": null},
                }))
                .unwrap();
                rows.put(ledger, record)?;
                rows.put(permit, Record::LeaseExecution(stale_generation))?;
                tx.commit().map_err(crate::database::sql_error)
            })
            .await
            .unwrap();
        let visited = store
            .database
            .snapshot(|rows| {
                let mut visited = Vec::new();
                rows.visit_lease_inventory(|entry| {
                    visited.push(entry.admission().execution.execution_generation);
                    Ok(true)
                })?;
                Ok(visited)
            })
            .await
            .unwrap();
        assert!(
            visited.starts_with(&[stale_generation, source]),
            "{visited:?}"
        );
        let mut observation = ReplacementObservation::default();
        assert_eq!(
            store
                .advance_stateless_replacement_at(target, &mut observation, 100)
                .await
                .unwrap(),
            ReplacementStep::Refused(canaveral_domain::ErrorCode::NoEligibleNode),
        );
        assert!(store
            .stateless_replacement_receipt(source)
            .await
            .unwrap()
            .is_none());
        let mut inventory = snapshot
            .nodes
            .iter()
            .find(|node| node.id == host_only.node_id)
            .unwrap()
            .inventory
            .clone();
        inventory.platform = canaveral_domain::HostPlatform::Linux;
        let contact = |sequence, received_at, previous_revision| {
            command(
                Actor::Node(host_only),
                sequence,
                None,
                Mutation::ObserveHost {
                    node: host_only,
                    received_at,
                    previous_revision,
                    inventory: inventory.clone(),
                },
            )
        };
        assert!(matches!(
            store.propose(contact(91_087, 54, 0)).await.unwrap(),
            Outcome::V1(Applied::Resource(_) | Applied::Empty)
        ));
        assert_eq!(
            store
                .advance_stateless_replacement_at(target, &mut observation, 100)
                .await
                .unwrap(),
            ReplacementStep::Refused(canaveral_domain::ErrorCode::NoEligibleNode),
        );
        assert!(matches!(
            store.propose(contact(91_088, 60, 1)).await.unwrap(),
            Outcome::V1(Applied::Resource(_) | Applied::Empty)
        ));
        assert_eq!(
            store
                .advance_stateless_replacement_at(target, &mut observation, 100)
                .await
                .unwrap(),
            ReplacementStep::Placed,
        );
        Applied::StatelessReplacement(
            store
                .stateless_replacement_receipt(source)
                .await
                .unwrap()
                .unwrap(),
        )
        .into()
    } else {
        submit(loss, revocation, ack()).await
    };
    let Outcome::V1(Applied::StatelessReplacement(receipt)) = outcome else {
        panic!("replacement refused: {outcome:?}");
    };
    assert_eq!(receipt.work.node(), destination);
    assert_eq!(submit(loss, revocation, ack()).await, outcome);
    assert_eq!(
        store.write_mesh_fence(release_current).await.unwrap(),
        Applied::Rejected(canaveral_domain::ErrorCode::OperationConflict).into()
    );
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

#[tokio::test(start_paused = true)]
async fn lost_vm_delete_and_edit_release_without_placing_the_old_generation() {
    for delete in [true, false] {
        let (group, authority) = make_loss_group(
            review_seed(560 + u64::from(delete)),
            tempfile::tempdir().unwrap(),
        )
        .await;
        let store = group.node(0);
        let [vm, ..] = host::placed_cluster(store).await;
        let source = Uuid::from_u128(92_001);
        let sequence = ProtectedSequence::new(
            store.identity().installation_id,
            &vm,
            source,
            LeasePosition {
                index: authority.membership.index,
                term: authority.membership.term,
                leader: authority.membership.leader,
            },
        );
        assert_eq!(
            store
                .propose(sequence.admit(10, Uuid::from_u128(92_002)))
                .await
                .unwrap(),
            Applied::Empty.into()
        );
        let version = match execution(store, vm.work()).await {
            View::PermanentExecution(view) => view.resource.version,
            _ => panic!("missing VM"),
        };
        let mutation = if delete {
            Mutation::DeletePermanent { object: vm.object }
        } else {
            Mutation::EditPermanent {
                object: vm.object,
                patch: serde_json::json!({"workload": {"config": {"resources": {"cpuMillicores": 20}}}}),
                manager: canaveral_domain::PermanentManager::Direct,
            }
        };
        assert!(matches!(
            store
                .propose(command(operator(), 92_003, Some(version), mutation))
                .await
                .unwrap(),
            Outcome::V1(Applied::Resource(_))
        ));
        let loss = LeasePosition {
            index: store.health().await.unwrap().last_applied.unwrap(),
            term: authority.term,
            leader: authority.leader.node_id,
        };
        for replica in 0..3 {
            group.applied(replica, loss.index).await;
            let follower = group.node(replica);
            let request = seed_loss(follower, vm.node, source).await;
            follower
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
        let mut observation = ReplacementObservation::default();
        assert_eq!(
            store
                .advance_stateless_replacement(vm.node, &mut observation)
                .await
                .unwrap(),
            ReplacementStep::Revoked
        );
        let revocation = store
            .mesh_exclusion(vm.node, || None)
            .await
            .unwrap()
            .unwrap()
            .revision;
        let release = |loss, revocation, mesh| {
            serde_json::from_value::<MeshFenceCommand>(serde_json::json!({
                "ReleaseLostVm": { "authority": authority, "target": vm.node, "loss": loss,
                    "revocation": revocation, "profile_version": 1, "source": source, "mesh": mesh }
            }))
            .unwrap()
        };
        use canaveral_domain::ErrorCode;
        let ack = || serde_json::json!("Acknowledged");
        let too_early = serde_json::json!({"Drained": {
            "start": {"origin": Uuid::from_u128(92_009), "elapsed_nanos": 1},
            "end": {"origin": Uuid::from_u128(92_009), "elapsed_nanos": 2}
        }});
        for (request, code) in [
            (release(loss, revocation, ack()), ErrorCode::VersionConflict),
            (
                release(loss, revocation, too_early),
                ErrorCode::VersionConflict,
            ),
            (
                release(
                    LeasePosition {
                        index: loss.index - 1,
                        ..loss
                    },
                    revocation,
                    ack(),
                ),
                ErrorCode::NotFound,
            ),
            (
                release(loss, revocation + 1, ack()),
                ErrorCode::VersionConflict,
            ),
        ] {
            assert_eq!(
                store.write_mesh_fence(request).await.unwrap(),
                Applied::Rejected(code).into()
            );
        }
        assert_eq!(
            apply_without_failover(store, release(loss, revocation, ack())).await,
            Applied::Rejected(ErrorCode::Forbidden).into()
        );
        let View::PermanentExecution(before) = execution(store, vm.work()).await else {
            panic!("missing source");
        };
        assert_eq!(before.permit, Some(vm.permit));
        assert_eq!(before.reservation.unwrap().node, vm.node);
        for node in store.read_control_snapshot().await.unwrap().unwrap().nodes {
            if node.id != vm.node.node_id {
                let survivor = canaveral_domain::NodeActor {
                    node_id: node.id,
                    incarnation: node.cluster.incarnation,
                };
                assert_eq!(
                    store.acknowledge_mesh(survivor, revocation).await.unwrap(),
                    Applied::Empty.into()
                );
            }
        }
        assert_eq!(
            store
                .advance_stateless_replacement(vm.node, &mut observation)
                .await
                .unwrap(),
            ReplacementStep::Released,
            "a stale or deleting VM must release its lost reservation"
        );
        assert_eq!(
            store
                .advance_stateless_replacement(vm.node, &mut observation)
                .await
                .unwrap(),
            ReplacementStep::Complete
        );
        let View::PermanentExecution(after) = execution(store, vm.work()).await else {
            panic!("missing source");
        };
        assert!(after.reservation.is_none());
        assert!(!after.runnable);
        assert!(store
            .stateless_replacement_receipt(source)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            store
                .read(Query {
                    actor: Actor::Internal,
                    at: 10,
                    kind: QueryKind::LeaseAdmission {
                        execution_generation: source
                    },
                })
                .await
                .unwrap()
                .unwrap()
                .value,
            View::LeaseAdmission(None)
        );
        let controller = canaveral_domain::NodeActor {
            node_id: authority.leader.node_id,
            incarnation: authority.leader.incarnation,
        };
        if delete {
            assert_eq!(
                store
                    .propose(command(
                        Actor::Node(controller),
                        92_016,
                        None,
                        Mutation::ConfirmPermanentRemoval { object: vm.object }
                    ))
                    .await
                    .unwrap(),
                Applied::Empty.into()
            );
        } else {
            let generation = after.resource.generation;
            assert_eq!(generation, vm.generation + 1);
            let destination =
                super::super::mesh_fencing::enrol_host(store, 93, 1, "edited-vm-survivor").await;
            let snapshot = store.read_control_snapshot().await.unwrap().unwrap();
            let node = snapshot
                .nodes
                .iter()
                .find(|node| node.id == destination.node_id)
                .unwrap();
            let Outcome::V1(Applied::Resource(canaveral_domain::Resource::Node(node))) = store
                .propose(command(
                    operator(),
                    92_017,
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
                    },
                ))
                .await
                .unwrap()
            else {
                panic!("failed to provision the destination");
            };
            assert!(matches!(
                store
                    .propose(command(
                        Actor::Node(controller),
                        92_018,
                        None,
                        Mutation::AssignPermanent {
                            object: vm.object,
                            replica: 0,
                            generation,
                            node: destination,
                            expected_revision: node.cluster.ledger_revision,
                        }
                    ))
                    .await
                    .unwrap(),
                Outcome::V1(Applied::Resource(_))
            ));
            assert!(matches!(
                store.propose(command(Actor::Node(controller), 92_019, None, Mutation::PermitPermanentReport {
                    object: vm.object, replica: 0, generation, node: destination,
                })).await.unwrap(),
                Outcome::V1(Applied::PermanentPermit(permit))
                    if permit.node == destination && permit.generation == generation && permit.id != vm.permit.id
            ));
        }
        group.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_dispatched_permit_without_an_admission_can_be_withdrawn() {
    let (group, authority) = make_loss_group(review_seed(562), tempfile::tempdir().unwrap()).await;
    let store = group.node(0);
    let [vm, admitted, _] = host::placed_cluster(store).await;
    let withdraw = |work, id| {
        command(
            Actor::Node(canaveral_domain::NodeActor {
                node_id: authority.leader.node_id,
                incarnation: authority.leader.incarnation,
            }),
            id,
            None,
            Mutation::WithdrawUnadmittedVm { work },
        )
    };
    let admit = |vm, id| {
        ProtectedSequence::new(
            store.identity().installation_id,
            vm,
            Uuid::from_u128(id),
            LeasePosition {
                index: authority.membership.index,
                term: authority.membership.term,
                leader: authority.membership.leader,
            },
        )
        .admit(10, Uuid::from_u128(id + 10))
    };
    use canaveral_domain::ErrorCode;
    assert_eq!(
        store
            .propose(command(
                Actor::Node(vm.node),
                92_030,
                None,
                Mutation::WithdrawUnadmittedVm { work: vm.work() },
            ))
            .await
            .unwrap(),
        Applied::Rejected(ErrorCode::Forbidden).into()
    );
    let mut stale = vm.work();
    stale.permit.id += 1;
    assert_eq!(
        store.propose(withdraw(stale, 92_004)).await.unwrap(),
        Applied::Rejected(ErrorCode::PermanentPlacementStale).into()
    );
    let withdrawal = |work: canaveral_domain::PermanentWork| async move {
        match store
            .read(Query {
                actor: Actor::Node(work.node()),
                at: 0,
                kind: QueryKind::ClusterVmWithdrawal { work },
            })
            .await
            .unwrap()
            .unwrap()
            .value
        {
            View::ClusterVmWithdrawal(withdrawn) => withdrawn,
            unexpected => panic!("missing withdrawal evidence: {unexpected:?}"),
        }
    };
    assert!(!withdrawal(vm.work()).await);
    let request = withdraw(vm.work(), 92_005);
    let outcome = store.propose(request.clone()).await.unwrap();
    assert!(withdrawal(vm.work()).await);
    assert!(!withdrawal(stale).await);
    assert!(
        matches!(outcome, Outcome::V1(Applied::Recorded { .. })),
        "{outcome:?}"
    );
    assert!(matches!(
        store
            .database
            .snapshot(move |rows| canaveral_domain::persistence::Reader::get(
                rows,
                &RecordKey::PermanentExecutionFence(vm.permit.id)
            ))
            .await
            .unwrap(),
        Some(Record::ExecutionRevision(_))
    ));
    assert_eq!(store.propose(request).await.unwrap(), outcome);
    assert_eq!(
        store.propose(withdraw(vm.work(), 92_033)).await.unwrap(),
        Applied::Rejected(ErrorCode::PermanentPlacementStale).into()
    );
    assert_eq!(
        store.propose(admit(&vm, 92_006)).await.unwrap(),
        Applied::Rejected(ErrorCode::InvalidRequest).into()
    );
    assert_eq!(
        store.propose(admit(&admitted, 92_007)).await.unwrap(),
        Applied::Empty.into()
    );
    let before = execution(store, admitted.work()).await;
    assert_eq!(
        store
            .propose(withdraw(admitted.work(), 92_008))
            .await
            .unwrap(),
        Applied::Rejected(ErrorCode::PermanentBusy).into()
    );
    assert_eq!(execution(store, admitted.work()).await, before);
    assert!(matches!(
        store
            .propose(command(
                Actor::Node(admitted.node),
                92_031,
                None,
                Mutation::ReportPermanent {
                    object: admitted.object,
                    report: canaveral_domain::ReplicaReport {
                        permit_id: admitted.permit.id,
                        replica: admitted.replica,
                        generation: admitted.generation,
                        sequence: 1,
                        exits: 0,
                        restarts: 0,
                        state: canaveral_domain::ReplicaState::Stopped,
                        stop_evidence: Some(canaveral_domain::StopEvidence::ExitConfirmed),
                    },
                }
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Recorded { .. })
    ));
    assert!(!withdrawal(admitted.work()).await);
    assert_eq!(
        store
            .propose(withdraw(admitted.work(), 92_032))
            .await
            .unwrap(),
        Applied::Rejected(ErrorCode::PermanentBusy).into()
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn legacy_vm_entries_and_snapshots_keep_local_placement() {
    use crate::{database::decode, raft::Backend};
    use canaveral_domain::{persistence::Reader, PermanentProtection, PermanentWork, Subject};
    use openraft::storage::RaftStateMachine;

    let work: PermanentWork = decode(include_bytes!("legacy-vm/work.json")).unwrap();
    let entries: Vec<crate::raft::Entry> =
        decode(include_bytes!("legacy-vm/entries.json")).unwrap();
    let meta = decode(include_bytes!("legacy-vm/meta.json")).unwrap();
    // A pre-gate image reaches this build only as a stored snapshot, which
    // the schema 56 upgrade reseals under the current marker.
    let image = snapshot::reseal_test_image(include_bytes!("legacy-vm/before.cnvsnp43"));

    let receiver = tempfile::tempdir().unwrap();
    let db = crate::database::Database::open(
        receiver.path().join("legacy.sqlite"),
        crate::OpenMode::EmptyMember(StoreMarker {
            installation_id: Uuid::from_u128(50_563),
            node_id: Uuid::from_u128(101),
            epoch: 1,
        }),
        true,
    )
    .unwrap();
    snapshot::install(&db, meta, image).await.unwrap();
    Backend(db.clone())
        .apply(futures_util::stream::iter(
            entries.into_iter().map(|entry| Ok((entry, None))),
        ))
        .await
        .unwrap();
    let admission = db
        .snapshot(move |rows| {
            assert!(rows
                .get(&RecordKey::PermanentProtection(work.object))?
                .is_none());
            let View::PermanentExecution(execution) = canaveral_domain::read_view(
                rows,
                Query {
                    actor: Actor::Node(work.node()),
                    at: 10,
                    kind: QueryKind::PermanentExecution {
                        object: work.object,
                        replica: work.replica,
                    },
                },
            )?
            .unwrap()
            .value
            else {
                panic!("missing legacy execution");
            };
            assert_eq!(execution.protection, PermanentProtection::Local);
            assert!(execution.runnable);
            assert_eq!(execution.permit, Some(work.permit));
            let View::LeaseAdmission(Some(admission)) = canaveral_domain::read_view(
                rows,
                Query {
                    actor: Actor::Internal,
                    at: 10,
                    kind: QueryKind::LeaseAdmission {
                        execution_generation: Uuid::from_u128(5631),
                    },
                },
            )?
            .unwrap()
            .value
            else {
                panic!("missing legacy admission");
            };
            assert_eq!(admission.permit_id, work.permit.id);
            Ok(admission)
        })
        .await
        .unwrap();

    db.run(move |handle| {
        let tx = handle
            .connection
            .transaction()
            .map_err(crate::database::sql_error)?;
        let mut rows = crate::records::Rows::new(&tx, None);
        let controller = canaveral_domain::NodeActor {
            node_id: Uuid::from_u128(100),
            incarnation: 1,
        };
        assert_eq!(
            canaveral_domain::apply(
                &mut rows,
                command(
                    Actor::Node(controller),
                    92_035,
                    None,
                    Mutation::WithdrawUnadmittedVm { work }
                )
            )?,
            Applied::Rejected(canaveral_domain::ErrorCode::PermanentPlacementStale).into()
        );

        // A stale admission naming a missing resource must not obstruct the scan.
        let key = RecordKey::Subject(Subject::Object(work.object));
        rows.put(key, Record::Pruned)?;
        assert_eq!(
            canaveral_domain::persistence::lost_vm_needs_release(&rows, admission)?,
            None
        );
        tx.rollback().map_err(crate::database::sql_error)
    })
    .await
    .unwrap();
    db.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn fenced_hold_preserves_protected_permits_until_their_exact_release() {
    use canaveral_domain::{
        ErrorCode, NodeActor, PlacementHold, ReplicaReport, ReplicaState, StopEvidence,
    };

    let (group, authority) = make_loss_group(review_seed(605), tempfile::tempdir().unwrap()).await;
    let store = group.node(0);
    let [admitted, offered, legacy] = host::placed_mixed(store).await;
    let controller = NodeActor {
        node_id: authority.leader.node_id,
        incarnation: authority.leader.incarnation,
    };
    let workload_host = Actor::Node(admitted.node);
    let control = Actor::Node(controller);
    let position = LeasePosition {
        index: authority.membership.index,
        term: authority.membership.term,
        leader: authority.membership.leader,
    };
    let source = Uuid::from_u128(92_080);
    let sequence = ProtectedSequence::new(
        store.identity().installation_id,
        &admitted,
        source,
        position,
    );
    assert_eq!(
        store
            .propose(sequence.admit(10, Uuid::from_u128(92_081)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let ledger = || async {
        let View::CapacityLedger(ledger) = store
            .read(Query {
                actor: Actor::Internal,
                at: 10,
                kind: QueryKind::CapacityLedger {
                    node: admitted.node,
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("missing capacity ledger");
        };
        ledger
    };
    let hold = |seq, expected_revision| {
        command(
            control,
            seq,
            None,
            Mutation::SetPlacementHold {
                node: admitted.node,
                expected_revision,
                hold: PlacementHold {
                    fenced: true,
                    draining: false,
                },
            },
        )
    };
    let count = ledger().await;
    assert_eq!(count.reservations.len(), 3);
    let fence = store.propose(hold(92_082, count.revision)).await.unwrap();
    let Outcome::V1(Applied::ProtectedReservationsHeld { held: 2, .. }) = fence else {
        panic!("hold did not report retained protected reservations: {fence:?}");
    };
    let frozen = ledger().await;
    assert!(frozen.reservations.contains_key(&admitted.workload_id));
    assert!(frozen.reservations.contains_key(&offered.workload_id));
    assert!(!frozen.reservations.contains_key(&legacy.workload_id));
    assert_eq!(
        store.propose(hold(92_083, frozen.revision)).await.unwrap(),
        fence
    );

    for request in [
        command(
            control,
            92_084,
            None,
            Mutation::Unassign {
                node: admitted.node,
                workload_id: admitted.workload_id,
                expected_revision: frozen.revision,
            },
        ),
        command(
            control,
            92_085,
            None,
            Mutation::WithdrawUnadmittedVm {
                work: admitted.work(),
            },
        ),
        command(
            control,
            92_086,
            None,
            Mutation::FencePermanentExecution {
                object: admitted.object,
                replica: admitted.replica,
                permit_id: admitted.permit.id,
            },
        ),
        command(
            Actor::Internal,
            92_087,
            None,
            Mutation::RetireProtectedExecution {
                execution_generation: source,
            },
        ),
    ] {
        assert_eq!(
            store.propose(request).await.unwrap(),
            Applied::Rejected(ErrorCode::PermanentBusy).into()
        );
    }
    assert!(matches!(
        store
            .propose(command(
                control,
                92_088,
                None,
                Mutation::WithdrawUnadmittedVm {
                    work: offered.work()
                },
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Recorded { .. })
    ));

    assert!(matches!(
        store
            .propose(command(
                workload_host,
                92_089,
                None,
                Mutation::ReportPermanent {
                    object: admitted.object,
                    report: ReplicaReport {
                        permit_id: admitted.permit.id,
                        replica: admitted.replica,
                        generation: admitted.generation,
                        sequence: 1,
                        exits: 0,
                        restarts: 0,
                        state: ReplicaState::Stopped,
                        stop_evidence: Some(StopEvidence::ExitConfirmed),
                    },
                }
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Recorded { .. })
    ));
    assert!(matches!(
        store
            .propose(command(
                control,
                92_090,
                None,
                Mutation::Unassign {
                    node: admitted.node,
                    workload_id: admitted.workload_id,
                    expected_revision: ledger().await.revision,
                }
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Recorded { .. })
    ));
    assert!(ledger().await.reservations.is_empty());
    group.close().await;
}
