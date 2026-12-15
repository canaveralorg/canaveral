use super::*;
use canaveral_domain_cluster::{PermanentHold, PermanentProtection, PermanentWork, Resources};
use canaveral_domain_foundation::{Collection, ErrorCode, Object, PermanentKind, ProjectScope};
use uuid::Uuid;

const HOST: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};

fn object() -> Object {
    Object {
        collection: Collection::Permanent {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(2),
                project_id: Uuid::from_u128(3),
            },
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(4),
    }
}

/// A desired service with two replicas at generation 3.
fn view() -> ServiceSlot<Vec<PermanentRun>> {
    ServiceSlot {
        state: PermanentState::Desired,
        generation: 3,
        replicas: 2,
        retiring_replica: None,
        permit: None,
        reservation: None,
        runs: Vec::new(),
        restart_blocked: false,
        restart_reserved: false,
    }
}

fn permit(generation: Version) -> ReportPermit {
    ReportPermit {
        id: 6,
        reservation_revision: Some(5),
        protection: PermanentProtection::Local,
        node: HOST,
        generation,
    }
}

fn reservation(generation: Version) -> PermanentReservation {
    PermanentReservation {
        object: object(),
        replica: 0,
        generation,
        node: HOST,
    }
}

/// An unstarted run of `permit` that a newer generation may clean up.
fn unstarted(permit: ReportPermit) -> PermanentRun {
    PermanentRun {
        work: PermanentWork {
            object: object(),
            replica: 0,
            permit,
        },
        retiring: false,
        first_dispatch: None,
        hold: None,
        resolution: None,
        sample: None,
        exit: None,
    }
}

fn placement(images_pinned: bool, decision: PlacementDecision) -> VisitPlacement {
    VisitPlacement {
        images_pinned,
        registry_allowed: true,
        decision,
    }
}

fn place() -> PlacementDecision {
    PlacementDecision::Place {
        node: HOST,
        expected_revision: 12,
        resources: Resources::default(),
        borrowed: Resources::default(),
    }
}

#[test]
fn a_slot_outside_the_service_is_done() {
    let view = view();
    assert_eq!(slot_withdrawing(&view, 2), None);
    assert_eq!(plan_visit(&view, None, 2), VisitAction::Done);
    assert_eq!(slot_withdrawing(&view, 1), Some(false));
}

#[test]
fn a_withdrawn_slot_cleans_up_its_permit_then_releases() {
    let mut view = view();
    view.state = PermanentState::Deleting;
    // The last replica of a deleted service releases even without a reservation.
    assert_eq!(
        plan_visit(&view, None, 1),
        VisitAction::Release { withdrawing: true }
    );
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
    view.permit = Some(permit(3));
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
    view.runs.push(unstarted(permit(3)));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::CleanupOffer {
            permit: permit(3),
            withdrawing: true,
        }
    );
}

#[test]
fn an_older_generation_permit_is_cleaned_up_before_a_start() {
    let mut view = view();
    view.permit = Some(permit(2));
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
    view.runs.push(unstarted(permit(2)));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::CleanupOffer {
            permit: permit(2),
            withdrawing: false,
        }
    );
}

#[test]
fn an_unused_reservation_is_released() {
    let mut view = view();
    view.reservation = Some(reservation(2));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: false }
    );
    view.reservation = Some(reservation(3));
    view.restart_blocked = true;
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: false }
    );
    // A timed back-off keeps its reservation for the restart.
    view.restart_reserved = true;
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
}

#[test]
fn unpinned_images_are_resolved_by_replica_zero_only() {
    let view = view();
    assert_eq!(plan_visit(&view, None, 0), VisitAction::ReadPlacement);
    let unpinned = placement(false, place());
    assert_eq!(
        plan_visit(&view, Some(&unpinned), 0),
        VisitAction::ResolveImages {
            registry_allowed: true
        }
    );
    assert_eq!(plan_visit(&view, Some(&unpinned), 1), VisitAction::Done);
}

#[test]
fn pinned_images_reserve_a_host_then_offer_it() {
    let mut view = view();
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::Reserve {
            node: HOST,
            ledger_revision: 12,
        }
    );
    let blocked = PlacementDecision::Blocked {
        reason: ErrorCode::VolumeNotReady,
        preemption: None,
    };
    assert_eq!(
        plan_visit(&view, Some(&placement(true, blocked)), 0),
        VisitAction::Done
    );
    view.reservation = Some(reservation(3));
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::StartOffer { node: HOST }
    );
}

#[test]
fn a_scaled_down_slot_cleans_up_its_permit_then_releases() {
    let mut view = view();
    view.retiring_replica = Some(0);
    assert_eq!(slot_withdrawing(&view, 0), Some(true));
    // Nothing to clean up: the slot's capacity goes back at once.
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: true }
    );
    view.permit = Some(permit(3));
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
    view.runs.push(unstarted(permit(3)));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::CleanupOffer {
            permit: permit(3),
            withdrawing: true,
        }
    );
}

#[test]
fn a_blocked_restart_without_a_reservation_waits() {
    let mut view = view();
    view.restart_blocked = true;
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::Done
    );
    // With an unused reservation the same slot releases it instead.
    view.reservation = Some(reservation(3));
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::Release { withdrawing: false }
    );
}

#[test]
fn a_permit_is_cleanup_ready_only_when_its_execution_is_done() {
    let mut view = view();
    let current = permit(3);
    view.permit = Some(current);
    // A current permit that never dispatched is not abandoned.
    view.runs.push(unstarted(current));
    assert!(!cleanup_ready(&view, current));
    // Once its generation is replaced it is.
    view.generation = 4;
    assert!(cleanup_ready(&view, current));
    // Another permit's run says nothing about this one.
    assert!(!cleanup_ready(&view, permit(2)));
    // A retired run is ready once its absence is proven and nothing holds it.
    view.generation = 3;
    view.runs[0].retiring = true;
    assert!(!cleanup_ready(&view, current));
    view.runs[0].resolution = Some(PermanentResolution::Absent);
    assert!(cleanup_ready(&view, current));
    view.runs[0].hold = Some(PermanentHold::Observe);
    assert!(!cleanup_ready(&view, current));
}
