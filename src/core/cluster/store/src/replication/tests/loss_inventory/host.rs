use super::*;
use crate::tests::{command, operator};
use canaveral_domain::{
    testing::compute::{vm_object, VmExecutionFixture, VmExecutionPlan},
    Actor, Applied, ControlCaIssuer, CredentialKind, HostRole, Mutation, NodeActor, NodeBudgets,
    NodeRoles, ProjectScope, Query, QueryKind, Resource, Resources, View,
};

/// Place three VM replicas on the same host enrolled after the voter roster is pinned.
pub(super) async fn placed(store: &SqliteStore) -> [VmExecutionFixture; 3] {
    place(store, [false; 3]).await
}

pub(super) async fn placed_cluster(store: &SqliteStore) -> [VmExecutionFixture; 3] {
    assert!(store.enable_vm_dispatch().await.unwrap());
    place(store, [true; 3]).await
}

pub(super) async fn placed_mixed(store: &SqliteStore) -> [VmExecutionFixture; 3] {
    assert!(store.enable_vm_dispatch().await.unwrap());
    place(store, [true, true, false]).await
}

async fn place(store: &SqliteStore, clustered: [bool; 3]) -> [VmExecutionFixture; 3] {
    let at = committed_clock(store).await;
    let View::Resource(Resource::Node(local)) = store
        .read(Query {
            actor: Actor::Internal,
            at,
            kind: QueryKind::LocalNode {
                node_id: store.identity().node_id,
            },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("no control node");
    };
    let controller = NodeActor {
        node_id: local.id,
        incarnation: local.cluster.incarnation,
    };
    let applied = |command| async move {
        let Outcome::V1(applied) = store.propose(command).await.unwrap();
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        applied
    };

    let ca = match local.cluster.control_ca {
        Some(ca) => ca,
        None => {
            let ca = control_ca(0);
            applied(command(
                Actor::Node(controller),
                99_401,
                None,
                Mutation::PublishControlCa {
                    node: controller,
                    ca: ca.clone(),
                    enrolment_public_key: None,
                },
            ))
            .await;
            ca
        }
    };
    let kind = CredentialKind::Join;
    let verifier = kind.verifier(&kind.generate().unwrap()).unwrap();
    applied(command(
        operator(),
        99_402,
        None,
        Mutation::CreateJoinToken {
            id: Uuid::from_u128(99_402),
            verifier,
            ttl_seconds: None,
            name: None,
            roles: Some(NodeRoles {
                control: false,
                host: [HostRole::Vm].into(),
            }),
        },
    ))
    .await;
    let Applied::Resource(Resource::Node(enrolled)) = applied(command(
        Actor::Join(verifier),
        99_403,
        None,
        Mutation::EnrolNode {
            node_id: Uuid::from_u128(99_400),
            previous_incarnation: None,
            name: "Loss inventory host".into(),
            inventory: local.inventory,
            mesh_public_key: "loss-inventory-mesh-key".into(),
            enrolment_public_key: None,
            endpoints: vec![],
        },
    ))
    .await
    else {
        panic!("enrolment did not return the host");
    };
    let node = NodeActor {
        node_id: enrolled.id,
        incarnation: enrolled.cluster.incarnation,
    };
    let Applied::Resource(Resource::Node(active)) = applied(command(
        Actor::Node(controller),
        99_404,
        None,
        Mutation::ActivateNode {
            node,
            certificate_fingerprint: "loss-inventory-certificate".into(),
            certificate_issuer: ControlCaIssuer {
                node_id: controller.node_id,
                ca_fingerprint: ca.fingerprint().to_owned(),
            },
            control_ca: None,
        },
    ))
    .await
    else {
        panic!("activation did not return the host");
    };
    let Applied::Resource(Resource::Node(mut host)) = applied(command(
        operator(),
        99_405,
        Some(active.version),
        Mutation::ConfigureNode {
            node,
            name: None,
            roles: None,
            tenancy: None,
            budgets: Some(NodeBudgets {
                permanent: Resources {
                    cpu_millicores: 100,
                    ..Resources::default()
                },
                ..NodeBudgets::default()
            }),
        },
    ))
    .await
    else {
        panic!("budget configuration did not return the host");
    };

    let project = ProjectScope {
        organisation_id: Uuid::from_u128(99_410),
        project_id: Uuid::from_u128(99_411),
    };
    let plans = [99_412, 99_413, 99_414].map(|id| VmExecutionPlan {
        object: vm_object(project, Uuid::from_u128(id)),
        owner: operator(),
        controller,
        node,
        architecture: host.inventory.architecture.clone(),
        at,
    });
    for command in plans[0].tenant() {
        applied(command).await;
    }

    let mut fixtures = Vec::with_capacity(plans.len());
    for (plan, clustered) in plans.into_iter().zip(clustered) {
        let mut create = plan.create();
        if clustered {
            let Command::V2(body) = &mut create;
            let Mutation::CreatePermanent {
                object,
                spec,
                manager,
            } = body.mutation.clone()
            else {
                unreachable!();
            };
            body.mutation = Mutation::CreateClusterVm {
                object,
                spec,
                manager,
            };
        }
        applied(create).await;
        let Applied::Resource(Resource::Node(assigned)) =
            applied(plan.assign(host.cluster.ledger_revision)).await
        else {
            panic!("assignment did not return the host");
        };
        host = assigned;
        let Applied::PermanentPermit(permit) = applied(plan.permit()).await else {
            panic!("no VM permit");
        };
        if clustered {
            assert_eq!(
                permit.protection,
                canaveral_domain::PermanentProtection::FailoverProtected
            );
            assert_eq!(permit.node, plan.node);
            assert!(permit.reservation_revision.is_some());
            fixtures.push(VmExecutionFixture {
                object: plan.object,
                replica: 0,
                workload_id: plan.workload_id(),
                permit,
                generation: permit.generation,
                node: plan.node,
            });
        } else {
            fixtures.push(plan.placed(permit));
        }
    }
    fixtures.try_into().unwrap()
}
