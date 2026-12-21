//! Phase 1 proofs 4 and 5 on the supervisor-process harness: the host half.
//! A host's real supervisor, in its own process, keeps a running guest while
//! Control loses its leader.
//!
//! Control is the four-voter lab of [`start_four_voter_lab`]; the host takes
//! the harness's own path (see [`super::exercise`]). Control authorizes the
//! first lease from the original leader, waits until every voter has applied
//! it, then drops one direction of that leader's Raft traffic
//! ([`Cut::OneWay`]) while the guest runs. A successor is elected in a higher
//! term and the old leader steps down. The supervisor's next heartbeat,
//! its own challenge for the same execution, goes first to the old leader,
//! which refuses it and signs nothing. Only then does the elected leader
//! renew exactly that heartbeat over the real mTLS listener: the grant is
//! committed in the new term and applied by all four voters. The host is told
//! the issuer and term to expect, checks them in the grant it accepts, and
//! then keeps its tick withheld until the renewed deadline halts the guest.
//!
//! Once that renewal has reached the driver, the supervisor sends a second
//! challenge of its own. Control heals the first cut, cuts the successor off
//! in both directions and waits for another election. The deposed successor
//! refuses the heartbeat and signs nothing. Control records the refusal,
//! sends no grant and closes its half of the transport. The
//! supervisor sees no later grant. The deadline of the first renewal stays
//! armed unchanged, the same generation runs past the first lease, and the
//! driver halts it at the once-renewed deadline. The stop is reported to the
//! current leader after the second cut is healed.
//!
//! The Apple driver adds nothing here but [`Elected`]: the same real guest, the
//! protected deadline checks of `apple_tests.rs` and the boot clock, never a
//! simulated one. Fixed `APPLE_ELECTION` lines on standard error carry boot
//! nanoseconds, voter indexes, terms and log positions. They carry no keys.
use super::*;

/// What the host must find in the grant it accepts, sent before the grant.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct Succession {
    issuer: Uuid,
    term: u64,
}

impl Succession {
    pub(super) fn assert_grant(self, grant: canaveral_supervisor::renewal::RenewalGrant) {
        assert_eq!(grant.issuer, self.issuer, "wrong issuer of the renewal");
        assert_eq!(grant.renewal.leader, self.issuer);
        assert_eq!(grant.renewal.term, self.term, "wrong term of the renewal");
        // The child already matched the signed heartbeat to its own request.
        // Its term floor is independent of Control's expected term.
        assert!(grant.renewal.term > grant.heartbeat.term_floor);
    }

    /// The supervisor's second challenge, after the grant of this succession:
    /// the same execution and origin, a later request, and the term of that
    /// grant as its floor.
    pub(super) fn assert_next(self, granted: Heartbeat, next: Heartbeat) {
        assert_eq!(next.execution, granted.execution);
        assert_eq!(next.request.origin, granted.request.origin);
        assert_eq!(next.policy, granted.policy);
        assert!(next.request.challenge > granted.request.challenge);
        assert!(next.request.sent > granted.request.sent);
        assert_eq!(next.term_floor, self.term, "the floor is the granted term");
    }
}

/// The supervisor's side of the second challenge: Control answers nothing and
/// closes its half of the transport, so no grant ever follows.
pub(super) async fn no_later_grant(channel: &mut UnixStream) {
    let read = tokio::time::timeout(SETUP + DEADLINE, channel.read(&mut [0]))
        .await
        .expect("Control neither refused nor closed after the second challenge")
        .unwrap();
    assert_eq!(read, 0, "a later grant followed the second challenge");
}

/// The host's side of the exchange: the expected issuer and term, which must
/// name another voter of the checkpoint than the leader of the first lease.
pub(super) async fn expectation(
    channel: &mut UnixStream,
    checkpoint: &Checkpoint,
    controller: NodeActor,
) -> Succession {
    let next: Succession = tokio::time::timeout(SETUP, read_frame(channel, REQUEST_LIMIT))
        .await
        .expect("Control named no successor")
        .unwrap();
    assert_ne!(
        next.issuer, controller.node_id,
        "the renewal must not come from the leader that was cut off"
    );
    assert!(
        checkpoint
            .voter_sets
            .iter()
            .any(|voters| voters.contains(&next.issuer)),
        "the successor is not a voter of the checkpoint"
    );
    next
}

/// Any guest of the harness, renewed by a successor leader.
pub(super) struct Elected<G>(G);

impl<G: Guest> Guest for Elected<G> {
    const COMPLETION_HOST_NS: u64 = G::COMPLETION_HOST_NS;
    const SUCCESSION: bool = true;

    type Backend = G::Backend;

    fn scratch_parent() -> std::path::PathBuf {
        G::scratch_parent()
    }

    fn setup(root: &Path, installation: Uuid) -> (Self, Self::Backend, VmSpec) {
        let (guest, driver, spec) = G::setup(root, installation);
        (Self(guest), driver, spec)
    }

    fn before_renewal(&self, driver: &Self::Backend, run: &RunRef, first: Deadline) -> Option<u64> {
        self.0.before_renewal(driver, run, first)
    }

    fn after_disconnect(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl FnOnce() -> Observation,
    ) -> Option<NativeHalt> {
        let halt = self
            .0
            .after_disconnect(driver, run, first, renewed, observe);
        report_halt(run, first, renewed, &halt);
        halt
    }

    fn before_second_request(&self, driver: &Self::Backend) {
        self.0.before_second_request(driver);
    }

    fn after_succession(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        let halt = self
            .0
            .after_succession(driver, run, first, renewed, observe);
        report_halt(run, first, renewed, &halt);
        halt
    }

    fn after_extension(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        ordinary: Deadline,
        extended: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        self.0
            .after_extension(driver, run, ordinary, extended, observe)
    }

    fn live_beyond(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        window: Deadline,
        before: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<u64> {
        self.0.live_beyond(driver, run, window, before, observe)
    }

    fn halt_at(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        armed: Deadline,
        running: Option<u64>,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        self.0.halt_at(driver, run, armed, running, observe)
    }
}

fn report_halt(run: &RunRef, first: Deadline, renewed: Deadline, halt: &Option<NativeHalt>) {
    if let Some(halt) = halt {
        eprintln!(
            "APPLE_ELECTION phase=halt generation={} first_due_ns={} renewed_due_ns={} complete_by_ns={} running_ns={} proof_seen_ns={} stopped_seen_ns={}",
            run.generation,
            first.due.0,
            renewed.due.0,
            renewed.complete_by.0,
            halt.running_ns,
            halt.halt_record_ns,
            halt.stopped_ns
        );
    }
}

#[test]
fn separate_supervisor_renews_from_the_elected_leader_after_a_one_way_raft_cut() {
    exercise::<Elected<Portable>>(
        "election::separate_supervisor_renews_from_the_elected_leader_after_a_one_way_raft_cut",
        false,
    );
}

/// Inputs as for the Apple renewal case; see [`super::apple`].
#[cfg(all(target_os = "macos", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Apple silicon Mac, a pre-signed helper and pinned guest media"]
fn separate_supervisor_echoes_past_the_first_lease_after_an_elected_leader_renews_then_confirms_apple_framework_stop(
) {
    exercise::<Elected<super::apple::Apple>>(
        "election::separate_supervisor_echoes_past_the_first_lease_after_an_elected_leader_renews_then_confirms_apple_framework_stop",
        true,
    );
}

/// The parent already holds `CLUSTER` when it starts the supervisor.
/// `native` selects the `APPLE_ELECTION` lines.
pub(super) async fn control(stream: &mut UnixStream, native: bool) -> Option<String> {
    let FourVoterLab {
        voters,
        stores,
        network,
        old,
        checkpoint,
        mut source,
        issued,
        work,
        listeners,
        lanes,
        addresses,
        ..
    } = start_four_voter_lab().await;
    let clock = BootClock::open().unwrap();
    let note = |phase: &str, detail: String| {
        if native {
            let (_, now) = clock.sample_non_decreasing().unwrap();
            eprintln!("APPLE_ELECTION phase={phase} boot_ns={} {detail}", now.0);
        }
    };
    let roster = roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let authority = stores[old].leader_command_authority().await.unwrap();
    let subject = source.subject;
    let mut partition = Partition {
        old,
        voters: &voters,
        stores: &stores,
        network: &network,
        endpoint: addresses[old],
        source: (&source.key, &issued),
        lane: &lanes[old],
        checkpoint: &checkpoint,
        authority,
        roster: &roster,
    };

    // The first lease comes from the original leader.
    send(
        stream,
        &Setup {
            work,
            subject,
            controller: voters[old].subject.actor(),
            checkpoint: checkpoint.clone(),
        },
    )
    .await;
    let claim: VmClaim = read_frame(stream, REQUEST_LIMIT).await.unwrap();
    assert_eq!(claim.work, work);
    let reply = source.authorize_with_quorum(&stores[old], claim).await;
    send(stream, &reply).await;
    let admitted = admission_for_execution(&stores[old], claim.heartbeat.execution.generation)
        .await
        .expect("the leader committed the admission before it granted");
    // Every voter has the admission and the grant before the cut.
    partition.wait_for_replicas().await;

    // Cut the old leader's outgoing Raft traffic. Its host's next challenge,
    // the supervisor's own, is the real heartbeat the old leader must refuse.
    note(
        "cut",
        format!("old_voter={old} old_term={}", authority.term),
    );
    let (new, request) = partition
        .refuse_with(Cut::OneWay, claim.heartbeat, admitted, work, async || {
            let request: Heartbeat =
                tokio::time::timeout(SETUP + DEADLINE, read_frame(stream, REQUEST_LIMIT))
                    .await
                    .expect("the supervisor sent no heartbeat")
                    .unwrap();
            note(
                "request",
                format!(
                    "sent_ns={} term_floor={}",
                    request.request.sent.0, request.term_floor
                ),
            );
            request
        })
        .await;
    assert_eq!(request.execution, claim.heartbeat.execution);
    let elected = stores[new].leader_command_authority().await.unwrap();
    assert!(elected.term > authority.term);
    assert_eq!(elected.membership, authority.membership);
    assert_ne!(new, old);
    note(
        "refused",
        format!(
            "old_voter={old} old_term={} new_voter={new} new_term={}",
            authority.term, elected.term
        ),
    );

    // Heal the cut so that all four voters can apply the grant, then let the
    // elected leader renew the very heartbeat the old leader refused.
    partition.split(&[]);
    partition.old = new;
    partition.endpoint = addresses[new];
    partition.lane = &lanes[new];
    partition.authority = elected;
    let reply = partition.renew_over_wire(request, admitted).await;
    let Reply::Renewal { envelope, .. } = &reply else {
        unreachable!("renew_over_wire returns only grants")
    };
    let Message::Grant(grant) = Message::decode(&STANDARD.decode(envelope).unwrap()).unwrap()
    else {
        unreachable!("renew_over_wire returns only grants")
    };
    assert_eq!(grant.issuer, voters[new].subject.node_id);
    assert_eq!(grant.renewal.term, elected.term);
    note(
        "granted",
        format!(
            "new_voter={new} grant_term={} grant_index={} old_term={}",
            grant.renewal.term, grant.renewal.index, authority.term
        ),
    );
    send(
        stream,
        &Succession {
            issuer: grant.issuer,
            term: grant.renewal.term,
        },
    )
    .await;
    send(stream, &reply).await;
    note("delivered", format!("new_voter={new}"));
    assert_eq!(
        unassign(&stores[new], voters[new].subject.actor(), subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );

    // The supervisor's second challenge, sent once the renewal has reached its
    // driver. Cut the successor off in both directions: it still believes it
    // leads, refuses the heartbeat and signs nothing. Control sends no reply.
    let renewed_through = grant.renewal;
    note(
        "second_cut",
        format!("old_voter={new} old_term={}", elected.term),
    );
    let (third, second) = partition
        .refuse_with(Cut::WhileRunning, request, admitted, work, async || {
            let second: Heartbeat =
                tokio::time::timeout(SETUP + DEADLINE, read_frame(stream, REQUEST_LIMIT))
                    .await
                    .expect("the supervisor sent no second heartbeat")
                    .unwrap();
            note(
                "second_request",
                format!(
                    "sent_ns={} term_floor={}",
                    second.request.sent.0, second.term_floor
                ),
            );
            second
        })
        .await;
    assert_eq!(second.execution, claim.heartbeat.execution);
    assert_eq!(second.term_floor, elected.term);
    let reelected = stores[third].leader_command_authority().await.unwrap();
    assert!(reelected.term > elected.term);
    assert_eq!(reelected.membership, authority.membership);
    assert_ne!(third, new);
    note(
        "second_refused",
        format!(
            "old_voter={new} old_term={} new_voter={third} new_term={}",
            elected.term, reelected.term
        ),
    );
    // The parent can read the halt report but can no longer send grants.
    stream.shutdown().await.unwrap();
    note("closed", format!("new_voter={third}"));

    // Heal the second cut. Nothing renewed: every voter, the deposed successor
    // included, still has the grant of the first cut as its newest renewal.
    partition.split(&[]);
    partition.old = third;
    partition.endpoint = addresses[third];
    partition.lane = &lanes[third];
    partition.authority = reelected;
    partition.wait_for_replicas().await;
    for replica in &stores {
        let cutoff = replica.renewal_cutoff().await.unwrap().unwrap();
        assert_eq!(cutoff.through.leader, renewed_through.leader);
        assert_eq!(cutoff.through.term, renewed_through.term);
        assert_eq!(cutoff.through.index, renewed_through.index);
    }
    let successor = &stores[third];
    let controller = voters[third].subject.actor();
    assert_eq!(
        unassign(successor, controller, subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );

    // The accepted deadline is at most one lease from the heartbeat.
    let report: placement::VmStop =
        tokio::time::timeout(LEASE + CLEANUP, read_frame(stream, REQUEST_LIMIT))
            .await
            .expect("missing halt report after lease and cleanup window")
            .unwrap();
    // Sample on receipt. The supervisor may already be writing its libtest
    // summary to the shared log, so let the parent print this after it exits.
    let stop_event = native.then(|| {
        let (_, now) = clock.sample_non_decreasing().unwrap();
        format!(
            "APPLE_ELECTION phase=stopped boot_ns={} new_voter={third}",
            now.0
        )
    });
    assert_eq!(report.work, work);
    assert_eq!(report.execution, renewal::execution(request));
    assert_eq!(
        report.execution.execution_generation, claim.heartbeat.execution.generation,
        "the renewal changed the generation"
    );
    assert_eq!(
        report.report.stop_evidence,
        Some(StopEvidence::ExitConfirmed)
    );
    assert_eq!(admission_for_run(successor, &report).await, Some(admitted));
    assert_eq!(
        unassign(successor, controller, subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );

    // The current leader takes the report and releases the reservation.
    source.state = MemberState::vm_lab(addresses[third], issued.clone(), &checkpoint);
    source.report(&report).await.unwrap();
    partition.wait_for_replicas().await;
    for replica in &stores {
        assert_eq!(admission_for_run(replica, &report).await, None);
    }
    assert!(matches!(
        unassign(successor, controller, subject, work).await,
        Applied::Recorded { .. }
    ));
    stop_four_voter_lab(listeners, stores).await;
    stop_event
}
