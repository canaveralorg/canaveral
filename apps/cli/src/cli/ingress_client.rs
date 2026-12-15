use super::{permanent, Api, Failure};
use canaveral_sdk::{
    types::{
        HostnameLimits, IngressDelegationRangesItem, IngressLimits, IngressPublishBindsItem,
        SharedWebListeners,
    },
    Body, Call, CanaveralClient,
};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    path::PathBuf,
};
use uuid::Uuid;

#[derive(Clone, Args)]
pub(super) struct Scope {
    #[arg(long)]
    organisation: Uuid,
    #[arg(long)]
    project: Uuid,
}

#[derive(Subcommand)]
pub(super) enum Command {
    Operator {
        #[command(subcommand)]
        command: Operator,
    },
    Project {
        #[command(flatten)]
        scope: Scope,
        #[command(subcommand)]
        command: Project,
    },
}

#[derive(Subcommand)]
pub(super) enum Operator {
    HostnameLimits,
    SetHostnameLimits {
        settings: PathBuf,
    },
    SharedWebListeners {
        node: Uuid,
    },
    SetSharedWebListeners {
        node: Uuid,
        #[arg(long = "address")]
        addresses: Vec<IpAddr>,
        #[arg(long = "port", value_parser = clap::value_parser!(u16))]
        ports: Vec<u16>,
    },
    Limits,
    SetLimits {
        settings: PathBuf,
    },
    Addresses {
        node: Uuid,
    },
    SetAddresses {
        node: Uuid,
        #[arg(long = "address")]
        addresses: Vec<IpAddr>,
    },
    Delegation {
        #[command(flatten)]
        scope: Scope,
    },
    SetDelegation {
        #[command(flatten)]
        scope: Scope,
        #[arg(long = "range", value_parser = port_range, value_name = "FIRST-LAST")]
        ranges: Vec<IngressDelegationRangesItem>,
    },
}

#[derive(Subcommand)]
pub(super) enum Project {
    #[command(subcommand)]
    Hostname(Hostname),
    Permission {
        member: Uuid,
    },
    Grant {
        member: Uuid,
    },
    Revoke {
        member: Uuid,
    },
    Show {
        route: Uuid,
    },
    Publish {
        route: Uuid,
        /// Generation of the route resource.
        #[arg(long)]
        generation: u64,
        #[arg(long = "bind", required = true, value_parser = bind, value_name = "NODE@ADDRESS")]
        binds: Vec<(Uuid, IpAddr)>,
    },
    Withdraw {
        route: Uuid,
        /// Generation of the publication claim.
        #[arg(long)]
        generation: u64,
    },
}

#[derive(Subcommand)]
pub(super) enum Hostname {
    Claim {
        route: Uuid,
        #[arg(long)]
        generation: u64,
        #[arg(long = "node", required = true)]
        nodes: Vec<Uuid>,
    },
    Txt {
        route: Uuid,
    },
    Verify {
        route: Uuid,
        #[arg(long)]
        generation: u64,
    },
    /// Show hostname and managed certificate status.
    Status {
        route: Uuid,
    },
    Withdraw {
        route: Uuid,
        #[arg(long)]
        generation: u64,
    },
}

#[derive(Subcommand)]
pub(super) enum Service {
    Show { id: Uuid },
}

impl Service {
    pub(super) async fn run(self, api: &Api, scope: Scope) -> Result<Value, Failure> {
        match self {
            Self::Show { id } => {
                permanent::Command::Show { id }
                    .run(
                        api,
                        scope.organisation,
                        scope.project,
                        permanent::Kind::Service,
                    )
                    .await
            }
        }
    }
}

/// Whether a limit fits the 16 bits that the API keeps for it.
fn fits_u16(value: u64) -> bool {
    u16::try_from(value).is_ok()
}

fn port_range(value: &str) -> Result<IngressDelegationRangesItem, String> {
    let invalid = || "expected an inclusive port range FIRST-LAST within 1-65535".to_owned();
    let (first, last) = value.split_once('-').ok_or_else(invalid)?;
    let first: u16 = first.parse().map_err(|_| invalid())?;
    let last: u16 = last.parse().map_err(|_| invalid())?;
    if first == 0 || last < first {
        return Err(invalid());
    }
    Ok(IngressDelegationRangesItem {
        first: first.into(),
        last: last.into(),
    })
}

fn bind(value: &str) -> Result<(Uuid, IpAddr), String> {
    let invalid = || "expected a bind in NODE@ADDRESS format".to_owned();
    let (node, address) = value.split_once('@').ok_or_else(invalid)?;
    Ok((
        node.parse().map_err(|_| invalid())?,
        address.parse().map_err(|_| invalid())?,
    ))
}

impl Command {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let txt = matches!(
            &self,
            Self::Project {
                command: Project::Hostname(Hostname::Txt { .. }),
                ..
            }
        );
        let value = api.send(self.call(&api.client)?).await?;
        if txt {
            Ok(json!({ "name": value["txtName"], "type": "TXT", "value": value["txtValue"] }))
        } else {
            Ok(value)
        }
    }

    fn call(self, client: &CanaveralClient) -> Result<Call, Failure> {
        match self {
            Self::Operator { command } => command.call(client),
            Self::Project { scope, command } => Ok(command.call(client, &scope)),
        }
    }
}

impl Operator {
    fn call(self, client: &CanaveralClient) -> Result<Call, Failure> {
        Ok(match self {
            Self::HostnameLimits => client.get_hostname_limits().untyped(),
            Self::SetHostnameLimits { settings } => {
                let body = permanent::read_spec(&settings)?;
                super::decode_known::<HostnameLimits>(&body)
                    .filter(|limits| {
                        [
                            limits.project_hostnames,
                            limits.hostname_connections_per_node,
                            limits.project_orders_per_day,
                            limits.installation_orders_per_day,
                        ]
                        .into_iter()
                        .all(fits_u16)
                    })
                    .ok_or_else(|| super::local("invalid hostname limits document"))?;
                client
                    .set_hostname_limits(Body::raw(body))
                    .untyped()
                    .untyped()
                    .untyped()
            }
            Self::SharedWebListeners { node } => client.get_shared_web_listeners(node).untyped(),
            Self::SetSharedWebListeners {
                node,
                addresses,
                ports,
            } => {
                let body = json!(SharedWebListeners {
                    addresses: addresses.iter().map(ToString::to_string).collect(),
                    ports: ports.into_iter().map(u64::from).collect(),
                });
                client
                    .set_shared_web_listeners(node, Body::raw(body))
                    .untyped()
                    .untyped()
            }
            Self::Limits => client.get_ingress_limits().untyped(),
            Self::SetLimits { settings } => {
                let body = permanent::read_spec(&settings)?;
                super::decode_known::<IngressLimits>(&body)
                    .filter(|limits| {
                        [
                            limits.project_routes,
                            limits.project_connections,
                            limits.node_listeners,
                            limits.node_connections,
                            limits.node_refreshes_per_five_seconds,
                        ]
                        .into_iter()
                        .all(fits_u16)
                            && limits
                                .connection_idle_seconds
                                .is_none_or(|seconds| u32::try_from(seconds).is_ok())
                    })
                    .ok_or_else(|| super::local("invalid ingress limits document"))?;
                client.set_ingress_limits(Body::raw(body)).untyped()
            }
            Self::Addresses { node } => client.get_ingress_addresses(node).untyped(),
            Self::SetAddresses { node, addresses } => client
                .set_ingress_addresses(node, Body::raw(json!({ "addresses": addresses })))
                .untyped(),
            Self::Delegation { scope } => client
                .get_ingress_delegation(scope.organisation, scope.project)
                .untyped(),
            Self::SetDelegation { scope, ranges } => client
                .set_ingress_delegation(
                    scope.organisation,
                    scope.project,
                    Body::raw(json!({ "ranges": ranges })),
                )
                .untyped(),
        })
    }
}

impl Project {
    fn call(self, client: &CanaveralClient, scope: &Scope) -> Call {
        let (org, project) = (scope.organisation, scope.project);
        let permit = |member, allowed: bool| {
            client.set_ingress_permission(
                org,
                project,
                member,
                Body::raw(json!({ "allowed": allowed })),
            )
        };
        match self {
            Self::Hostname(command) => command
                .call(client, scope)
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            Self::Permission { member } => client
                .get_ingress_permission(org, project, member)
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            Self::Grant { member } => permit(member, true).untyped(),
            Self::Revoke { member } => permit(member, false).untyped(),
            Self::Show { route } => client
                .get_ingress_publication(org, project, route)
                .untyped(),
            Self::Publish {
                route,
                generation,
                binds,
            } => {
                let mut by_node = BTreeMap::<_, BTreeSet<_>>::new();
                for (node, address) in binds {
                    by_node.entry(node).or_default().insert(address);
                }
                let binds: Vec<_> = by_node
                    .into_iter()
                    .map(|(node_id, addresses)| IngressPublishBindsItem {
                        node_id,
                        addresses: addresses.iter().map(ToString::to_string).collect(),
                    })
                    .collect();
                let body = json!({ "routeGeneration": generation, "binds": binds });
                client
                    .publish_ingress(org, project, route, Body::raw(body))
                    .untyped()
            }
            Self::Withdraw { route, generation } => client
                .withdraw_ingress(org, project, route, generation)
                .untyped(),
        }
    }
}

impl Hostname {
    fn call(self, client: &CanaveralClient, scope: &Scope) -> Call {
        let (org, project) = (scope.organisation, scope.project);
        match self {
            Self::Claim {
                route,
                generation,
                nodes,
            } => {
                let body = json!({ "routeGeneration": generation, "nodes": nodes });
                client
                    .claim_hostname(org, project, route, Body::raw(body))
                    .untyped()
            }
            Self::Txt { route } | Self::Status { route } => {
                client.get_hostname(org, project, route).untyped()
            }
            Self::Verify { route, generation } => client
                .verify_hostname(org, project, route, generation)
                .untyped(),
            Self::Withdraw { route, generation } => client
                .withdraw_hostname(org, project, route, generation)
                .untyped(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    struct Request {
        method: &'static str,
        path: String,
        body: Option<Value>,
        version: Option<u64>,
    }

    fn parse(arguments: &[&str]) -> Request {
        let options = super::super::Args::try_parse_from(
            std::iter::once("canaveral").chain(arguments.iter().copied()),
        )
        .unwrap();
        let super::super::Operation::Ingress { command } = options.command else {
            panic!("expected an ingress client command");
        };
        let url = "http://127.0.0.1:1".parse().unwrap();
        let client = super::super::connect(url, None, None, |_| {}).unwrap();
        let call = command.call(&client).unwrap();
        Request {
            method: call.route().method,
            path: call.path().to_owned(),
            body: call.json_body().cloned(),
            version: call.expected_version(),
        }
    }

    #[test]
    fn hostname_client_uses_only_public_http_resources() {
        let org = "00000000-0000-0000-0000-000000000001";
        let project = "00000000-0000-0000-0000-000000000002";
        let route = "00000000-0000-0000-0000-000000000003";
        let node = "00000000-0000-0000-0000-000000000004";
        let base = format!("/organisations/{org}/projects/{project}/routes/{route}/hostname");
        let project_command = |mut args: Vec<&str>| {
            let mut prefix = vec![
                "ingress",
                "project",
                "--organisation",
                org,
                "--project",
                project,
                "hostname",
            ];
            prefix.append(&mut args);
            parse(&prefix)
        };
        let claim = project_command(vec!["claim", route, "--generation", "7", "--node", node]);
        assert_eq!((claim.method, claim.path), ("PUT", base.clone()));
        assert_eq!(
            claim.body,
            Some(json!({"routeGeneration":7,"nodes":[node]}))
        );
        for verb in ["txt", "status"] {
            let request = project_command(vec![verb, route]);
            assert_eq!((request.method, request.path), ("GET", base.clone()));
        }
        let verify = project_command(vec!["verify", route, "--generation", "8"]);
        assert_eq!(
            (verify.method, verify.path, verify.version),
            ("POST", format!("{base}/verification"), Some(8))
        );
        let withdraw = project_command(vec!["withdraw", route, "--generation", "8"]);
        assert_eq!(
            (withdraw.method, withdraw.path, withdraw.version),
            ("DELETE", base, Some(8))
        );
        let reserve = parse(&[
            "ingress",
            "operator",
            "set-shared-web-listeners",
            node,
            "--address",
            "192.0.2.1",
            "--port",
            "443",
        ]);
        assert_eq!(
            (reserve.method, reserve.path),
            ("PUT", format!("/nodes/{node}/shared-web-listeners"))
        );
        assert_eq!(
            reserve.body,
            Some(json!({"addresses":["192.0.2.1"],"ports":[443]}))
        );
        for verb in ["hostname-limits", "shared-web-listeners"] {
            let mut command = vec!["ingress", "operator", verb];
            if verb == "shared-web-listeners" {
                command.push(node);
            }
            assert_eq!(parse(&command).method, "GET");
        }
    }

    #[test]
    fn ingress_client_uses_the_public_operator_and_project_resources() {
        let org = "00000000-0000-0000-0000-000000000001";
        let project = "00000000-0000-0000-0000-000000000002";
        let route = "00000000-0000-0000-0000-000000000003";
        let node = "00000000-0000-0000-0000-000000000004";
        let base = format!("/organisations/{org}/projects/{project}");

        let service = super::super::Args::try_parse_from([
            "canaveral",
            "service",
            "--organisation",
            org,
            "--project",
            project,
            "show",
            route,
        ])
        .unwrap();
        assert!(matches!(service.command, super::super::Operation::Service {
            command: Service::Show { id }, ..
        } if id.to_string() == route));

        let limits = parse(&["ingress", "operator", "limits"]);
        assert_eq!(
            (limits.method, limits.path.as_str()),
            ("GET", "/installation/ingress-limits")
        );
        let addresses = parse(&[
            "ingress",
            "operator",
            "set-addresses",
            node,
            "--address",
            "192.0.2.1",
        ]);
        assert_eq!(
            (addresses.method, addresses.path),
            ("PUT", format!("/nodes/{node}/ingress-addresses"))
        );
        assert_eq!(addresses.body, Some(json!({"addresses":["192.0.2.1"]})));
        let delegation = parse(&[
            "ingress",
            "operator",
            "set-delegation",
            "--organisation",
            org,
            "--project",
            project,
            "--range",
            "9000-9015",
        ]);
        assert_eq!(
            (delegation.method, delegation.path),
            ("PUT", format!("{base}/ingress-delegation"))
        );
        assert_eq!(
            delegation.body,
            Some(json!({"ranges":[{"first":9000,"last":9015}]}))
        );
        assert!(port_range("9001-9000").is_err());

        let grant = parse(&[
            "ingress",
            "project",
            "--organisation",
            org,
            "--project",
            project,
            "grant",
            node,
        ]);
        assert_eq!(
            (grant.method, grant.path),
            ("PUT", format!("{base}/members/{node}/ingress-permission"))
        );
        assert_eq!(grant.body, Some(json!({"allowed":true})));
        let publication = format!("{base}/routes/{route}/publication");
        let request = parse(&[
            "ingress",
            "project",
            "--organisation",
            org,
            "--project",
            project,
            "publish",
            route,
            "--generation",
            "7",
            "--bind",
            &format!("{node}@192.0.2.1"),
            "--bind",
            &format!("{node}@2001:db8::1"),
            "--bind",
            &format!("{node}@192.0.2.1"),
            "--bind",
            &format!("{route}@192.0.2.3"),
        ]);
        assert_eq!((request.method, request.path), ("PUT", publication.clone()));
        assert_eq!(
            request.body,
            Some(
                json!({"routeGeneration":7,"binds":[{"nodeId":route,"addresses":["192.0.2.3"]},{"nodeId":node,"addresses":["192.0.2.1","2001:db8::1"]}]})
            )
        );
        assert_eq!(request.version, None);
        let withdraw = parse(&[
            "ingress",
            "project",
            "--organisation",
            org,
            "--project",
            project,
            "withdraw",
            route,
            "--generation",
            "8",
        ]);
        assert_eq!(
            (withdraw.method, withdraw.path, withdraw.version),
            ("DELETE", publication, Some(8))
        );
    }
}
