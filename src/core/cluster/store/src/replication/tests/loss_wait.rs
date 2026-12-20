//! Early installation of the local wait for a fresh loss.
//!
//! The wait in these fixtures is the 105-second policy floor. Each test
//! proposes its first loss only once that wait could be complete, so a loss
//! that had to install its own wait would be refused.

use super::*;

const SECOND: u64 = 1_000_000_000;
const WAIT: u64 = 105 * SECOND;

fn at(origin: u128, elapsed_nanos: u64) -> RenewalInstant {
    RenewalInstant {
        origin: Uuid::from_u128(origin),
        elapsed_nanos,
    }
}

async fn installation(store: &SqliteStore) -> Option<RenewalInstant> {
    store
        .database
        .run(|handle| super::super::loss_history::anchored_installation(&handle.connection))
        .await
        .unwrap()
}

async fn early_group(seed: u64) -> (Group, LeaderCommandAuthority) {
    let (group, authority) = make_loss_group(seed, tempfile::tempdir().unwrap()).await;
    for gate in &group.gates {
        *gate.loss_bounds.lock().unwrap() = Some([Some(2), Some(WAIT), None]);
    }
    (group, authority)
}

/// Refuse at one nanosecond before `start + WAIT` without moving the log or
/// the installation, then admit at `start + WAIT`.
async fn assert_admitted_at(group: &Group, voter: usize, origin: u128, start: u64) {
    let store = group.node(voter);
    let gate = &group.gates[voter];
    let authority = store.leader_command_authority().await.unwrap();
    let command = leader_test_command();
    let before = store.health().await.unwrap().last_applied;
    let installed = installation(store).await;
    loss_clock(gate, origin, start + WAIT - 1);
    assert!(
        store
            .propose_leader_command(authority, command.clone())
            .await
            .is_err(),
        "loss admitted one nanosecond before its wait ended"
    );
    assert_eq!(store.health().await.unwrap().last_applied, before);
    assert_eq!(installation(store).await, installed);
    assert_eq!(
        store.lookup_loss_outcome(command.clone()).await.unwrap(),
        None
    );
    loss_clock(gate, origin, start + WAIT);
    let receipt = store
        .propose_leader_command(authority, command.clone())
        .await
        .unwrap();
    assert!(matches!(
        receipt.outcome,
        Outcome::V1(canaveral_domain::Applied::Session(_))
    ));
    assert_eq!(
        store.lookup_loss_outcome(command).await.unwrap(),
        Some(receipt.outcome)
    );
}

#[tokio::test(start_paused = true)]
async fn early_loss_wait_admits_at_the_last_applied_grant_plus_the_wait() {
    let seed = review_seed(330);
    eprintln!("seed {seed}: install the loss wait before the first loss attempt");
    let (group, authority) = early_group(seed).await;
    let leader = group.node(0);
    let gate = &group.gates[0];
    let lane = leader.replication.as_ref().unwrap();

    loss_clock(gate, 100, 1_000 * SECOND);
    // A real installation still serializes with membership changes.
    {
        let _busy = lane.membership_operation.try_lock().unwrap();
        assert_eq!(
            leader.prepare_loss_wait(authority).await,
            Err(StoreError::Unavailable)
        );
        assert_eq!(installation(leader).await, None);
    }
    leader.prepare_loss_wait(authority).await.unwrap();
    assert_eq!(installation(leader).await, Some(at(100, 1_000 * SECOND)));

    // A follower or a stale token cannot install a wait.
    assert_eq!(
        group.node(1).prepare_loss_wait(authority).await,
        Err(StoreError::Unavailable)
    );
    let mut forged = authority;
    forged.term += 1;
    assert_eq!(
        leader.prepare_loss_wait(forged).await,
        Err(StoreError::Unavailable)
    );
    assert_eq!(installation(leader).await, Some(at(100, 1_000 * SECOND)));

    // The host's last grant applies at 1050 s on the leader's clock.
    loss_clock(gate, 100, 1_050 * SECOND);
    let grant = leader
        .propose_leader_command(authority, heartbeat_fixture(leader, 9_570, "Early wait"))
        .await
        .unwrap();
    let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
    assert_eq!(cutoff.through, grant.applied);
    assert_eq!(cutoff.at, at(100, 1_050 * SECOND));

    // Repeats under the same healthy leadership keep the first installation,
    // including one that runs beside another renewal.
    for now in [1_060, 1_100, 1_150] {
        loss_clock(gate, 100, now * SECOND);
        leader.prepare_loss_wait(authority).await.unwrap();
        assert_eq!(installation(leader).await, Some(at(100, 1_000 * SECOND)));
    }
    let (renewal, prepared) = tokio::join!(
        leader.propose_leader_command(authority, heartbeat_fixture(leader, 9_571, "Early wait")),
        leader.prepare_loss_wait(authority),
    );
    renewal.unwrap();
    prepared.unwrap();
    assert_eq!(installation(leader).await, Some(at(100, 1_000 * SECOND)));
    let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
    assert_eq!(cutoff.at, at(100, 1_150 * SECOND));

    // A healthy repeat does not contend with membership or need another
    // quorum read. The existing installation remains the only evidence.
    {
        let _busy = lane.membership_operation.try_lock().unwrap();
        leader.prepare_loss_wait(authority).await.unwrap();
    }
    assert_eq!(installation(leader).await, Some(at(100, 1_000 * SECOND)));

    // No loss was attempted before this point. The first attempt waits only
    // for the last applied grant, which is later than the installation.
    assert_eq!(*gate.last_loss_cutoff.lock().unwrap(), None);
    assert_admitted_at(&group, 0, 100, 1_150 * SECOND).await;
    assert_eq!(*gate.last_loss_cutoff.lock().unwrap(), Some(cutoff));
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn late_initial_loss_wait_runs_from_its_installation() {
    let seed = review_seed(331);
    eprintln!("seed {seed}: install the loss wait after the last grant");
    let (group, authority) = early_group(seed).await;
    let leader = group.node(0);
    let gate = &group.gates[0];

    loss_clock(gate, 100, 1_000 * SECOND);
    leader
        .propose_leader_command(authority, heartbeat_fixture(leader, 9_572, "Late wait"))
        .await
        .unwrap();
    assert_eq!(installation(leader).await, None);

    loss_clock(gate, 100, 1_050 * SECOND);
    leader.prepare_loss_wait(authority).await.unwrap();
    assert_eq!(installation(leader).await, Some(at(100, 1_050 * SECOND)));

    // The grant's own wait would end at 1105 s. The later installation wins.
    loss_clock(gate, 100, 1_105 * SECOND);
    assert!(leader
        .propose_leader_command(authority, leader_test_command())
        .await
        .is_err());
    assert_admitted_at(&group, 0, 100, 1_050 * SECOND).await;
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn a_new_term_restarts_an_early_loss_wait_in_full() {
    let seed = review_seed(332);
    eprintln!("seed {seed}: an early wait does not survive a change of term");
    let (mut group, first) = early_group(seed).await;
    loss_clock(&group.gates[0], 100, 1_000 * SECOND);
    group.node(0).prepare_loss_wait(first).await.unwrap();
    assert_eq!(
        installation(group.node(0)).await,
        Some(at(100, 1_000 * SECOND))
    );

    group.gates[0]
        .postpone_campaign
        .store(true, Ordering::Release);
    group.gates[1]
        .postpone_campaign
        .store(false, Ordering::Release);
    for peer in [1, 2] {
        group.network.cut(group.id(0), group.id(peer), true);
        group.network.cut(group.id(peer), group.id(0), true);
    }
    assert_eq!(group.leader(0).await, 1, "seed {seed}");
    let second = group.node(1).leader_command_authority().await.unwrap();
    assert_eq!(
        group.node(1).prepare_loss_wait(first).await,
        Err(StoreError::Unavailable)
    );
    for peer in [1, 2] {
        group.network.cut(group.id(0), group.id(peer), false);
        group.network.cut(group.id(peer), group.id(0), false);
    }
    let through = group.node(1).leader_barrier().await.unwrap().through.index;
    group.applied(0, through).await;
    group.gates[1]
        .postpone_campaign
        .store(true, Ordering::Release);
    group.stop(1).await;
    group.gates[0]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(1).await, 0, "seed {seed}");
    let regained = group.node(0).leader_command_authority().await.unwrap();
    assert!(regained.term > second.term);

    // The clock never broke, but the earlier term's installation is void.
    loss_clock(&group.gates[0], 100, 1_200 * SECOND);
    assert_eq!(
        group.node(0).prepare_loss_wait(first).await,
        Err(StoreError::Unavailable)
    );
    group.node(0).prepare_loss_wait(regained).await.unwrap();
    assert_eq!(
        installation(group.node(0)).await,
        Some(at(100, 1_200 * SECOND))
    );
    loss_clock(&group.gates[0], 100, 1_105 * SECOND);
    group.node(0).prepare_loss_wait(regained).await.unwrap_err();
    assert_eq!(installation(group.node(0)).await, None);
    loss_clock(&group.gates[0], 100, 1_210 * SECOND);
    group.node(0).prepare_loss_wait(regained).await.unwrap();
    assert_admitted_at(&group, 0, 100, 1_210 * SECOND).await;
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn restart_and_clock_breaks_restart_an_early_loss_wait_in_full() {
    let seed = review_seed(333);
    eprintln!("seed {seed}: restart, regression and a new clock origin");
    let (mut group, first) = early_group(seed).await;
    let gate = group.gates[0].clone();
    loss_clock(&gate, 100, 1_000 * SECOND);
    group.node(0).prepare_loss_wait(first).await.unwrap();
    loss_clock(&gate, 100, 1_010 * SECOND);
    group
        .node(0)
        .propose_leader_command(first, heartbeat_fixture(group.node(0), 9_573, "Breaks"))
        .await
        .unwrap();

    // Startup discards the anchor, and the next term installs afresh.
    group.stop(0).await;
    loss_clock(&gate, 100, 1_100 * SECOND);
    group.restart(0).await;
    assert_eq!(group.leader(usize::MAX).await, 0, "seed {seed}");
    let leader = group.node(0);
    let next = leader.leader_command_authority().await.unwrap();
    assert!(next.term > first.term);
    assert_eq!(installation(leader).await, None);
    leader.prepare_loss_wait(next).await.unwrap();
    assert_eq!(installation(leader).await, Some(at(100, 1_100 * SECOND)));

    // A regression in the same origin refuses and drops the anchor. Catching
    // up earns nothing: the next call installs at its own sample.
    loss_clock(&gate, 100, 1_050 * SECOND);
    assert_eq!(
        leader.prepare_loss_wait(next).await,
        Err(StoreError::Unavailable)
    );
    assert_eq!(installation(leader).await, None);
    loss_clock(&gate, 100, 1_120 * SECOND);
    leader.prepare_loss_wait(next).await.unwrap();
    assert_eq!(installation(leader).await, Some(at(100, 1_120 * SECOND)));

    // A new clock origin starts a full wait and rebases the grant cutoff.
    loss_clock(&gate, 200, 50 * SECOND);
    leader.prepare_loss_wait(next).await.unwrap();
    assert_eq!(installation(leader).await, Some(at(200, 50 * SECOND)));
    assert_eq!(
        leader.renewal_cutoff().await.unwrap().unwrap().at,
        at(200, 50 * SECOND)
    );
    loss_clock(&gate, 200, 60 * SECOND);
    leader.prepare_loss_wait(next).await.unwrap();
    assert_eq!(installation(leader).await, Some(at(200, 50 * SECOND)));
    assert_admitted_at(&group, 0, 200, 50 * SECOND).await;
    group.close().await;
}
