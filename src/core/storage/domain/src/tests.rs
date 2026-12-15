use super::*;
use canaveral_domain_cluster::ReportPermit;
use uuid::Uuid;

#[test]
fn engine_identity_is_scoped_to_the_project() {
    let scope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };
    let id = Uuid::from_u128(3);
    let object = volume_object(scope, id);
    assert_eq!(
        volume_engine_id(object),
        volume_engine_id(volume_object(scope, id))
    );
    for other in [
        ProjectScope {
            organisation_id: Uuid::from_u128(4),
            ..scope
        },
        ProjectScope {
            project_id: Uuid::from_u128(4),
            ..scope
        },
    ] {
        assert_ne!(
            volume_engine_id(object),
            volume_engine_id(volume_object(other, id))
        );
    }
}

#[test]
fn consumer_identity_changes_with_the_execution_permit() {
    let work = PermanentWork {
        object: Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(1),
                    project_id: Uuid::from_u128(2),
                },
                resource_kind: PermanentKind::Vm,
            },
            id: Uuid::from_u128(3),
        },
        replica: 0,
        permit: ReportPermit {
            id: 8,
            reservation_revision: Some(5),
            protection: Default::default(),
            node: NodeActor {
                node_id: Uuid::from_u128(6),
                incarnation: 7,
            },
            generation: 1,
        },
    };
    let replacement = PermanentWork {
        permit: ReportPermit {
            id: 9,
            ..work.permit
        },
        ..work
    };
    assert_ne!(volume_consumer_id(work), volume_consumer_id(replacement));
}
