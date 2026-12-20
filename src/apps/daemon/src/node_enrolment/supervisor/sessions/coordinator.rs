//! The host daemon's maintenance coordinator (D118).
//!
//! One committed maintenance offer names this host incarnation and the
//! complete, sorted list of supervisor challenges for its protected
//! executions. D118 lets the host acknowledge that offer only after every
//! one of those executions durably prepared the offer's deadline. A
//! [`Round`] carries that rule for one host over the private session socket:
//!
//! 1. The caller pins the exact inventory: this host incarnation and every
//!    protected execution it runs, read from one applied state of its own
//!    replica ([`Pinned::new`]).
//! 2. [`Round::collect`] checks the supervisor's session list against the
//!    pin and takes one fresh maintenance request from each execution. Its
//!    [`Round::requests`] is this host's entry for the controller's offer.
//! 3. Once the caller's replica applied an offer, [`Round::prepare`] checks
//!    that its entry names exactly this host incarnation and the collected
//!    challenges, that the qualified bound covers its duration, and that the
//!    live inventory still matches the pin. It prepares the offer on every
//!    pinned execution, verifies each preparation, checks the inventory once
//!    more and returns the one host acknowledgement.
//! 4. For each controller solicitation after the activation committed,
//!    [`Round::answer`] installs the activation on the execution whose
//!    request the solicitation names and returns the solicitation unchanged
//!    with the confirmation.
//!
//! Every failure returns no acknowledgement and leaves the round usable.
//! Requests carry no authority. Durable preparations stay in the
//! supervisor's journals: retrying `prepare` with the same committed offer
//! re-confirms each one without moving any deadline or arm, and a later
//! offer from a controller retry replaces them. While a preparation can still
//! extend an execution's authority the supervisor issues it no new request,
//! so `collect` for a new round is declined until it lapses.
//!
//! The caller must run at most one round per host at a time, must read the
//! offer and activation from its own replica's applied state, and must relay
//! the acknowledgement and each reply over a channel that authenticates this
//! host incarnation. No such channel, inventory source or qualified clock
//! bound exists yet: nothing in a shipping build calls this module, and the
//! supervisor's closed gate refuses `collect` before anything is journaled.
#![cfg_attr(not(test), allow(dead_code))]

use super::maintenance::{log_id, names, Activation, CallError, Offer, MAX_OFFER_CHALLENGES};
use super::{Client, Exact, Operation, Reply, Slot, State};
use canaveral_domain::{NodeActor, MAX_MAINTENANCE_DURATION_NS};
use canaveral_store::replication::{
    CommittedMaintenanceActivation, CommittedMaintenanceOffer, ConfirmationSolicitation,
    InstalledMaintenanceConfirmation, LogPosition, MaintenanceAcknowledgement,
    MaintenanceHostRequests,
};
use canaveral_supervisor::{MaintenanceClockBound, MaintenanceRequest, PreparedMaintenance};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The context the supervisor and the store bind into a host's challenge
/// list digest. A preparation for another list carries another digest.
const CHALLENGES_CONTEXT: &[u8] = b"canaveral/maintenance-challenges/v1\0";

/// The most session list pages one inventory check reads.
const MAX_PAGES: usize = 64;

/// The exact inventory the caller pinned for one round: this host
/// incarnation and each protected execution it runs, keyed by slot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::node_enrolment) struct Pinned {
    host: NodeActor,
    executions: BTreeMap<Slot, Exact>,
}

impl Pinned {
    /// `InvalidInventory` for an empty pin, more executions than an offer
    /// entry can name, an execution on another host or incarnation, or a
    /// repeated slot or execution generation.
    pub(in crate::node_enrolment) fn new(
        host: NodeActor,
        executions: impl IntoIterator<Item = Exact>,
    ) -> Result<Self, Failure> {
        let mut pinned = BTreeMap::new();
        let mut generations = BTreeSet::new();
        for exact in executions {
            if exact.execution.node != host
                || !generations.insert(exact.execution.execution_generation)
                || pinned.insert(exact.key.slot(), exact).is_some()
            {
                return Err(Failure::InvalidInventory);
            }
        }
        if pinned.is_empty() || pinned.len() > MAX_OFFER_CHALLENGES {
            return Err(Failure::InvalidInventory);
        }
        Ok(Self {
            host,
            executions: pinned,
        })
    }

    pub(in crate::node_enrolment) fn host(&self) -> NodeActor {
        self.host
    }
}

/// How the supervisor's session list differs from the pin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::node_enrolment) enum Mismatch {
    /// A pinned execution is not listed.
    Missing(Slot),
    /// An unpinned session that is prepared, running or uncertain.
    Extra(Slot),
    /// The list names the slot twice.
    Duplicate(Slot),
    /// The slot holds another execution than the pin.
    Changed(Slot),
    /// A live session names another host or incarnation.
    OtherHost(Slot),
    /// A pinned execution is uncertain.
    Uncertain(Slot),
    /// A pinned execution is prepared, stopped or never started.
    NotRunning(Slot),
}

/// How a committed offer fails this round before anything is sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::node_enrolment) enum OfferMismatch {
    /// No entry, or more than one, names this host incarnation.
    NotNamed,
    /// The entry's challenges are not exactly the collected requests.
    Challenges,
    /// The qualified bound does not cover the duration, or the duration
    /// leaves no deadline after the bound's charge.
    NotCovered,
    /// The activation does not name this offer, or this round has not
    /// acknowledged it.
    NotAcknowledged,
    /// The solicitation names another host, request or position.
    Solicitation,
}

/// Why a round step produced nothing. None of these yields an
/// acknowledgement or a reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::node_enrolment) enum Failure {
    /// No qualified maintenance clock bound was supplied. Nothing was sent.
    Closed,
    /// The pin is malformed.
    InvalidInventory,
    /// The supervisor's sessions differ from the pin.
    Inventory(Mismatch),
    /// The session list could not be read or was malformed.
    Unavailable,
    /// The committed offer, activation or solicitation does not fit.
    Offer(OfferMismatch),
    /// A call for the pinned execution in this slot was declined or its
    /// effect is uncertain. An uncertain preparation may be durable: retry
    /// with the same offer.
    Call(Slot, CallError),
    /// A reply that does not verify against the call: another request,
    /// position, challenge list, duration or a deadline not charged with the
    /// qualified bound. Treat it as uncertain and retry.
    Unverified(Slot),
}

/// One host's maintenance round: the pin and the request collected from
/// each pinned execution.
#[derive(Debug)]
pub(in crate::node_enrolment) struct Round {
    pinned: Pinned,
    requests: BTreeMap<Slot, MaintenanceRequest>,
    challenges: Vec<Uuid>,
    /// The committed offer whose verified preparations `prepared` holds.
    offer: Option<CommittedMaintenanceOffer>,
    prepared: BTreeMap<Slot, PreparedMaintenance>,
    /// Every pinned execution prepared `offer` and the acknowledgement
    /// was returned.
    acknowledged: bool,
}

impl Round {
    /// Check the live sessions against the pin, take a fresh request from
    /// each pinned execution and check the sessions again. A request names
    /// its exact execution and supervisor origin, and every ID is distinct.
    pub(in crate::node_enrolment) async fn collect(
        client: &Client,
        pinned: Pinned,
    ) -> Result<Self, Failure> {
        inventory(client, &pinned).await?;
        let mut requests = BTreeMap::new();
        let mut challenges = BTreeSet::new();
        for (&slot, &exact) in &pinned.executions {
            let request = client
                .maintenance_request(exact)
                .await
                .map_err(|error| Failure::Call(slot, error))?;
            if !names(exact, request) || request.id.is_nil() || !challenges.insert(request.id) {
                return Err(Failure::Unverified(slot));
            }
            requests.insert(slot, request);
        }
        inventory(client, &pinned).await?;
        Ok(Self {
            pinned,
            requests,
            challenges: challenges.into_iter().collect(),
            offer: None,
            prepared: BTreeMap::new(),
            acknowledged: false,
        })
    }

    /// This host's entry for the controller's offer: its incarnation and the
    /// sorted challenges of every pinned execution.
    pub(in crate::node_enrolment) fn requests(&self) -> MaintenanceHostRequests {
        MaintenanceHostRequests {
            host: self.pinned.host,
            challenges: self.challenges.clone(),
        }
    }

    /// The request collected from the pinned execution in `slot`.
    pub(in crate::node_enrolment) fn request(&self, slot: Slot) -> Option<MaintenanceRequest> {
        self.requests.get(&slot).copied()
    }

    /// Prepare `offer`, read from the caller's own replica's applied state,
    /// on every pinned execution, and return this host's one
    /// acknowledgement of it. `bound` is the qualified maintenance clock
    /// bound the supervisor charges; `None`, the only value any build has,
    /// sends nothing. After a failure, retry with the same offer: each
    /// durable preparation is re-confirmed unchanged. Once acknowledged, a
    /// repeat for the same offer sends nothing and returns the identical
    /// acknowledgement, which the controller counts once. Another offer
    /// starts over and replaces this one's acknowledgement.
    pub(in crate::node_enrolment) async fn prepare(
        &mut self,
        client: &Client,
        offer: &CommittedMaintenanceOffer,
        bound: Option<MaintenanceClockBound>,
    ) -> Result<MaintenanceAcknowledgement, Failure> {
        let bound = bound.ok_or(Failure::Closed)?;
        self.fits(offer, bound)?;
        let acknowledgement = MaintenanceAcknowledgement {
            host: self.pinned.host,
            offer: offer.position,
            challenges: self.challenges.clone(),
        };
        if self.offer.as_ref() == Some(offer) {
            if self.acknowledged {
                return Ok(acknowledgement);
            }
        } else {
            self.offer = Some(offer.clone());
            self.prepared.clear();
            self.acknowledged = false;
        }
        inventory(client, &self.pinned).await?;
        let digest = challenge_digest(&self.challenges);
        for (&slot, &exact) in &self.pinned.executions {
            let request = self.requests[&slot];
            let call = Offer::from_committed(offer, self.pinned.host, request)
                .ok_or(Failure::Offer(OfferMismatch::NotNamed))?;
            let prepared = client
                .prepare_maintenance(exact, call)
                .await
                .map_err(|error| Failure::Call(slot, error))?;
            // A preparation already verified for this offer is durable: a
            // retry must return it unchanged.
            if !verified(
                &prepared,
                request,
                offer.position,
                offer.proposal.duration_ns,
                bound,
                digest,
            ) || self
                .prepared
                .get(&slot)
                .is_some_and(|earlier| *earlier != prepared)
            {
                return Err(Failure::Unverified(slot));
            }
            self.prepared.insert(slot, prepared);
        }
        inventory(client, &self.pinned).await?;
        self.acknowledged = true;
        Ok(acknowledgement)
    }

    /// Answer one controller solicitation for `activation` of the offer this
    /// round acknowledged, both read from the caller's own replica: install
    /// it on the pinned execution whose request the solicitation names, and
    /// return the solicitation unchanged with the confirmation. After
    /// `Uncertain`, answer a new solicitation with the same activation.
    pub(in crate::node_enrolment) async fn answer(
        &self,
        client: &Client,
        offer: &CommittedMaintenanceOffer,
        activation: &CommittedMaintenanceActivation,
        solicitation: ConfirmationSolicitation,
    ) -> Result<(ConfirmationSolicitation, InstalledMaintenanceConfirmation), Failure> {
        if !self.acknowledged
            || self.offer.as_ref() != Some(offer)
            || activation.offer != offer.position
        {
            return Err(Failure::Offer(OfferMismatch::NotAcknowledged));
        }
        if solicitation.host != self.pinned.host
            || solicitation.offer != offer.position
            || solicitation.activation != activation.position
        {
            return Err(Failure::Offer(OfferMismatch::Solicitation));
        }
        let (slot, request) = self
            .requests
            .iter()
            .find(|(_, request)| request.id == solicitation.request)
            .map(|(slot, request)| (*slot, *request))
            .ok_or(Failure::Offer(OfferMismatch::Solicitation))?;
        if !self.prepared.contains_key(&slot) {
            return Err(Failure::Offer(OfferMismatch::NotAcknowledged));
        }
        let exact = self.pinned.executions[&slot];
        let call = Offer::from_committed(offer, self.pinned.host, request)
            .and_then(|call| Activation::from_committed(activation, call))
            .ok_or(Failure::Offer(OfferMismatch::NotAcknowledged))?;
        client
            .answer_solicitation(exact, call, solicitation)
            .await
            .map_err(|error| Failure::Call(slot, error))
    }

    /// The offer names this host incarnation exactly once with exactly the
    /// collected challenges, and the bound covers its duration.
    fn fits(
        &self,
        offer: &CommittedMaintenanceOffer,
        bound: MaintenanceClockBound,
    ) -> Result<(), Failure> {
        let mut entries = offer
            .proposal
            .hosts
            .iter()
            .filter(|entry| entry.host.node_id == self.pinned.host.node_id);
        let entry = match (entries.next(), entries.next()) {
            (Some(entry), None) if entry.host == self.pinned.host => entry,
            _ => return Err(Failure::Offer(OfferMismatch::NotNamed)),
        };
        if entry.challenges != self.challenges {
            return Err(Failure::Offer(OfferMismatch::Challenges));
        }
        let duration = offer.proposal.duration_ns;
        if duration > MAX_MAINTENANCE_DURATION_NS
            || duration > bound.interval_ns()
            || duration <= bound.lost_host_ns()
        {
            return Err(Failure::Offer(OfferMismatch::NotCovered));
        }
        Ok(())
    }
}

/// The preparation names the offer's position, the request and this host's
/// challenge list, keeps the request's sample and the offer's duration, and
/// its deadline is ordered and charged with at least the bound's loss.
fn verified(
    prepared: &PreparedMaintenance,
    request: MaintenanceRequest,
    position: LogPosition,
    duration: u64,
    bound: MaintenanceClockBound,
    digest: [u8; 32],
) -> bool {
    let deadline = prepared.deadline;
    prepared.position == log_id(position)
        && prepared.request == request
        && prepared.challenges == digest
        && deadline.sent == request.sent
        && deadline.duration_ns == duration
        && deadline.sent < deadline.due
        && deadline.due <= deadline.initiate_by
        && deadline.initiate_by < deadline.complete_by
        && duration
            .checked_sub(bound.lost_host_ns())
            .is_some_and(|usable| deadline.due.0 - deadline.sent.0 <= usable)
}

/// The supervisor's digest of a host's sorted challenge list.
fn challenge_digest(challenges: &[Uuid]) -> [u8; 32] {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(CHALLENGES_CONTEXT);
    for id in challenges {
        context.update(id.as_bytes());
    }
    let mut digest = [0; 32];
    digest.copy_from_slice(context.finish().as_ref());
    digest
}

/// Read every page of the supervisor's sessions and check them against the
/// pin: each pinned execution listed once and running, no other live
/// session. A stopped or never-started session outside the pin holds no
/// authority and is ignored; retired ones are not listed.
async fn inventory(client: &Client, pinned: &Pinned) -> Result<(), Failure> {
    let mut seen = BTreeSet::new();
    let mut after = None;
    for _ in 0..MAX_PAGES {
        let Ok(Reply::Sessions { sessions, next }) = client.call(Operation::List { after }).await
        else {
            return Err(Failure::Unavailable);
        };
        for view in sessions {
            let slot = view.exact.key.slot();
            if !seen.insert(slot) {
                return Err(Failure::Inventory(Mismatch::Duplicate(slot)));
            }
            let live = matches!(
                view.state,
                State::Prepared | State::Running | State::Uncertain
            );
            match pinned.executions.get(&slot) {
                Some(exact) if *exact != view.exact => {
                    return Err(Failure::Inventory(Mismatch::Changed(slot)));
                }
                Some(_) => match view.state {
                    State::Running => {}
                    State::Uncertain => return Err(Failure::Inventory(Mismatch::Uncertain(slot))),
                    _ => return Err(Failure::Inventory(Mismatch::NotRunning(slot))),
                },
                None if live && view.exact.execution.node != pinned.host => {
                    return Err(Failure::Inventory(Mismatch::OtherHost(slot)));
                }
                None if live => return Err(Failure::Inventory(Mismatch::Extra(slot))),
                None => {}
            }
        }
        match next {
            None => {
                return match pinned.executions.keys().find(|slot| !seen.contains(slot)) {
                    Some(slot) => Err(Failure::Inventory(Mismatch::Missing(*slot))),
                    None => Ok(()),
                };
            }
            Some(next) if after.is_none_or(|after| next > after) => after = Some(next),
            Some(_) => return Err(Failure::Unavailable),
        }
    }
    Err(Failure::Unavailable)
}

#[cfg(test)]
mod tests;
