//! Route specs: how a permanent route listens, which backend it forwards to
//! and who may reach it. `PermanentConfig::Route` carries a `RouteSpec`.

use crate::{
    CommandV2, ErrorCode, Mutation, Object, PermanentConfig, PermanentResource, PermanentSpec,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RouteListener {
    Https { hostname: String },
    Tcp { port: u16 },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RouteBackend {
    Service { service_id: Uuid, port: String },
    Environment { request_id: Uuid, port: u16 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteAudience {
    Public,
    ProjectMembers,
    MeshOnly,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteSpec {
    pub listener: RouteListener,
    pub backend: RouteBackend,
    pub audience: RouteAudience,
}

impl RouteSpec {
    /// Whether the route is valid on its own, as replicated apply judges it.
    /// A reserved hostname is its own refusal; every other problem is
    /// `Ok(false)`. The hostname rules are frozen at `0.10.0-rc.1`, so a route
    /// committed then under a zone reserved since, such as `.cvl`, applies the
    /// same way on every voter. New routes meet the strict rules in
    /// [`admit_hostnames`] before proposal.
    pub(crate) fn validate(&self) -> Result<bool, ErrorCode> {
        let listener = match &self.listener {
            RouteListener::Https { hostname } => match crate::replay_canonical_hostname(hostname) {
                Err(ErrorCode::HostnameReserved) => return Err(ErrorCode::HostnameReserved),
                result => result.is_ok(),
            },
            RouteListener::Tcp { port } => *port != 0,
        };
        Ok(listener
            && match &self.backend {
                RouteBackend::Service { service_id, port } => {
                    !service_id.is_nil() && canaveral_domain_foundation::label(port)
                }
                RouteBackend::Environment { request_id, port } => {
                    !request_id.is_nil() && *port != 0
                }
            })
    }

    /// Refuse a hostname that new work may no longer use. Only a reserved
    /// name is refused here; apply decides every other problem.
    fn admit(&self) -> Result<(), ErrorCode> {
        match &self.listener {
            RouteListener::Https { hostname }
                if crate::canonical_hostname(hostname) == Err(ErrorCode::HostnameReserved) =>
            {
                Err(ErrorCode::HostnameReserved)
            }
            _ => Ok(()),
        }
    }
}

/// Strict hostname admission of a new command, checked before it is proposed.
///
/// Replicated apply judges hostnames by the rules frozen at `0.10.0-rc.1`, so
/// a route, edit or claim committed before `cvl` was reserved keeps its
/// outcome on a voter that applies it late. New work must not use such a
/// name: this refuses, with `hostname_reserved`, a create whose route names
/// one, an edit whose merged route still names one, and a claim on a route
/// generation that names one. `current` is the committed resource the
/// command targets, as the proposing node last applied it; when it is
/// missing, or not at the edit's precondition or the claim's route
/// generation, the command is left to apply. Every other problem is left to
/// apply too, so the refusal codes stay those of apply.
pub fn admit_hostnames(
    command: &CommandV2,
    current: Option<&PermanentResource>,
) -> Result<(), ErrorCode> {
    let route = |spec: &PermanentSpec| match &spec.workload {
        PermanentConfig::Route(route) => route.admit(),
        _ => Ok(()),
    };
    let current = |object: &Object| current.filter(|row| row.id == object.id);
    match &command.mutation {
        Mutation::CreatePermanent { spec, .. } | Mutation::CreateClusterVm { spec, .. } => {
            route(spec)
        }
        Mutation::EditPermanent { object, patch, .. } if patch.is_object() => {
            let Some(row) = current(object).filter(|row| command.if_match == Some(row.version))
            else {
                return Ok(());
            };
            let Ok(mut merged) = serde_json::to_value(&row.spec) else {
                return Ok(());
            };
            crate::permanent::merge_patch(&mut merged, patch);
            PermanentSpec::decode_write(merged).map_or(Ok(()), |spec| route(&spec))
        }
        Mutation::ClaimHostname {
            route: object,
            route_generation,
            ..
        } => current(object)
            .filter(|row| row.generation == *route_generation)
            .map_or(Ok(()), |row| route(&row.spec)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(listener: RouteListener, backend: RouteBackend) -> RouteSpec {
        RouteSpec {
            listener,
            backend,
            audience: RouteAudience::Public,
        }
    }

    fn https(hostname: &str) -> RouteListener {
        RouteListener::Https {
            hostname: hostname.into(),
        }
    }

    fn service(id: u128, port: &str) -> RouteBackend {
        RouteBackend::Service {
            service_id: Uuid::from_u128(id),
            port: port.into(),
        }
    }

    fn environment(id: u128, port: u16) -> RouteBackend {
        RouteBackend::Environment {
            request_id: Uuid::from_u128(id),
            port,
        }
    }

    #[test]
    fn route_validation_table() {
        let cases = [
            (
                "reserved hostname",
                route(https("web.cnv"), service(1, "http")),
                Err(ErrorCode::HostnameReserved),
            ),
            (
                "reserved hostname before a bad backend",
                route(https("web.cnv"), service(0, "http")),
                Err(ErrorCode::HostnameReserved),
            ),
            // Apply keeps the 0.10.0-rc.1 rules, which did not reserve the
            // project zone. New routes there are refused before proposal.
            (
                "project zone reserved after rc.1",
                route(https("web.cvl"), service(1, "http")),
                Ok(true),
            ),
            (
                "invalid hostname",
                route(https("no_dots"), service(1, "http")),
                Ok(false),
            ),
            (
                "tcp port zero",
                route(RouteListener::Tcp { port: 0 }, service(1, "http")),
                Ok(false),
            ),
            (
                "nil service id",
                route(https("app.example.org"), service(0, "http")),
                Ok(false),
            ),
            (
                "bad port label",
                route(https("app.example.org"), service(1, "HTTP")),
                Ok(false),
            ),
            (
                "environment port zero",
                route(RouteListener::Tcp { port: 5432 }, environment(2, 0)),
                Ok(false),
            ),
            (
                "nil environment request",
                route(RouteListener::Tcp { port: 5432 }, environment(0, 8080)),
                Ok(false),
            ),
            (
                "valid https",
                route(https("app.example.org"), service(1, "http")),
                Ok(true),
            ),
            (
                "valid tcp",
                route(RouteListener::Tcp { port: 5432 }, environment(2, 8080)),
                Ok(true),
            ),
        ];
        for (name, spec, expected) in cases {
            assert_eq!(spec.validate(), expected, "{name}");
        }
    }

    #[test]
    fn admission_refuses_new_cvl_routes_edits_and_claims_and_leaves_the_rest_to_apply() {
        use crate::{
            Actor, Collection, PermanentKind, PermanentManager, PermanentState, ProjectScope,
        };
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        };
        let object = Object {
            collection: Collection::Permanent {
                project,
                resource_kind: PermanentKind::Route,
            },
            id: Uuid::from_u128(3),
        };
        let spec = |listener| PermanentSpec {
            schema_version: 1,
            name: "web".into(),
            workload: PermanentConfig::Route(route(listener, service(1, "http"))),
        };
        let row = |hostname: &str| PermanentResource {
            id: object.id,
            project,
            spec: spec(https(hostname)),
            version: 4,
            generation: 2,
            state: PermanentState::Desired,
            managed_by: PermanentManager::Direct,
            drift: None,
            observed: Vec::new(),
            conditions: Vec::new(),
            replica_steps: Vec::new(),
            ingress_routes: Vec::new(),
        };
        let command = |if_match, mutation| CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match,
            mutation,
        };
        let create = |listener| {
            command(
                None,
                Mutation::CreatePermanent {
                    object,
                    spec: Box::new(spec(listener)),
                    manager: PermanentManager::Direct,
                },
            )
        };
        let edit = |if_match, patch| {
            command(
                if_match,
                Mutation::EditPermanent {
                    object,
                    patch,
                    manager: PermanentManager::Direct,
                },
            )
        };
        let claim = |route_generation| {
            command(
                None,
                Mutation::ClaimHostname {
                    route: object,
                    route_generation,
                    nodes: vec![Uuid::from_u128(9)],
                },
            )
        };
        let reserved = Err(ErrorCode::HostnameReserved);
        let legacy = row("app.cvl");
        let public = row("app.example.com");
        let other = PermanentResource {
            id: Uuid::from_u128(4),
            ..legacy.clone()
        };
        let hostname = |name: &str| serde_json::json!({"workload": {"config": {"listener": {"hostname": name}}}});
        let audience = serde_json::json!({"workload": {"config": {"audience": "mesh_only"}}});
        type Case<'a> = (
            &'static str,
            CommandV2,
            Option<&'a PermanentResource>,
            Result<(), ErrorCode>,
        );
        let cases: [Case; 17] = [
            (
                "create in the project zone",
                create(https("web.cvl")),
                None,
                reserved,
            ),
            (
                "create in the zone apex",
                create(https("CVL.")),
                None,
                reserved,
            ),
            (
                "create in the legacy zone",
                create(https("web.cnv")),
                None,
                reserved,
            ),
            (
                "create a public name",
                create(https("web.example.com")),
                None,
                Ok(()),
            ),
            (
                "create a name containing the label",
                create(https("cvl.example.com")),
                None,
                Ok(()),
            ),
            (
                "create with an invalid name",
                create(https("no_dots")),
                None,
                Ok(()),
            ),
            (
                "create a TCP route",
                create(RouteListener::Tcp { port: 443 }),
                None,
                Ok(()),
            ),
            (
                "edit to the project zone",
                edit(Some(4), hostname("api.cvl")),
                Some(&public),
                reserved,
            ),
            (
                "edit that keeps a legacy name",
                edit(Some(4), audience.clone()),
                Some(&legacy),
                reserved,
            ),
            (
                "edit away from a legacy name",
                edit(Some(4), hostname("app.example.com")),
                Some(&legacy),
                Ok(()),
            ),
            (
                "edit of a public route",
                edit(Some(4), audience.clone()),
                Some(&public),
                Ok(()),
            ),
            (
                "edit at another version",
                edit(Some(3), audience.clone()),
                Some(&legacy),
                Ok(()),
            ),
            (
                "edit of another resource",
                edit(Some(4), audience.clone()),
                Some(&other),
                Ok(()),
            ),
            (
                "edit with a malformed patch",
                edit(Some(4), serde_json::json!("app.cvl")),
                Some(&public),
                Ok(()),
            ),
            (
                "claim on a legacy route generation",
                claim(2),
                Some(&legacy),
                reserved,
            ),
            (
                "claim on another generation",
                claim(1),
                Some(&legacy),
                Ok(()),
            ),
            ("claim on a public route", claim(2), Some(&public), Ok(())),
        ];
        for (name, command, current, expected) in cases {
            assert_eq!(admit_hostnames(&command, current), expected, "{name}");
        }
        // Without the committed resource the proposing node cannot decide.
        assert_eq!(admit_hostnames(&claim(2), None), Ok(()));
        assert_eq!(admit_hostnames(&edit(Some(4), audience), None), Ok(()));
        // Withdrawal and deletion are never refused for the name.
        for mutation in [
            Mutation::WithdrawHostname { route: object },
            Mutation::DeletePermanent { object },
        ] {
            assert_eq!(
                admit_hostnames(&command(Some(4), mutation), Some(&legacy)),
                Ok(())
            );
        }
    }

    #[test]
    fn route_spec_json_golden() {
        let cases = [
            (
                RouteSpec {
                    listener: https("app.example.org"),
                    backend: service(1, "http"),
                    audience: RouteAudience::Public,
                },
                r#"{"listener":{"kind":"https","hostname":"app.example.org"},"backend":{"kind":"service","serviceId":"00000000-0000-0000-0000-000000000001","port":"http"},"audience":"public"}"#,
            ),
            (
                RouteSpec {
                    listener: RouteListener::Tcp { port: 5432 },
                    backend: environment(2, 8080),
                    audience: RouteAudience::ProjectMembers,
                },
                r#"{"listener":{"kind":"tcp","port":5432},"backend":{"kind":"environment","requestId":"00000000-0000-0000-0000-000000000002","port":8080},"audience":"project_members"}"#,
            ),
            (
                RouteSpec {
                    listener: RouteListener::Tcp { port: 22 },
                    backend: service(3, "ssh"),
                    audience: RouteAudience::MeshOnly,
                },
                r#"{"listener":{"kind":"tcp","port":22},"backend":{"kind":"service","serviceId":"00000000-0000-0000-0000-000000000003","port":"ssh"},"audience":"mesh_only"}"#,
            ),
        ];
        for (spec, json) in cases {
            assert_eq!(serde_json::to_string(&spec).unwrap(), json);
            assert_eq!(serde_json::from_str::<RouteSpec>(json).unwrap(), spec);
        }
    }
}
