//! The maintenance operations on the private session socket (D117, D118).
//!
//! The host daemon relays three calls for one exact running execution: collect
//! the supervisor's maintenance request, prepare a committed offer, and install
//! a committed activation as the reply to one controller solicitation. It reads
//! the offer and activation from its own replica's applied state and sends
//! them over the session socket, which accepts only the daemon's UID. Under
//! D117 the supervisor trusts that relay of committed state and rebuilds its
//! verified offer and activation from these fields; nothing here comes from a
//! peer. Every check below runs before the run loop is asked to move the
//! durable record or the watchdog.
//!
//! The supervisor's maintenance gate stays closed in every normal build, so a
//! session answers each call with `closed`, and no production code calls them.
use canaveral_domain::NodeActor;
use canaveral_supervisor::{renewal::LogId, MaintenanceRequest, SolicitationId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A committed maintenance offer's entry for this host, read from the host
/// daemon's own replica, and the supervisor request it answers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Offer {
    /// The offer's committed log position.
    pub(in crate::node_enrolment) position: LogId,
    /// The host incarnation the entry names.
    pub(in crate::node_enrolment) host: NodeActor,
    /// The entry's whole challenge list, sorted, without nil or repeats.
    pub(in crate::node_enrolment) challenges: Vec<Uuid>,
    /// The supervisor's original request, one of `challenges`.
    pub(in crate::node_enrolment) request: MaintenanceRequest,
    pub(in crate::node_enrolment) duration_ns: u64,
}

/// A committed activation of `offer`. The host daemon sends it only once its
/// replica applied an activation that carries every named host's
/// acknowledgement of that offer (D118).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Activation {
    /// The activation's committed log position.
    pub(in crate::node_enrolment) position: LogId,
    pub(in crate::node_enrolment) offer: Offer,
}

/// The fields of the controller's `ConfirmationSolicitation` that the
/// supervisor checks. The host daemon keeps the solicitation and returns it
/// unchanged with the confirmation; the supervisor binds `id` untouched into
/// the confirmation it samples after the call arrives.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Solicitation {
    /// The store-issued ID. Deserialization refuses the nil ID.
    pub(in crate::node_enrolment) id: SolicitationId,
    pub(in crate::node_enrolment) host: NodeActor,
    pub(in crate::node_enrolment) request: Uuid,
    pub(in crate::node_enrolment) offer: LogId,
    pub(in crate::node_enrolment) activation: LogId,
}

/// Why a session prepared or installed nothing. None of these moved the
/// execution's durable record or its watchdog arm. A call whose effect is not
/// known gets `Uncertain` instead.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::node_enrolment) enum Decline {
    /// No qualified maintenance clock bound: the gate is closed.
    Closed,
    /// The session holds no live run for the exact execution.
    NoRun,
    /// The exact execution is not running.
    NotRunning,
    /// The request does not name the exact execution.
    WrongExecution,
    /// The offer names another host incarnation or is malformed: too many
    /// challenges, an unsorted, nil or repeated one, no entry for the request,
    /// an empty log position or a duration out of range.
    InvalidOffer,
    /// The activation does not follow its offer in the log.
    InvalidActivation,
    /// The solicitation names another host incarnation, request, offer or
    /// activation than the call carries.
    SolicitationMismatch,
    /// The supervisor kept no request or preparation.
    Declined,
    NoQualifiedBound,
    BoundDoesNotCover,
    NotPrepared,
    WrongOffer,
    ExecutionNotLive,
    /// The supervisor state machine refused.
    Supervisor,
    NotConfirmed,
    Storage,
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::node_enrolment) use checks::*;

/// The checks both ends run before anything moves.
#[cfg(any(target_os = "linux", test))]
mod checks {
    use super::*;
    use crate::node_enrolment::supervisor::sessions::Exact;
    use canaveral_domain::MAX_MAINTENANCE_DURATION_NS;
    use canaveral_supervisor::{VerifiedMaintenanceActivation, VerifiedMaintenanceOffer};

    /// The most challenges a session accepts in one offer's host entry: the
    /// requests of this host's protected executions. The frame limit alone would
    /// allow several thousand.
    pub(in crate::node_enrolment) const MAX_OFFER_CHALLENGES: usize = 1024;

    impl Offer {
        /// The verified offer for `exact`. The request must name `exact`, and the
        /// entry must name its host incarnation.
        pub(in crate::node_enrolment) fn verify(
            &self,
            exact: Exact,
        ) -> Result<VerifiedMaintenanceOffer, Decline> {
            if !names(exact, self.request) {
                return Err(Decline::WrongExecution);
            }
            let position = self.position;
            (self.challenges.len() <= MAX_OFFER_CHALLENGES
                && (1..=MAX_MAINTENANCE_DURATION_NS).contains(&self.duration_ns)
                && self.host == exact.execution.node
                && position.term != 0
                && position.index != 0
                && !position.leader.is_nil())
            .then(|| {
                VerifiedMaintenanceOffer::from_verified(
                    position,
                    self.host.node_id,
                    self.host.incarnation,
                    &self.challenges,
                    self.request,
                    self.duration_ns,
                )
            })
            .flatten()
            .ok_or(Decline::InvalidOffer)
        }
    }

    impl Activation {
        /// The verified activation for `exact`: a valid offer and a later log
        /// position.
        pub(in crate::node_enrolment) fn verify(
            &self,
            exact: Exact,
        ) -> Result<VerifiedMaintenanceActivation, Decline> {
            let offer = self.offer.verify(exact)?;
            let (position, after) = (self.position, self.offer.position);
            if position.term < after.term
                || position.index <= after.index
                || position.leader.is_nil()
            {
                return Err(Decline::InvalidActivation);
            }
            Ok(VerifiedMaintenanceActivation::from_verified(
                position, offer,
            ))
        }
    }

    impl Solicitation {
        /// It names the exact execution's host incarnation and exactly the
        /// request, offer and activation the call carries.
        pub(in crate::node_enrolment) fn matches(
            &self,
            exact: Exact,
            activation: &Activation,
        ) -> bool {
            self.host == exact.execution.node
                && self.request == activation.offer.request.id
                && self.offer == activation.offer.position
                && self.activation == activation.position
        }
    }

    /// The request names the exact execution and its supervisor clock origin.
    pub(in crate::node_enrolment) fn names(exact: Exact, request: MaintenanceRequest) -> bool {
        let execution = exact.execution;
        let run = request.execution;
        run.target.installation == execution.installation_id
            && run.target.host == execution.node.node_id
            && run.target.workload == execution.workload_id
            && run.placement.epoch == execution.epoch
            && run.placement.incarnation == execution.node.incarnation
            && run.placement.generation == execution.generation
            && run.generation == execution.execution_generation
            && request.origin.boot == execution.boot_origin
            && request.origin.supervisor == execution.supervisor_origin
    }
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::node_enrolment) use daemon::*;

/// The host daemon's side: build the calls from its replica's committed
/// state and turn a confirmation into the store gate's form.
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(test), allow(dead_code))]
mod daemon {
    use super::*;
    use crate::node_enrolment::supervisor::sessions::Exact;
    use canaveral_store::replication::{
        CommittedMaintenanceActivation, CommittedMaintenanceOffer, ConfirmationSolicitation,
        ConfirmedExecution, HostDeadline, InstalledMaintenanceConfirmation, LogPosition,
        SolicitationId as StoreSolicitationId, SupervisorOrigin,
    };
    use canaveral_supervisor::{Deadline, MaintenanceConfirmation};

    /// Why a client call returned nothing.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(in crate::node_enrolment) enum CallError {
        /// Refused before anything moved, by the supervisor or by the same
        /// checks run locally before sending.
        Declined(Decline),
        /// No answer, or one that does not match the call. A preparation or
        /// installation may have happened: prepare the same offer again, or
        /// answer a new solicitation with the same activation.
        Uncertain,
    }

    pub(in crate::node_enrolment) fn log_id(position: LogPosition) -> LogId {
        LogId {
            term: position.term,
            index: position.index,
            leader: position.leader,
        }
    }

    fn position(id: LogId) -> LogPosition {
        LogPosition {
            term: id.term,
            leader: id.leader,
            index: id.index,
        }
    }

    impl Offer {
        /// This host's entry of a committed offer the caller read from its
        /// own replica's applied state, for the supervisor's `request`.
        pub(in crate::node_enrolment) fn from_committed(
            offer: &CommittedMaintenanceOffer,
            host: NodeActor,
            request: MaintenanceRequest,
        ) -> Option<Self> {
            let entry = offer
                .proposal
                .hosts
                .iter()
                .find(|entry| entry.host == host)?;
            Some(Self {
                position: log_id(offer.position),
                host,
                challenges: entry.challenges.clone(),
                request,
                duration_ns: offer.proposal.duration_ns,
            })
        }
    }

    impl Activation {
        /// A committed activation of `offer` the caller read from its own
        /// replica's applied state. `None` unless it names the offer's
        /// position and carries this host's acknowledgement of the offer's
        /// exact challenge list. The store committed it only with every named
        /// host's acknowledgement (D118).
        pub(in crate::node_enrolment) fn from_committed(
            activation: &CommittedMaintenanceActivation,
            offer: Offer,
        ) -> Option<Self> {
            let at = position(offer.position);
            (activation.offer == at
                && activation.acknowledgements.iter().any(|ack| {
                    ack.host == offer.host && ack.offer == at && ack.challenges == offer.challenges
                }))
            .then(|| Self {
                position: log_id(activation.position),
                offer,
            })
        }
    }

    impl Solicitation {
        /// The fields of a store-issued solicitation the supervisor checks,
        /// with its ID unchanged.
        pub(in crate::node_enrolment) fn from_store(
            solicitation: &ConfirmationSolicitation,
        ) -> Option<Self> {
            Some(Self {
                id: SolicitationId::new(solicitation.id.get())?,
                host: solicitation.host,
                request: solicitation.request,
                offer: log_id(solicitation.offer),
                activation: log_id(solicitation.activation),
            })
        }
    }

    /// The confirmation the supervisor returned for `sent`, checked against
    /// the call and converted field for field for the store's gate. `None`
    /// unless it names the exact execution, the activation's offer, positions
    /// and request, and is bound to the solicitation's ID.
    pub(in crate::node_enrolment) fn confirmed(
        exact: Exact,
        activation: &Activation,
        sent: Solicitation,
        confirmation: MaintenanceConfirmation,
    ) -> Option<InstalledMaintenanceConfirmation> {
        let installed = &confirmation.installed;
        let request = activation.offer.request;
        (confirmation.solicitation == sent.id
            && confirmation.execution == request.execution
            && confirmation.origin == request.origin
            && names(exact, request)
            && installed.offer == activation.offer.position
            && installed.activation == activation.position
            && installed.request == request.id)
            .then(|| installed_confirmation(confirmation))
            .flatten()
            .filter(|converted| converted.solicitation.get() == sent.id.get())
    }

    /// The supervisor's confirmation as the store's gate reads it, field for
    /// field. `None` only for a nil solicitation ID, which the supervisor
    /// never binds.
    pub(in crate::node_enrolment) fn installed_confirmation(
        confirmation: MaintenanceConfirmation,
    ) -> Option<InstalledMaintenanceConfirmation> {
        let MaintenanceConfirmation {
            execution,
            origin,
            installed,
            solicitation,
            sampled,
        } = confirmation;
        let Deadline {
            sent,
            duration_ns,
            due,
            initiate_by,
            complete_by,
        } = installed.deadline;
        Some(InstalledMaintenanceConfirmation {
            execution: ConfirmedExecution {
                installation: execution.target.installation,
                host: execution.target.host,
                workload: execution.target.workload,
                epoch: execution.placement.epoch,
                incarnation: execution.placement.incarnation,
                placement_generation: execution.placement.generation,
                generation: execution.generation,
            },
            origin: SupervisorOrigin {
                boot: origin.boot,
                supervisor: origin.supervisor,
            },
            offer: position(installed.offer),
            activation: position(installed.activation),
            request: installed.request,
            challenges: installed.challenges,
            deadline: HostDeadline {
                sent: sent.0,
                duration_ns,
                due: due.0,
                initiate_by: initiate_by.0,
                complete_by: complete_by.0,
            },
            solicitation: StoreSolicitationId::new(solicitation.get())?,
            sampled: sampled.0,
        })
    }
}

#[cfg(test)]
mod tests;
