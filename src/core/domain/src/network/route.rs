//! Route specs: how a permanent route listens, which backend it forwards to
//! and who may reach it. `PermanentConfig::Route` carries a `RouteSpec`.

use crate::ErrorCode;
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
    /// Whether the route is valid on its own. A reserved hostname is its own
    /// refusal; every other problem is `Ok(false)`.
    pub(crate) fn validate(&self) -> Result<bool, ErrorCode> {
        let listener = match &self.listener {
            RouteListener::Https { hostname } => match crate::canonical_hostname(hostname) {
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
                route(https("web.cvl"), service(1, "http")),
                Err(ErrorCode::HostnameReserved),
            ),
            (
                "reserved hostname before a bad backend",
                route(https("web.cvl"), service(0, "http")),
                Err(ErrorCode::HostnameReserved),
            ),
            (
                "hostname in the legacy project zone",
                route(https("web.cnv"), service(1, "http")),
                Err(ErrorCode::HostnameReserved),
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
