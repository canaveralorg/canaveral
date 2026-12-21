//! Proof 7 with a pending pin, through the genuine admission path only.
//!
//! Two voters: A leads, B follows. Host H1 falls silent and the leader's
//! detector commands make it suspect. A cut lets B issue H1 a real promise,
//! which durably reserves H1 on B. After the heal A's loss wait completes
//! while that reservation is still live, so A appends and pins its own
//! confirmation and B defers it. In a second cut only A is reachable: A
//! refuses H1 and keeps H2, while the unpinned B still promises to H1.
//!
//! The follower-reservation test advances both simulated clocks together
//! and uses no deferral hook. The installed split and its portable check
//! use a separate helper below to defer the follower's confirmation.
use super::*;
use crate::node_enrolment::promise::Request as PromiseRequest;
use canaveral_store::replication::{LossPinSlot, LossPinSummary, LossSubject};

const SECOND: u64 = 1_000_000_000;
/// Long enough for B to lose fresh evidence of the preceding quorum.
const FRESHNESS_LAPSE: Duration = Duration::from_millis(5250);

/// Advance every voter clock to the same reading, as real time would.
fn set_clocks(simulation: &LossVoters, at: u64) {
    for clock in &simulation.now {
        clock.store(at, Ordering::Release);
    }
}

fn loss(row: &canaveral_store::replication::ProtectedHostObservation) -> Command {
    let mutation = Mutation::DeclareProtectedHostLost {
        node: row.node,
        execution: row.execution,
        expected: row.liveness,
        profile_version: 1,
        close_authority: true,
    };
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        if_match: None,
        operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
        mutation,
    })
}

/// Propose the detector's own silence observations until the host is a
/// suspect, as `loss_detector::run` does once per interval.
async fn make_suspect(
    store: &SqliteStore,
    authority: canaveral_store::replication::LeaderCommandAuthority,
    node: NodeActor,
) -> canaveral_store::replication::ProtectedHostObservation {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let row = store
                .loss_detector_state()
                .await
                .unwrap()
                .0
                .into_iter()
                .find(|row| row.node == node)
                .expect("admitted protected host");
            if row.liveness.suspect() {
                break row;
            }
            let mutation = Mutation::ObserveProtectedHostSilence {
                node: row.node,
                execution: row.execution,
                expected: row.liveness,
            };
            store
                .propose_leader_command(
                    authority,
                    Command::V2(CommandV2 {
                        actor: Actor::Internal,
                        at: 0,
                        if_match: None,
                        operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
                        mutation,
                    }),
                )
                .await
                .unwrap();
        }
    })
    .await
    .expect("the silent host did not become a suspect")
}

/// Stage the installed split's pending confirmation with the follower's
/// deferral hook. The portable pair also exercises this after a voter restart.
/// The callers have drained host traffic before restoring the quorum.
pub(super) async fn stage_loss_pin(
    stores: &[Arc<SqliteStore>],
    simulation: &LossVoters,
    index: usize,
    affected: NodeActor,
) -> tokio::task::JoinHandle<()> {
    let writer = &stores[index];
    let authority = writer.leader_command_authority().await.unwrap();
    let suspect = make_suspect(writer, authority, affected).await;
    simulation.defer_confirmation[1 - index].store(true, Ordering::Release);
    // An unsuccessful proposal does not prove that the leader installed its
    // wait. Require the store's own quorum barrier before advancing only this
    // voter's simulated clock. No supervisor or guest clock moves with it.
    writer
        .prepare_loss_wait(authority)
        .await
        .expect("install the current leader's loss wait after the heal");
    assert_eq!(
        writer.loss_pin_summary().await.unwrap(),
        LossPinSummary::default()
    );
    simulation.now[index].fetch_add(4 * LEASE_DURATION_NS, Ordering::AcqRel);
    writer.refresh_promise_reservations().await.unwrap();
    assert_eq!(writer.leader_command_authority().await.unwrap(), authority);
    let command = loss(&suspect);
    let submit = tokio::spawn({
        let writer = writer.clone();
        async move {
            let result = writer.propose_leader_command(authority, command).await;
            eprintln!("pending loss proposal returned {result:?}");
        }
    });
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            // If completion races a read, take a final sample after it.
            let finished = submit.is_finished();
            if let Some(position) = writer.oldest_historical_loss_pin().await.unwrap() {
                let pins = writer.historical_loss_pins(position).await.unwrap();
                assert!(pins.iter().any(|pin| pin.subject == affected.into()));
                assert_eq!(
                    writer.loss_pin_summary().await.unwrap(),
                    LossPinSummary {
                        count: 1,
                        oldest: vec![LossPinSlot {
                            index: position,
                            subject: affected.into()
                        }],
                    }
                );
                break;
            }
            if finished {
                assert_eq!(writer.leader_command_authority().await.unwrap(), authority);
                let current = writer
                    .loss_detector_state()
                    .await
                    .unwrap()
                    .0
                    .into_iter()
                    .find(|row| row.node == affected)
                    .unwrap();
                assert_eq!(
                    current.liveness, suspect.liveness,
                    "contact changed after the heal"
                );
                panic!("loss proposal finished without a durable pending pin");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("durable pending loss pin");
    assert_eq!(
        stores[1 - index].loss_pin_summary().await.unwrap(),
        LossPinSummary::default()
    );
    for store in stores {
        assert!(store
            .recorded_protected_host_loss(affected)
            .await
            .unwrap()
            .is_none());
    }
    submit
}

async fn applied(store: &SqliteStore) -> u64 {
    store.health().await.unwrap().last_applied.unwrap_or(0)
}

#[tokio::test]
async fn follower_reservation_defers_a_real_confirmation_and_pins_only_the_leader() {
    let _cluster = CLUSTER.lock().await;
    let simulation = LossVoters::with_failover(true);
    let (mut voters, stores, network, checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::PromisePair(simulation.clone()),
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let a = elected(&voters, &stores, None).await;
    let b = 1 - a;
    let leader = stores[a].clone();
    let hosts = enrol_renewal_hosts(
        &leader,
        operator,
        &voters[0].ca,
        voters[0].directory.path(),
        &checkpoint,
        2,
    )
    .await;
    let profile = LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredLab,
        evidence: "two-voter pending pin fixture".into(),
        mesh_drain: None,
        executions: hosts
            .iter()
            .map(|(_, _, heartbeat)| {
                (
                    heartbeat.execution.generation,
                    ExecutionLossBounds {
                        slow_host_ppm: 1_000_000,
                        fast_controller_ppm: 1_000_000,
                        stop_host_ns: SECOND,
                        lost_host_ns: 0,
                        initiation_real_ns: 0,
                        controller_error_ns: 0,
                    },
                )
            })
            .collect(),
    };
    let authority = leader.leader_command_authority().await.unwrap();
    let receipt = leader
        .propose_leader_command(
            authority,
            Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 0,
                if_match: None,
                operation: Some(Operation {
                    id: Uuid::from_u128(83_200),
                    fingerprint: Fingerprint::of(b"pending pin timing"),
                }),
                mutation: Mutation::SetLossTimingProfile {
                    profile: Box::new(profile),
                },
            }),
        )
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::V1(Applied::Empty));
    // Both hosts hold ordinary authority at clock reading zero. H1 then
    // renews no more; H2 is the protected bystander.
    admit_grant(&leader, &checkpoint, hosts[0].2).await;
    admit_grant(&leader, &checkpoint, hosts[1].2).await;
    let through = leader.leader_barrier().await.unwrap().through.index;
    for store in &stores {
        wait_applied(std::slice::from_ref(store.as_ref()), through).await;
    }
    for store in &stores {
        assert_eq!(
            store.loss_pin_summary().await.unwrap(),
            LossPinSummary::default()
        );
    }

    let endpoints = [voters[0].address(), voters[1].address()];
    let roots = [
        voters[0].ca.certificate.clone(),
        voters[1].ca.certificate.clone(),
    ];
    let servers: Vec<_> = (0..2)
        .map(|i| voters[i].serve_with(stores[i].clone(), OrdinaryRenewal::LeaseAware))
        .collect();
    let roster = canaverald::control_renewal::renewal_roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let state =
        member::MemberState::vm_pair_fixture(hosts[0].1.clone(), &checkpoint, endpoints.to_vec());
    let (first, second) = tokio::join!(
        member::vm_sessions::promise_exchange(
            &state,
            &hosts[0].0,
            endpoints[0],
            PromiseRequest::Roster
        ),
        member::vm_sessions::promise_exchange(
            &state,
            &hosts[0].0,
            endpoints[1],
            PromiseRequest::Roster
        ),
    );
    let attestations = [
        first.expect("voter 0 roster"),
        second.expect("voter 1 roster"),
    ];
    let scope = VerifiedRoster::verify(&roster, hosts[0].2.policy.duration, &attestations).unwrap();
    let send = |voter: usize, host: usize, heartbeat: Heartbeat| {
        let promise = scope.requests(heartbeat).unwrap().next().unwrap();
        exchange(
            endpoints[voter],
            &roots[voter],
            &hosts[host],
            PromiseRequest::Reserve {
                promise: Box::new(promise),
            },
        )
    };
    let continues = |heartbeat: Heartbeat, evidence: &Signed| {
        scope.deadline(
            heartbeat,
            heartbeat.request.origin.boot,
            Instant(heartbeat.request.sent.0 + 1),
            std::slice::from_ref(evidence),
        ) == Some(Instant(
            heartbeat.request.sent.0 + heartbeat.policy.duration.0,
        ))
    };
    let next = |heartbeat: &mut Heartbeat, after: u64| {
        heartbeat.request.challenge += 1;
        heartbeat.request.sent.0 += after;
    };

    // The leader's detector makes H1 a suspect. Its first loss attempt is
    // not yet due and only anchors the leader's installation at reading 1.
    let node = hosts[0].1.subject.actor();
    let suspect = make_suspect(&leader, authority, node).await;
    let declare = loss(&suspect);
    assert!(leader
        .propose_leader_command(authority, declare.clone())
        .await
        .is_err());
    assert_eq!(
        leader.loss_pin_summary().await.unwrap(),
        LossPinSummary::default()
    );

    // At 70 s H1 can still reach B, which refuses while it has fresh
    // majority contact. A cut then lets B promise and reserve H1 through
    // 70 + 90 + 1 s on its own clock.
    set_clocks(&simulation, 70 * SECOND);
    let mut h1 = hosts[0].2;
    next(&mut h1, 70 * SECOND);
    assert!(matches!(
        send(b, 0, h1).await,
        Reply::Rejected {
            code: ErrorCode::Unavailable
        }
    ));
    split(&network, &voters, true);
    tokio::time::sleep(FRESHNESS_LAPSE).await;
    let reserved = signed(send(b, 0, h1).await);
    assert!(continues(h1, &reserved));
    // The isolated leader keeps its term: pre-vote stops B from raising it.
    // Heal A to B first so B accepts A's term before its next campaign. A
    // symmetric heal usually keeps A too, but in one run B won an election
    // at the heal. B elected then anchors a fresh loss wait that outlasts
    // its own reservation, and holds that target itself, so that order
    // yields no pending pin.
    let (from_a, from_b) = (voters[a].subject.node_id, voters[b].subject.node_id);
    network.cut(from_a, from_b, false);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let health = stores[b].health().await.unwrap();
            if health
                .peer_progress
                .get(&from_a)
                .and_then(|peer| peer.last_contact_age)
                .is_some_and(|age| age < Duration::from_millis(250))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the follower did not accept the leader's term after the heal");
    network.cut(from_b, from_a, false);
    // The same authority survives, and with it the loss installation
    // anchored before the cut.
    assert_eq!(elected(&voters, &stores, None).await, a);
    assert_eq!(leader.leader_command_authority().await.unwrap(), authority);

    // At 110 s A's wait from its installation (90 + 15 s) has elapsed and
    // B's reservation has not. The intent commits; the confirmation pins A
    // and B defers it.
    set_clocks(&simulation, 110 * SECOND);
    let mut proposal = tokio::spawn({
        let leader = leader.clone();
        let declare = declare.clone();
        async move { leader.propose_leader_command(authority, declare).await }
    });
    let pinned = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let summary = leader.loss_pin_summary().await.unwrap();
            if summary.count > 0 {
                break summary;
            }
            if proposal.is_finished() {
                panic!(
                    "the loss proposal ended without a pin: {:?}",
                    (&mut proposal).await
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the leader did not pin its confirmation");
    let subject = LossSubject::from(node);
    let [slot] = pinned.oldest.as_slice() else {
        panic!("expected exactly one pin: {pinned:?}");
    };
    assert_eq!(
        pinned,
        LossPinSummary {
            count: 1,
            oldest: vec![LossPinSlot {
                index: slot.index,
                subject
            }],
        }
    );
    let index = slot.index;
    // B applies the committed intent just before the confirmation and
    // stores neither the confirmation nor a pin.
    tokio::time::timeout(Duration::from_secs(15), async {
        while applied(&stores[b]).await < index - 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the follower did not apply the committed intent");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(applied(&stores[b]).await, index - 1);
    assert_eq!(applied(&leader).await, index - 1);
    assert_eq!(
        stores[b].loss_pin_summary().await.unwrap(),
        LossPinSummary::default()
    );
    assert!(stores[b]
        .historical_loss_pins(index)
        .await
        .unwrap()
        .is_empty());
    assert!(!proposal.is_finished());
    for store in &stores {
        assert!(store
            .recorded_protected_host_loss(node)
            .await
            .unwrap()
            .is_none());
    }

    // Second cut, both hosts reaching only A. A refuses its pinned target
    // and still promises to H2. The unpinned B could still promise to H1.
    split(&network, &voters, true);
    tokio::time::sleep(FRESHNESS_LAPSE).await;
    next(&mut h1, 40 * SECOND);
    assert!(matches!(send(a, 0, h1).await, Reply::Rejected { .. }));
    let mut h2 = hosts[1].2;
    next(&mut h2, 110 * SECOND);
    let kept = signed(send(a, 1, h2).await);
    assert!(continues(h2, &kept));
    let unpinned = signed(send(b, 0, h1).await);
    assert!(continues(h1, &unpinned));
    assert_eq!(leader.loss_pin_summary().await.unwrap(), pinned);
    assert_eq!(
        stores[b].loss_pin_summary().await.unwrap(),
        LossPinSummary::default()
    );
    assert_no_replacement(&stores[0], &hosts).await;
    assert_no_replacement(&stores[1], &hosts).await;
    split(&network, &voters, false);

    proposal.abort();
    let _ = proposal.await;
    drop(leader);
    for (stop, server) in servers {
        stop.send(()).unwrap();
        server.await.unwrap();
    }
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
