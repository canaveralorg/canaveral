use super::*;
mod review;

const TIMING: LossTiming = LossTiming {
    slow_host_ppm: 500_000,
    fast_controller_ppm: 1_000_000,
    stop_host_ns: 2,
    lost_host_ns: 1,
    initiation_real_ns: 2,
    controller_error_ns: 1,
    minimum_wait_ns: HOLD + 1,
};
// ceil(2 * (5 + 2 + 1) + 2 + 1).
const HOLD: u64 = 19;

async fn request(group: &Group, target: LossSubject) -> PromiseRequest {
    let view = group.node(0).view().await.unwrap();
    PromiseRequest {
        target,
        execution: None,
        scope: PromiseScope::from_configuration(&view.committed, 0).unwrap(),
        challenge: Uuid::from_u128(235),
        sent: RenewalInstant {
            origin: Uuid::from_u128(236),
            elapsed_nanos: 50,
        },
        duration_nanos: 5,
    }
}

fn target() -> LossSubject {
    LossSubject {
        node_id: Uuid::from_u128(237),
        incarnation: 2,
    }
}

fn authorize(group: &Group, replica: usize) {
    *group.gates[replica].promise_timing.lock().unwrap() = Some(TIMING);
    loss_clock(&group.gates[replica], 100 + replica as u128, 10);
}

async fn drained(store: &SqliteStore, scope: &PromiseScope) -> bool {
    let scope = scope.clone();
    store
        .update_gate_state(move |state| state.promise_scope_drained(&scope))
        .await
        .unwrap()
}

async fn sample(group: &Group, replica: usize, origin: u128, at: u64) {
    loss_clock(&group.gates[replica], origin, at);
    group
        .node(replica)
        .refresh_promise_reservations()
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn restart_before_reply_and_snapshot_keep_the_receivers_hold() {
    let (mut group, old) = make_loss_group(review_seed(506), tempfile::tempdir().unwrap()).await;
    for replica in [0, 1] {
        authorize(&group, replica);
    }
    let promise = request(&group, target()).await;
    let store = group.node(0);
    let pause = Pause::default();
    *store
        .replication
        .as_ref()
        .unwrap()
        .pause_promise_reply
        .lock()
        .unwrap() = Some(pause.clone());
    tokio::select! {
        reply = store.reserve_legacy_promise_fixture(promise.clone()) => panic!("reply before crash: {reply:?}"),
        seen = tokio::time::timeout(TEST_TIMEOUT, pause.entered.notified()) => seen.unwrap(),
    }
    assert!(!drained(store, &promise.scope).await);
    let synchronous = store
        .database
        .run(|handle| {
            handle
                .connection
                .pragma_query_value(None, "synchronous", |row| row.get::<_, i64>(0))
                .map_err(crate::database::sql_error)
        })
        .await
        .unwrap();
    assert_eq!(synchronous, 2);
    group.stop(0).await;
    group.gates[1]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(usize::MAX).await, 1);
    let successor = group.node(1).leader_command_authority().await.unwrap();
    assert!(successor.term > old.term);

    // Both sides have local holds. A sender's clock and journal never
    // replace or extend the receiver's journal.
    let mut sender = promise.clone();
    sender.target.node_id = Uuid::from_u128(238);
    *group.gates[1].promise_contact_term.lock().unwrap() = Some(old.term);
    assert_eq!(
        group
            .node(1)
            .reserve_legacy_promise_fixture(sender.clone())
            .await
            .unwrap(),
        Some(sender)
    );
    group.restart(0).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    let image = snapshot::build(&group.node(1).database).await.unwrap();
    snapshot::install(&group.node(0).database, image.meta, image.snapshot)
        .await
        .unwrap();
    assert!(!drained(group.node(0), &promise.scope).await);
    sample(&group, 0, 100, 15).await;
    sample(&group, 0, 100, 15 + HOLD - 1).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    sample(&group, 0, 100, 15 + HOLD).await;
    assert!(drained(group.node(0), &promise.scope).await);
    assert!(!drained(group.node(1), &promise.scope).await);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn a_discontinuity_restarts_each_original_hold_and_catch_up_earns_no_time() {
    let mut group = Group::start_with_gate(review_seed(507), 1, GateMode::Test).await;
    authorize(&group, 0);
    let promise = request(&group, target()).await;
    assert_eq!(
        group
            .node(0)
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap(),
        Some(promise.clone())
    );
    sample(&group, 0, 100, 25).await;
    sample(&group, 0, 100, 24).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    group.stop(0).await;
    group.restart(0).await;
    // Even the old elapsed deadline would have passed by this sample.
    sample(&group, 0, 100, 30).await;
    assert!(!drained(group.node(0), &promise.scope).await);

    *group.gates[0].renewal_instant.lock().unwrap() = None;
    group.node(0).refresh_promise_reservations().await.unwrap();
    assert!(group
        .node(0)
        .reserve_legacy_promise_fixture(promise.clone())
        .await
        .unwrap()
        .is_none());
    sample(&group, 0, 100, 57).await;
    assert!(!drained(group.node(0), &promise.scope).await);

    // The renewal path can be the only observer of a continuity break.
    *group.gates[0].renewal_instant.lock().unwrap() = None;
    group.node(0).renewal_cutoff().await.unwrap();
    sample(&group, 0, 100, 80).await;
    assert!(!drained(group.node(0), &promise.scope).await);

    sample(&group, 0, 901, 120).await;
    group.stop(0).await;
    group.restart(0).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    sample(&group, 0, 901, 125).await;
    sample(&group, 0, 901, 125 + HOLD - 1).await;
    assert!(!drained(group.node(0), &promise.scope).await);
    sample(&group, 0, 901, 125 + HOLD).await;
    assert!(drained(group.node(0), &promise.scope).await);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn exact_scope_and_challenge_bind_each_hold_and_fresh_contact_stops_issuance() {
    let group = Group::start_with_gate(review_seed(508), 1, GateMode::Test).await;
    let store = group.node(0);
    let promise = request(&group, target()).await;
    assert!(store
        .reserve_legacy_promise_fixture(promise.clone())
        .await
        .unwrap()
        .is_none());
    authorize(&group, 0);
    let term = store.leader_command_authority().await.unwrap().term;
    *group.gates[0].promise_contact_term.lock().unwrap() = Some(term);
    assert!(store
        .reserve_legacy_promise_fixture(promise.clone())
        .await
        .unwrap()
        .is_none());
    *group.gates[0].promise_contact_term.lock().unwrap() = None;

    let mut configuration = store.view().await.unwrap().committed;
    let mut extra = configuration.peers[&group.identities[0].node_id].clone();
    extra.identity.node_id = Uuid::from_u128(240);
    configuration.voter_sets[0].insert(extra.identity.node_id);
    configuration.peers.insert(extra.identity.node_id, extra);
    let other_scope = PromiseScope::from_configuration(&configuration, 0).unwrap();
    let mut invalid = promise.clone();
    invalid.scope = other_scope.clone();
    assert!(store
        .reserve_legacy_promise_fixture(invalid)
        .await
        .unwrap()
        .is_none());
    let mut invalid = promise.clone();
    invalid.duration_nanos = u64::MAX;
    assert!(store
        .reserve_legacy_promise_fixture(invalid)
        .await
        .unwrap()
        .is_none());
    for invalid in [
        PromiseRequest {
            challenge: Uuid::nil(),
            ..promise.clone()
        },
        PromiseRequest {
            sent: RenewalInstant {
                origin: Uuid::nil(),
                ..promise.sent
            },
            ..promise.clone()
        },
        PromiseRequest {
            target: LossSubject {
                node_id: Uuid::nil(),
                ..promise.target
            },
            ..promise.clone()
        },
        PromiseRequest {
            target: LossSubject {
                incarnation: 0,
                ..promise.target
            },
            ..promise.clone()
        },
        PromiseRequest {
            duration_nanos: 0,
            ..promise.clone()
        },
    ] {
        assert!(store
            .reserve_legacy_promise_fixture(invalid)
            .await
            .unwrap()
            .is_none());
    }
    // The writer remains available while admission holds the authority
    // guard. A promise must still wait for that guard before it can write.
    let guard = store.replication.as_ref().unwrap().authority.lock().await;
    let mut pending = Box::pin(store.reserve_legacy_promise_fixture(promise.clone()));
    tokio::select! {
        biased;
        reply = &mut pending => panic!("promise raced admission: {reply:?}"),
        () = std::future::ready(()) => {}
    }
    let scope = promise.scope.clone();
    assert!(store
        .database
        .run(move |handle| { super::super::promises::scope_drained(&handle.connection, &scope) })
        .await
        .unwrap());
    drop(guard);
    assert_eq!(pending.await.unwrap(), Some(promise.clone()));
    assert!(drained(store, &other_scope).await);

    // A replay of this challenge does not move its hold. A later challenge
    // can chain after ordinary authority has expired, with a different end.
    sample(&group, 0, 100, 15).await;
    assert_eq!(
        store
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap(),
        Some(promise.clone())
    );
    let mut newer = promise.clone();
    newer.duration_nanos += 1;
    assert!(store
        .reserve_legacy_promise_fixture(newer)
        .await
        .unwrap()
        .is_none());
    sample(&group, 0, 100, 10 + HOLD).await;
    assert!(drained(store, &promise.scope).await);
    let mut newer = promise.clone();
    newer.challenge = Uuid::from_u128(239);
    newer.sent.elapsed_nanos += 12;
    assert_eq!(
        store
            .reserve_legacy_promise_fixture(newer.clone())
            .await
            .unwrap(),
        Some(newer)
    );
    *group.gates[0].promise_contact_term.lock().unwrap() = Some(term);
    assert!(store
        .reserve_legacy_promise_fixture(promise.clone())
        .await
        .unwrap()
        .is_none());
    sample(&group, 0, 100, 10 + 2 * HOLD - 1).await;
    assert!(!drained(store, &promise.scope).await);
    sample(&group, 0, 100, 10 + 2 * HOLD).await;
    assert!(drained(store, &promise.scope).await);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn a_shorter_later_round_cannot_shorten_an_earlier_hold() {
    let group = Group::start_members(review_seed(510), 3, 2, GateMode::Test).await;
    for replica in 0..3 {
        authorize(&group, replica);
    }
    let short = request(&group, target()).await;
    assert!(group
        .node(2)
        .reserve_legacy_promise_fixture(short.clone())
        .await
        .unwrap()
        .is_none());
    let long = PromiseRequest {
        duration_nanos: 20,
        challenge: Uuid::from_u128(243),
        ..short.clone()
    };
    assert_eq!(
        group
            .node(0)
            .reserve_legacy_promise_fixture(long.clone())
            .await
            .unwrap(),
        Some(long)
    );
    sample(&group, 0, 100, 30).await;
    assert_eq!(
        group
            .node(0)
            .reserve_legacy_promise_fixture(short.clone())
            .await
            .unwrap(),
        Some(short.clone())
    );
    sample(&group, 0, 100, 30 + HOLD).await;
    assert!(!drained(group.node(0), &short.scope).await);
    // The first hold lasts 30 units longer than the short one.
    sample(&group, 0, 100, 10 + HOLD + 30).await;
    assert!(drained(group.node(0), &short.scope).await);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn holds_defer_loss_and_unresolved_pins_refuse_only_the_target() {
    let (mut group, old) = make_loss_group(review_seed(509), tempfile::tempdir().unwrap()).await;
    for replica in 0..3 {
        authorize(&group, replica);
    }
    let target = group.gates[0].loss_subject.lock().unwrap().unwrap();
    let promise = request(&group, target).await;
    for replica in 0..3 {
        assert_eq!(
            group
                .node(replica)
                .reserve_legacy_promise_fixture(promise.clone())
                .await
                .unwrap(),
            Some(promise.clone())
        );
    }
    let cmd = leader_test_command();
    let leader = group.node(0);
    assert!(leader
        .propose_leader_command(old, cmd.clone())
        .await
        .is_err());
    assert_eq!(leader.oldest_historical_loss_pin().await.unwrap(), None);
    group.stop(0).await;
    group.gates[1]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(usize::MAX).await, 1);
    let leader = group.node(1);
    let next = leader.leader_command_authority().await.unwrap();
    assert!(next.term > old.term);
    sample(&group, 1, 101, 10 + HOLD).await;
    sample(&group, 2, 102, 10 + HOLD - 1).await;
    let proposal = leader.propose_leader_command(next, cmd);
    let unblock = async {
        let mut probes = group.gates[2].prefix_ack.subscribe();
        tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                if let Some(slot) = leader.oldest_historical_loss_pin().await.unwrap() {
                    let before = *probes.borrow_and_update();
                    probes.wait_for(|count| *count > before).await.unwrap();
                    assert_eq!(
                        group.node(2).oldest_historical_loss_pin().await.unwrap(),
                        None
                    );
                    assert!(leader.health().await.unwrap().last_applied < Some(slot));
                    break;
                }
                probes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let mut later = promise.clone();
        later.challenge = Uuid::from_u128(241);
        later.sent.elapsed_nanos += 10;
        assert!(leader
            .reserve_legacy_promise_fixture(later.clone())
            .await
            .unwrap()
            .is_none());
        later.target.node_id = Uuid::from_u128(242);
        assert_eq!(
            leader
                .reserve_legacy_promise_fixture(later.clone())
                .await
                .unwrap(),
            Some(later)
        );
        loss_clock(&group.gates[2], 102, 10 + HOLD);
    };
    let (receipt, ()) = tokio::join!(proposal, unblock);
    assert!(receipt.is_ok());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn committed_cutoff_refuses_promises_only_for_the_exact_incarnation() {
    use canaveral_domain::{
        persistence::{Record, RecordKey, Transaction},
        Actor, CommandV2, Mutation, NodeActor,
    };
    let group = Group::start_with_gate(review_seed(515), 1, GateMode::Test).await;
    authorize(&group, 0);
    let promise = request(&group, target()).await;
    let store = group.node(0);
    let actor = NodeActor {
        node_id: promise.target.node_id,
        incarnation: promise.target.incarnation,
    };
    for close_authority in [false, true] {
        let leader = store.identity().node_id;
        store
            .database
            .run(move |handle| {
                let mutation = Mutation::DeclareProtectedHostLost {
                    node: actor,
                    execution: Uuid::from_u128(238),
                    expected: canaveral_domain::ProtectedHostLiveness {
                        renewal_revision: 0,
                        silent_intervals: 3,
                    },
                    profile_version: 1,
                    close_authority,
                };
                let command = Command::V2(CommandV2 {
                    actor: Actor::Internal,
                    at: 0,
                    if_match: None,
                    operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
                    mutation,
                });
                let record = serde_json::from_value(serde_json::json!({
                    "command": command,
                    "confirmation": { "term": 1, "index": 10, "leader": leader },
                    "provenance": "measured-lab",
                    "evidence": "simulated cutoff",
                }))
                .unwrap();
                let tx = handle
                    .connection
                    .transaction()
                    .map_err(crate::database::sql_error)?;
                let mut rows = crate::records::Rows::new(&tx, None);
                rows.put(
                    RecordKey::ProtectedHostLoss(actor),
                    Record::ProtectedHostLoss(Box::new(record)),
                )?;
                tx.commit().map_err(crate::database::sql_error)?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            store
                .reserve_legacy_promise_fixture(promise.clone())
                .await
                .unwrap(),
            (!close_authority).then(|| promise.clone())
        );
    }
    let mut next = promise;
    next.target.incarnation += 1;
    assert_eq!(
        store
            .reserve_legacy_promise_fixture(next.clone())
            .await
            .unwrap(),
        Some(next)
    );
    group.close().await;
}
