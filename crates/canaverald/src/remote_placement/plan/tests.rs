use super::*;
use canaveral_domain::{
    Collection, ErrorCode, ImageRef, Object, PermanentConfig, PermanentKind, PermanentManager,
    PermanentProtection, PermanentReservation, PermanentResource, PermanentRun, PermanentSpec,
    PermanentWork, ProjectScope, Resources, RestartPolicy, ServiceContainer, ServiceSpec,
    VolumeAccess, VolumeRequirements,
};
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
fn view() -> PermanentExecution {
    let object = object();
    let Collection::Permanent { project, .. } = object.collection else {
        unreachable!()
    };
    PermanentExecution {
        resource: PermanentResource {
            id: object.id,
            project,
            spec: PermanentSpec {
                schema_version: 1,
                name: "fixture-service".into(),
                workload: PermanentConfig::Service(ServiceSpec {
                    architecture: "x86_64".into(),
                    replicas: 2,
                    containers: vec![ServiceContainer {
                        name: "web".into(),
                        image: ImageRef {
                            id: Uuid::from_u128(5),
                        },
                        resources: Resources {
                            cpu_millicores: 100,
                            ..Default::default()
                        },
                        ports: Vec::new(),
                        health_check: None,
                        restart_policy: RestartPolicy::OnFailure,
                        volumes: Vec::new(),
                        secrets: Vec::new(),
                        command: None,
                        args: None,
                    }],
                }),
            },
            version: 9,
            generation: 3,
            state: PermanentState::Desired,
            managed_by: PermanentManager::Direct,
            drift: None,
            observed: Vec::new(),
            conditions: Vec::new(),
            replica_steps: Vec::new(),
            ingress_routes: Vec::new(),
        },
        permit: None,
        runnable: false,
        reservation: None,
        reservation_revision: None,
        protection: PermanentProtection::Local,
        runs: Vec::new(),
        restart_blocked: false,
        restart_reserved: false,
        refresh_service_readiness: false,
        retiring_replica: None,
        restart_due: false,
        volumes: VolumeRequirements {
            node: None,
            access: VolumeAccess::Ready,
        },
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

fn placement(images_pinned: bool, decision: PlacementDecision) -> Placement {
    Placement {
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
    assert_eq!(withdrawing(&view, 2), None);
    assert_eq!(plan_visit(&view, None, 2), VisitAction::Done);
    assert_eq!(withdrawing(&view, 1), Some(false));
}

#[test]
fn a_withdrawn_slot_cleans_up_its_permit_then_releases() {
    let mut view = view();
    view.resource.state = PermanentState::Deleting;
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
