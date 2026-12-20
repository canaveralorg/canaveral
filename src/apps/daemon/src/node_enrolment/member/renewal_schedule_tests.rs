//! How one heartbeat round spends its contact budget across control
//! endpoints, against scripted controls that answer after measured delays.
//!
//! The delays come from a real four-voter trial with 30 ± 20 ms of outbound
//! delay on every guest and 2 % random loss. A fresh TCP and mutual TLS
//! connection costs about three round trips, 180 ms. A control spends a median
//! 154 ms on `RenewalReady`, because every renewal request starts with a
//! ReadIndex barrier. A grant runs that barrier, the admission ReadIndex, the
//! intent and confirmation commits and the signing ReadIndex, and took
//! 418–527 ms; refused attempts were still running at 616 ms. One lost segment
//! costs at least the 200 ms minimum retransmission timeout.

use super::*;
use canaveral_supervisor::renewal::{LogId, RenewalGrant};
use std::sync::{Arc, Mutex};

const CONNECTION: Duration = Duration::from_millis(180);
const READY: Duration = Duration::from_millis(180 + 154);
/// The slowest grant work seen in the trial plus one retransmission.
const GRANT: Duration = Duration::from_millis(180 + 616 + 200);
/// A fresh connection and the slowest grant the trial measured, 527 ms.
const MEASURED_GRANT: Duration = Duration::from_millis(180 + 527);

// Each measured delay already includes one TCP and TLS connection.
// Count the real handshake and request read toward that part only. A
// slow loopback connection must still pay the full control work and
// any modelled retransmission after the request arrives.
fn scripted_wait(delay: Duration, elapsed: Duration) -> Duration {
    delay.saturating_sub(elapsed.min(CONNECTION))
}

#[test]
fn the_connection_is_counted_once_without_shortening_control_work() {
    let ms = Duration::from_millis;
    for (delay, work) in [
        (CONNECTION, ms(0)),
        (READY, ms(154)),
        (MEASURED_GRANT, ms(527)),
        (GRANT, ms(616 + 200)),
    ] {
        for elapsed in [ms(0), ms(55), CONNECTION, ms(220), ms(1_500)] {
            let remaining = scripted_wait(delay, elapsed);
            assert_eq!(remaining, CONNECTION.saturating_sub(elapsed) + work);
            assert_eq!(elapsed + remaining, elapsed.max(CONNECTION) + work);
        }
    }
    assert_eq!(scripted_wait(Duration::ZERO, ms(55)), Duration::ZERO);
}

enum Answer {
    Reply(Box<Reply>),
    Grant(u64),
}

fn answer(reply: Reply) -> Answer {
    Answer::Reply(Box::new(reply))
}

enum Step {
    After(Duration, Answer),
    Stall,
    Close,
}

type Script = Arc<dyn Fn(Option<renewal::Attempt>) -> Step + Send + Sync>;

#[derive(Clone, Copy, Debug)]
struct Seen {
    endpoint: usize,
    attempt: Option<(u64, Duration)>,
    at: tokio::time::Instant,
}

struct Controls {
    state: MemberState,
    key: KeyPair,
    heartbeat: Heartbeat,
    clock: BootClock,
    seen: Arc<Mutex<Vec<Seen>>>,
    term: u64,
    addresses: Vec<SocketAddr>,
}

impl Controls {
    /// `count` endpoints of one roster voter, so a scripted hint between them
    /// passes the member's checks. `scripts` builds each endpoint's answers
    /// from the endpoints' addresses, the current term and the voter; `None`
    /// leaves an endpoint that accepts TCP and never completes TLS.
    async fn start(
        count: usize,
        scripts: impl FnOnce(&[SocketAddr], u64, Uuid) -> Vec<Option<Script>>,
    ) -> Self {
        Self::with_stalled_reconnect(count, None, scripts).await
    }

    /// The selected endpoint completes TLS for the probe only.
    async fn with_stalled_reconnect(
        count: usize,
        stall: Option<usize>,
        scripts: impl FnOnce(&[SocketAddr], u64, Uuid) -> Vec<Option<Script>>,
    ) -> Self {
        let super::super::control::renewal_tests::HeartbeatTls {
            listener,
            acceptor,
            mut checkpoint,
            key,
            issued,
            mut heartbeat,
            signer,
        } = super::super::control::renewal_tests::heartbeat_tls().await;
        let clock = BootClock::open().unwrap();
        let (boot, sent) = clock.sample().unwrap();
        heartbeat.request.origin.boot = boot;
        heartbeat.request.sent = sent;
        let mut listeners = vec![listener];
        for _ in 1..count {
            listeners.push(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap());
        }
        let addresses = listeners
            .iter()
            .map(|listener| listener.local_addr().unwrap())
            .collect::<Vec<_>>();
        let voter = *checkpoint.authorities.keys().next().unwrap();
        checkpoint.endpoints.insert(voter, addresses.clone());
        let term = heartbeat.term_floor.max(1) + 1;
        let signer = Arc::new(signer);
        let grant = move |term: u64| {
            let bytes = Message::Grant(RenewalGrant {
                heartbeat,
                issuer: voter,
                renewal: LogId {
                    term,
                    index: heartbeat.policy.roster.index + 1,
                    leader: voter,
                },
                required_revocation: 0,
            })
            .encode()
            .unwrap();
            let signature = signer.sign(&Message::signing_bytes(&bytes)).unwrap();
            Reply::Renewal {
                envelope: STANDARD.encode(bytes),
                signature: STANDARD.encode(signature),
            }
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        for (endpoint, (listener, script)) in listeners
            .into_iter()
            .zip(scripts(&addresses, term, voter))
            .enumerate()
        {
            let (acceptor, seen, grant) = (acceptor.clone(), Arc::clone(&seen), grant.clone());
            tokio::spawn(async move {
                let Some(script) = script else {
                    // Keep the listener: connections complete TCP and stall in TLS.
                    let _held = listener;
                    std::future::pending::<()>().await;
                    return;
                };
                let mut first = true;
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let accepted = tokio::time::Instant::now();
                    if stall == Some(endpoint) && !first {
                        // Hold TCP open without ever answering the TLS handshake.
                        std::future::pending::<()>().await;
                    }
                    first = false;
                    let (acceptor, seen, grant, script) = (
                        acceptor.clone(),
                        Arc::clone(&seen),
                        grant.clone(),
                        Arc::clone(&script),
                    );
                    tokio::spawn(async move {
                        let Ok(mut stream) = acceptor.accept(stream).await else {
                            return;
                        };
                        let Ok(Request::Heartbeat { attempt, .. }) =
                            read_frame(&mut stream, REQUEST_LIMIT).await
                        else {
                            return;
                        };
                        seen.lock().unwrap().push(Seen {
                            endpoint,
                            attempt: attempt.map(|attempt| (attempt.term, attempt.budget())),
                            at: tokio::time::Instant::now(),
                        });
                        let (delay, answer) = match script(attempt) {
                            Step::Stall => std::future::pending().await,
                            Step::Close => return,
                            Step::After(delay, answer) => (delay, answer),
                        };
                        // A control stops waiting once the carried budget runs out.
                        let reply = match attempt.map(renewal::Attempt::budget) {
                            Some(budget) if budget < delay => {
                                tokio::time::sleep(budget).await;
                                renewal::Refused::Unavailable.reply()
                            }
                            _ => {
                                tokio::time::sleep(scripted_wait(delay, accepted.elapsed())).await;
                                match answer {
                                    Answer::Reply(reply) => *reply,
                                    Answer::Grant(term) => grant(term),
                                }
                            }
                        };
                        let _ = write_frame(&mut stream, &reply, REPLY_LIMIT).await;
                    });
                }
            });
        }
        let state = MemberState {
            installation_id: issued.subject.installation_id,
            node_id: issued.subject.node_id,
            endpoints: addresses.clone(),
            authorities: checkpoint.authorities.values().cloned().collect(),
            epoch: initial_epoch(),
            _bundle_revision: 0,
            checkpoint: Some(checkpoint),
            renewal_handoff: None,
            private_key: String::new(),
            pending_mesh_key: None,
            phase: Phase::Active {
                certificate: issued,
            },
        };
        Self {
            state,
            key,
            heartbeat,
            clock,
            seen,
            term,
            addresses,
        }
    }

    /// One round from a fresh worker, its result and how long it took.
    async fn round(
        &self,
        worker: &mut HeartbeatWorker,
    ) -> (Result<HeartbeatReply, ContactFailure>, Duration) {
        let start = tokio::time::Instant::now();
        let result = submit_heartbeat_wire(
            &self.state,
            &self.key,
            self.heartbeat,
            Some(&self.clock),
            worker,
        )
        .await;
        (result, start.elapsed())
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn submissions(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|seen| seen.attempt.is_some())
            .collect()
    }
}

/// A follower that names the voter at `address` as leader after one
/// connection's delay.
fn follower(address: SocketAddr, voter: Uuid) -> Script {
    Arc::new(move |_| {
        Step::After(
            CONNECTION,
            answer(Reply::RenewalRefused {
                reason: renewal::Refused::NotLeader,
                not_submitted: false,
                leader: Some(renewal::LeaderContact { id: voter, address }),
            }),
        )
    })
}

/// A leader that answers a probe after `ready` and grants after `grant`.
fn leader(term: u64, ready: Duration, grant: Duration) -> Script {
    Arc::new(move |attempt| match attempt {
        None => Step::After(ready, answer(Reply::RenewalReady { term })),
        Some(_) => Step::After(grant, Answer::Grant(term)),
    })
}

fn granted(result: &Result<HeartbeatReply, ContactFailure>, term: u64) -> bool {
    matches!(
        result,
        Ok(reply) if matches!(reply.verified.message(), Message::Grant(grant) if grant.renewal.term == term)
    )
}

/// The trial's failure: with four voters every endpoint had a quarter of the
/// budget, 1,187 ms, which the leader path needs whole without loss: a
/// probe, a second connection and the grant's quorum rounds. One retransmission
/// pushed it over, and every follower restarted discovery with even less. The
/// schedule now lets the contact the leader authenticated with `RenewalReady`
/// submit with the rest of the round, less one share for the others.
#[tokio::test]
async fn four_voter_round_grants_when_the_leader_path_outlasts_an_equal_share() {
    let controls = Controls::start(4, |addresses, term, voter| {
        vec![
            Some(follower(addresses[1], voter)),
            Some(leader(term, READY, GRANT)),
            Some(follower(addresses[1], voter)),
            Some(follower(addresses[1], voter)),
        ]
    })
    .await;
    let share = renewal::contact_budget() / 4;
    assert!(
        READY + GRANT > share,
        "the scripted leader path must exceed a quarter"
    );
    let mut worker = HeartbeatWorker::default();
    let (result, elapsed) = controls.round(&mut worker).await;
    let submissions = controls.submissions();
    assert!(
        granted(&result, controls.term),
        "result {:?} after {elapsed:?}, contacts {:?}",
        result.as_ref().err(),
        controls.seen()
    );
    assert!(
        elapsed <= renewal::contact_budget(),
        "round took {elapsed:?}"
    );
    // One submission, at the leader, that carried more than an equal share.
    assert_eq!(submissions.len(), 1, "{submissions:?}");
    assert_eq!(submissions[0].endpoint, 1);
    let (term, budget) = submissions[0].attempt.unwrap();
    assert_eq!(term, controls.term);
    assert!(budget > share, "carried {budget:?}");
    assert!(budget <= renewal::contact_budget() - share);
    // The next round starts with the leader, which the round remembered.
    assert_eq!(worker.preferred, Some(controls.addresses[1]));
}

/// A leader that answered `RenewalReady` and then died must not take the
/// whole round: the share kept back reaches the remaining endpoints, past
/// an endpoint that never completes TLS, to the new leader.
#[tokio::test]
async fn a_leader_that_dies_after_ready_leaves_a_share_for_the_others() {
    let controls = Controls::start(3, |_, term, _| {
        vec![
            Some(
                Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                    None => Step::After(Duration::ZERO, answer(Reply::RenewalReady { term })),
                    Some(_) => Step::Stall,
                }) as Script,
            ),
            None,
            Some(leader(term, Duration::ZERO, Duration::ZERO)),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker::default();
    let (result, elapsed) = controls.round(&mut worker).await;
    assert!(
        granted(&result, controls.term),
        "{:?}",
        result.as_ref().err()
    );
    assert!(
        elapsed <= renewal::contact_budget(),
        "round took {elapsed:?}"
    );
    let share = renewal::contact_budget() / 3;
    let submissions = controls.submissions();
    assert_eq!(
        submissions
            .iter()
            .map(|seen| seen.endpoint)
            .collect::<Vec<_>>(),
        [0, 2]
    );
    // The dead leader's submission ended one share before the round's end.
    let (_, dead) = submissions[0].attempt.unwrap();
    assert!(dead > share && dead <= renewal::contact_budget() - share);
}

/// The leader the round started with answers `RenewalReady` and dies before
/// it grants. Its submission holds the round until one share before the end,
/// and the successor elected in a higher term is the next endpoint. The
/// fallback share is that successor's: an equal part of it for discovery
/// alone left 396 ms for the probe, a second connection and the grant, which
/// need about 1,040 ms at the trial's delays.
#[tokio::test]
async fn a_higher_term_successor_gets_the_fallback_share_after_the_leader_dies() {
    let controls = Controls::start(4, |addresses, term, voter| {
        vec![
            Some(
                Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                    None => Step::After(READY, answer(Reply::RenewalReady { term })),
                    Some(_) => Step::Stall,
                }) as Script,
            ),
            Some(leader(term + 1, READY, MEASURED_GRANT)),
            Some(follower(addresses[1], voter)),
            Some(follower(addresses[1], voter)),
        ]
    })
    .await;
    let share = renewal::contact_budget() / 4;
    assert!(
        READY + MEASURED_GRANT < share,
        "the successor's path must fit the fallback share"
    );
    assert!(
        READY + MEASURED_GRANT > share / 3,
        "the successor's path must outlast its part of the share for discovery"
    );
    let mut worker = HeartbeatWorker::default();
    let (result, elapsed) = controls.round(&mut worker).await;
    let submissions = controls.submissions();
    assert!(
        granted(&result, controls.term + 1),
        "result {:?}, submissions {submissions:?}",
        result.as_ref().err()
    );
    assert!(
        elapsed <= renewal::contact_budget(),
        "round took {elapsed:?}"
    );
    // One submission per leader, each in its own term.
    assert_eq!(
        submissions
            .iter()
            .map(|seen| (seen.endpoint, seen.attempt.unwrap().0))
            .collect::<Vec<_>>(),
        [(0, controls.term), (1, controls.term + 1)]
    );
    // The dead leader kept the fallback share back; the successor used it.
    let (_, dead) = submissions[0].attempt.unwrap();
    assert!(
        dead <= renewal::contact_budget() - share,
        "carried {dead:?}"
    );
    let (_, successor) = submissions[1].attempt.unwrap();
    assert!(successor >= MEASURED_GRANT, "carried {successor:?}");
    assert!(successor < share, "carried {successor:?}");
    // The next round starts with the successor.
    assert_eq!(worker.preferred, Some(controls.addresses[1]));
}

/// The first leader answered Ready but its second TLS connection never
/// completed. No submission reached it. The next endpoint still has the
/// whole fallback share for its higher-term grant.
#[tokio::test]
async fn a_stalled_reconnect_after_ready_preserves_the_successor_share() {
    let controls = Controls::with_stalled_reconnect(4, Some(0), |addresses, term, voter| {
        vec![
            Some(leader(term, READY, MEASURED_GRANT)),
            Some(leader(term + 1, READY, MEASURED_GRANT)),
            Some(follower(addresses[1], voter)),
            Some(follower(addresses[1], voter)),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker::default();
    let (result, elapsed) = controls.round(&mut worker).await;
    let attempts = controls.submissions();
    assert!(granted(&result, controls.term + 1), "{attempts:?}");
    assert!(elapsed <= renewal::contact_budget());
    assert_eq!(controls.seen()[0].endpoint, 0);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].endpoint, 1);
    let (term, budget) = attempts[0].attempt.unwrap();
    assert_eq!(term, controls.term + 1);
    assert!(budget >= MEASURED_GRANT);
    assert_eq!(worker.preferred, Some(controls.addresses[1]));
}

/// A leader whose submission times out may be dead, so the next round does
/// not start with it again.
#[tokio::test]
async fn a_timed_out_submission_forgets_the_preferred_leader() {
    let controls = Controls::start(2, |_, term, _| {
        vec![
            None,
            Some(
                Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                    None => Step::After(Duration::ZERO, answer(Reply::RenewalReady { term })),
                    Some(_) => Step::Stall,
                }) as Script,
            ),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker {
        preferred: Some(controls.addresses[1]),
        ..HeartbeatWorker::default()
    };
    let (result, elapsed) = controls.round(&mut worker).await;
    assert!(result.is_err());
    assert!(elapsed <= renewal::contact_budget() + Duration::from_millis(100));
    assert_eq!(controls.submissions()[0].endpoint, 1);
    assert_eq!(worker.preferred, None);
}

/// A leader reached through a follower's hint and then timed out hands the
/// preference back to that follower, which answered and can name the next
/// leader. Reaching the same leader again in the same term earns it no
/// fallback share and does not restore it either.
#[tokio::test]
async fn a_timed_out_hinted_leader_returns_the_preference_to_its_follower() {
    let controls = Controls::start(2, |addresses, term, voter| {
        vec![
            Some(follower(addresses[1], voter)),
            Some(
                Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                    None => Step::After(Duration::ZERO, answer(Reply::RenewalReady { term })),
                    Some(_) => Step::Stall,
                }) as Script,
            ),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker::default();
    let (result, elapsed) = controls.round(&mut worker).await;
    assert!(result.is_err());
    assert!(elapsed <= renewal::contact_budget() + Duration::from_millis(100));
    let submissions = controls.submissions();
    assert_eq!(
        submissions
            .iter()
            .map(|seen| (seen.endpoint, seen.attempt.unwrap().0))
            .collect::<Vec<_>>(),
        [(1, controls.term), (1, controls.term)]
    );
    assert_eq!(worker.preferred, Some(controls.addresses[0]));
}

/// A deposed leader's refusal moves the round on, and a later leader in a
/// higher term grants. A reply whose term is below the heartbeat's floor or
/// below a term already submitted to is unfresh: it is never submitted to.
#[tokio::test]
async fn deposed_and_unfresh_contacts_do_not_hold_the_round() {
    let controls = Controls::start(3, |_, term, _| {
        let stale = term - 2;
        vec![
            // Deposed between its `RenewalReady` and the proposal.
            Some(
                Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                    None => Step::After(Duration::ZERO, answer(Reply::RenewalReady { term })),
                    Some(_) => Step::After(
                        Duration::ZERO,
                        answer(renewal::Refused::Unavailable.reply()),
                    ),
                }) as Script,
            ),
            // Still claims a term older than one already submitted to.
            Some(leader(stale, Duration::ZERO, Duration::ZERO)),
            Some(leader(term + 1, Duration::ZERO, Duration::ZERO)),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker::default();
    let (result, elapsed) = controls.round(&mut worker).await;
    assert!(
        granted(&result, controls.term + 1),
        "{:?}",
        result.as_ref().err()
    );
    assert!(elapsed <= renewal::contact_budget());
    let submissions = controls.submissions();
    assert_eq!(
        submissions
            .iter()
            .map(|seen| (seen.endpoint, seen.attempt.unwrap().0))
            .collect::<Vec<_>>(),
        [(0, controls.term), (2, controls.term + 1)]
    );
}

/// Two voters without a majority: the voter that can still answer
/// `RenewalReady` stalls on the grant, and the other one cannot serve a
/// barrier. The round still asks the second voter, ends inside the budget and
/// reports a failure that lets the daemon gather promises.
#[tokio::test]
async fn two_voters_without_a_majority_end_the_round_in_time_for_promises() {
    let controls = Controls::start(2, |_, term, _| {
        vec![
            Some(
                Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                    None => Step::After(Duration::ZERO, answer(Reply::RenewalReady { term })),
                    Some(_) => Step::Stall,
                }) as Script,
            ),
            Some(Arc::new(|_| Step::Stall) as Script),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker::default();
    let start = tokio::time::Instant::now();
    let (result, elapsed) = controls.round(&mut worker).await;
    let failure = result.err().expect("no grant without a majority");
    assert!(failure.allows_continuation(), "{failure:?}");
    assert!(elapsed <= renewal::contact_budget() + Duration::from_millis(100));
    let seen = controls.seen();
    let second = seen
        .iter()
        .find(|seen| seen.endpoint == 1)
        .expect("the second voter was never asked");
    let half = renewal::contact_budget() / 2;
    assert!(second.at.duration_since(start) >= half - Duration::from_millis(100));
    assert!(second.at.duration_since(start) < renewal::contact_budget());
}

/// Two voters without a majority, where the second claims a higher term and
/// cannot commit either: the claim earns no time past the round, which
/// still ends inside the budget with a failure that lets the daemon gather
/// promises.
#[tokio::test]
async fn a_higher_term_claim_without_a_majority_still_ends_in_time_for_promises() {
    let controls = Controls::start(2, |_, term, _| {
        let ready_then_stall = move |term: u64| {
            Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                None => Step::After(Duration::ZERO, answer(Reply::RenewalReady { term })),
                Some(_) => Step::Stall,
            }) as Script
        };
        vec![
            Some(ready_then_stall(term)),
            Some(ready_then_stall(term + 1)),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker::default();
    let start = tokio::time::Instant::now();
    let (result, elapsed) = controls.round(&mut worker).await;
    let failure = result.err().expect("no grant without a majority");
    assert!(failure.allows_continuation(), "{failure:?}");
    assert!(elapsed <= renewal::contact_budget() + Duration::from_millis(100));
    let submissions = controls.submissions();
    assert_eq!(
        submissions
            .iter()
            .map(|seen| (seen.endpoint, seen.attempt.unwrap().0))
            .collect::<Vec<_>>(),
        [(0, controls.term), (1, controls.term + 1)]
    );
    let half = renewal::contact_budget() / 2;
    assert!(submissions[1].at.duration_since(start) >= half - Duration::from_millis(100));
    assert!(submissions[1].attempt.unwrap().1 <= half);
    // Neither stalled leader is preferred next round.
    assert_eq!(worker.preferred, None);
}

/// Every endpoint stalls at a different stage, and closes or refuses do not
/// stretch the round either: it ends at the overall budget.
#[tokio::test]
async fn the_round_never_outlasts_its_contact_budget() {
    let controls = Controls::start(4, |addresses, term, voter| {
        vec![
            None,
            Some(
                Arc::new(move |attempt: Option<renewal::Attempt>| match attempt {
                    None => Step::After(READY, answer(Reply::RenewalReady { term })),
                    Some(_) => Step::Stall,
                }) as Script,
            ),
            Some(Arc::new(|_| Step::Close) as Script),
            Some(follower(addresses[1], voter)),
        ]
    })
    .await;
    let mut worker = HeartbeatWorker::default();
    let (result, elapsed) = controls.round(&mut worker).await;
    assert!(result.is_err());
    assert!(
        elapsed <= renewal::contact_budget() + Duration::from_millis(100),
        "round took {elapsed:?}"
    );
    for seen in controls.submissions() {
        assert!(seen.attempt.unwrap().1 <= renewal::contact_budget());
    }
}

#[test]
fn schedule_windows_stay_inside_the_round_and_the_lease() {
    let start = tokio::time::Instant::now();
    let budget = renewal::contact_budget();
    let schedule = ContactSchedule::new(start, budget, 4);
    let share = budget / 4;
    let lease = Duration::from_secs(90);
    // The first endpoint discovers within an equal share and, once a leader
    // answers, submits until one share before the end.
    let first = schedule.window(start, 0, lease).unwrap();
    assert_eq!(first.discovery, start + share);
    assert_eq!(first.submission, start + budget - share);
    // Later endpoints share what is left; the last may use all of it.
    let later = start + budget - share;
    let third = schedule.window(later, 2, lease).unwrap();
    assert_eq!(third.discovery, later + share / 2);
    assert_eq!(third.submission, third.discovery);
    let last = schedule.window(later, 3, lease).unwrap();
    assert_eq!(last.discovery, start + budget);
    assert_eq!(last.submission, start + budget);
    // Nothing is left once the round or the lease is spent.
    assert_eq!(schedule.window(start + budget, 1, lease), None);
    assert_eq!(schedule.window(start, 0, Duration::ZERO), None);
    // A nearly spent lease caps both deadlines.
    let short = Duration::from_millis(300);
    let capped = schedule.window(start, 0, short).unwrap();
    assert_eq!(capped.discovery, start + short / 4);
    assert_eq!(capped.submission, start + short / 4);
    // One endpoint keeps nothing back.
    let single = ContactSchedule::new(start, budget, 1)
        .window(start, 0, lease)
        .unwrap();
    assert_eq!(
        (single.discovery, single.submission),
        (start + budget, start + budget)
    );
    // No window ever ends after the round.
    for tried in 0..6 {
        for elapsed in (0..=budget.as_millis() as u64).step_by(97) {
            let now = start + Duration::from_millis(elapsed);
            if let Some(window) = schedule.window(now, tried, lease) {
                assert!(window.discovery <= window.submission);
                assert!(window.submission <= start + budget);
                assert!(window.discovery > now);
            }
        }
    }
}

#[test]
fn only_a_higher_term_successor_takes_the_fallback_share() {
    let start = tokio::time::Instant::now();
    let budget = renewal::contact_budget();
    let schedule = ContactSchedule::new(start, budget, 4);
    let share = budget / 4;
    let lease = Duration::from_secs(90);
    let end = start + budget;
    let term = 7;
    // Without an earlier submission this round, every leader keeps the
    // ordinary window, which holds one share back.
    let first = schedule.window(start, 0, lease).unwrap();
    assert_eq!(first.submission_deadline(start, term, None), end - share);
    // The leader before it held the round until the fallback share. Only a
    // newly confirmed leader in a higher term may use the share.
    let fallback = end - share;
    let next = schedule.window(fallback, 1, lease).unwrap();
    assert_eq!(next.submission, next.discovery);
    assert_eq!(next.discovery, fallback + share / 3);
    assert!(fallback + READY < next.discovery);
    let ready = fallback + READY;
    assert_eq!(next.submission_deadline(ready, term + 1, Some(term)), end);
    assert_eq!(
        next.submission_deadline(ready, term, Some(term)),
        next.submission
    );
    assert_eq!(
        next.submission_deadline(ready, term - 1, Some(term)),
        next.submission
    );
    assert_eq!(
        next.submission_deadline(ready, term + 1, None),
        next.submission
    );
    // A successor found early keeps the share back for the others while that
    // still leaves it a full share of its own.
    let early = schedule.window(start + share, 1, lease).unwrap();
    let ready = start + share + READY;
    assert_eq!(
        early.submission_deadline(ready, term + 1, Some(term)),
        end - share
    );
    assert!(end - share - ready >= share);
    // At two shares before the end it would not, so it takes the rest.
    let late = end - share * 2;
    let window = schedule.window(late - READY, 1, lease).unwrap();
    assert_eq!(window.submission_deadline(late, term + 1, Some(term)), end);
    // The lease still caps the successor's window.
    let short = Duration::from_millis(300);
    let capped = schedule.window(fallback, 1, short).unwrap();
    assert_eq!(
        capped.submission_deadline(fallback, term + 1, Some(term)),
        fallback + short
    );
}
