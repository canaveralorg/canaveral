//! Removal of deleted routes on the control scan.
//!
//! Network owns the route rule: a route that was deleted is removed once
//! Network has withdrawn it. The control scan only carries that rule, so a
//! deleted route does not stay `Deleting` on a control node that places
//! services remotely and never runs the local reconciler. Virtual machines
//! are not touched here; the local reconciler confirms their removal.

use super::{propose_command, PlacementReconciler};
use crate::local_cli::Failure;
use canaveral_domain::*;
use canaveral_store::SqliteStore;
use canaverald::ChangeSignal;

/// Whether the route row is waiting for its removal to be confirmed.
fn is_deleting(view: &PermanentExecution) -> bool {
    view.resource.state == PermanentState::Deleting
}

/// Whether a refusal only means the removal is not ready yet.
fn try_later(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::PermanentBusy | ErrorCode::IngressWithdrawalPending
    )
}

fn confirmation(controller: NodeActor, object: Object) -> Command {
    let bytes = serde_json::to_vec(&("confirm-route-removal", controller, object))
        .expect("serializable route removal identity");
    let fingerprint = Fingerprint::of(&bytes);
    let id = uuid::Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length"));
    Command::V2(CommandV2 {
        actor: Actor::Node(controller),
        at: 0,
        operation: Some(Operation { id, fingerprint }),
        if_match: None,
        mutation: Mutation::ConfirmPermanentRemoval { object },
    })
}

impl PlacementReconciler {
    /// Confirm the removal of a route that is `Deleting`. A route that is
    /// not deleting, still busy or still claimed by Network is left for a
    /// later pass.
    pub(super) async fn confirm_route_removal(
        &self,
        store: &SqliteStore,
        replicated: bool,
        signal: Option<&ChangeSignal>,
        object: Object,
    ) -> Result<(), Failure> {
        let View::PermanentExecution(view) = self
            .read(store, QueryKind::PermanentExecution { object, replica: 0 })
            .await?
        else {
            return Err(crate::local("unexpected route execution state"));
        };
        if !is_deleting(&view) {
            return Ok(());
        }
        let command = confirmation(self.controller, object);
        let Outcome::V1(applied) = propose_command(store, replicated, command).await?;
        match applied {
            Applied::Rejected(code) if try_later(code) => Ok(()),
            Applied::Rejected(code) => Err(Failure::Api(code)),
            _ => {
                if let Some(signal) = signal {
                    signal.notify();
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn only_busy_and_pending_withdrawal_refusals_wait_for_a_later_pass() {
        assert!(try_later(ErrorCode::PermanentBusy));
        assert!(try_later(ErrorCode::IngressWithdrawalPending));
        assert!(!try_later(ErrorCode::Forbidden));
        assert!(!try_later(ErrorCode::Unavailable));
    }

    #[test]
    fn the_confirmation_is_one_deterministic_operation_per_route() {
        let controller = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        let route = |id| Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                resource_kind: PermanentKind::Route,
            },
            id: Uuid::from_u128(id),
        };
        let operation = |command| {
            let Command::V2(CommandV2 { operation, .. }) = command;
            operation.unwrap()
        };
        assert_eq!(
            operation(confirmation(controller, route(4))).id,
            operation(confirmation(controller, route(4))).id
        );
        assert_ne!(
            operation(confirmation(controller, route(4))).id,
            operation(confirmation(controller, route(5))).id
        );
    }

    async fn propose(store: &SqliteStore, actor: Actor, mutation: Mutation) -> Applied {
        let bytes = serde_json::to_vec(&mutation).unwrap();
        let Outcome::V1(applied) = store
            .propose(Command::V2(CommandV2 {
                actor,
                at: 0,
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(&bytes),
                }),
                if_match: None,
                mutation,
            }))
            .await
            .unwrap();
        applied
    }

    /// A control node, an operator session and a route in a project.
    async fn fixture(directory: &std::path::Path) -> (SqliteStore, Actor, NodeActor, Object) {
        let store = SqliteStore::create(
            &directory.join("store"),
            canaveral_store::OpenOptions::default(),
        )
        .await
        .unwrap();
        let loaded =
            canaverald::initialise_durable(&store, directory, "Fixture", "Control", false, |_| {
                Ok(())
            })
            .await
            .unwrap();
        let bootstrap = CredentialKind::Setup
            .verifier(&loaded.setup_credential.unwrap())
            .unwrap();
        let account_id = bootstrap.setup_account_id();
        let setup = propose(
            &store,
            Actor::Setup(bootstrap),
            Mutation::RedeemSetup {
                account_id,
                display_name: "Operator".into(),
                password: PasswordHash::prepare("fixture operator password").unwrap(),
            },
        )
        .await;
        assert!(!matches!(setup, Applied::Rejected(_)), "{setup:?}");
        let session = CredentialKind::Session
            .verifier(&CredentialKind::Session.generate().unwrap())
            .unwrap();
        let expires_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 600;
        propose(
            &store,
            Actor::Internal,
            Mutation::SignIn {
                account_id,
                checked_version: 1,
                session_id: Uuid::new_v4(),
                verifier: session,
                expires_at,
            },
        )
        .await;
        let operator = Actor::Session(session);
        let project = ProjectScope {
            organisation_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
        };
        propose(
            &store,
            operator,
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Fixture organisation".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
        )
        .await;
        propose(
            &store,
            operator,
            Mutation::CreateProject {
                project,
                name: "Fixture project".into(),
                first_owner_id: Uuid::new_v4(),
            },
        )
        .await;
        let route = Object {
            collection: Collection::Permanent {
                project,
                resource_kind: PermanentKind::Route,
            },
            id: Uuid::from_u128(5),
        };
        let created = propose(
            &store,
            operator,
            Mutation::CreatePermanent {
                object: route,
                manager: PermanentManager::Direct,
                spec: Box::new(PermanentSpec {
                    schema_version: 1,
                    name: "fixture-route".into(),
                    workload: PermanentConfig::Route(RouteSpec {
                        listener: RouteListener::Tcp { port: 8080 },
                        backend: RouteBackend::Service {
                            service_id: Uuid::from_u128(6),
                            port: "http".into(),
                        },
                        audience: RouteAudience::MeshOnly,
                    }),
                }),
            },
        )
        .await;
        assert!(matches!(created, Applied::Resource(_)), "{created:?}");
        let controller = NodeActor {
            node_id: store.identity().node_id,
            incarnation: 1,
        };
        (store, operator, controller, route)
    }

    async fn route_row(store: &SqliteStore, operator: Actor, route: Object) -> Option<Resource> {
        store
            .read(Query {
                actor: operator,
                at: 0,
                kind: QueryKind::Get(Subject::Object(route)),
            })
            .await
            .unwrap()
            .ok()
            .map(|view| match view.value {
                View::Resource(resource) => resource,
                other => panic!("unexpected view {other:?}"),
            })
    }

    async fn delete(store: &SqliteStore, operator: Actor, route: Object) {
        let Some(Resource::Permanent(row)) = route_row(store, operator, route).await else {
            panic!("route missing");
        };
        let Outcome::V1(applied) = store
            .propose(Command::V2(CommandV2 {
                actor: operator,
                at: 0,
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(b"delete route"),
                }),
                if_match: Some(row.version),
                mutation: Mutation::DeletePermanent { object: route },
            }))
            .await
            .unwrap();
        assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    }

    #[tokio::test]
    async fn deleted_route_is_removed_by_the_control_scan() {
        let directory = tempfile::tempdir().unwrap();
        let (store, operator, controller, route) = fixture(directory.path()).await;
        let mut reconciler = PlacementReconciler::new(controller);
        // A live route is left alone.
        reconciler
            .confirm_route_removal(&store, false, None, route)
            .await
            .unwrap();
        assert!(matches!(
            route_row(&store, operator, route).await,
            Some(Resource::Permanent(row)) if row.state == PermanentState::Desired
        ));
        delete(&store, operator, route).await;
        // The scan itself reaches the route and confirms its removal.
        while reconciler
            .step_with_resolver(&store, false, None, |_, _| {
                None::<std::future::Ready<Option<ServiceImages>>>
            })
            .await
            .unwrap()
        {}
        assert!(route_row(&store, operator, route).await.is_none());
        store.shutdown().await.unwrap();
    }
}
