//! Removal of deleted routes on the control scan.
//!
//! Network owns the route rule: a route that was deleted is removed once
//! Network has withdrawn it. The control scan only carries that rule, so a
//! deleted route does not stay `Deleting` on a control node that places
//! services remotely and never runs the local reconciler. Virtual machines
//! are not touched here; the local reconciler confirms their removal.

use super::PlacementReconciler;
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

/// What the control scan does with the answer to a confirmation: whether the
/// removal happened and the change should be signalled, or a refusal that
/// only means try again on a later pass. Any other refusal is an error.
fn settle(applied: Applied) -> Result<bool, Failure> {
    match applied {
        Applied::Rejected(code) if try_later(code) => Ok(false),
        Applied::Rejected(code) => Err(Failure::Api(code)),
        _ => Ok(true),
    }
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
    ///
    /// The confirmation is an ordinary write under this node's identity,
    /// replicated or not, like a VM's removal. The leader-proof path of
    /// `propose_command` admits only internal commands that need a proof, so
    /// it would refuse this one on every pass.
    pub(super) async fn confirm_route_removal(
        &self,
        store: &SqliteStore,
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
        let Outcome::V1(applied) = store
            .propose(command)
            .await
            .map_err(|_| Failure::Api(ErrorCode::Unavailable))?;
        if settle(applied)? {
            if let Some(signal) = signal {
                signal.notify();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_store::replication::{
        MemoryNetwork, PeerIdentity, ReplicationOptions, TokioClock,
    };
    use canaverald::{
        control_features::OrdinaryRenewal,
        control_renewal::{AuthorityEpoch, ControlRenewalGate},
    };
    use uuid::Uuid;

    #[test]
    fn only_busy_and_pending_withdrawal_refusals_wait_for_a_later_pass() {
        assert!(try_later(ErrorCode::PermanentBusy));
        assert!(try_later(ErrorCode::IngressWithdrawalPending));
        assert!(!try_later(ErrorCode::Forbidden));
        assert!(!try_later(ErrorCode::Unavailable));
    }

    #[test]
    fn a_held_route_waits_and_any_other_refusal_aborts_the_step() {
        for code in [
            ErrorCode::PermanentBusy,
            ErrorCode::IngressWithdrawalPending,
        ] {
            assert!(!settle(Applied::Rejected(code)).unwrap());
        }
        assert!(matches!(
            settle(Applied::Rejected(ErrorCode::Forbidden)),
            Err(Failure::Api(ErrorCode::Forbidden))
        ));
        assert!(settle(Applied::Empty).unwrap());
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
        populate(store, directory).await
    }

    /// The same fixture on a one-voter replicated store with ordinary
    /// renewal enabled, as a control-only node runs it.
    async fn replicated_fixture(
        directory: &std::path::Path,
    ) -> (SqliteStore, Actor, NodeActor, Object) {
        let identity = PeerIdentity {
            installation_id: Uuid::from_u128(10),
            node_id: Uuid::from_u128(11),
            incarnation: 1,
            epoch: 1,
        };
        let network = MemoryNetwork::new(7, std::sync::Arc::new(TokioClock));
        let mut options = ReplicationOptions::new(network.attach(identity).unwrap());
        options.gate = std::sync::Arc::new(ControlRenewalGate::new(
            OrdinaryRenewal::LeaseAware,
            AuthorityEpoch::BOOTSTRAP,
        ));
        options.membership_domain_effect =
            Some(std::sync::Arc::new(canaverald::ControlDomainEffect));
        let store = SqliteStore::create_replicated(
            directory.join("store"),
            canaveral_store::OpenOptions {
                installation_id: Some(identity.installation_id),
                node_id: Some(identity.node_id),
            },
            options,
        )
        .await
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            while store.leader_command_authority().await.is_err() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("sole voter leads");
        populate(store, directory).await
    }

    async fn populate(
        store: SqliteStore,
        directory: &std::path::Path,
    ) -> (SqliteStore, Actor, NodeActor, Object) {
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

    /// A store refusal that is no "not yet" fails the step and leaves the
    /// route `Deleting`, so the fault is seen instead of retried silently.
    /// A held route cannot be driven here: the store refuses to delete a
    /// route that a claim holds, so the hold never coexists with `Deleting`
    /// through commands; `settle` covers that answer on its own.
    #[tokio::test]
    async fn a_store_refusal_fails_the_step_and_keeps_the_route() {
        let directory = tempfile::tempdir().unwrap();
        let (store, operator, controller, route) = fixture(directory.path()).await;
        delete(&store, operator, route).await;
        // A stale incarnation of the controller is refused by the store.
        let stranger = NodeActor {
            incarnation: controller.incarnation + 1,
            ..controller
        };
        assert_ne!(stranger, controller);
        let outcome = PlacementReconciler::new(stranger)
            .confirm_route_removal(&store, None, route)
            .await;
        assert!(
            matches!(outcome, Err(Failure::Api(ErrorCode::StaleIncarnation))),
            "{outcome:?}"
        );
        assert!(matches!(
            route_row(&store, operator, route).await,
            Some(Resource::Permanent(row)) if row.state == PermanentState::Deleting
        ));
        // The real controller still removes it on its pass.
        PlacementReconciler::new(controller)
            .confirm_route_removal(&store, None, route)
            .await
            .unwrap();
        assert!(route_row(&store, operator, route).await.is_none());
        store.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn deleted_route_is_removed_by_the_control_scan() {
        let directory = tempfile::tempdir().unwrap();
        let (store, operator, controller, route) = fixture(directory.path()).await;
        let mut reconciler = PlacementReconciler::new(controller);
        // A live route is left alone.
        reconciler
            .confirm_route_removal(&store, None, route)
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

    /// A replicated control node with no host role removes a deleted route
    /// through the same scan. The confirmation is an ordinary replicated
    /// write by the node, not a leader-proof command.
    #[tokio::test]
    async fn deleted_route_is_removed_by_the_replicated_control_scan() {
        let directory = tempfile::tempdir().unwrap();
        let (store, operator, controller, route) = replicated_fixture(directory.path()).await;
        delete(&store, operator, route).await;
        let mut reconciler = PlacementReconciler::new(controller);
        while reconciler
            .step_with_resolver(&store, true, None, |_, _| {
                None::<std::future::Ready<Option<ServiceImages>>>
            })
            .await
            .unwrap()
        {}
        assert!(route_row(&store, operator, route).await.is_none());
        store.shutdown().await.unwrap();
    }
}
