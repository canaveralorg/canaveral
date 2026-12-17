use super::*;
use crate::{
    database::{encode, raft_state, sql_error},
    raft::{Entry, LogId, Payload},
    replication::{loss_history, promises::holds_target},
};
use canaveral_domain::persistence::{Record, RecordKey, Transaction};

async fn admit_for_promise(
    group: &Group,
) -> (LeaderCommandAuthority, ProtectedSequence, PromiseRequest) {
    let leader = group.node(0);
    let authority = leader.leader_command_authority().await.unwrap();
    for (index, gate) in group.gates.iter().enumerate() {
        *gate.promise_timing.lock().unwrap() = Some(timing(1));
        loss_clock(gate, 100 + index as u128, 10);
        if !group.managed {
            group
                .node(index)
                .pin_renewal_roster(authority.membership)
                .await
                .unwrap();
        }
    }
    let [vm, ..] = host::placed(leader).await;
    let mut run = ProtectedSequence::new(
        leader.identity().installation_id,
        &vm,
        Uuid::from_u128(55_501),
        LeasePosition {
            term: authority.membership.term,
            index: authority.membership.index,
            leader: authority.membership.leader,
        },
    );
    if group.managed {
        enable_seals(group);
        let voters = leader.view().await.unwrap().committed.voter_sets;
        let digest = super::super::membership_seals::roster_digest(&voters, group);
        run.admission.voter_keys_digest = digest;
        run.renewal.voter_keys_digest = digest;
    }
    let execution = run.admission.execution;
    let request = PromiseRequest {
        target: execution.node.into(),
        execution: Some(execution),
        scope: leader.applied_promise_scopes().await.unwrap().remove(0),
        challenge: Uuid::from_u128(55_502),
        sent: RenewalInstant {
            origin: execution.boot_origin,
            elapsed_nanos: 20,
        },
        duration_nanos: LEASE_DURATION_NS,
    };
    assert_eq!(
        leader
            .propose(run.admit(10, Uuid::from_u128(55_503)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    (authority, run, request)
}

async fn commit_ordinary_grant(
    group: &Group,
    authority: LeaderCommandAuthority,
    run: ProtectedSequence,
) {
    let mut command = run.renew(10, Uuid::from_u128(55_504));
    let Command::V2(body) = &mut command;
    let canaveral_domain::Mutation::RenewProtectedExecution {
        committing_term, ..
    } = &mut body.mutation
    else {
        unreachable!()
    };
    *committing_term = authority.term;
    let grant = group
        .node(0)
        .propose_leader_command(authority, command)
        .await
        .unwrap();
    assert_eq!(grant.outcome, Applied::Empty.into());
    for index in 1..group.gates.len() {
        group.applied(index, grant.applied.index).await;
    }
}

async fn enable_failover_fixture(store: &SqliteStore) {
    store
        .database
        .run(|handle| {
            let tx = handle.connection.transaction().map_err(sql_error)?;
            let mut rows = crate::records::Rows::new(&tx, None);
            rows.put(
                RecordKey::ProtectedHostFailover,
                Record::ProtectedHostFailover,
            )?;
            tx.commit().map_err(sql_error)?;
            Ok(())
        })
        .await
        .unwrap();
}

fn enable_seals(group: &Group) {
    for (index, gate) in group.gates.iter().enumerate() {
        *gate.seal_key.lock().unwrap() = Some(control_fixture_keys()[index].clone());
    }
}

async fn pin_target(store: &SqliteStore, authority: LeaderCommandAuthority, target: LossSubject) {
    let configuration = store.view().await.unwrap().committed;
    let local = store.marker();
    store
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().map_err(sql_error)?;
            let previous = crate::raft::last_applied(&tx)?.ok_or(StoreError::Corrupt)?;
            let predecessor =
                persistence::entry_identity_at(&tx, previous)?.ok_or(StoreError::Corrupt)?;
            let id = LogId::new(*previous.committed_leader_id(), previous.index + 1);
            let entry = Entry {
                log_id: id,
                payload: Payload::Normal(Prepared::LeaderConfirmation {
                    intent: predecessor.position,
                    request: Box::new(LeaderCommand {
                        authority,
                        command: leader_test_command(),
                    }),
                }),
            };
            let assigned = AssignedConfiguration {
                installation_id: local.installation_id,
                epoch: local.epoch,
                entry: loss_history::entry_identity(id, &encode(&entry)?),
                predecessor,
                configuration,
            };
            loss_history::pin_confirmation(
                &tx,
                local.node_id,
                HistoricalLossPin {
                    subject: target,
                    assigned,
                },
            )?;
            tx.commit().map_err(sql_error)?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn execution_bound_promise_requires_committed_authority_and_replays_without_a_hold() {
    let mut group = Group::start(review_seed(555), 2).await;
    let (authority, run, request) = admit_for_promise(&group).await;
    let leader = group.node(0);
    let index = leader.health().await.unwrap().last_applied.unwrap();
    group.applied(1, index).await;
    let follower = group.node(1);
    // Enable the lease-aware policy for the admission check, then restore
    // the original signing fixture while its ordinary renewal is committed.
    enable_failover_fixture(follower).await;
    *group.gates[1].seal_key.lock().unwrap() = Some(control_fixture_keys()[1].clone());
    assert_eq!(
        follower.reserve_promise(request.clone()).await.unwrap(),
        None
    );
    *group.gates[1].seal_key.lock().unwrap() = None;
    commit_ordinary_grant(&group, authority, run).await;
    enable_seals(&group);
    assert_eq!(leader.reserve_promise(request.clone()).await.unwrap(), None);

    let mut stale_scope = request.clone();
    let PromiseScope::Activation { activation, .. } = &mut stale_scope.scope else {
        panic!("expected an activated scope");
    };
    activation.index += 1;
    let mut unbound = request.clone();
    unbound.execution = None;
    let mut other_execution = request.clone();
    other_execution
        .execution
        .as_mut()
        .unwrap()
        .execution_generation = Uuid::from_u128(55_505);
    let mut other_target = request.clone();
    other_target.target.incarnation += 1;
    let mut wrong_clock = request.clone();
    wrong_clock.sent.origin = Uuid::from_u128(55_506);
    // The generation still has a committed grant. Each altered execution
    // must independently disagree with that grant.
    let mut different_boot = wrong_clock.clone();
    different_boot.execution.as_mut().unwrap().boot_origin = wrong_clock.sent.origin;
    let mut different_supervisor = request.clone();
    different_supervisor
        .execution
        .as_mut()
        .unwrap()
        .supervisor_origin += 1;
    let mut different_workload = request.clone();
    different_workload.execution.as_mut().unwrap().workload_id = Uuid::from_u128(55_507);
    for invalid in [
        unbound,
        stale_scope,
        other_execution,
        other_target,
        wrong_clock,
        different_boot,
        different_supervisor,
        different_workload,
    ] {
        assert_eq!(follower.reserve_promise(invalid).await.unwrap(), None);
    }
    assert_eq!(
        follower.reserve_promise(request.clone()).await.unwrap(),
        Some(request.clone())
    );
    let target = request.target;
    follower
        .database
        .run(move |handle| {
            assert!(holds_target(&handle.connection, target)?);
            assert!(!holds_target(
                &handle.connection,
                LossSubject {
                    incarnation: target.incarnation + 1,
                    ..target
                }
            )?);
            Ok(())
        })
        .await
        .unwrap();

    group.stop(1).await;
    group.restart(1).await;
    let follower = group.node(1);
    let first = 20 + LEASE_DURATION_NS;
    loss_clock(&group.gates[1], 101, first);
    follower.refresh_promise_reservations().await.unwrap();
    let held = request.scope.clone();
    assert!(!follower
        .update_gate_state(move |state| state.promise_scope_drained(&held))
        .await
        .unwrap());
    loss_clock(&group.gates[1], 101, first + LEASE_DURATION_NS + 1);
    follower.refresh_promise_reservations().await.unwrap();
    let mut changed_retry = request.clone();
    changed_retry.sent.elapsed_nanos += 1;
    let mut older_challenge = request.clone();
    older_challenge.challenge = Uuid::from_u128(55_508);
    older_challenge.sent.elapsed_nanos -= 1;
    for invalid in [changed_retry, older_challenge] {
        assert_eq!(follower.reserve_promise(invalid).await.unwrap(), None);
    }
    assert_eq!(
        follower.reserve_promise(request.clone()).await.unwrap(),
        Some(request.clone())
    );
    let scope = request.scope.clone();
    assert!(follower
        .update_gate_state(move |state| state.promise_scope_drained(&scope))
        .await
        .unwrap());

    pin_target(follower, authority, request.target).await;
    let mut next = request;
    next.challenge = Uuid::from_u128(55_509);
    next.sent.elapsed_nanos += 2;
    assert_eq!(follower.reserve_promise(next).await.unwrap(), None);
    group.close().await;
}

async fn replace_voter_in_joint(group: &Group, stable: Revision) -> (Uuid, Revision) {
    let leader = group.node(0);
    let change = MembershipIntent {
        operation_id: Uuid::from_u128(55_520),
        expected_revision: stable,
        change: MembershipChange::Transition {
            voters: [group.id(0), group.id(2)].into(),
            departing: [(group.id(1), DepartingVoter::Remove)].into(),
        },
    };
    leader.prepare_membership(change.clone()).await.unwrap();
    assert!(matches!(
        leader.apply_membership(change.operation_id, stable).await,
        Err(MembershipError::CheckpointRequired(_))
    ));
    let joint = leader.view().await.unwrap().committed;
    assert_eq!(
        joint.voter_sets,
        vec![
            [group.id(0), group.id(1)].into(),
            [group.id(0), group.id(2)].into()
        ]
    );
    let position = joint.revision.unwrap();
    for index in 1..3 {
        group.applied(index, position.index).await;
    }
    (change.operation_id, position)
}

#[tokio::test(start_paused = true)]
async fn retiring_voter_cannot_reserve_in_an_unsealed_joint_transition() {
    // Index 0 is B, index 1 is A, and index 2 is C in [A,B] -> [B,C].
    let group = Group::start_config(review_seed(556), 3, 2, GateMode::Test, true).await;
    let (authority, run, request) = admit_for_promise(&group).await;
    commit_ordinary_grant(&group, authority, run).await;
    // The existing grant can survive a control restart with lease-awareness
    // disabled. The transition that follows therefore carries no seal.
    for gate in &group.gates {
        *gate.seal_key.lock().unwrap() = None;
    }
    let leader = group.node(0);
    let retiring = group.node(1);
    enable_failover_fixture(retiring).await;
    let stable = retiring.reserve_promise(request.clone()).await.unwrap();
    let (operation, joint) = replace_voter_in_joint(&group, authority.membership).await;
    assert!(!retiring.read_control_state().await.unwrap().seal_required);
    let without_keys = retiring.reserve_promise(request.clone()).await.unwrap();
    *group.gates[1].seal_key.lock().unwrap() = Some(control_fixture_keys()[1].clone());
    let keys_without_seal = retiring.reserve_promise(request.clone()).await.unwrap();
    // An older joint entry can leave a newly opted-in voter with a final
    // entry to check. The voter still requires the retiring-list seal.
    let database = retiring.database.clone();
    let admission = database.clone();
    let proof = database.run(move |handle| {
        let tx = &handle.connection;
        let pending = super::super::super::control::control_state(tx)?.pending.unwrap();
        let membership = raft_state(tx, crate::raft::MEMBERSHIP)?.unwrap();
        let tail = crate::raft::durable_tail(tx)?.unwrap();
        let final_entry = transition_entry(&membership, tail, &pending, authority);
        assert!(matches!(&final_entry.payload, Payload::Control(_, effect) if effect.step == MembershipStep::Final));
        super::super::super::membership_seal::admits(&admission, tx, &[final_entry])
    }).await.unwrap();
    assert_eq!(
        proof,
        super::super::super::membership_seal::Admission::Refused
    );
    *group.gates[1].seal_key.lock().unwrap() = None;

    apply_test_membership(leader, operation, joint)
        .await
        .unwrap();
    assert_eq!(
        leader.view().await.unwrap().committed.voter_sets,
        vec![[group.id(0), group.id(2)].into()]
    );
    retiring
        .database
        .run(move |handle| {
            assert!(!holds_target(&handle.connection, request.target)?);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        (stable, without_keys, keys_without_seal),
        (None, None, None)
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn sealed_joint_promise_replies_keep_independent_list_streams() {
    let group = Group::start_config(review_seed(557), 3, 2, GateMode::Test, true).await;
    let (authority, run, mut request) = admit_for_promise(&group).await;
    commit_ordinary_grant(&group, authority, run).await;
    let shared = group.node(0);
    enable_failover_fixture(shared).await;
    replace_voter_in_joint(&group, authority.membership).await;
    assert!(shared.read_control_state().await.unwrap().seal_required);
    let active = shared.applied_promise_scopes().await.unwrap();
    let [old, incoming] = active.as_slice() else {
        panic!("expected two active lists");
    };
    assert_eq!(&request.scope, old);
    let old = request.clone();
    request.scope = incoming.clone();
    assert_eq!(
        shared.reserve_promise(old.clone()).await.unwrap(),
        Some(old.clone())
    );
    assert_eq!(
        shared.reserve_promise(request.clone()).await.unwrap(),
        Some(request.clone())
    );

    loss_clock(&group.gates[0], 100, 11 + LEASE_DURATION_NS);
    shared.refresh_promise_reservations().await.unwrap();
    let mut advanced_old = old;
    advanced_old.challenge = Uuid::from_u128(55_521);
    advanced_old.sent.elapsed_nanos += 1;
    assert_eq!(
        shared.reserve_promise(advanced_old.clone()).await.unwrap(),
        Some(advanced_old)
    );
    assert_eq!(
        shared.reserve_promise(request.clone()).await.unwrap(),
        Some(request.clone())
    );
    assert!(shared
        .update_gate_state(move |state| state.promise_scope_drained(&request.scope))
        .await
        .unwrap());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn execution_bound_promise_refuses_a_stable_three_voter_roster() {
    let group = Group::start(review_seed(558), 3).await;
    let (authority, run, request) = admit_for_promise(&group).await;
    commit_ordinary_grant(&group, authority, run).await;
    enable_seals(&group);
    let store = group.node(0);
    enable_failover_fixture(store).await;
    assert_eq!(store.reserve_promise(request).await.unwrap(), None);
    group.close().await;
}

async fn assert_no_replacement(store: &SqliteStore, request: &PromiseRequest) {
    use crate::replication::{ReplacementObservation, ReplacementStep};
    let execution = request.execution.unwrap();
    let result = store
        .advance_stateless_replacement(execution.node, &mut ReplacementObservation::default())
        .await;
    assert!(matches!(
        result,
        Ok(ReplacementStep::LossNotConfirmed) | Err(StoreError::Unavailable)
    ));
    assert!(store
        .stateless_replacement_receipt(execution.execution_generation)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn restarted_voter_requires_a_seal_until_its_bound_hold_drains() {
    // Exercise both the leader's local preflight and the receiving voter's
    // append preflight. The joint configuration needs both old voters.
    for holder in [0, 1] {
        let mut group = Group::start_config(review_seed(559), 3, 2, GateMode::Test, true).await;
        let (authority, run, request) = admit_for_promise(&group).await;
        commit_ordinary_grant(&group, authority, run).await;
        for index in 0..3 {
            enable_failover_fixture(group.node(index)).await;
        }
        assert_eq!(
            group
                .node(holder)
                .reserve_promise(request.clone())
                .await
                .unwrap(),
            Some(request.clone())
        );
        group.stop(holder).await;
        for gate in &group.gates {
            *gate.seal_key.lock().unwrap() = None;
        }
        group.restart(holder).await;
        assert_eq!(group.leader(usize::MAX).await, 0);
        let leader = group.node(0);
        let intent = MembershipIntent {
            operation_id: Uuid::from_u128(55_523),
            expected_revision: authority.membership,
            change: MembershipChange::Transition {
                voters: [group.id(0), group.id(2)].into(),
                departing: [(group.id(1), DepartingVoter::Remove)].into(),
            },
        };
        let prepared = leader.prepare_membership(intent.clone()).await.unwrap();
        group.applied(holder, prepared.index).await;

        let origin = 100 + holder as u128;
        let first = 20 + LEASE_DURATION_NS;
        loss_clock(&group.gates[holder], origin, first);
        let result = leader
            .apply_membership(intent.operation_id, authority.membership)
            .await;
        if holder == 0 {
            assert_eq!(result, Err(MembershipError::InProgress));
        } else {
            assert_eq!(result, Err(MembershipError::Unavailable));
        }
        assert_eq!(
            leader.view().await.unwrap().committed.voter_sets,
            vec![[group.id(0), group.id(1)].into()]
        );
        assert_no_replacement(leader, &request).await;

        // The first preflight after restart rebases the original hold.
        // Advancing the clock is enough for Raft to drain it on the next append.
        loss_clock(&group.gates[holder], origin, first + LEASE_DURATION_NS + 1);
        let receipt = tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                let revision = leader.view().await.unwrap().committed.revision.unwrap();
                match apply_test_membership(leader, intent.operation_id, revision).await {
                    Ok(receipt) => break receipt,
                    Err(
                        MembershipError::InProgress
                        | MembershipError::Unavailable
                        | MembershipError::StaleRevision,
                    ) => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    Err(error) => panic!("transition refused: {error:?}"),
                }
            }
        })
        .await
        .expect("transition must finish without a manual refresh");
        group.applied(0, receipt.position.index).await;
        assert_eq!(
            leader.view().await.unwrap().committed.voter_sets,
            vec![[group.id(0), group.id(2)].into()]
        );
        group.close().await;
    }
}

fn transition_entry(
    current: &crate::raft::Membership,
    previous_log: LogId,
    pending: &PendingMembership,
    authority: LeaderCommandAuthority,
) -> Entry {
    let (step, members) = super::super::super::control::next_config(
        current,
        &pending.intent.change,
        authority.leader,
    )
    .unwrap();
    Entry {
        log_id: LogId::new(*previous_log.committed_leader_id(), previous_log.index + 1),
        payload: Payload::Control(
            members,
            MembershipEffect {
                operation_id: pending.intent.operation_id,
                intent_position: pending.position,
                previous: Revision::from_log_id(current.log_id().unwrap().to_owned()),
                step,
                seal_required: false,
                domain_effect: None,
                lease_seal: None,
            },
        ),
    }
}

#[tokio::test(start_paused = true)]
async fn voter_reenabled_after_restart_cannot_promise_across_an_unapplied_transition() {
    use openraft::storage::{IOFlushed, RaftLogStorage};
    let mut group = Group::start_config(review_seed(561), 3, 2, GateMode::Test, true).await;
    let (authority, run, request) = admit_for_promise(&group).await;
    commit_ordinary_grant(&group, authority, run).await;
    for index in 0..3 {
        enable_failover_fixture(group.node(index)).await;
        *group.gates[index].seal_key.lock().unwrap() = None;
    }
    let intent = MembershipIntent {
        operation_id: Uuid::from_u128(55_525),
        expected_revision: authority.membership,
        change: MembershipChange::Transition {
            voters: [group.id(0), group.id(2)].into(),
            departing: [(group.id(1), DepartingVoter::Remove)].into(),
        },
    };
    let prepared = group.node(0).prepare_membership(intent).await.unwrap();
    group.applied(1, prepared.index).await;
    let retiring = group.node(1);
    let entries = retiring
        .database
        .run(move |handle| {
            let tx = &handle.connection;
            let pending = super::super::super::control::control_state(tx)?
                .pending
                .unwrap();
            let membership = raft_state(tx, crate::raft::MEMBERSHIP)?.unwrap();
            let tail = crate::raft::durable_tail(tx)?.unwrap();
            let joint = transition_entry(&membership, tail, &pending, authority);
            let Payload::Control(members, _) = &joint.payload else {
                unreachable!()
            };
            let joint_config = crate::raft::Membership::new(Some(joint.log_id), members.clone());
            let final_entry = transition_entry(&joint_config, joint.log_id, &pending, authority);
            Ok(vec![joint, final_entry])
        })
        .await
        .unwrap();
    let joint_index = entries[0].log_id.index;
    let mut backend = crate::raft::Backend(retiring.database.clone());
    for other in [0, 2] {
        group.network.cut(group.id(other), group.id(1), true);
        group.network.cut(group.id(1), group.id(other), true);
    }
    // The old two-voter quorum could already credit these durable appends.
    // The retiring voter has received no commit or apply notification.
    backend.append(entries, IOFlushed::noop()).await.unwrap();
    drop(backend);
    group.stop(1).await;
    *group.gates[1].seal_key.lock().unwrap() = Some(control_fixture_keys()[1].clone());
    let options = group.restart_options(1).await;
    for other in [0, 2] {
        group.network.cut(group.id(other), group.id(1), true);
        group.network.cut(group.id(1), group.id(other), true);
    }
    group.nodes[1] = Some(
        SqliteStore::open_replicated(group.path(1), group.marker(1), options)
            .await
            .unwrap(),
    );
    let retiring = group.node(1);
    assert!(retiring.health().await.unwrap().last_applied.unwrap() < joint_index);
    assert_eq!(
        retiring.applied_promise_scopes().await.unwrap(),
        vec![request.scope.clone()]
    );
    assert_eq!(
        retiring.reserve_promise(request.clone()).await.unwrap(),
        None
    );
    assert_no_replacement(retiring, &request).await;
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn reply_capacity_preserves_live_rows_and_prunes_a_retired_execution() {
    // Use real reply keys and grants across hosts without provisioning 512 VMs.
    const CAPACITY: i64 = 512;
    let group = Group::start(review_seed(560), 2).await;
    let (authority, run, request) = admit_for_promise(&group).await;
    let mut command = run.renew(10, Uuid::from_u128(55_504));
    commit_ordinary_grant(&group, authority, run).await;
    enable_seals(&group);
    let voter = group.node(1);
    enable_failover_fixture(voter).await;
    let fixture = request.clone();
    let (first_key, scoped_key, last_key, first_generation) = voter
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().map_err(sql_error)?;
            let mut reply = fixture;
            let original = reply.execution.unwrap().execution_generation;
            let data: Vec<u8> = tx
                .query_row(
                    "SELECT grant FROM renewal_confirmations WHERE execution_id = ?1",
                    [original.as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            let mut grant: serde_json::Value = crate::database::decode(&data)?;
            let mut keys = Vec::new();
            for offset in 0..CAPACITY {
                let generation = Uuid::from_u128(56_000 + offset as u128);
                let execution = reply.execution.as_mut().unwrap();
                execution.node.node_id = Uuid::from_u128(57_000 + offset as u128);
                execution.execution_generation = generation;
                reply.target = execution.node.into();
                let Command::V2(body) = &mut command;
                let canaveral_domain::Mutation::RenewProtectedExecution { renewal, .. } =
                    &mut body.mutation
                else {
                    unreachable!()
                };
                renewal.execution = *execution;
                grant["command"] = serde_json::to_value(&command).unwrap();
                tx.execute(
                    "INSERT INTO renewal_confirmations VALUES (?1, ?2, ?3)",
                    rusqlite::params![
                        generation.as_bytes().as_slice(),
                        56_000 + offset,
                        encode(&grant)?
                    ],
                )
                .map_err(sql_error)?;
                let key = reply.reply_key().unwrap();
                crate::database::save_raft_state(&tx, &key, &reply)?;
                keys.push(key);
            }
            tx.commit().map_err(sql_error)?;
            Ok((
                keys[0].clone(),
                keys[1].clone(),
                keys.pop().unwrap(),
                Uuid::from_u128(56_000),
            ))
        })
        .await
        .unwrap();

    assert_eq!(voter.reserve_promise(request.clone()).await.unwrap(), None);
    let stale_key = first_key.clone();
    let retired_scope = voter
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().map_err(sql_error)?;
            assert!(raft_state::<PromiseRequest>(&tx, &stale_key)?.is_some());
            assert_eq!(
                tx.execute(
                    "DELETE FROM renewal_confirmations WHERE execution_id = ?1",
                    [first_generation.as_bytes().as_slice()],
                )
                .map_err(sql_error)?,
                1
            );
            // This reply still has its ordinary grant. Only its activation
            // ceased to be current.
            let mut retired = raft_state::<PromiseRequest>(&tx, &scoped_key)?.unwrap();
            let PromiseScope::Activation { activation, .. } = &mut retired.scope else {
                unreachable!()
            };
            activation.leader = Uuid::from_u128(55_526);
            let key = retired.reply_key().unwrap();
            tx.execute("DELETE FROM raft_state WHERE key = ?1", [scoped_key])
                .map_err(sql_error)?;
            crate::database::save_raft_state(&tx, &key, &retired)?;
            tx.commit().map_err(sql_error)?;
            Ok(key)
        })
        .await
        .unwrap();
    assert_eq!(
        voter.reserve_promise(request.clone()).await.unwrap(),
        Some(request)
    );
    voter
        .database
        .run(move |handle| {
            let tx = &handle.connection;
            assert!(raft_state::<PromiseRequest>(tx, &first_key)?.is_none());
            assert!(raft_state::<PromiseRequest>(tx, &retired_scope)?.is_none());
            assert!(raft_state::<PromiseRequest>(tx, &last_key)?.is_some());
            let count: i64 = tx
                .query_row(
                    "SELECT count(*) FROM raft_state WHERE key GLOB 'promise_latest_reply/*'",
                    [],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            assert_eq!(count, CAPACITY - 1);
            Ok(())
        })
        .await
        .unwrap();
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn ordinary_membership_is_legacy_only_for_lease_aware_voters() {
    use super::super::super::{control, membership_seal};
    for managed in [false, true] {
        let group = Group::start_config(review_seed(562), 2, 2, GateMode::Test, managed).await;
        enable_seals(&group);
        let database = group.node(0).database.clone();
        let admission = database.clone();
        let allowed = database
            .run(move |handle| {
                let tx = &handle.connection;
                let membership: crate::raft::Membership =
                    raft_state(tx, crate::raft::MEMBERSHIP)?.unwrap();
                assert_eq!(control::trusted(&membership), managed);
                let members = crate::raft::Voters::new(
                    membership.get_joint_config().clone(),
                    membership
                        .nodes()
                        .map(|(id, member)| (*id, member.clone()))
                        .collect::<BTreeMap<_, _>>(),
                )
                .unwrap();
                let tail = crate::raft::durable_tail(tx)?.unwrap();
                let entry = Entry {
                    log_id: LogId::new(*tail.committed_leader_id(), tail.index + 1),
                    payload: Payload::Membership(members),
                };
                membership_seal::admits(&admission, tx, &[entry])
            })
            .await
            .unwrap();
        let expected = if managed {
            membership_seal::Admission::Refused
        } else {
            membership_seal::Admission::Allowed
        };
        assert_eq!(allowed, expected);
        group.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn sealed_retiring_voter_refuses_a_bound_promise_before_final_apply() {
    let group = Group::start_config(review_seed(563), 3, 2, GateMode::Test, true).await;
    let (authority, run, mut request) = admit_for_promise(&group).await;
    commit_ordinary_grant(&group, authority, run).await;
    let retiring = group.node(1);
    enable_failover_fixture(retiring).await;
    assert_eq!(
        retiring.reserve_promise(request.clone()).await.unwrap(),
        Some(request.clone())
    );
    let (_, joint) = replace_voter_in_joint(&group, authority.membership).await;
    let scopes = retiring.applied_promise_scopes().await.unwrap();
    let cut: super::super::super::membership_seal::Cut =
        serde_json::from_value(serde_json::json!({
            "installation": authority.leader.installation_id,
            "epoch": authority.leader.epoch,
            "revision": joint,
            "retiring": scopes[0],
            "incoming": scopes[1],
        }))
        .unwrap();
    let replica = retiring.replication.as_ref().unwrap();
    assert!(replica
        .seal_local(authority.leader, authority.term, cut.clone())
        .await
        .unwrap()
        .is_none());

    loss_clock(&group.gates[1], 101, 11 + LEASE_DURATION_NS);
    assert!(replica
        .seal_local(authority.leader, authority.term, cut)
        .await
        .unwrap()
        .is_some());
    // A retiring voter with unapplied final membership can still see the
    // old activation and the old execution. Its durable seal closes both
    // fresh challenges and retries in the retiring activation.
    assert_eq!(retiring.applied_promise_scopes().await.unwrap(), scopes);
    assert_eq!(
        retiring.reserve_promise(request.clone()).await.unwrap(),
        None
    );
    request.challenge = Uuid::from_u128(55_524);
    request.sent.elapsed_nanos += 1;
    assert_eq!(retiring.reserve_promise(request).await.unwrap(), None);
    group.close().await;
}
