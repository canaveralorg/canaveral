//! Deterministic planning for managed certificate orders.
//!
//! These functions decide what the order worker does next from committed
//! state and the authority's observation. They do no I/O; the worker
//! performs the reads, proof checks, commits and authority requests.

use super::Phase;
use canaveral_domain::{
    canonical_hostname, HostnameClaim, HostnameOrder, HostnameOrderFailure as Failure,
    HostnameOrderState as State, HostnameState, Timestamp,
};

/// What the worker does with a claim before any authority request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrepareAction {
    /// Refresh the DNS proof and begin a new attempt if it still matches.
    BeginAfterProofRefresh,
    /// Fail the active attempt because the claim is withdrawing.
    Cancel,
    /// Fail the active attempt because its challenge acknowledgement expired.
    TimeOut,
    /// Hand the active attempt to the authority step.
    Step,
    /// Nothing to do.
    Idle,
}

/// The attempt the claim currently pins, if the stored order is that attempt.
fn active<'a>(
    claim: &HostnameClaim,
    order: Option<&'a HostnameOrder>,
) -> Option<&'a HostnameOrder> {
    order.filter(|order| Some(order.attempt_id) == claim.order_attempt)
}

/// Whether [`prepare`] compares the committed clock with a challenge
/// deadline. The worker reads the clock only then.
pub(super) fn awaits_challenge_deadline(
    claim: &HostnameClaim,
    order: Option<&HostnameOrder>,
) -> bool {
    active(claim, order).is_some_and(|order| {
        claim.state != HostnameState::Withdrawing && order.state == State::ChallengePublished
    })
}

pub(super) fn prepare(
    claim: &HostnameClaim,
    order: Option<&HostnameOrder>,
    clock: Timestamp,
    wrapping_ready: bool,
) -> PrepareAction {
    let Some(order) = active(claim, order) else {
        // A claim committed before its name was reserved, such as one under
        // `cvl`, stays on record but is never served, so it gets no new
        // attempt: the authority would refuse the name, and every attempt
        // spends the project's and the installation's daily orders.
        return if wrapping_ready
            && matches!(claim.state, HostnameState::Verified | HostnameState::Active)
            && canonical_hostname(&claim.hostname).as_deref() == Ok(claim.hostname.as_str())
        {
            PrepareAction::BeginAfterProofRefresh
        } else {
            PrepareAction::Idle
        };
    };
    if claim.state == HostnameState::Withdrawing {
        return PrepareAction::Cancel;
    }
    if order.state == State::ChallengePublished
        && order
            .challenge_deadline
            .is_none_or(|deadline| deadline <= clock)
    {
        return PrepareAction::TimeOut;
    }
    PrepareAction::Step
}

/// What the worker does after inspecting a known authority order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Reconcile {
    /// Publish the observed HTTP-01 challenge, or wait while none is offered.
    PublishChallenge,
    /// Record that the authority already considers the order ready.
    RecordReady,
    /// Ask the authority to validate the published challenge.
    Validate,
    /// Recheck the proof and seal the certificate key for finalisation.
    PrepareFinalise,
    /// Send the recorded finalisation.
    Finalise,
    /// Record that the authority finalised the order.
    ConfirmFinalised,
    /// Record a confirmed failure.
    Fail(Failure),
    /// Nothing to do until the authority moves.
    Wait,
}

/// `has_challenge` says whether the stored order carries a published challenge.
pub(super) fn reconcile(state: State, phase: Phase, has_challenge: bool) -> Reconcile {
    match (state, phase) {
        (State::Creating, Phase::Pending) => Reconcile::PublishChallenge,
        (State::Creating, Phase::Ready) => Reconcile::RecordReady,
        (State::Creating, Phase::Invalid | Phase::Valid | Phase::Processing) => {
            Reconcile::Fail(Failure::OrderRejected)
        }
        (State::ChallengeAnswered, Phase::Pending) if has_challenge => Reconcile::Validate,
        (State::ChallengeAnswered, Phase::Ready) => Reconcile::PrepareFinalise,
        (State::ChallengeAnswered, Phase::Invalid | Phase::Valid | Phase::Processing) => {
            Reconcile::Fail(Failure::ValidationRejected)
        }
        (State::Finalising, Phase::Ready) => Reconcile::Finalise,
        (State::Finalising, Phase::Valid) => Reconcile::ConfirmFinalised,
        (State::Finalising, Phase::Invalid) => Reconcile::Fail(Failure::FinalisationRejected),
        _ => Reconcile::Wait,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{Collection, Object};
    use uuid::Uuid;

    const ATTEMPT: Uuid = Uuid::from_u128(7);

    fn claim(state: HostnameState, order_attempt: Option<Uuid>) -> HostnameClaim {
        HostnameClaim {
            route: Object {
                collection: Collection::HostnameReconcile,
                id: Uuid::from_u128(1),
            },
            route_generation: 1,
            hostname: "app.example.com".into(),
            generation: 1,
            nodes: Vec::new(),
            state,
            verification: None,
            last_failed_proof_at: None,
            proof_revision: 1,
            ordered_proof_revision: 0,
            order_attempt,
        }
    }

    fn order(
        attempt_id: Uuid,
        state: State,
        challenge_deadline: Option<Timestamp>,
    ) -> HostnameOrder {
        HostnameOrder {
            attempt_id,
            revision: 1,
            state,
            started_at: 100,
            authority_order: None,
            challenge_deadline,
            challenge: None,
            pending_key: None,
            failure: None,
            retry_at: None,
        }
    }

    #[test]
    fn prepare_plans_every_claim_and_attempt() {
        use HostnameState::*;
        use PrepareAction::*;
        let published = |deadline| order(ATTEMPT, State::ChallengePublished, deadline);
        let creating = order(ATTEMPT, State::Creating, None);
        let stale = order(Uuid::from_u128(8), State::Creating, None);
        let reserved = |state, order_attempt| HostnameClaim {
            hostname: "app.cvl".into(),
            ..claim(state, order_attempt)
        };
        let cases: Vec<(
            HostnameClaim,
            Option<HostnameOrder>,
            Timestamp,
            bool,
            PrepareAction,
        )> = vec![
            // No active attempt: begin only with custody and a verified claim.
            (claim(Verified, None), None, 0, true, BeginAfterProofRefresh),
            (claim(Active, None), None, 0, true, BeginAfterProofRefresh),
            (claim(Verified, None), None, 0, false, Idle),
            (claim(Pending, None), None, 0, true, Idle),
            (claim(Withdrawing, None), None, 0, true, Idle),
            (claim(Released, None), None, 0, true, Idle),
            // A name reserved after its claim was committed gets no new
            // attempt, but its withdrawal still cancels an active one.
            (reserved(Verified, None), None, 0, true, Idle),
            (reserved(Active, None), None, 0, true, Idle),
            (
                reserved(Withdrawing, Some(ATTEMPT)),
                Some(creating.clone()),
                0,
                true,
                Cancel,
            ),
            (
                reserved(Active, Some(ATTEMPT)),
                Some(creating.clone()),
                0,
                true,
                Step,
            ),
            // A stored order from another attempt is not active.
            (
                claim(Verified, Some(ATTEMPT)),
                Some(stale.clone()),
                0,
                true,
                BeginAfterProofRefresh,
            ),
            (
                claim(Withdrawing, Some(ATTEMPT)),
                Some(stale),
                0,
                true,
                Idle,
            ),
            // The claim pins an attempt the store no longer holds.
            (claim(Active, Some(ATTEMPT)), None, 0, false, Idle),
            // Withdrawal cancels before any deadline check, with or without custody.
            (
                claim(Withdrawing, Some(ATTEMPT)),
                Some(creating.clone()),
                0,
                false,
                Cancel,
            ),
            (
                claim(Withdrawing, Some(ATTEMPT)),
                Some(published(None)),
                500,
                true,
                Cancel,
            ),
            // Challenge deadlines use the committed clock.
            (
                claim(Active, Some(ATTEMPT)),
                Some(published(Some(160))),
                159,
                true,
                Step,
            ),
            (
                claim(Active, Some(ATTEMPT)),
                Some(published(Some(160))),
                160,
                true,
                TimeOut,
            ),
            (
                claim(Active, Some(ATTEMPT)),
                Some(published(None)),
                0,
                true,
                TimeOut,
            ),
            // Other states step even without custody; the step itself refuses.
            (
                claim(Verified, Some(ATTEMPT)),
                Some(creating),
                0,
                false,
                Step,
            ),
        ];
        for (claim, order, clock, wrapping_ready, expected) in cases {
            assert_eq!(
                prepare(&claim, order.as_ref(), clock, wrapping_ready),
                expected,
                "{:?} {:?} at {clock}",
                claim.state,
                order.as_ref().map(|order| order.state),
            );
        }
    }

    #[test]
    fn the_clock_is_read_only_for_a_published_challenge() {
        let published = order(ATTEMPT, State::ChallengePublished, Some(160));
        let creating = order(ATTEMPT, State::Creating, None);
        let active = claim(HostnameState::Active, Some(ATTEMPT));
        let withdrawing = claim(HostnameState::Withdrawing, Some(ATTEMPT));
        assert!(awaits_challenge_deadline(&active, Some(&published)));
        assert!(!awaits_challenge_deadline(&active, Some(&creating)));
        assert!(!awaits_challenge_deadline(&active, None));
        assert!(!awaits_challenge_deadline(&withdrawing, Some(&published)));
        assert!(!awaits_challenge_deadline(
            &claim(HostnameState::Active, Some(Uuid::from_u128(8))),
            Some(&published)
        ));
    }

    #[test]
    fn reconcile_plans_every_state_and_phase() {
        use Reconcile::*;
        let phases = [
            Phase::Pending,
            Phase::Ready,
            Phase::Processing,
            Phase::Valid,
            Phase::Invalid,
        ];
        let states = [
            State::ProofFresh,
            State::Creating,
            State::ChallengePublished,
            State::ChallengeAnswered,
            State::Finalising,
            State::Finalised,
            State::CertificateStored,
            State::Failed,
        ];
        let expected = |state, phase, has_challenge| match (state, phase) {
            (State::Creating, Phase::Pending) => PublishChallenge,
            (State::Creating, Phase::Ready) => RecordReady,
            (State::Creating, _) => Fail(Failure::OrderRejected),
            (State::ChallengeAnswered, Phase::Pending) if has_challenge => Validate,
            (State::ChallengeAnswered, Phase::Pending) => Wait,
            (State::ChallengeAnswered, Phase::Ready) => PrepareFinalise,
            (State::ChallengeAnswered, _) => Fail(Failure::ValidationRejected),
            (State::Finalising, Phase::Ready) => Finalise,
            (State::Finalising, Phase::Valid) => ConfirmFinalised,
            (State::Finalising, Phase::Invalid) => Fail(Failure::FinalisationRejected),
            _ => Wait,
        };
        let mut seen = std::collections::BTreeSet::new();
        for state in states {
            for phase in phases {
                for has_challenge in [false, true] {
                    let planned = reconcile(state, phase, has_challenge);
                    assert_eq!(
                        planned,
                        expected(state, phase, has_challenge),
                        "{state:?} {phase:?} challenge {has_challenge}"
                    );
                    seen.insert(format!("{planned:?}"));
                }
            }
        }
        // Every arm is reachable.
        assert_eq!(seen.len(), 10, "{seen:?}");
        // Spot checks that pin the table independently of the expectation above.
        assert_eq!(reconcile(State::Finalising, Phase::Processing, true), Wait);
        assert_eq!(
            reconcile(State::ChallengePublished, Phase::Ready, true),
            Wait
        );
        assert_eq!(reconcile(State::Finalised, Phase::Valid, false), Wait);
    }
}
