use super::*;
use canaveral_domain::persistence::{Reader, Record};

const WAIT: u64 = LEASE_DURATION_NS + 7;
const FIRST: u64 = WAIT + 20;
const LATEST: u64 = FIRST + 20;

async fn elect(
    group: &Group,
    index: usize,
    previous: LeaderCommandAuthority,
) -> LeaderCommandAuthority {
    group.gates[index]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(usize::MAX).await, index);
    let next = group.node(index).leader_command_authority().await.unwrap();
    assert!(next.term > previous.term);
    assert_eq!(next.membership, previous.membership);
    next
}

// Voter 2 issues both grants. Voter 0 applies them as a follower and
// recovers its own durable cutoff or pending watermark after restart.
async fn grant(
    group: &Group,
    issuer: LeaderCommandAuthority,
    run: ProtectedSequence,
    at: Option<u64>,
) -> (Command, LeaderCommandReceipt) {
    if let Some(now) = at {
        loss_clock(&group.gates[0], 100, now);
    } else {
        *group.gates[0].renewal_instant.lock().unwrap() = None;
    }
    let mut command = run.renew(
        10,
        Uuid::from_u128(run.execution_generation().as_u128() + 20),
    );
    let Command::V2(body) = &mut command;
    let canaveral_domain::Mutation::RenewProtectedExecution {
        committing_term, ..
    } = &mut body.mutation
    else {
        unreachable!()
    };
    *committing_term = issuer.term;
    let store = group.node(2);
    let receipt = store
        .propose_leader_command(issuer, command.clone())
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Applied::Empty.into());
    let position = receipt.applied;
    group.gates[2]
        .renewal_clock_step
        .store(1, Ordering::Release);
    sign_after_fixture_quorum(store, issuer, async || {
        let expected = command.clone();
        store
            .sign_renewal(&receipt, move |proof, applied| {
                assert_eq!(proof.confirmation, position);
                assert_eq!(applied, &expected);
            })
            .await
    })
    .await;
    group.gates[2]
        .renewal_clock_step
        .store(0, Ordering::Release);
    for follower in [0, 1] {
        group.applied(follower, position.index).await;
    }
    assert_eq!(
        group.node(0).renewal_cutoff().await.unwrap(),
        at.map(|elapsed_nanos| RenewalCutoff {
            through: position,
            at: RenewalInstant {
                origin: Uuid::from_u128(100),
                elapsed_nanos
            },
        })
    );
    (command, receipt)
}

async fn entry(store: &SqliteStore, slot: u64) -> EntryIdentity {
    let mut reader = crate::raft::Backend(store.database.clone());
    let entries = reader.try_get_log_entries(slot..=slot).await.unwrap();
    assert_eq!(entries.len(), 1);
    loss_entry_identity(&entries[0])
}

async fn leave_minority(group: &mut Group, authority: LeaderCommandAuthority) -> EntryIdentity {
    for replica in [1, 2] {
        hold_loss(group.node(replica), true).await;
    }
    let lane = group.node(0).replication.as_ref().unwrap().clone();
    let write = tokio::spawn(async move {
        lane.write_leader_command(authority, leader_test_command(), ())
            .await
    });
    for replica in [1, 2] {
        tokio::time::timeout(
            TEST_TIMEOUT,
            group.gates[replica].deferred_suffix.notified(),
        )
        .await
        .unwrap();
    }
    let leader = group.node(0);
    let slot = leader.oldest_historical_loss_pin().await.unwrap().unwrap();
    let old = entry(leader, slot).await;
    assert_uncommitted_pin(group, old).await;
    for replica in [1, 2] {
        let follower = group.node(replica);
        group.applied(replica, slot - 1).await;
        assert_eq!(follower.oldest_historical_loss_pin().await.unwrap(), None);
        let mut reader = crate::raft::Backend(follower.database.clone());
        assert!(reader
            .try_get_log_entries(slot..=slot)
            .await
            .unwrap()
            .is_empty());
    }
    group.stop(0).await;
    assert!(write.await.unwrap().is_err());
    for replica in [1, 2] {
        hold_loss(group.node(replica), false).await;
    }
    old
}

async fn saved(store: &SqliteStore) -> Option<Record> {
    let Command::V2(body) = leader_test_command();
    let key = loss_fixture_key(body.operation.unwrap().id);
    store
        .database
        .snapshot(move |rows| Reader::get(rows, &key))
        .await
        .unwrap()
}

async fn assert_restored(
    store: &SqliteStore,
    expected: &Record,
    grants: &[(Command, LeaderCommandReceipt)],
) {
    assert_eq!(saved(store).await.as_ref(), Some(expected));
    assert_eq!(store.oldest_historical_loss_pin().await.unwrap(), None);
    for (command, receipt) in grants {
        let retained = store
            .lookup_renewal_confirmation(receipt.authority.term, command)
            .await
            .unwrap();
        assert_eq!(retained.applied, receipt.applied);
        assert_eq!(retained.intent, receipt.intent);
        assert_eq!(retained.authority, receipt.authority);
        assert_eq!(retained.outcome, receipt.outcome);
        let Command::V2(body) = command;
        let canaveral_domain::Mutation::RenewProtectedExecution {
            renewal,
            committing_term,
        } = body.mutation
        else {
            unreachable!()
        };
        store
            .database
            .snapshot(move |rows| {
                canaveral_domain::persistence::check_inventory_grant(
                    rows,
                    &renewal,
                    committing_term,
                )
            })
            .await
            .unwrap();
    }
}

fn isolate_writer(group: &Group, cut: bool) {
    for peer in [1, 2] {
        group.network.cut(group.id(0), group.id(peer), cut);
        group.network.cut(group.id(peer), group.id(0), cut);
    }
}

async fn snapshot_boundary(store: &SqliteStore) -> EntryIdentity {
    store
        .database
        .run(|handle| crate::database::raft_state(&handle.connection, snapshot::SNAPSHOT_BOUNDARY))
        .await
        .unwrap()
        .expect("published snapshot boundary")
}

async fn snapshot_and_reopen(
    group: &mut Group,
    expected: &Record,
    grants: &[(Command, LeaderCommandReceipt)],
) {
    // Every voter has released the retained prefix. Advance the log with
    // voter 2 offline, then purge beyond its last applied position so that
    // it must install a snapshot before it can participate again.
    let before = group.node(2).health().await.unwrap().last_applied.unwrap();
    group.stop(2).await;
    let leader = group.node(1);
    assert!(matches!(
        leader.propose(edit(1)).await.unwrap(),
        Outcome::V1(Applied::Resource(_))
    ));
    let marker = leader.leader_barrier().await.unwrap().through.index;
    assert!(marker > before);
    let exact = entry(leader, marker).await;
    publish_and_purge(leader, marker).await;
    assert_eq!(snapshot_boundary(leader).await, exact);
    assert_restored(leader, expected, grants).await;
    loss_clock(&group.gates[2], 102, 500);
    group.restart(2).await;
    group.applied(2, marker).await;
    for reopened in [false, true] {
        if reopened {
            group.stop(2).await;
            group.restart(2).await;
        }
        let receiver = group.node(2);
        let installed = receiver
            .health()
            .await
            .unwrap()
            .snapshot_last_index
            .unwrap();
        assert_eq!(installed, marker);
        assert_eq!(snapshot_boundary(receiver).await, exact);
        let cutoff = receiver.renewal_cutoff().await.unwrap().unwrap();
        assert_eq!(cutoff.through, exact.position);
        assert_eq!(cutoff.at.origin, Uuid::from_u128(102));
        assert_eq!(cutoff.at.elapsed_nanos, 500);
        assert_restored(receiver, expected, grants).await;
    }
}

// A snapshot can retain old grants and the loss result, but cannot restore
// signing authority or elapsed time for another loss proposal.
async fn replay_after_snapshot(
    group: &mut Group,
    previous: LeaderCommandAuthority,
    expected: &Record,
    grants: &[(Command, LeaderCommandReceipt)],
) {
    group.gates[1]
        .postpone_campaign
        .store(true, Ordering::Release);
    group.stop(1).await;
    let restored = elect(group, 2, previous).await;
    group.restart(1).await;
    let store = group.node(2);
    let Record::Receipt { outcome, .. } = expected else {
        unreachable!()
    };
    for (_, receipt) in grants {
        assert_eq!(
            store.sign_renewal(receipt, |_, _| unreachable!()).await,
            Err::<(), _>(RenewalError::ConfirmationUnavailable)
        );
    }
    let command = leader_test_command();
    assert_eq!(
        store
            .lookup_loss_outcome(command.clone())
            .await
            .unwrap()
            .as_ref(),
        Some(outcome)
    );
    let before = store.health().await.unwrap().last_applied;
    for now in [600, 600 + WAIT - 1] {
        loss_clock(&group.gates[2], 102, now);
        assert!(store
            .propose_leader_command(restored, command.clone())
            .await
            .is_err());
        assert_eq!(store.health().await.unwrap().last_applied, before);
        assert_eq!(store.oldest_historical_loss_pin().await.unwrap(), None);
    }
    loss_clock(&group.gates[2], 102, 600 + WAIT);
    let replay = store
        .propose_leader_command(restored, command)
        .await
        .unwrap();
    assert_eq!(&replay.outcome, outcome);
    assert_eq!(replay.applied.term, restored.term);
    assert!(Some(replay.intent.index) > before);
    wait_loss_release(group).await;
    for replica in 0..3 {
        group.applied(replica, replay.applied.index).await;
        assert_restored(group.node(replica), expected, grants).await;
    }
}

async fn recover_writer(
    group: &mut Group,
    initial: LeaderCommandAuthority,
    long: ProtectedSequence,
    short: ProtectedSequence,
    missing: bool,
) -> (LeaderCommandAuthority, [(Command, LeaderCommandReceipt); 2]) {
    for gate in &group.gates {
        *gate.protected_bounds.lock().unwrap() =
            vec![(long.admission, timing(7)), (short.admission, timing(2))];
    }
    let before_election = group.node(0).leader_barrier().await.unwrap().through.index;
    for voter in [1, 2] {
        group.applied(voter, before_election).await;
    }
    group.gates[0]
        .postpone_campaign
        .store(true, Ordering::Release);
    group.stop(0).await;
    let issuer = elect(group, 2, initial).await;
    group.restart(0).await;
    group
        .applied(
            0,
            group.node(2).leader_barrier().await.unwrap().through.index,
        )
        .await;
    let grants = [
        grant(group, issuer, long, Some(FIRST)).await,
        grant(group, issuer, short, (!missing).then_some(LATEST)).await,
    ];
    // When the second grant has no sample, the earlier pending
    // watermark is the last known reading before restart.
    let floor = if missing { FIRST } else { LATEST };
    group.stop(0).await;
    loss_clock(&group.gates[0], 100, floor - WAIT);
    group.restart(0).await;
    group.applied(0, grants[1].1.applied.index).await;
    group.gates[2]
        .postpone_campaign
        .store(true, Ordering::Release);
    group.stop(2).await;
    let origin = elect(group, 0, issuer).await;
    group.restart(2).await;
    let leader = group.node(0);
    group
        .applied(2, leader.leader_barrier().await.unwrap().through.index)
        .await;
    assert_eq!(leader.renewal_cutoff().await.unwrap(), None);
    refused(leader, origin).await;
    if !missing {
        loss_clock(&group.gates[0], 100, FIRST);
        assert_eq!(leader.renewal_cutoff().await.unwrap(), None);
        refused(leader, origin).await;
    }
    loss_clock(&group.gates[0], 100, floor);
    let recovered = leader.renewal_cutoff().await.unwrap().unwrap();
    assert_eq!(recovered.through, grants[1].1.applied);
    assert_eq!(recovered.at.elapsed_nanos, floor);
    refused(leader, origin).await;
    loss_clock(&group.gates[0], 100, floor + WAIT - 1);
    refused(leader, origin).await;
    loss_clock(&group.gates[0], 100, floor + WAIT);
    let bounds = &group.gates[0].protected_bounds;
    let both = bounds.lock().unwrap().clone();
    assert_eq!(both.len(), 2);
    for known in &both {
        *bounds.lock().unwrap() = vec![*known];
        refused(leader, origin).await;
    }
    *bounds.lock().unwrap() = both;
    group.gates[0]
        .postpone_campaign
        .store(true, Ordering::Release);
    (origin, grants)
}

async fn resolve(
    group: &mut Group,
    origin: LeaderCommandAuthority,
    inherit: bool,
) -> (LeaderCommandAuthority, EntryIdentity) {
    let old = if inherit {
        leave_loss_for_successor(group, origin).await
    } else {
        leave_minority(group, origin).await
    };
    assert_eq!(old.position.term, origin.term);
    let slot = old.position.index;
    let successor = elect(group, 1, origin).await;
    let store = group.node(1);
    let barrier = store.leader_barrier().await.unwrap().through;
    assert_eq!(barrier.term, successor.term);
    let command = leader_test_command();
    if inherit {
        assert_eq!(store.renewal_cutoff().await.unwrap(), None);
        assert!(barrier.index > slot);
        let proof = store.loss_commit_evidence(old).await.unwrap().unwrap();
        assert_eq!(proof.committing_term, successor.term);
        assert_eq!(proof.issuer, successor.leader);
        assert!(proof.committed_through.index > slot);
    } else {
        assert_eq!(barrier.index, slot);
        assert_eq!(entry(store, slot).await.position, barrier);
        assert_eq!(
            store.lookup_loss_outcome(command.clone()).await.unwrap(),
            None
        );
        assert_eq!(store.loss_commit_evidence(old).await.unwrap(), None);
    }

    // Inspect the old writer before any traffic from the successor can
    // resolve its pin. Even a majority-stored confirmation has not applied here.
    let options = group.restart_options(0).await;
    isolate_writer(group, true);
    group.nodes[0] = Some(
        SqliteStore::open_replicated(group.path(0), group.marker(0), options)
            .await
            .unwrap(),
    );
    assert_uncommitted_pin(group, old).await;
    let old_writer = group.node(0);
    assert_eq!(
        old_writer.oldest_historical_loss_pin().await.unwrap(),
        Some(slot)
    );
    assert_eq!(entry(old_writer, slot).await, old);
    assert_eq!(saved(old_writer).await, None);
    isolate_writer(group, false);
    group.applied(0, barrier.index).await;
    assert_eq!(old_writer.oldest_historical_loss_pin().await.unwrap(), None);
    let store = group.node(1);
    let resolved = if inherit {
        assert_eq!(entry(old_writer, slot).await, old);
        old
    } else {
        assert_eq!(saved(old_writer).await, None);
        assert_eq!(entry(old_writer, slot).await, entry(store, slot).await);
        assert_eq!(old_writer.loss_commit_evidence(old).await.unwrap(), None);
        assert_eq!(old_writer.assigned_configuration(old).await.unwrap(), None);
        loss_clock(&group.gates[1], 101, 100);
        refused(store, successor).await;
        loss_clock(&group.gates[1], 101, 100 + WAIT - 1);
        refused(store, successor).await;
        loss_clock(&group.gates[1], 101, 100 + WAIT);
        let retry = store
            .propose_leader_command(successor, command.clone())
            .await
            .unwrap();
        assert!(retry.intent.index > slot);
        assert_eq!(retry.applied.index, retry.intent.index + 1);
        assert_eq!(retry.applied.term, successor.term);
        assert_eq!(store.loss_commit_evidence(old).await.unwrap(), None);
        let exact = entry(store, retry.applied.index).await;
        let proof = store.loss_commit_evidence(exact).await.unwrap().unwrap();
        assert_eq!(proof.committing_term, successor.term);
        assert_eq!(proof.issuer, successor.leader);
        exact
    };
    (successor, resolved)
}

async fn replay(inherit: bool, missing: bool) {
    let (mut group, initial, short, long, ordinary) = placed_group().await;
    let before = execution(group.node(0), ordinary).await;
    let (origin, grants) = recover_writer(&mut group, initial, long, short, missing).await;
    let (successor, resolved) = resolve(&mut group, origin, inherit).await;
    let store = group.node(1);
    let command = leader_test_command();
    let outcome = store
        .lookup_loss_outcome(command.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(outcome, Outcome::V1(Applied::Session(_))));
    let Command::V2(body) = command;
    let evidence = LossApplyEvidence {
        installation_id: successor.leader.installation_id,
        epoch: successor.leader.epoch,
        membership: successor.membership,
        subject: LossSubject {
            node_id: ordinary.node().node_id,
            incarnation: ordinary.node().incarnation,
        },
        operation_id: body.operation.unwrap().id,
        intent: entry(store, resolved.position.index - 1).await,
        confirmation: resolved,
    };
    let expected = Record::Receipt {
        at: body.at,
        fingerprint: loss_fixture_fingerprint(&evidence, body.at).unwrap(),
        outcome,
    };
    wait_loss_release(&group).await;
    for replica in 0..3 {
        group.applied(replica, resolved.position.index).await;
        assert_restored(group.node(replica), &expected, &grants).await;
    }
    assert_eq!(execution(store, ordinary).await, before);
    snapshot_and_reopen(&mut group, &expected, &grants).await;
    replay_after_snapshot(&mut group, successor, &expected, &grants).await;
    assert_eq!(execution(group.node(2), ordinary).await, before);
    group.converge(2).await;
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn protected_loss_inherits_the_exact_confirmation_after_restart() {
    for missing in [false, true] {
        replay(true, missing).await;
    }
}

#[tokio::test(start_paused = true)]
async fn protected_loss_overwrites_then_retries_after_restart() {
    for missing in [false, true] {
        replay(false, missing).await;
    }
}
