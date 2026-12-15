//! Container's placement policy for one visit to a service replica slot. The
//! control daemon scans, reads the facts, asks [`plan_visit`] what to do and
//! submits at most one placement action; it keeps only the scan, the retry,
//! the image lookup through its resolver port, logging and the submit.
//!
//! The planner is a pure function of the committed execution view and the
//! placement facts the daemon read. It touches no reader and no record name.

use canaveral_domain_cluster::{
    NodeActor, PermanentObservationState, PermanentReservation, PermanentResolution, PermanentRun,
    PlacementDecision, ReportPermit,
};
use canaveral_domain_foundation::{PermanentState, Version};

/// Facts of one service slot at a committed revision.
pub struct ServiceSlot<R> {
    pub state: PermanentState,
    pub generation: Version,
    pub replicas: u16,
    pub retiring_replica: Option<u16>,
    pub permit: Option<ReportPermit>,
    pub reservation: Option<PermanentReservation>,
    pub runs: R,
    pub restart_blocked: bool,
    pub restart_reserved: bool,
}

/// The placement facts for a slot that may need a new execution.
pub struct VisitPlacement {
    pub images_pinned: bool,
    pub registry_allowed: bool,
    pub decision: PlacementDecision,
}

/// The one action a visit takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisitAction {
    /// Hand the permit back to its host for ordered cleanup. A withdrawing
    /// slot (deleted or scaled down) is finished afterwards; otherwise the
    /// slot is visited again for its start offer.
    CleanupOffer {
        permit: ReportPermit,
        withdrawing: bool,
    },
    /// Hand the slot's reservation back to the host's budget.
    Release {
        withdrawing: bool,
    },
    /// The next decision needs the slot's placement facts.
    ReadPlacement,
    /// Resolve and pin the service's images; replica 0 does this for all.
    ResolveImages {
        registry_allowed: bool,
    },
    /// Reserve capacity on the placed host.
    Reserve {
        node: NodeActor,
        ledger_revision: Version,
    },
    /// Offer the reserved host a permit for this generation.
    StartOffer {
        node: NodeActor,
    },
    Done,
}

/// Whether a visit to this slot can act, and if so whether the slot is
/// being withdrawn (its service deleted or this replica scaled down).
pub fn slot_withdrawing(
    view: &ServiceSlot<impl AsRef<[PermanentRun]>>,
    replica: u16,
) -> Option<bool> {
    let deleting = view.state == PermanentState::Deleting;
    let scaling_down = view.retiring_replica == Some(replica);
    if !scaling_down && replica >= view.replicas {
        return None;
    }
    if view.state != PermanentState::Desired && !deleting {
        return None;
    }
    Some(deleting || scaling_down)
}

/// Whether `permit`'s execution is done and its host can be handed the
/// permit back for cleanup: a retired run with its absence proven, a run
/// whose container exited with no hold pending, or a permit that was never
/// dispatched and is being deleted, scaled down or replaced.
///
/// This is a pre-filter on the committed view. The transaction-time check in
/// `apply/container/placement.rs`, which reads the `RemoteProgress` receipts,
/// stays authoritative: an offer the planner sends too early is refused
/// there and tried again on a later pass.
fn cleanup_ready(view: &ServiceSlot<impl AsRef<[PermanentRun]>>, permit: ReportPermit) -> bool {
    let deleting = view.state == PermanentState::Deleting;
    view.runs.as_ref().iter().any(|run| {
        // The view is one slot's, so a run's replica is the visited one.
        let scaling_down = view.retiring_replica == Some(run.work.replica);
        run.work.permit == permit
            && ((run.retiring
                && run.hold.is_none()
                && run.resolution == Some(PermanentResolution::Absent))
                || run.sample.is_some_and(|sample| {
                    matches!(
                        sample.state,
                        PermanentObservationState::Exited {
                            container: Some(_),
                            pending_hold: None,
                            ..
                        }
                    )
                })
                || ((deleting || scaling_down || permit.generation < view.generation)
                    && run.first_dispatch.is_none()
                    && run.sample.is_none()
                    && run.hold.is_none()))
    })
}

pub fn plan_visit(
    view: &ServiceSlot<impl AsRef<[PermanentRun]>>,
    placement: Option<&VisitPlacement>,
    replica: u16,
) -> VisitAction {
    let Some(withdrawing) = slot_withdrawing(view, replica) else {
        return VisitAction::Done;
    };
    let scaling_down = view.retiring_replica == Some(replica);
    if withdrawing {
        // Renewal is withdrawn. A possibly running permit waits for
        // the host's ordered report before reconciliation can release it.
        return match view.permit {
            Some(permit) if cleanup_ready(view, permit) => VisitAction::CleanupOffer {
                permit,
                withdrawing,
            },
            Some(_) => VisitAction::Done,
            None if scaling_down || view.reservation.is_some() || replica + 1 == view.replicas => {
                VisitAction::Release { withdrawing }
            }
            None => VisitAction::Done,
        };
    }
    if let Some(permit) = view.permit {
        if cleanup_ready(view, permit) {
            return VisitAction::CleanupOffer {
                permit,
                withdrawing,
            };
        }
        return VisitAction::Done;
    }
    // An older generation's reservation, or one the restart policy
    // leaves unused at this generation, goes back to the host's budget
    // once the old permit is cleaned up. A timed back-off keeps its
    // reservation for the restart.
    if view
        .reservation
        .is_some_and(|held| held.generation < view.generation)
        || (view.reservation.is_some() && view.restart_blocked && !view.restart_reserved)
    {
        return VisitAction::Release { withdrawing };
    }
    if view.restart_blocked {
        return VisitAction::Done;
    }
    let Some(placement) = placement else {
        return VisitAction::ReadPlacement;
    };
    let generation = view.generation;
    if !placement.images_pinned {
        // Other replicas use the same committed pin.
        if replica == 0 {
            return VisitAction::ResolveImages {
                registry_allowed: placement.registry_allowed,
            };
        }
        return VisitAction::Done;
    }
    if let Some(reservation) = view
        .reservation
        .filter(|reservation| reservation.generation == generation)
    {
        VisitAction::StartOffer {
            node: reservation.node,
        }
    } else if let PlacementDecision::Place {
        node,
        expected_revision,
        ..
    } = placement.decision
    {
        VisitAction::Reserve {
            node,
            ledger_revision: expected_revision,
        }
    } else {
        VisitAction::Done
    }
}

#[cfg(test)]
mod tests;
