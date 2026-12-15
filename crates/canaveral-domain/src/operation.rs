//! The route of each operation as the domain uses it: method, path template
//! and `x-authorization` actions, read from the operation metadata generated
//! from the API contract (`canaveral_api::OPERATIONS`). The domain keeps no
//! route table of its own.

use canaveral_api::{operation, OperationId};
use canaveral_domain_identity::Action;
use std::sync::LazyLock;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HttpRoute {
    pub(crate) method: &'static str,
    pub(crate) template: &'static str,
    pub(crate) actions: &'static [Action],
}

/// The route of `id`.
pub(crate) fn route(id: OperationId) -> HttpRoute {
    ROUTES[id as usize]
}

/// Every route, indexed by `OperationId as usize`. The contract's action
/// names are resolved once, by their serde names, to the domain's `Action`.
static ROUTES: LazyLock<Vec<HttpRoute>> = LazyLock::new(|| {
    OperationId::ALL
        .iter()
        .enumerate()
        .map(|(index, &id)| {
            assert_eq!(id as usize, index, "OperationId::ALL is out of order");
            let operation = operation(id);
            let actions: Vec<Action> = operation
                .actions
                .iter()
                .map(|action| action_named(action.name))
                .collect();
            HttpRoute {
                method: operation.method.as_str(),
                template: operation.path,
                actions: Vec::leak(actions),
            }
        })
        .collect()
});

/// The domain action the contract calls `name`.
fn action_named(name: &str) -> Action {
    serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .unwrap_or_else(|_| panic!("the contract action {name} is not a domain Action"))
}

impl HttpRoute {
    pub(crate) fn path(self, ids: &[Uuid]) -> String {
        let mut ids = ids.iter();
        let mut path = String::new();
        for segment in self.template.split('/').skip(1) {
            path.push('/');
            if segment.starts_with('{') {
                path.push_str(&ids.next().expect("route parameter").to_string());
            } else {
                path.push_str(segment);
            }
        }
        assert!(ids.next().is_none(), "extra route parameter");
        path
    }

    pub(crate) fn action(self) -> Action {
        let [action] = self.actions else {
            panic!("use the action for the watch scope")
        };
        *action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every operation of the contract resolves, with at least one action
    /// the domain knows, and a binding for the domain to honour.
    #[test]
    fn every_operation_resolves() {
        for &id in OperationId::ALL {
            let route = route(id);
            let operation = operation(id);
            assert_eq!(route.method, operation.method.as_str());
            assert_eq!(route.template, operation.path);
            assert_eq!(route.actions.len(), operation.actions.len(), "{id:?}");
            assert!(!route.actions.is_empty(), "{id:?}");
            assert!(
                operation.binding.is_some(),
                "{id:?} has no x-domain-binding"
            );
        }
    }

    /// The receipt path of a route is the template with its parameters
    /// filled in order, as the routes table wrote it before the switch.
    #[test]
    fn route_path_fills_parameters_in_order() {
        let organisation = Uuid::from_u128(1);
        let project = Uuid::from_u128(2);
        let key = Uuid::from_u128(3);
        let route = route(OperationId::CreateProjectKey);
        assert_eq!(route.method, "PUT");
        assert_eq!(
            route.path(&[organisation, project, key]),
            format!("/organisations/{organisation}/projects/{project}/keys/{key}")
        );
        assert_eq!(route.action(), Action::ManageProjectKeys);
        assert_eq!(
            super::route(OperationId::WatchResources).actions,
            [
                Action::WatchInstallation,
                Action::WatchOrganisation,
                Action::WatchProject
            ]
        );
    }
}
