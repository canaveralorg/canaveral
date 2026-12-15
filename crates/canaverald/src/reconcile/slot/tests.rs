use super::*;
use canaveral_domain::{
    Collection, ImageRef, PermanentCondition, PermanentConfig, PermanentKind, PermanentManager,
    PermanentReservation, PermanentResource, PermanentRun, PermanentSpec, ProjectScope,
    ReplicaReport, ReportPermit, Resources, VmBoot, VmSpec, VolumeRequirements,
};
use uuid::Uuid;

const LOCAL: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};
const OTHER: NodeActor = NodeActor {
    node_id: Uuid::from_u128(2),
    incarnation: 1,
};

fn project() -> ProjectScope {
    ProjectScope {
        organisation_id: Uuid::from_u128(10),
        project_id: Uuid::from_u128(11),
    }
}

fn object() -> Object {
    Object {
        collection: Collection::Permanent {
            project: project(),
            resource_kind: PermanentKind::Vm,
        },
        id: Uuid::from_u128(20),
    }
}

fn view() -> PermanentExecution {
    PermanentExecution {
        resource: PermanentResource {
            id: object().id,
            project: project(),
            spec: PermanentSpec {
                schema_version: 1,
                name: "fixture-vm".into(),
                workload: PermanentConfig::Vm(VmSpec {
                    architecture: "x86_64".into(),
                    resources: Resources {
                        cpu_millicores: 100,
                        ..Default::default()
                    },
                    boot: VmBoot::Linux {
                        image: ImageRef {
                            id: Uuid::from_u128(30),
                        },
                    },
                    volumes: Vec::new(),
                    secrets: Vec::new(),
                }),
            },
            version: 7,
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
        runnable: true,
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

fn permit(node: NodeActor) -> ReportPermit {
    ReportPermit {
        id: 5,
        reservation_revision: Some(4),
        protection: PermanentProtection::Local,
        node,
        generation: 3,
    }
}

/// A view whose permit for `LOCAL` may start at once.
fn permitted() -> PermanentExecution {
    let mut view = view();
    view.permit = Some(permit(LOCAL));
    view.reservation = Some(PermanentReservation {
        object: object(),
        replica: 0,
        generation: 3,
        node: LOCAL,
    });
    view
}

fn execution(view: &PermanentExecution) -> Execution {
    Execution {
        object: object(),
        replica: 0,
        permit: view.permit.expect("permit"),
    }
}

fn run(work: Execution) -> PermanentRun {
    PermanentRun {
        work,
        retiring: false,
        first_dispatch: None,
        hold: None,
        resolution: None,
        sample: None,
        exit: None,
    }
}

fn plan(view: &PermanentExecution, assignment: Option<NodeActor>) -> SlotAction {
    plan_slot(&SlotInput {
        node: LOCAL,
        object: object(),
        replica: 0,
        view,
        assignment,
        local: None,
    })
}

#[test]
fn a_slot_held_by_another_node_is_remote_dispatch() {
    assert_eq!(plan(&view(), Some(OTHER)), SlotAction::RemoteDispatch);
    let mut view = view();
    view.permit = Some(permit(OTHER));
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::RemoteDispatch);
}

#[test]
fn a_volume_condition_that_no_longer_matches_is_refreshed_first() {
    let mut view = permitted();
    view.volumes.access = VolumeAccess::RequiresAttachment;
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::RefreshVolumes);
    view.resource.conditions.push(PermanentCondition {
        message: Some("Replica 0".into()),
        ..PermanentConditionType::VolumeNotReady.condition()
    });
    let work = execution(&view);
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::GrantAttachments(work));
    // A protected slot does not refresh its volume condition.
    view.resource.conditions.clear();
    view.protection = PermanentProtection::FailoverProtected;
    assert_ne!(plan(&view, Some(LOCAL)), SlotAction::RefreshVolumes);
}

#[test]
fn an_older_permit_still_running_keeps_the_slot_idle() {
    let mut view = permitted();
    let mut older = execution(&view);
    older.permit.id = 4;
    view.runs.push(run(older));
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::Idle);
}

#[test]
fn a_permitted_slot_refreshes_readiness_before_it_drives() {
    let mut view = permitted();
    let work = execution(&view);
    view.refresh_service_readiness = true;
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::RefreshReadiness(work));
    view.refresh_service_readiness = false;
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::Drive(work));
}

#[test]
fn an_untracked_start_waits_for_its_volumes() {
    let mut view = permitted();
    view.volumes.access = VolumeAccess::Blocked(ErrorCode::VolumeWriterBusy);
    view.resource.conditions.push(PermanentCondition {
        message: Some("Replica 0".into()),
        ..PermanentConditionType::VolumeWriterBusy.condition()
    });
    assert_eq!(
        plan(&view, Some(LOCAL)),
        SlotAction::Blocked(ErrorCode::VolumeWriterBusy)
    );
    // A tracked run is driven whatever its volumes, so it can stop.
    let work = execution(&view);
    view.runs.push(run(work));
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::Drive(work));
}

#[test]
fn a_stopped_untracked_permit_is_forgotten_before_the_local_node_is_read() {
    let mut view = permitted();
    view.resource.observed.push(ReplicaReport {
        permit_id: 5,
        replica: 0,
        generation: 3,
        sequence: 1,
        state: ReplicaState::Stopped,
        exits: 0,
        restarts: 0,
        stop_evidence: None,
    });
    let work = execution(&view);
    assert_eq!(plan(&view, Some(LOCAL)), SlotAction::Forget(work));
    // Without a permit the planner needs the local node record next.
    assert_eq!(plan(&self::view(), None), SlotAction::ReadLocalNode);
}
