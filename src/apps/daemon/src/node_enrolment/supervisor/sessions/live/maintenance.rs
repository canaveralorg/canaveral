//! Supervisor-side maintenance bridge for one exact live execution (D118).
//!
//! The run loop that owns an execution's supervisor binding collects its
//! maintenance request, durably prepares a verified offer and installs a
//! committed activation as the reply to one controller solicitation, then
//! returns the confirmation read back from the durable record and the
//! confirmed arm, bound to that solicitation. [`Live::answer_solicitation`]
//! adapts that confirmation, field for field, to the controller's planned
//! shutdown gate in the store. [`Live::answer_maintenance`] serves the same
//! three steps on the private session socket from the host daemon's relay of
//! committed state (D117), and checks every mismatch before the run loop is
//! asked to move anything. No production code calls them: no qualified clock
//! bound exists, and no channel relays a solicitation from the controller or
//! its reply back. The gate is closed in every normal build, so nothing here
//! writes or arms anything there.
#![cfg_attr(not(test), allow(dead_code))]

use super::super::maintenance::{self as wire, installed_confirmation as installed, Decline};
use super::{Action, Binding, Driver, Exact, Live, Operation, Reply as SessionReply, Run, State};
use canaveral_store::replication::{ConfirmationSolicitation, InstalledMaintenanceConfirmation};
use canaveral_supervisor::{
    MaintenanceClockBound, MaintenanceConfirmation, MaintenanceRefusal, MaintenanceRequest,
    PreparedMaintenance, SolicitationId, VerifiedMaintenanceActivation, VerifiedMaintenanceOffer,
};
use std::sync::mpsc;

/// The qualified maintenance clock bound this supervisor may charge.
/// Canaveral ships no qualified value, and no production path opens the gate.
#[derive(Default)]
pub(super) struct Gate {
    bound: Option<MaintenanceClockBound>,
}

impl Gate {
    /// Open the gate with a bound for tests. It is not a qualified host value.
    #[cfg(test)]
    pub(super) fn qualified_for_test(bound: Option<MaintenanceClockBound>) -> Self {
        Self { bound }
    }
}

/// Why the bridge prepared or installed nothing. None of these changes the
/// execution's authority, its durable record or its arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    /// No qualified maintenance clock bound: the gate is closed.
    Closed,
    /// This worker holds no live run for the exact execution.
    NoRun,
    /// The exact execution is not running: it is prepared, stopping,
    /// uncertain or terminal.
    NotRunning,
    /// The request does not name the exact execution's host, incarnation,
    /// generation or supervisor origin.
    WrongExecution,
    /// The confirmation is not bound to the solicitation the install call
    /// carried.
    WrongSolicitation,
    /// The controller's solicitation names another host incarnation or
    /// request than the exact execution's, or another offer or activation
    /// position than the installation confirmed. Nothing is returned for it.
    SolicitationMismatch,
    /// The supervisor kept no request or preparation: the offer does not
    /// match the pending request and live execution, or its deadline would
    /// not extend ordinary authority.
    Declined,
    /// No answer within the run's bound. An installation may still have
    /// happened. Retry the same activation for a new solicitation: an
    /// installed one confirms again without moving its deadline.
    Uncertain,
    /// The supervisor refused.
    Refused(MaintenanceRefusal),
}

pub(super) enum Step {
    Request,
    Prepare(VerifiedMaintenanceOffer, MaintenanceClockBound),
    Install(
        VerifiedMaintenanceActivation,
        SolicitationId,
        MaintenanceClockBound,
    ),
}

pub(super) enum Answer {
    Requested(MaintenanceRequest),
    Prepared(PreparedMaintenance),
    Installed(MaintenanceConfirmation),
}

pub(super) type Reply = mpsc::SyncSender<Result<Answer, Failure>>;

impl Step {
    /// Apply on the run loop that owns the binding, only while its own state
    /// is running and no stop was requested.
    pub(super) fn apply<D: Driver + Send + Sync + 'static>(
        self,
        binding: &mut Binding<'_, D>,
        state: State,
    ) -> Result<Answer, Failure> {
        if state != State::Running {
            return Err(Failure::NotRunning);
        }
        match self {
            Self::Request => binding
                .begin_maintenance()
                .map_err(Failure::Refused)?
                .map(Answer::Requested)
                .ok_or(Failure::Declined),
            Self::Prepare(offer, bound) => binding
                .prepare_maintenance(offer, Some(bound))
                .map_err(Failure::Refused)?
                .map(Answer::Prepared)
                .ok_or(Failure::Declined),
            Self::Install(activation, solicitation, bound) => binding
                .install_maintenance(activation, solicitation, Some(bound))
                .map(Answer::Installed)
                .map_err(Failure::Refused),
        }
    }
}

impl Run {
    fn maintenance(&self, step: Step) -> Result<Answer, Failure> {
        let (send, receive) = mpsc::sync_channel(1);
        // The run loop answers on this channel before its ordinary reply.
        let _ = self.call(Action::Maintenance(step, send));
        receive.try_recv().unwrap_or(Err(Failure::Uncertain))
    }
}

impl Live {
    /// Collect the supervisor's maintenance request for the exact running
    /// execution. A request carries no authority. `Declined` means a durable
    /// preparation for this execution can still extend its authority.
    pub(super) fn maintenance_request(&self, exact: Exact) -> Result<MaintenanceRequest, Failure> {
        let request = match self.maintenance(exact, |_| Step::Request)? {
            Answer::Requested(request) => request,
            _ => return Err(Failure::Uncertain),
        };
        names(exact, request)?;
        Ok(request)
    }

    /// Durably prepare the deadline of a verified offer for the exact running
    /// execution and return the acknowledgement evidence. The caller must
    /// have authenticated the committed offer and its host entry. Preparation
    /// never moves the deadline the watchdog enforces.
    pub(super) fn prepare_maintenance(
        &self,
        exact: Exact,
        offer: VerifiedMaintenanceOffer,
    ) -> Result<PreparedMaintenance, Failure> {
        names(exact, offer.request())?;
        match self.maintenance(exact, |bound| Step::Prepare(offer, bound))? {
            Answer::Prepared(prepared) => Ok(prepared),
            _ => Err(Failure::Uncertain),
        }
    }

    /// Install a committed activation that carries every named host's
    /// acknowledgement (D118) on the exact running execution, and return the
    /// confirmation read back from the durable record and the confirmed arm.
    /// Call it once for each controller solicitation, after it arrives, and
    /// return the confirmation unchanged with that solicitation: never answer
    /// one with a confirmation taken for another.
    pub(super) fn install_maintenance(
        &self,
        exact: Exact,
        activation: VerifiedMaintenanceActivation,
        solicitation: SolicitationId,
    ) -> Result<MaintenanceConfirmation, Failure> {
        names(exact, activation.offer().request())?;
        let confirmation = match self.maintenance(exact, |bound| {
            Step::Install(activation, solicitation, bound)
        })? {
            Answer::Installed(confirmation) => confirmation,
            _ => return Err(Failure::Uncertain),
        };
        if confirmation.execution != activation.offer().request().execution {
            return Err(Failure::WrongExecution);
        }
        if confirmation.solicitation != solicitation {
            return Err(Failure::WrongSolicitation);
        }
        Ok(confirmation)
    }

    /// Answer one controller solicitation for the planned shutdown gate:
    /// install the activation on the exact running execution as the reply to
    /// that solicitation, and return the solicitation unchanged with the
    /// confirmation converted field for field. The caller must have verified
    /// the activation as for [`Self::install_maintenance`], and must relay the
    /// pair unchanged over a channel that authenticates this host
    /// incarnation. No such channel exists yet. A solicitation that names
    /// another host incarnation or request installs nothing; one that names
    /// other positions than the verified activation's gets no reply, although
    /// the verified activation may then have been installed or confirmed.
    pub(super) fn answer_solicitation(
        &self,
        exact: Exact,
        activation: VerifiedMaintenanceActivation,
        solicitation: ConfirmationSolicitation,
    ) -> Result<(ConfirmationSolicitation, InstalledMaintenanceConfirmation), Failure> {
        if solicitation.host != exact.execution.node
            || solicitation.request != activation.offer().request().id
        {
            return Err(Failure::SolicitationMismatch);
        }
        // Both IDs are never nil, so the conversion cannot fail.
        let id = SolicitationId::new(solicitation.id.get()).ok_or(Failure::WrongSolicitation)?;
        let confirmation = self.install_maintenance(exact, activation, id)?;
        let installed = installed(confirmation).ok_or(Failure::WrongSolicitation)?;
        if installed.solicitation != solicitation.id {
            return Err(Failure::WrongSolicitation);
        }
        if installed.offer != solicitation.offer || installed.activation != solicitation.activation
        {
            return Err(Failure::SolicitationMismatch);
        }
        Ok((solicitation, installed))
    }

    fn maintenance(
        &self,
        exact: Exact,
        step: impl FnOnce(MaintenanceClockBound) -> Step,
    ) -> Result<Answer, Failure> {
        let bound = self.maintenance.bound.ok_or(Failure::Closed)?;
        let run = self
            .runs
            .get(&exact.key.slot())
            .filter(|run| run.exact == exact)
            .ok_or(Failure::NoRun)?;
        if self
            .journal
            .find(exact)
            .is_none_or(|entry| entry.state != State::Running)
        {
            return Err(Failure::NotRunning);
        }
        run.maintenance(step(bound))
    }
}

impl Live {
    /// Serve one maintenance operation from the session socket. The host
    /// daemon relays committed state over the socket that accepts only its
    /// UID, and the supervisor rebuilds the verified offer and activation
    /// from it (D117). Every identity, position, challenge and solicitation
    /// mismatch is refused here, before the run loop sees the call.
    pub(super) fn answer_maintenance(&self, operation: Operation) -> SessionReply {
        let answer = match operation {
            Operation::MaintenanceRequest { exact } => self
                .maintenance_request(exact)
                .map(SessionReply::MaintenanceRequested),
            Operation::PrepareMaintenance { exact, offer } => match offer.verify(exact) {
                Ok(offer) => self
                    .prepare_maintenance(exact, offer)
                    .map(|prepared| SessionReply::MaintenancePrepared(Box::new(prepared))),
                Err(decline) => return SessionReply::MaintenanceDeclined(decline),
            },
            Operation::InstallMaintenance {
                exact,
                activation,
                solicitation,
            } => {
                let verified = match activation.verify(exact) {
                    Ok(verified) => verified,
                    Err(decline) => return SessionReply::MaintenanceDeclined(decline),
                };
                if !solicitation.matches(exact, &activation) {
                    return SessionReply::MaintenanceDeclined(Decline::SolicitationMismatch);
                }
                match self.install_maintenance(exact, verified, solicitation.id) {
                    Ok(confirmation)
                        if confirmation.installed.offer == solicitation.offer
                            && confirmation.installed.activation == solicitation.activation =>
                    {
                        Ok(SessionReply::MaintenanceConfirmed {
                            solicitation,
                            confirmation: Box::new(confirmation),
                        })
                    }
                    // The call reached the run loop: an installation may have
                    // happened.
                    Ok(_) | Err(Failure::WrongExecution | Failure::WrongSolicitation) => {
                        Err(Failure::Uncertain)
                    }
                    Err(failure) => Err(failure),
                }
            }
            _ => Err(Failure::Uncertain),
        };
        answer.unwrap_or_else(|failure| {
            failure
                .decline()
                .map_or(SessionReply::Uncertain, SessionReply::MaintenanceDeclined)
        })
    }
}

impl Failure {
    /// The wire refusal, or `None` when an effect is not known.
    fn decline(self) -> Option<Decline> {
        use MaintenanceRefusal as Refusal;
        Some(match self {
            Self::Closed => Decline::Closed,
            Self::NoRun => Decline::NoRun,
            Self::NotRunning => Decline::NotRunning,
            Self::WrongExecution => Decline::WrongExecution,
            Self::SolicitationMismatch => Decline::SolicitationMismatch,
            Self::Declined => Decline::Declined,
            Self::Refused(refusal) => match refusal {
                Refusal::NoQualifiedBound => Decline::NoQualifiedBound,
                Refusal::BoundDoesNotCover => Decline::BoundDoesNotCover,
                Refusal::InvalidActivation => Decline::InvalidActivation,
                Refusal::WrongExecution => Decline::WrongExecution,
                Refusal::NotPrepared => Decline::NotPrepared,
                Refusal::WrongOffer => Decline::WrongOffer,
                Refusal::ExecutionNotLive => Decline::ExecutionNotLive,
                Refusal::Supervisor(_) => Decline::Supervisor,
                Refusal::NotConfirmed => Decline::NotConfirmed,
                Refusal::Storage => Decline::Storage,
            },
            Self::WrongSolicitation | Self::Uncertain => return None,
        })
    }
}

/// The request must name the exact execution this run was prepared for.
fn names(exact: Exact, request: MaintenanceRequest) -> Result<(), Failure> {
    wire::names(exact, request)
        .then_some(())
        .ok_or(Failure::WrongExecution)
}
