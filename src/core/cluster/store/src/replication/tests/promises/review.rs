use super::*;
use crate::database::{encode, raft_state, save_raft_state, sql_error};
use canaveral_domain::LEASE_DURATION_NS;

const JOURNAL: &str = "promise_reservations";

async fn hold(group: &Group) -> PromiseRequest {
    authorize(group, 0);
    let promise = request(group, target()).await;
    assert_eq!(
        group
            .node(0)
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap(),
        Some(promise.clone())
    );
    promise
}

#[tokio::test(start_paused = true)]
async fn restart_covers_a_break_seen_only_by_the_previous_session() {
    let mut group = Group::start_with_gate(review_seed(511), 1, GateMode::Test).await;
    let promise = hold(&group).await;
    *group.gates[0].renewal_instant.lock().unwrap() = None;
    group.node(0).renewal_cutoff().await.unwrap();
    group.stop(0).await;
    loss_clock(&group.gates[0], 100, 60);
    group.restart(0).await;

    sample(&group, 0, 100, 60).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    sample(&group, 0, 100, 60 + HOLD - 1).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    sample(&group, 0, 100, 60 + HOLD).await;
    assert!(drained(group.node(0), &promise.scope).await);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn refresh_persists_a_generation_change_at_the_same_watermark() {
    let group = Group::start_with_gate(review_seed(512), 1, GateMode::Test).await;
    let promise = hold(&group).await;
    sample(&group, 0, 100, 20).await;
    *group.gates[0].renewal_instant.lock().unwrap() = None;
    group.node(0).renewal_cutoff().await.unwrap();

    // The watermark, row count and final uncertainty flag stay the same.
    // The re-anchored hold must commit with the new generation.
    sample(&group, 0, 100, 20).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    sample(&group, 0, 100, 20 + HOLD).await;
    assert!(drained(group.node(0), &promise.scope).await);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn absent_and_nil_samples_persist_uncertainty() {
    let nil = RenewalInstant {
        origin: Uuid::nil(),
        elapsed_nanos: 100,
    };
    for (seed, missing) in [(520, None), (521, Some(nil))] {
        let group = Group::start_with_gate(review_seed(seed), 1, GateMode::Test).await;
        authorize(&group, 0);
        let promise = request(&group, target()).await;
        // The first observation cannot infer uncertainty from an older
        // generation, so test the missing-sample branch directly.
        *group.gates[0].renewal_instant.lock().unwrap() = missing;
        assert!(group
            .node(0)
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap()
            .is_none());
        let journal = group
            .node(0)
            .database
            .run(|handle| raft_state::<serde_json::Value>(&handle.connection, JOURNAL))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(journal["uncertain"], true, "{missing:?}");
        assert!(drained(group.node(0), &promise.scope).await);
        group.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn duration_and_journal_capacity_are_enforced_by_the_store() {
    let group = Group::start_with_gate(review_seed(514), 1, GateMode::Test).await;
    let promise = hold(&group).await;
    let store = group.node(0);
    let too_long = PromiseRequest {
        duration_nanos: LEASE_DURATION_NS + 1,
        challenge: Uuid::from_u128(2),
        ..promise.clone()
    };
    assert!(store
        .reserve_legacy_promise_fixture(too_long)
        .await
        .unwrap()
        .is_none());
    // Seed valid active challenges in one transaction to avoid timing hundreds of fsyncs.
    store
        .database
        .run(|handle| {
            let mut journal: serde_json::Value = raft_state(&handle.connection, JOURNAL)?.unwrap();
            let reservations = journal["reservations"].as_array_mut().unwrap();
            let original = reservations[0].clone();
            for index in 1..super::super::super::promises::MAX_RESERVATIONS {
                let mut hold = original.clone();
                hold["request"]["challenge"] =
                    serde_json::to_value(Uuid::from_u128(10_000 + index as u128)).unwrap();
                reservations.push(hold);
            }
            save_raft_state(&handle.connection, JOURNAL, &journal)
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap(),
        Some(promise.clone())
    );
    let next = PromiseRequest {
        duration_nanos: LEASE_DURATION_NS,
        challenge: Uuid::from_u128(3),
        ..promise.clone()
    };
    assert!(store
        .reserve_legacy_promise_fixture(next.clone())
        .await
        .unwrap()
        .is_none());
    assert!(!drained(store, &promise.scope).await);
    sample(&group, 0, 100, 10 + HOLD).await;
    assert_eq!(
        store
            .reserve_legacy_promise_fixture(next.clone())
            .await
            .unwrap(),
        Some(next)
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn a_new_list_only_voter_refuses_a_promise_for_a_pinned_target() {
    let group = Group::start_members(review_seed(515), 4, 3, GateMode::Test).await;
    let joint = interrupt(&group, &group.ids(&[0, 1, 3])).await;
    group.applied(3, joint.index).await;
    authorize(&group, 3);
    let store = group.node(3);
    let configuration = store.view().await.unwrap().committed;
    assert!(!configuration.voter_sets[0].contains(&group.id(3)));
    assert!(configuration.voter_sets[1].contains(&group.id(3)));
    let promise = PromiseRequest {
        scope: PromiseScope::from_configuration(&configuration, 1).unwrap(),
        ..request(&group, target()).await
    };
    let local = group.identities[3];
    let issuer = group.identities[0];
    let subject = promise.target;
    // Joint loss admission belongs to package 12. Exercise the storage
    // step with its already-admitted confirmation and real joint roster.
    store
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().map_err(sql_error)?;
            let prior = crate::raft::last_applied(&tx)?.ok_or(StoreError::Corrupt)?;
            let predecessor =
                persistence::entry_identity_at(&tx, prior)?.ok_or(StoreError::Corrupt)?;
            let id = crate::raft::LogId::new(*prior.committed_leader_id(), prior.index + 1);
            let entry = crate::raft::Entry {
                log_id: id,
                payload: crate::raft::Payload::Normal(Prepared::LeaderConfirmation {
                    intent: predecessor.position,
                    request: Box::new(LeaderCommand {
                        authority: LeaderCommandAuthority {
                            leader: issuer,
                            term: id.committed_leader_id().term,
                            membership: joint,
                        },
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
                HistoricalLossPin { subject, assigned },
            )?;
            tx.commit().map_err(sql_error)?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(store
        .reserve_legacy_promise_fixture(promise.clone())
        .await
        .unwrap()
        .is_none());
    let mut successor = promise.clone();
    successor.target.incarnation += 1;
    assert_eq!(
        store
            .reserve_legacy_promise_fixture(successor.clone())
            .await
            .unwrap(),
        Some(successor)
    );
    let mut unrelated = promise;
    unrelated.target.node_id = Uuid::from_u128(29);
    assert_eq!(
        store
            .reserve_legacy_promise_fixture(unrelated.clone())
            .await
            .unwrap(),
        Some(unrelated)
    );
    group.close().await;
}
