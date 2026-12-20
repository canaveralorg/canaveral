use super::{Api, Failure};
use crate::local;
use canaveral_sdk::{
    compose_join_string,
    types::{HostRoleV1, NodeBudgets, NodeRoles, NodeTenancy},
    Body, CredentialKind, JoinMaterial, JoinStringError, ListOptions, RemoveNodeOptions,
};
use clap::Subcommand;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Node {
    ControlSet,
    /// Submit a prepared membership step from a JSON file using --operation-id.
    Membership {
        request_file: PathBuf,
    },
    List {
        #[arg(long)]
        limit: Option<u16>,
        #[arg(long)]
        cursor: Option<String>,
    },
    Show {
        node_id: Uuid,
    },
    Usage {
        node_id: Uuid,
    },
    Update {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        roles_file: Option<PathBuf>,
        #[arg(long)]
        budgets_file: Option<PathBuf>,
        #[arg(long)]
        tenancy_file: Option<PathBuf>,
    },
    Remove {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        force: bool,
    },
    Identity {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        mesh_public_key: String,
        #[arg(long)]
        endpoint: Vec<String>,
    },
    /// Drain a VM host so control moves its cluster VMs elsewhere. Pass
    /// --operation-id to retry the same drain safely.
    Drain {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
    },
    /// Let a drained VM host take placements again.
    Undrain {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

#[derive(Subcommand)]
pub(super) enum Defaults {
    Show,
    Update {
        #[arg(long)]
        version: u64,
        #[arg(long)]
        roles_file: PathBuf,
        #[arg(long)]
        budgets_file: PathBuf,
    },
}

#[derive(Subcommand)]
pub(super) enum Token {
    Material,
    List {
        #[arg(long)]
        limit: Option<u16>,
        #[arg(long)]
        cursor: Option<String>,
    },
    Create {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        ttl_seconds: Option<u32>,
        #[arg(long)]
        roles_file: Option<PathBuf>,
        #[arg(long, help = "Override the committed control enrolment endpoints")]
        endpoint: Vec<SocketAddr>,
    },
    Revoke {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<T, Failure> {
    let bytes =
        std::fs::read(path).map_err(|_| local("could not read node configuration input"))?;
    serde_json::from_slice(&bytes).map_err(|_| local("invalid node configuration input"))
}

/// Node roles from a file, each host role once and in the API's order. A
/// role that the API does not define is refused here.
fn roles(path: &Path) -> Result<NodeRoles, Failure> {
    let mut roles = load::<NodeRoles>(path)?;
    if roles
        .host
        .iter()
        .any(|role| matches!(role, HostRoleV1::Unknown(_)))
    {
        return Err(local("invalid node configuration input"));
    }
    roles.host.sort();
    roles.host.dedup();
    Ok(roles)
}

/// A node tenancy from a file. A kind that the API does not define is
/// refused here.
fn tenancy(path: &Path) -> Result<NodeTenancy, Failure> {
    let tenancy = load::<NodeTenancy>(path)?;
    let known = match &tenancy {
        NodeTenancy::Shared(shared) => shared.kind == "shared",
        NodeTenancy::Dedicated(dedicated) => dedicated.kind == "dedicated",
    };
    if !known {
        return Err(local("invalid node configuration input"));
    }
    Ok(tenancy)
}

impl Node {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::ControlSet => client
                .get_control_set()
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            Self::Membership { request_file } => {
                if api.operation_id.is_none() {
                    return Err(local("node membership requires --operation-id"));
                }
                client
                    .manage_control_membership(Body::raw(load::<Value>(&request_file)?))
                    .untyped()
                    .untyped()
                    .untyped()
                    .untyped()
            }
            Self::List { limit, cursor } => client
                .list_nodes(ListOptions { cursor, limit })
                .untyped()
                .untyped()
                .untyped(),
            Self::Usage { node_id } => client.get_node_usage(node_id).untyped(),
            Self::Show { node_id } => client.get_node(node_id).untyped(),
            Self::Update {
                node_id,
                version,
                name,
                roles_file,
                budgets_file,
                tenancy_file,
            } => {
                let mut patch = serde_json::Map::new();
                if let Some(name) = name {
                    patch.insert("name".into(), json!(name));
                }
                if let Some(path) = roles_file {
                    patch.insert("roles".into(), json!(roles(&path)?));
                }
                if let Some(path) = budgets_file {
                    patch.insert("budgets".into(), json!(load::<NodeBudgets>(&path)?));
                }
                if let Some(path) = tenancy_file {
                    patch.insert("tenancy".into(), json!(tenancy(&path)?));
                }
                if patch.is_empty() {
                    return Err(local(
                        "specify a node name, roles file, budgets file or tenancy file",
                    ));
                }
                client
                    .edit_node(node_id, version, Body::raw(Value::Object(patch)))
                    .untyped()
            }
            Self::Remove {
                node_id,
                version,
                force,
            } => client
                .remove_node(node_id, version, RemoveNodeOptions { force: Some(force) })
                .untyped(),
            Self::Identity {
                node_id,
                version,
                mesh_public_key,
                endpoint,
            } => {
                let body = json!({"meshPublicKey": mesh_public_key, "endpoints": endpoint});
                client
                    .rotate_node_identity(node_id, version, Body::raw(body))
                    .untyped()
            }
            Self::Drain { node_id, version } => client
                .set_node_placement(node_id, version, Body::raw(json!({"draining": true})))
                .untyped(),
            Self::Undrain { node_id, version } => client
                .set_node_placement(node_id, version, Body::raw(json!({"draining": false})))
                .untyped(),
        };
        api.send(call).await
    }
}

impl Defaults {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let call = match self {
            Self::Show => api.client.get_node_defaults(),
            Self::Update {
                version,
                roles_file,
                budgets_file,
            } => {
                let body = json!({
                    "roles": roles(&roles_file)?,
                    "budgets": load::<NodeBudgets>(&budgets_file)?,
                });
                api.client.set_node_defaults(version, Body::raw(body))
            }
        };
        api.send(call).await
    }
}

impl Token {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Material => client.get_join_material().untyped(),
            Self::List { limit, cursor } => client
                .list_join_tokens(ListOptions { cursor, limit })
                .untyped()
                .untyped(),
            Self::Revoke { id, version } => client.revoke_join_token(id, version).untyped(),
            Self::Create {
                id,
                name,
                ttl_seconds,
                roles_file,
                endpoint,
            } => {
                // The joining node checks the authorities; the SDK checks the
                // endpoints and the size before it composes the string.
                let material = api.send(client.get_join_material()).await?;
                let mut material: JoinMaterial =
                    serde_json::from_value(material).map_err(|_| Failure::Network)?;
                if !endpoint.is_empty() {
                    material.endpoints = endpoint;
                }
                let token = super::token(CredentialKind::Join)?;
                let join_string =
                    compose_join_string(material, token.expose()).map_err(|error| {
                        local(match error {
                            JoinStringError::InvalidMaterial => "invalid join string",
                            JoinStringError::TooLarge => "join string exceeds the size limit",
                        })
                    })?;
                let roles = roles_file.as_deref().map(roles).transpose()?;
                let id = id.unwrap_or_else(Uuid::new_v4);
                let mut body = json!({"token": token.expose(), "name": name, "roles": roles});
                if let Some(ttl_seconds) = ttl_seconds {
                    body["ttlSeconds"] = json!(ttl_seconds);
                }
                let metadata = api
                    .send(client.create_join_token(id, Body::raw(body)))
                    .await?;
                return Ok(json!({"joinToken": metadata, "joinString": join_string.expose()}));
            }
        };
        api.send(call).await
    }
}
