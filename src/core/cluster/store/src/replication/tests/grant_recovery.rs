use super::*;

const WAIT: u64 = 5;

#[tokio::test(start_paused = true)]
async fn signing_refuses_an_aged_round_or_observed_voter_loss() {
    let (mut group, authority) = make_loss_group(319, tempfile::tempdir().unwrap()).await;
    group.stop(2).await;
    let store = group.node(0);
    let lane = store.replication.as_ref().unwrap();
    let gate = &group.gates[0];
    let grant = store
        .propose_leader_command(
            authority,
            heartbeat_fixture(store, 9_550, "Fresh ReadIndex"),
        )
        .await
        .unwrap();
    let cutoff = store.renewal_cutoff().await.unwrap();
    let from = group.id(1);
    let to = group.id(0);
    let bound = u64::try_from(DEFAULT_RENEWAL_FRESHNESS.as_nanos()).unwrap();

    for (offset, elapsed, lose_reply, expected) in [
        (0, bound, false, Ok(())),
        (1, bound + 1, false, Err(RenewalError::MajorityContactStale)),
        (2, 1, true, Err(RenewalError::MajorityContactStale)),
        (3, 1, false, Ok(())),
    ] {
        let start = 100 + offset * (bound + 2);
        loss_clock(gate, 100, start);
        let result = store
            .sign_renewal_with_check(
                &grant,
                async {
                    if lose_reply {
                        group.network.cut(from, to, true);
                        let reply = lane
                            .rpc(&group.peer(1), Request::Progress, Duration::from_millis(20))
                            .await;
                        group.network.cut(from, to, false);
                        assert!(reply.is_err());
                    }
                    loss_clock(gate, 100, start + elapsed);
                    Ok(())
                },
                |_, _, ()| (),
            )
            .await;
        assert_eq!(
            result, expected,
            "age {elapsed}, observed loss {lose_reply}"
        );
        assert_eq!(store.renewal_cutoff().await.unwrap(), cutoff);
    }
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn signing_samples_clock_and_losses_before_read_index() {
    let (mut group, authority) = make_loss_group(320, tempfile::tempdir().unwrap()).await;
    group.stop(2).await;
    let leader = group.node(0);
    let lane = leader.replication.as_ref().unwrap();
    let gate = &group.gates[0];
    let grant = leader
        .propose_leader_command(
            authority,
            heartbeat_fixture(leader, 9_551, "In-flight ReadIndex"),
        )
        .await
        .unwrap();
    let quorum_peer = group.id(1);
    let issuer = group.id(0);
    let bound = u64::try_from(DEFAULT_RENEWAL_FRESHNESS.as_nanos()).unwrap();

    for (iteration, jump) in [true, false].into_iter().enumerate() {
        let start = 100 + iteration as u64 * (bound + 2);
        loss_clock(gate, 100, start);
        let pause = Pause::default();
        *lane.pause_renewal_read.lock().unwrap() = Some(pause.clone());
        group.network.cut(quorum_peer, issuer, true);
        let (result, ()) = tokio::join!(
            leader.sign_renewal_with_check(
                &grant,
                async {
                    let advance = if jump { bound + 2 } else { 2 };
                    loss_clock(gate, 100, start + advance);
                    Ok(())
                },
                |_, _, ()| (),
            ),
            async {
                pause.entered.notified().await;
                // The only available follower has no reply path yet.
                if jump {
                    loss_clock(gate, 100, start + bound + 1);
                } else {
                    lane.record_renewal_peer_loss(quorum_peer);
                    loss_clock(gate, 100, start + 1);
                }
                group.network.cut(quorum_peer, issuer, false);
                pause.resume.notify_one();
            }
        );
        assert_eq!(
            result,
            Err(RenewalError::MajorityContactStale),
            "forward clock jump: {jump}"
        );
    }
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn signing_with_one_stopped_voter_survives_repeated_reply_cuts() {
    let (mut group, authority) = make_loss_group(321, tempfile::tempdir().unwrap()).await;
    group.stop(2).await;
    let store = group.node(0);
    let lane = store.replication.as_ref().unwrap();
    let gate = &group.gates[0];
    let grant = store
        .propose_leader_command(authority, heartbeat_fixture(store, 9_552, "Flapping voter"))
        .await
        .unwrap();
    gate.renewal_clock_step.store(1, Ordering::Release);
    let follower = group.id(1);
    let leader = group.id(0);
    let stopped = group.id(2);
    let follower_losses = || {
        lane.renewal_peer_losses
            .lock()
            .unwrap()
            .get(&follower)
            .copied()
            .unwrap_or_default()
    };
    let sign = async || {
        sign_after_fixture_quorum(store, authority, async || {
            let before = follower_losses();
            let result = store
                .sign_renewal_with_check(
                    &grant,
                    async {
                        // Only the stopped voter loses contact here. This
                        // must not invalidate an otherwise fresh majority.
                        lane.record_renewal_peer_loss(stopped);
                        Ok(())
                    },
                    |_, _, ()| (),
                )
                .await;
            if result == Err(RenewalError::MajorityContactStale) {
                // A reply dropped during a cut may time out after recovery.
                // Retry only when the live voter's observations also changed.
                assert_ne!(
                    before,
                    follower_losses(),
                    "loss of the stopped voter blocked signing"
                );
            }
            result
        })
        .await;
    };
    for _ in 0..3 {
        for _ in 0..3 {
            sign().await;
        }
        group.network.cut(follower, leader, true);
        assert!(store
            .sign_renewal(&grant, |_, _| panic!("no acknowledging majority"))
            .await
            .is_err());
        group.network.cut(follower, leader, false);
    }
    sign().await;
    group.close().await;
}

/// Every follower's round trip is longer than Openraft's 50 ms default call
/// deadline, as on a routed network with jitter. Under that default no
/// heartbeat or append was acknowledged, so the leader kept its term but
/// could neither confirm ReadIndex nor commit and sign a renewal.
#[tokio::test(start_paused = true)]
async fn delayed_links_keep_fresh_read_index_and_renewal_then_an_isolated_leader_refuses() {
    let voters = 4;
    let (group, authority) = make_loss_group_of(322, voters, tempfile::tempdir().unwrap()).await;
    let store = group.node(0);
    let lane = store.replication.as_ref().unwrap();
    let leader = group.id(0);
    // One-way delays of 30, 45 and 60 ms give round trips of 60, 90 and
    // 120 ms. The quorum of three needs the 90 ms follower.
    let distance = |node: usize| Duration::from_millis([0, 30, 45, 60][node]);
    for from in 0..voters {
        for to in (0..voters).filter(|&to| to != from) {
            let one_way = distance(from) + distance(to);
            group
                .network
                .set_latency(group.id(from), group.id(to), one_way);
        }
    }
    // Calls sent before the delays took effect have finished.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let losses = || {
        lane.renewal_peer_losses
            .lock()
            .unwrap()
            .values()
            .sum::<u64>()
    };
    let lease = Duration::from_millis(crate::raft::LEADER_LEASE_MS);

    group.gates[0]
        .renewal_clock_step
        .store(1, Ordering::Release);
    let before = losses();
    for round in 0..3 {
        let started = tokio::time::Instant::now();
        let barrier = store.leader_barrier().await.expect("fresh ReadIndex");
        assert_eq!(barrier.leader, authority.leader);
        assert!(started.elapsed() < lease, "round {round}: slow ReadIndex");
        let grant = store
            .propose_leader_command(
                authority,
                heartbeat_fixture(store, 9_560 + round, "Delayed links"),
            )
            .await
            .expect("renewal commits over delayed links");
        let evidence = store
            .sign_renewal(&grant, |evidence, _| evidence)
            .await
            .expect("renewal signs with a fresh majority over delayed links");
        assert_eq!(evidence.confirmation, grant.applied);
        assert_eq!(evidence.committing_term, authority.term);
        assert_eq!(evidence.issuer, authority.leader);
    }
    // Every heartbeat and append was answered within its deadline.
    assert_eq!(losses(), before);
    let grant = store
        .propose_leader_command(
            authority,
            heartbeat_fixture(store, 9_570, "Isolated leader"),
        )
        .await
        .unwrap();

    for follower in 1..voters {
        group.network.cut(leader, group.id(follower), true);
        group.network.cut(group.id(follower), leader, true);
    }
    // An isolated leader refuses well within a host's wait for one control
    // endpoint, and signs nothing.
    let refusal = lease + Duration::from_millis(100);
    let started = tokio::time::Instant::now();
    assert!(store.leader_barrier().await.is_err());
    assert!(started.elapsed() <= refusal, "{:?}", started.elapsed());
    let started = tokio::time::Instant::now();
    assert!(store
        .sign_renewal(&grant, |_, _| panic!("no acknowledging majority"))
        .await
        .is_err());
    assert!(started.elapsed() <= refusal, "{:?}", started.elapsed());
    assert!(store
        .propose_leader_command(
            authority,
            heartbeat_fixture(store, 9_571, "Isolated renewal"),
        )
        .await
        .is_err());
    group.close().await;
}

async fn assert_loss_wait(group: &Group, voter: usize, cutoff: RenewalCutoff, start: u64) {
    let store = group.node(voter);
    let gate = &group.gates[voter];
    let authority = store.leader_command_authority().await.unwrap();
    let command = leader_test_command();
    let before = store.health().await.unwrap().last_applied;
    for now in [start, start + WAIT - 1] {
        loss_clock(gate, cutoff.at.origin.as_u128(), now);
        *gate.last_loss_cutoff.lock().unwrap() = None;
        assert!(
            store
                .propose_leader_command(authority, command.clone())
                .await
                .is_err(),
            "premature loss at {now}"
        );
        assert_eq!(*gate.last_loss_cutoff.lock().unwrap(), Some(cutoff));
        assert_eq!(store.health().await.unwrap().last_applied, before);
        assert_eq!(store.oldest_historical_loss_pin().await.unwrap(), None);
        assert_eq!(
            store.lookup_loss_outcome(command.clone()).await.unwrap(),
            None
        );
    }
    loss_clock(gate, cutoff.at.origin.as_u128(), start + WAIT);
    let result = store
        .propose_leader_command(authority, command.clone())
        .await
        .unwrap();
    assert!(matches!(
        result.outcome,
        Outcome::V1(canaveral_domain::Applied::Session(_))
    ));
    assert_eq!(
        store.lookup_loss_outcome(command).await.unwrap(),
        Some(result.outcome)
    );
}

#[tokio::test(start_paused = true)]
async fn loss_wait_restarts_when_a_renewal_check_observes_clock_uncertainty() {
    for (signing, step) in [(false, 0), (true, 0), (true, 1)] {
        for sample in [None, Some(9)] {
            let (group, authority) = make_loss_group(316, tempfile::tempdir().unwrap()).await;
            let leader = group.node(0);
            let gate = &group.gates[0];
            *gate.loss_bounds.lock().unwrap() = Some([Some(2), Some(WAIT), None]);
            let command = heartbeat_fixture(leader, 9_550, "Clock recovery");
            let grant = leader
                .propose_leader_command(authority, command)
                .await
                .unwrap();
            let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
            assert_eq!(cutoff.through, grant.applied);
            assert!(leader
                .propose_leader_command(authority, leader_test_command())
                .await
                .is_err());

            // The loss lane never sees the bad sample directly. Its next
            // read alone would make the original wait appear complete.
            *gate.renewal_instant.lock().unwrap() = sample.map(|elapsed_nanos| RenewalInstant {
                origin: cutoff.at.origin,
                elapsed_nanos,
            });
            if signing {
                // With step one, the ReadIndex check starts below the
                // durable floor but catches up by the second sample.
                gate.renewal_clock_step.store(step, Ordering::Release);
                assert_eq!(
                    leader.sign_renewal(&grant, |_, _| ()).await,
                    Err(RenewalError::ClockUnavailable)
                );
                gate.renewal_clock_step.store(0, Ordering::Release);
            } else {
                assert_eq!(leader.renewal_cutoff().await.unwrap(), None);
            }
            loss_clock(gate, 100, 100);
            assert_eq!(leader.renewal_cutoff().await.unwrap(), Some(cutoff));
            assert_loss_wait(&group, 0, cutoff, 100).await;
            group.close().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn loss_wait_tracks_the_latest_renewal_read_even_above_the_grant_cutoff() {
    let (group, authority) = make_loss_group(317, tempfile::tempdir().unwrap()).await;
    let leader = group.node(0);
    let gate = &group.gates[0];
    *gate.loss_bounds.lock().unwrap() = Some([Some(2), Some(WAIT), None]);
    let command = heartbeat_fixture(leader, 9_550, "Clock observation");
    let grant = leader
        .propose_leader_command(authority, command)
        .await
        .unwrap();
    assert!(leader
        .propose_leader_command(authority, leader_test_command())
        .await
        .is_err());
    loss_clock(gate, 100, 50);
    let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
    assert_eq!(cutoff.through, grant.applied);
    assert_eq!(cutoff.at.elapsed_nanos, 10);
    // 40 is later than the grant and the original installation, but
    // earlier than the observation made on the renewal path.
    // A repeat at 40 cannot establish a lower watermark. Even an
    // immediate recovery to 50 during the proposal must earn no time.
    // The last case starts the quorum read at 50 and first detects
    // the regression at installation, after that read has completed.
    for (start, next, step) in [(40, None, 0), (40, None, 10), (50, Some(40), 10)] {
        loss_clock(gate, 100, start);
        *gate.next_renewal_elapsed.lock().unwrap() = next;
        *gate.last_loss_cutoff.lock().unwrap() = None;
        gate.renewal_clock_step.store(step, Ordering::Release);
        assert!(
            leader
                .propose_leader_command(authority, leader_test_command())
                .await
                .is_err(),
            "counted a clock rollback toward the wait from {start} with step {step}"
        );
        assert_eq!(*gate.next_renewal_elapsed.lock().unwrap(), None);
        assert_eq!(*gate.last_loss_cutoff.lock().unwrap(), None);
        assert_eq!(leader.oldest_historical_loss_pin().await.unwrap(), None);
    }
    gate.renewal_clock_step.store(0, Ordering::Release);
    assert_loss_wait(&group, 0, cutoff, 50).await;
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn loss_wait_restarts_on_progress_failure_or_final_clock_regression() {
    for boundary in ["progress", "final", "concurrent", "cancel"] {
        let (group, authority) = make_loss_group(318, tempfile::tempdir().unwrap()).await;
        let store = group.node(0);
        let gate = &group.gates[0];
        *gate.loss_bounds.lock().unwrap() = Some([Some(2), Some(WAIT), None]);
        let grant = store
            .propose_leader_command(authority, heartbeat_fixture(store, 9_550, "Signing check"))
            .await
            .unwrap();
        let cutoff = store.renewal_cutoff().await.unwrap().unwrap();
        assert!(store
            .propose_leader_command(authority, leader_test_command())
            .await
            .is_err());

        // The checks before and after ReadIndex see 20 and 30. A final
        // sample above 20 can still go backwards relative to the latest
        // observation, including one made by a separate cutoff reader.
        loss_clock(gate, 100, 20);
        gate.renewal_clock_step.store(10, Ordering::Release);
        let (ready, entered) = tokio::sync::oneshot::channel();
        let (release, proceed) = tokio::sync::oneshot::channel();
        let mut signing = Box::pin(store.sign_renewal_with_check(
            &grant,
            async {
                ready.send(()).unwrap();
                proceed.await.unwrap();
                if boundary == "progress" {
                    Err(RenewalError::ClockUnavailable)
                } else {
                    Ok(())
                }
            },
            |_, _, ()| panic!("unexpected grant"),
        ));
        tokio::select! {
            result = &mut signing => panic!("signing ended before the check: {result:?}"),
            result = entered => result.unwrap(),
        }
        if boundary == "concurrent" {
            assert_eq!(store.renewal_cutoff().await.unwrap(), Some(cutoff));
            loss_clock(gate, 100, 35);
        } else {
            loss_clock(gate, 100, 25);
        }
        release.send(()).unwrap();
        if boundary == "cancel" {
            // Dispatch the Raft callback but never collect its response.
            assert!(futures_util::poll!(&mut signing).is_pending());
            store.leader_command_authority().await.unwrap();
            assert_eq!(
                gate.renewal_instant.lock().unwrap().unwrap().elapsed_nanos,
                35
            );
            drop(signing);
        } else {
            assert!(matches!(signing.await, Err(RenewalError::ClockUnavailable)));
        }
        gate.renewal_clock_step.store(0, Ordering::Release);
        assert_loss_wait(&group, 0, cutoff, 100).await;
        group.close().await;
    }
}

#[cfg(unix)]
mod crash {
    use super::*;
    use crate::tests::{Fault, Point};
    use std::os::unix::process::ExitStatusExt;
    use tokio::io::AsyncBufReadExt;

    const SEED: u64 = 315;
    const RECEIVER: usize = 2;

    #[tokio::test]
    async fn follower_apply_child() {
        let Some(parent) = std::env::var_os("CANAVERAL_GRANT_APPLY_DIR") else {
            return;
        };
        let (group, authority) = make_loss_group(SEED, tempfile::tempdir_in(parent).unwrap()).await;
        let leader = group.node(0);
        let first = leader
            .propose_leader_command(authority, heartbeat_fixture(leader, 9_570, "First grant"))
            .await
            .unwrap();
        group.applied(RECEIVER, first.applied.index).await;

        // Commit using voters 0 and 1 before delivering the suffix to 2.
        group.network.cut(group.id(0), group.id(RECEIVER), true);
        let second = leader
            .propose_leader_command(authority, heartbeat_fixture(leader, 9_571, "Second grant"))
            .await
            .unwrap();
        group.applied(1, second.applied.index).await;
        assert_eq!(
            leader.renewal_cutoff().await.unwrap().unwrap().through,
            second.applied
        );
        let point = match std::env::var("CANAVERAL_GRANT_APPLY_POINT")
            .unwrap()
            .as_str()
        {
            "before" => Point::BeforeApplyCommit,
            "after" => Point::AfterApply,
            _ => unreachable!(),
        };
        group
            .node(RECEIVER)
            .database
            .run(move |handle| {
                handle.fault = Some(Fault::Park(point));
                Ok(())
            })
            .await
            .unwrap();
        loss_clock(&group.gates[RECEIVER], 102, 40);
        println!(
            "GRANTS {}",
            serde_json::to_string(&(group.directory.path(), first.applied, second.applied))
                .unwrap()
        );
        group.network.cut(group.id(0), group.id(RECEIVER), false);
        std::future::pending::<()>().await;
    }

    async fn interrupt_follower(point: &str) -> (Group, LogPosition, LogPosition) {
        let parent = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "replication::tests::grant_recovery::crash::follower_apply_child",
                "--nocapture",
            ])
            .env("CANAVERAL_GRANT_APPLY_DIR", parent.path())
            .env("CANAVERAL_GRANT_APPLY_POINT", point)
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let (dir, first, second): (std::path::PathBuf, LogPosition, LogPosition) =
            tokio::time::timeout(TEST_TIMEOUT, async {
                let mut grants = None;
                while let Some(line) = lines.next_line().await.unwrap() {
                    if let Some(record) = line.strip_prefix("GRANTS ") {
                        grants = Some(serde_json::from_str(record).unwrap());
                    }
                    if line == "STORE_CHILD PARKED" {
                        return grants.expect("child parked without reporting the grant positions");
                    }
                }
                panic!("child exited before {point} follower commit");
            })
            .await
            .unwrap();
        child.start_kill().unwrap();
        assert_eq!(child.wait().await.unwrap().signal(), Some(9));
        let group = Group::empty(SEED, 3, GateMode::Test, false, parent);
        for replica in 0..3 {
            std::fs::rename(
                dir.join(replica.to_string()),
                group.directory.path().join(replica.to_string()),
            )
            .unwrap();
            let gate = &group.gates[replica];
            gate.postpone_campaign.store(true, Ordering::Release);
            *gate.loss_subject.lock().unwrap() = Some(LossSubject {
                node_id: Uuid::from_u128(99_400),
                incarnation: 2,
            });
            *gate.loss_bounds.lock().unwrap() = Some([Some(2), Some(WAIT), None]);
            loss_clock(gate, 100 + replica as u128, 50);
        }
        (group, first, second)
    }

    #[tokio::test]
    async fn follower_grant_and_loss_cutoff_recover_together_across_sigkill() {
        for (point, origin) in [("before", 102), ("after", 102), ("after", 302)] {
            let (mut group, first, second) = interrupt_follower(point).await;
            // Inspect the WAL before Raft startup can replay an entry or
            // rebase the local clock. The intent can be in either batch.
            let db = Database::open(
                group.path(RECEIVER),
                crate::database::OpenMode::Existing(group.marker(RECEIVER).into()),
                true,
            )
            .unwrap();
            let (applied, cutoff) = db
                .run(|handle| {
                    let tx = &handle.connection;
                    let (_, cutoff, _) = renewal::loss_cutoff(tx, None, false)?;
                    Ok((
                        crate::raft::last_applied(tx)?.unwrap().index,
                        cutoff.unwrap(),
                    ))
                })
                .await
                .unwrap();
            db.close().await.unwrap();
            assert!(applied >= first.index);
            assert_eq!(applied >= second.index, point == "after");
            assert_eq!(
                cutoff.through,
                if point == "before" { first } else { second }
            );
            assert_eq!(cutoff.at.origin, Uuid::from_u128(102));
            assert_eq!(
                cutoff.at.elapsed_nanos,
                if point == "before" { 10 } else { 40 }
            );

            loss_clock(&group.gates[RECEIVER], origin, 50);
            for voter in [RECEIVER, 0, 1] {
                group.restart(voter).await;
            }
            group.gates[RECEIVER]
                .postpone_campaign
                .store(false, Ordering::Release);
            assert_eq!(group.leader(usize::MAX).await, RECEIVER);
            let store = group.node(RECEIVER);
            let command = heartbeat_fixture(group.node(0), 9_571, "Second grant");
            let restored = store
                .lookup_renewal_confirmation(second.term, &command)
                .await
                .unwrap();
            assert_eq!(restored.applied, second);
            let expected = RenewalCutoff {
                through: second,
                at: RenewalInstant {
                    origin: Uuid::from_u128(origin),
                    elapsed_nanos: if point == "after" && origin == 102 {
                        40
                    } else {
                        50
                    },
                },
            };
            assert_eq!(store.renewal_cutoff().await.unwrap(), Some(expected));
            assert_loss_wait(&group, RECEIVER, expected, 50).await;
            group.close().await;
        }
    }
}
