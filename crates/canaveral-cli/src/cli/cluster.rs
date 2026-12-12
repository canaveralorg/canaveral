use super::{Api, Failure};
use crate::local;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use canaveral_domain::{CredentialKind, JoinMaterial, NodeBudgets, NodeRoles, NodeTenancy};
use clap::Subcommand;
use reqwest::{Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize)]
struct Offer {
    #[serde(flatten)]
    material: JoinMaterial,
    token: String,
}

impl Offer {
    fn encode(&self) -> Result<String, Failure> {
        let endpoints = &self.material.endpoints;
        if endpoints.is_empty()
            || endpoints.len() > 16
            || self.material.authorities.is_empty()
            || endpoints
                .iter()
                .any(|addr| addr.port() == 0 || addr.ip().is_unspecified())
            || CredentialKind::Join.verifier(&self.token).is_err()
        {
            return Err(local("invalid join string"));
        }
        let data = serde_json::to_vec(self).map_err(|_| local("could not encode join string"))?;
        if data.len() > 128 * 1024 {
            return Err(local("join string exceeds the size limit"));
        }
        Ok(format!("cnv1.{}", URL_SAFE_NO_PAD.encode(data)))
    }
}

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
    /// Show hardware inventory and the last power operation for a node.
    Hardware {
        node_id: Uuid,
    },
    /// Reboot a node. Requires --confirm and --operation-id.
    Reboot {
        node_id: Uuid,
        #[arg(long, value_name = "NODE_ID")]
        confirm: Uuid,
    },
    /// Shut down a node. Requires --confirm and --operation-id.
    ///
    /// To turn it back on, you may need physical access or a working Wake-on-LAN setup.
    Shutdown {
        node_id: Uuid,
        #[arg(long, value_name = "NODE_ID")]
        confirm: Uuid,
    },
    /// Send a Wake-on-LAN packet on the local LAN using a unicast MAC address.
    Wake {
        #[arg(value_parser = super::wake::MacAddress::parse)]
        mac: super::wake::MacAddress,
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

fn page(path: &str, limit: Option<u16>, cursor: Option<&str>) -> Result<String, Failure> {
    let query = serde_urlencoded::to_string(
        [
            ("limit", limit.map(|value| value.to_string())),
            ("cursor", cursor.map(str::to_owned)),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)))
        .collect::<Vec<_>>(),
    )
    .map_err(|_| local("invalid list parameters"))?;
    Ok(if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{query}")
    })
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<T, Failure> {
    let bytes =
        std::fs::read(path).map_err(|_| local("could not read node configuration input"))?;
    serde_json::from_slice(&bytes).map_err(|_| local("invalid node configuration input"))
}

#[derive(Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum PowerAction {
    Reboot,
    Shutdown,
}

fn hardware_path(node_id: Uuid) -> String {
    format!("/nodes/{node_id}/hardware")
}

async fn power(
    api: &Api,
    node_id: Uuid,
    confirm: Uuid,
    action: PowerAction,
) -> Result<Value, Failure> {
    if confirm != node_id {
        return Err(local("--confirm must match NODE_ID"));
    }
    let operation_id = api
        .operation_id
        .ok_or_else(|| local("node reboot and shutdown require --operation-id"))?;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Hardware {
        node_id: Uuid,
        boot_id: Option<Uuid>,
        power_available: bool,
    }

    let hardware = api.get(&hardware_path(node_id)).await?;
    let hardware: Hardware =
        serde_json::from_value(hardware).map_err(|_| local("invalid node hardware response"))?;
    if hardware.node_id != node_id {
        return Err(local("hardware response node ID does not match NODE_ID"));
    }
    if !hardware.power_available {
        return Err(local("power control is unavailable for this node"));
    }
    let boot_id = hardware
        .boot_id
        .ok_or_else(|| local("invalid node hardware response"))?;

    // Send once. A lost reply can mean the node has already begun powering down.
    let response = api
        .request(
            Method::POST,
            &format!("/nodes/{node_id}/power"),
            Some(json!({"action": action, "bootId": boot_id})),
            None,
            true,
        )?
        .send()
        .await
        .map_err(|_| Failure::PowerOutcomeUnknown)?;
    let status = response.status();
    if status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || (status.is_success() && status != StatusCode::ACCEPTED)
    {
        return Err(Failure::PowerOutcomeUnknown);
    }
    let result = Api::decode_response(response).await.map_err(|error| {
        if matches!(error, Failure::Network) {
            Failure::PowerOutcomeUnknown
        } else {
            error
        }
    })?;

    #[derive(Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct Receipt {
        node_id: Uuid,
        operation_id: Uuid,
        action: PowerAction,
        boot_id: Uuid,
    }
    let expected = Receipt {
        node_id,
        operation_id,
        action,
        boot_id,
    };
    if Receipt::deserialize(&result).is_ok_and(|receipt| receipt == expected) {
        Ok(result)
    } else {
        Err(Failure::PowerOutcomeUnknown)
    }
}

impl Node {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        match self {
            Self::ControlSet => api.get("/installation/control-set").await,
            Self::Membership { request_file } => {
                if api.operation_id.is_none() {
                    return Err(local("node membership requires --operation-id"));
                }
                api.put(
                    "/installation/control-membership",
                    load::<Value>(&request_file)?,
                )
                .await
            }
            Self::List { limit, cursor } => {
                api.get(&page("/nodes", limit, cursor.as_deref())?).await
            }
            Self::Usage { node_id } => api.get(&format!("/nodes/{node_id}/usage")).await,
            Self::Show { node_id } => api.get(&format!("/nodes/{node_id}")).await,
            Self::Hardware { node_id } => api.get(&hardware_path(node_id)).await,
            Self::Reboot { node_id, confirm } => {
                power(api, node_id, confirm, PowerAction::Reboot).await
            }
            Self::Shutdown { node_id, confirm } => {
                power(api, node_id, confirm, PowerAction::Shutdown).await
            }
            Self::Wake { .. } => unreachable!("wake does not use the API"),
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
                    patch.insert("roles".into(), json!(load::<NodeRoles>(&path)?));
                }
                if let Some(path) = budgets_file {
                    patch.insert("budgets".into(), json!(load::<NodeBudgets>(&path)?));
                }
                if let Some(path) = tenancy_file {
                    patch.insert("tenancy".into(), json!(load::<NodeTenancy>(&path)?));
                }
                if patch.is_empty() {
                    return Err(local(
                        "specify a node name, roles file, budgets file or tenancy file",
                    ));
                }
                api.patch(&format!("/nodes/{node_id}"), version, Value::Object(patch))
                    .await
            }
            Self::Remove {
                node_id,
                version,
                force,
            } => {
                api.delete(&format!("/nodes/{node_id}?force={force}"), version)
                    .await
            }
            Self::Identity {
                node_id,
                version,
                mesh_public_key,
                endpoint,
            } => {
                api.patch(
                    &format!("/nodes/{node_id}/identity"),
                    version,
                    json!({"meshPublicKey": mesh_public_key, "endpoints": endpoint}),
                )
                .await
            }
        }
    }
}

impl Defaults {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let path = "/installation/node-defaults";
        match self {
            Self::Show => api.get(path).await,
            Self::Update { version, roles_file, budgets_file } => api.patch(path, version, json!({
                "roles": load::<NodeRoles>(&roles_file)?, "budgets": load::<NodeBudgets>(&budgets_file)?,
            })).await,
        }
    }
}

impl Token {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        match self {
            Self::Material => api.get("/installation/join-material").await,
            Self::List { limit, cursor } => {
                api.get(&page("/join-tokens", limit, cursor.as_deref())?)
                    .await
            }
            Self::Revoke { id, version } => {
                api.delete(&format!("/join-tokens/{id}"), version).await
            }
            Self::Create {
                id,
                name,
                ttl_seconds,
                roles_file,
                endpoint,
            } => {
                let mut material: JoinMaterial =
                    serde_json::from_value(api.get("/installation/join-material").await?)
                        .map_err(|_| Failure::Network)?;
                if !endpoint.is_empty() {
                    material.endpoints = endpoint;
                }
                let offer = Offer {
                    material,
                    token: super::token(CredentialKind::Join)?,
                };
                let join_string = offer.encode()?;
                let roles = roles_file.as_deref().map(load::<NodeRoles>).transpose()?;
                let id = id.unwrap_or_else(Uuid::new_v4);
                let mut body = json!({"token": offer.token, "name": name, "roles": roles});
                if let Some(ttl_seconds) = ttl_seconds {
                    body["ttlSeconds"] = json!(ttl_seconds);
                }
                let metadata = api.put(&format!("/join-tokens/{id}"), body).await?;
                Ok(json!({"joinToken": metadata, "joinString": join_string}))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{run, Args};
    use clap::Parser;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn node_hardware_and_power_use_the_confirmed_target_and_current_boot() {
        use axum::{
            http::HeaderMap,
            routing::{get, post},
            Json, Router,
        };

        let node_id = Uuid::from_u128(1);
        let boot_id = Uuid::from_u128(2);
        let operation_id = Uuid::from_u128(3);
        let other_id = Uuid::from_u128(4);
        let shutdown_operation_id = Uuid::from_u128(5);
        let receipt = json!({
            "nodeId": node_id,
            "operationId": operation_id,
            "action": "reboot",
            "bootId": boot_id,
        });
        let hardware = json!({
            "nodeId": node_id,
            "bootId": boot_id,
            "powerAvailable": true,
            "hardware": {
                "interfaces": [{"name": "eth0", "mac": "02:1a:2b:03:04:05", "state": "up"}]
            },
            "lastPowerOperation": null
        });
        let reported = Arc::new(Mutex::new(hardware.clone()));
        let power_reply = Arc::new(Mutex::new((StatusCode::ACCEPTED, receipt.clone())));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let token = CredentialKind::Session.generate().unwrap();
        let bearer = format!("Bearer {token}");
        let routes = Router::new()
            .route(
                &format!("/api/v1/nodes/{node_id}/hardware"),
                get({
                    let reported = Arc::clone(&reported);
                    let requests = Arc::clone(&requests);
                    let bearer = bearer.clone();
                    move |headers: HeaderMap| async move {
                        assert_eq!(headers["authorization"], bearer.as_str());
                        assert!(!headers.contains_key("operation-id"));
                        requests.lock().unwrap().push(json!("hardware"));
                        Json(reported.lock().unwrap().clone())
                    }
                }),
            )
            .route(
                &format!("/api/v1/nodes/{node_id}/power"),
                post({
                    let requests = Arc::clone(&requests);
                    let power_reply = Arc::clone(&power_reply);
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert_eq!(headers["authorization"], bearer.as_str());
                        let id = if body["action"] == "shutdown" {
                            shutdown_operation_id
                        } else {
                            operation_id
                        };
                        assert_eq!(headers["operation-id"], id.to_string().as_str());
                        requests.lock().unwrap().push(body);
                        let (status, reply) = power_reply.lock().unwrap().clone();
                        (status, Json(reply))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (shutdown, stopping) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, routes)
                .with_graceful_shutdown(async {
                    let _ = stopping.await;
                })
                .await
                .unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("session");
        Api::open(origin.parse().unwrap(), session.clone(), None, None)
            .unwrap()
            .save_session(&token)
            .unwrap();
        let args = |command: &str| {
            let prefix = [
                "canaveral",
                "--api",
                &origin,
                "--session-file",
                session.to_str().unwrap(),
            ];
            Args::try_parse_from(prefix.into_iter().chain(command.split_whitespace()))
        };
        assert!(args(&format!(
            "node reboot {node_id} --operation-id {operation_id}"
        ))
        .is_err());
        assert!(args("node shutdown --help")
            .err()
            .unwrap()
            .to_string()
            .contains("physical access or a working Wake-on-LAN setup"));
        for command in [
            format!("node reboot {node_id} --confirm {node_id}"),
            format!("node shutdown {node_id} --confirm {other_id} --operation-id {operation_id}"),
        ] {
            assert!(matches!(
                run(args(&command).unwrap()).await,
                Err(Failure::Local(_))
            ));
        }
        assert!(requests.lock().unwrap().is_empty());

        let shown = run(args(&format!("node hardware {node_id}")).unwrap())
            .await
            .unwrap();
        assert_eq!(shown, Some(hardware.clone()));
        requests.lock().unwrap().clear();
        let reboot =
            format!("node reboot {node_id} --confirm {node_id} --operation-id {operation_id}");
        for (overrides, message) in [
            (
                json!({"nodeId": other_id}),
                "hardware response node ID does not match NODE_ID",
            ),
            (
                json!({"bootId": "invalid"}),
                "invalid node hardware response",
            ),
            (json!({"bootId": null}), "invalid node hardware response"),
            (
                json!({"bootId": null, "powerAvailable": false}),
                "power control is unavailable for this node",
            ),
        ] {
            let mut snapshot = hardware.clone();
            snapshot
                .as_object_mut()
                .unwrap()
                .extend(overrides.as_object().unwrap().clone());
            *reported.lock().unwrap() = snapshot;
            assert!(matches!(
                run(args(&reboot).unwrap()).await,
                Err(Failure::Local(actual)) if actual == message
            ));
            assert_eq!(
                std::mem::take(&mut *requests.lock().unwrap()),
                [json!("hardware")]
            );
            *reported.lock().unwrap() = hardware.clone();
        }
        assert_eq!(
            run(args(&reboot).unwrap()).await.unwrap(),
            Some(receipt.clone())
        );
        assert_eq!(
            std::mem::take(&mut *requests.lock().unwrap()),
            [
                json!("hardware"),
                json!({"action": "reboot", "bootId": boot_id})
            ]
        );
        for (field, invalid) in [
            ("nodeId", json!(other_id)),
            ("operationId", json!(other_id)),
            ("action", json!("shutdown")),
            ("bootId", json!(other_id)),
            ("bootId", Value::Null),
        ] {
            let mut mismatched = receipt.clone();
            mismatched[field] = invalid;
            *power_reply.lock().unwrap() = (StatusCode::ACCEPTED, mismatched);
            assert!(
                matches!(
                    run(args(&reboot).unwrap()).await,
                    Err(Failure::PowerOutcomeUnknown)
                ),
                "{field}"
            );
            assert_eq!(
                std::mem::take(&mut *requests.lock().unwrap()),
                [
                    json!("hardware"),
                    json!({"action": "reboot", "bootId": boot_id})
                ]
            );
        }

        let shutdown_command = format!(
            "node shutdown {node_id} --confirm {node_id} --operation-id {shutdown_operation_id}"
        );
        for (status, code) in [
            (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
            (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        ] {
            *power_reply.lock().unwrap() = (status, json!({"code": code}));
            let failure = run(args(&shutdown_command).unwrap()).await.unwrap_err();
            assert!(matches!(failure, Failure::PowerOutcomeUnknown));
            assert_eq!(
                std::mem::take(&mut *requests.lock().unwrap()),
                [
                    json!("hardware"),
                    json!({"action": "shutdown", "bootId": boot_id})
                ]
            );
        }
        shutdown.send(()).unwrap();
        server.await.unwrap();
    }

    #[test]
    fn join_string_matches_shared_wire_golden() {
        #[derive(Deserialize)]
        struct Fixture {
            offer: serde_json::Value,
            encoded: String,
            #[serde(default, rename = "invalidEndpoints")]
            invalid_endpoints: Vec<String>,
        }

        let mut fixture: Fixture =
            serde_json::from_str(include_str!("../../../../api/fixtures/join-string-v1.json"))
                .unwrap();
        let token = fixture
            .offer
            .as_object_mut()
            .unwrap()
            .remove("token")
            .unwrap();
        let offer = Offer {
            material: serde_json::from_value(fixture.offer).unwrap(),
            token: serde_json::from_value(token).unwrap(),
        };
        assert_eq!(offer.encode().unwrap(), fixture.encoded);
        for endpoint in fixture.invalid_endpoints {
            let mut material = serde_json::to_value(&offer.material).unwrap();
            material["endpoints"] = json!([endpoint]);
            assert!(
                serde_json::from_value::<JoinMaterial>(material).map_or(true, |material| Offer {
                    material,
                    token: offer.token.clone()
                }
                .encode()
                .is_err()),
                "accepted invalid endpoint {endpoint:?}"
            );
        }
    }
}
