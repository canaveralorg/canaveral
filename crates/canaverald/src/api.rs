use crate::{
    auth::{self, RateLimit},
    cursor::{Owner, Position, Sealer},
    diagnostics::Diagnostics,
    now, watch, ApiResult, ChangeSignal, Limits,
};
use axum::{
    body::to_bytes,
    extract::{ConnectInfo, FromRequestParts, Path, Request, State as AxumState},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{on, MethodFilter},
    Json, Router,
};
use canaveral_domain::*;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
};
use tokio::sync::{RwLock, Semaphore};
use uuid::Uuid;

/// A request body: a JSON object with exactly these fields.
macro_rules! input {
    ($name:ident { $($field:ident: $type:ty),* $(,)? }) => {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct $name { $($field: $type),* }
    };
}

mod capabilities;
mod capability_display;
mod capability_network;
mod cluster;
mod compute;
mod container;
mod environment;
mod identity;
pub(crate) mod input;
pub(crate) mod network;
mod storage;
// TODO(CVRL-105): callers outside the Network adapter still use these paths;
// they move to `api::network::hostname` when the router is composed.
pub(crate) use network::hostname;
pub use network::hostname::{HostnameTxtResolver, TxtLookup};

#[derive(Clone)]
pub struct ApiConfig {
    pub origin: String,
    pub secure: bool,
    pub limits: Limits,
    pub change_signal: ChangeSignal,
}

pub(crate) struct State<S> {
    pub store: Arc<S>,
    pub diagnostics: Option<Diagnostics<S>>,
    pub capabilities: Arc<dyn crate::CapabilityHop>,
    pub capability_sockets: Arc<capabilities::SocketAdmission>,
    /// Every capability target check of the HTTP routes goes through here.
    pub access_authority: Arc<dyn crate::capability_host::TargetAuthority>,
    pub capability_node: Option<NodeActor>,
    pub capability_remote_files: bool,
    pub archive_failure: std::sync::Mutex<Option<crate::control_membership::ArchiveFailure>>,
    pub config: ApiConfig,
    pub sealer: Sealer,
    pub dummy: PasswordHash,
    pub sign_in_slots: Arc<Semaphore>,
    pub setup_slots: Arc<Semaphore>,
    pub watch_limits: watch::Admission,
    proposals: Arc<Semaphore>,
    hostname_verifier: hostname::Verifier,
    pub rate: Arc<Mutex<RateLimit>>,
    pub shutdown: Option<tokio::sync::watch::Receiver<()>>,
    // Order watch snapshots with API mutations. Socket I/O never takes this permit.
    pub changes: RwLock<()>,
}

impl<S: Store> State<S> {
    pub async fn read(&self, actor: Actor, kind: QueryKind) -> ApiResult<Versioned<View>> {
        Ok(self
            .store
            .read(Query {
                actor,
                at: now(),
                kind,
            })
            .await??)
    }

    pub async fn propose(self: &Arc<Self>, command: CommandV2) -> ApiResult<Applied>
    where
        S: 'static,
    {
        let queued = Arc::clone(&self.proposals)
            .try_acquire_owned()
            .map_err(|_| ErrorCode::Unavailable)?;
        let state = Arc::clone(self);
        // Keep an admitted proposal and its notification alive if a client
        // disconnects or the HTTP request deadline expires after submission.
        let result = tokio::spawn(async move {
            let _queued = queued;
            let _ordered = state.changes.write().await;
            let result = state.store.propose(Command::V2(command)).await;
            state.config.change_signal.notify();
            result
        })
        .await
        .map_err(|_| ErrorCode::Internal)?;
        let Outcome::V1(applied) = result?;
        match applied {
            Applied::Rejected(code) => Err(code.into()),
            result => Ok(result),
        }
    }

    /// The committed outcome of `command`'s operation, without proposing it.
    /// `None` means the operation has not committed and would be new work.
    pub async fn replay(&self, command: CommandV2) -> ApiResult<Option<Applied>> {
        let View::Replay(outcome) = self
            .read(command.actor, QueryKind::Replay(Box::new(command)))
            .await?
            .value
        else {
            return Err(ErrorCode::Internal.into());
        };
        match outcome {
            None => Ok(None),
            Some(Outcome::V1(Applied::Rejected(code))) => Err(code.into()),
            Some(Outcome::V1(applied)) => Ok(Some(applied)),
        }
    }

    pub async fn owner(&self, actor: Actor) -> ApiResult<Owner> {
        match actor {
            Actor::Session(_) => match self.read(actor, QueryKind::Session).await?.value {
                View::Session(session) => Ok(Owner::Account(session.account_id)),
                _ => Err(ErrorCode::Internal.into()),
            },
            Actor::ProjectKey(verifier) => Ok(Owner::Key(verifier)),
            _ => Err(ErrorCode::Unauthenticated.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Endpoint {
    HostnameLimits,
    SharedWebListeners,
    Hostname,
    HostnameVerification,
    IngressLimits,
    IngressAddresses,
    IngressDelegation,
    IngressPermission,
    IngressPublication,
    Installation,
    Diagnostics,
    Volumes,
    Volume,
    VolumeRecovery,
    ClearVolumeHold,
    DiscardVolumeCopy,
    PermanentList(PermanentKind),
    PermanentItem(PermanentKind),
    PermanentManagement(PermanentKind),
    ControlSet,
    ControlMembership,
    Nodes,
    Placement,
    EphemeralRequests,
    EphemeralRequest,
    CancelEphemeral,
    RenewEphemeral,
    ReleaseEphemeral,
    ExplainEphemeral,
    LeaseKey,
    Access(capabilities::AccessOperation),
    OrganisationEphemeralPolicy,
    OrganisationEphemeralCeiling,
    ProjectEphemeralPolicy,
    EphemeralQueue,
    Node,
    NodeUsage,
    JoinMaterial,
    RemoveNode,
    NodeIdentity,
    NodeDefaults,
    JoinTokens,
    JoinToken,
    Organisations,
    Organisation,
    OrganisationMembers,
    OrganisationMember,
    SetupCredentials,
    SetupCredential,
    FirstOwnerSetup,
    Projects,
    Project,
    ProjectMembers,
    ProjectMember,
    GrantCandidates,
    Keys,
    Key,
    Me,
    OpenApi,
    Setup,
    Login,
    Logout,
    Watch,
}

/// One operation of the contract and the endpoint that serves it.
type Binding = (&'static str, Endpoint);

/// The bindings of every owner, by the owner's fragment name. Each group
/// names exactly the operations of `api/<owner>.yaml`; `root` would hold the
/// operations still in `api/root.yaml`, which has none. Adding an operation
/// edits one fragment and adds one binding to that owner's group.
const BINDINGS: &[(&str, &[Binding])] = &[
    ("access", capabilities::BINDINGS),
    ("cluster", cluster::BINDINGS),
    ("compute", compute::BINDINGS),
    ("container", container::BINDINGS),
    ("environment", environment::BINDINGS),
    ("foundation", FOUNDATION),
    ("identity", identity::BINDINGS),
    ("network", network::BINDINGS),
    ("storage", storage::BINDINGS),
];

const FOUNDATION: &[Binding] = &[
    ("watchResources", Endpoint::Watch),
    ("getOpenApi", Endpoint::OpenApi),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnboundKind {
    /// The contract has the operation and no owner binds it.
    Missing,
    /// Two bindings name the same operation.
    Duplicate,
    /// A binding names an operation the contract does not have.
    Unknown,
    /// A binding sits in the group of an owner that does not define its
    /// operation.
    WrongOwner,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Unbound {
    operation_id: &'static str,
    kind: UnboundKind,
}

/// An operation of the generated contract and the endpoint that serves it.
type Bound = (&'static canaveral_api::Operation, Endpoint);

/// Pair every operation of the contract with its endpoint by operation ID, in
/// the contract's order. The table must bind each operation exactly once, in
/// the group of the owner whose fragment defines it, and bind nothing else.
fn bind(
    operations: &'static [canaveral_api::Operation],
    bindings: &[(&str, &[Binding])],
) -> Result<Vec<Bound>, Unbound> {
    let mut bound = std::collections::BTreeMap::new();
    for &(owner, group) in bindings {
        for &(operation_id, endpoint) in group {
            let Some(operation) = operations
                .iter()
                .find(|operation| operation.id.as_str() == operation_id)
            else {
                return Err(Unbound {
                    operation_id,
                    kind: UnboundKind::Unknown,
                });
            };
            if operation.owner != owner {
                return Err(Unbound {
                    operation_id,
                    kind: UnboundKind::WrongOwner,
                });
            }
            if bound.insert(operation_id, endpoint).is_some() {
                return Err(Unbound {
                    operation_id,
                    kind: UnboundKind::Duplicate,
                });
            }
        }
    }
    operations
        .iter()
        .map(|operation| match bound.get(operation.id.as_str()) {
            Some(&endpoint) => Ok((operation, endpoint)),
            None => Err(Unbound {
                operation_id: operation.id.as_str(),
                kind: UnboundKind::Missing,
            }),
        })
        .collect()
}

fn register<S: Store + 'static>(bound: &[Bound]) -> Router<Arc<State<S>>> {
    bound
        .iter()
        .fold(Router::new(), |router, &(operation, endpoint)| {
            let expected = Method::from_bytes(operation.method.as_str().as_bytes())
                .expect("contract method is valid");
            let filter = MethodFilter::try_from(expected.clone()).expect("routable method");
            // Axum merges the method routers of one path, so every method of a
            // path reaches its own endpoint.
            router.route(
                operation.path,
                on(filter, move |state, request| {
                    let expected = expected.clone();
                    async move {
                        dispatch(endpoint, expected, state, request)
                            .await
                            .map_err(|error| {
                                if endpoint.hides_unauthenticated() && error.0.status() == 401 {
                                    ErrorCode::NotFound.into()
                                } else {
                                    error
                                }
                            })
                    }
                }),
            )
        })
}

/// How the API reaches capability targets.
pub enum CapabilityPorts<S: Store> {
    /// No connector: every capability call is refused with
    /// `capability_unavailable`. The caller names this on purpose; there is no
    /// silent default.
    Refusing,
    /// This node's own host connector, supervised by the caller.
    Local {
        node: NodeActor,
        connector: Arc<dyn crate::TargetConnector>,
    },
    /// The session registry shared with the host listener.
    Channel {
        local: Arc<crate::capability_channel::LocalCapabilityHop<S>>,
        client: crate::capability_channel::Client<S>,
    },
}

/// Everything the API is built from.
pub struct ApiPorts<S: Store> {
    pub store: Arc<S>,
    pub diagnostics: Option<Diagnostics<S>>,
    pub capabilities: CapabilityPorts<S>,
}

/// Build the API from its ports.
pub async fn build<S: Store + 'static>(
    ports: ApiPorts<S>,
    mut config: ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
) -> Result<Router, ErrorCode> {
    if let CapabilityPorts::Channel { local, .. } = &ports.capabilities {
        config.change_signal = local.changes.clone();
    }
    let limits = config.limits;
    let state = build_state_with_connector(ports, config, shutdown).await?;
    let missing = || async { crate::ApiError(ErrorCode::NotFound) };
    let bound = bind(canaveral_api::OPERATIONS, BINDINGS).map_err(|unbound| {
        tracing::error!(
            ?unbound,
            "the API binding table does not match the contract"
        );
        ErrorCode::Internal
    })?;
    let api = register(&bound)
        .fallback(missing)
        .method_not_allowed_fallback(|| async { crate::ApiError(ErrorCode::MethodNotAllowed) })
        .layer(middleware::from_fn(move |request, next| {
            request_log(request, next, limits)
        }))
        .with_state(state);
    let missing_api = || async {
        let mut response = crate::ApiError(ErrorCode::NotFound).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    };
    Ok(Router::new()
        .nest("/api/v1", api)
        .route("/api", axum::routing::any(missing_api))
        .route("/api/{*rest}", axum::routing::any(missing_api)))
}

/// Build the API against a caller-owned store.
pub async fn router<S: Store + 'static>(
    store: Arc<S>,
    config: ApiConfig,
) -> Result<Router, ErrorCode> {
    router_with_shutdown(store, config, None, None).await
}

/// Build the API with the local control context supplied by the caller.
pub async fn router_with_diagnostics<S: Store + 'static>(
    store: Arc<S>,
    config: ApiConfig,
    diagnostics: Diagnostics<S>,
) -> Result<Router, ErrorCode> {
    router_with_shutdown(store, config, None, Some(diagnostics)).await
}

pub(crate) async fn router_with_shutdown<S: Store + 'static>(
    store: Arc<S>,
    config: ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
    diagnostics: Option<Diagnostics<S>>,
) -> Result<Router, ErrorCode> {
    let ports = ApiPorts {
        store,
        diagnostics,
        capabilities: CapabilityPorts::Refusing,
    };
    build(ports, config, shutdown).await
}

/// Build an API with the local host's connector supplied by its supervisor.
pub async fn router_with_connector<S: Store + 'static>(
    store: Arc<S>,
    config: ApiConfig,
    node: NodeActor,
    connector: Arc<dyn crate::TargetConnector>,
    shutdown: tokio::sync::watch::Receiver<()>,
) -> Result<Router, ErrorCode> {
    let ports = ApiPorts {
        store,
        diagnostics: None,
        capabilities: CapabilityPorts::Local { node, connector },
    };
    build(ports, config, Some(shutdown)).await
}

/// Build the control API using the session registry shared with the host listener.
pub async fn router_with_capability_channel<S: Store + 'static>(
    config: ApiConfig,
    local: Arc<crate::capability_channel::LocalCapabilityHop<S>>,
    channel: crate::capability_channel::Client<S>,
) -> Result<Router, ErrorCode> {
    let ports = ApiPorts {
        store: local.store.clone(),
        diagnostics: None,
        capabilities: CapabilityPorts::Channel {
            client: channel,
            local: local.clone(),
        },
    };
    build(ports, config, local.shutdown.clone()).await
}

#[cfg(test)]
pub(crate) async fn build_state<S: Store + 'static>(
    store: Arc<S>,
    config: ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
    diagnostics: Option<Diagnostics<S>>,
) -> Result<Arc<State<S>>, ErrorCode> {
    let ports = ApiPorts {
        store,
        diagnostics,
        capabilities: CapabilityPorts::Refusing,
    };
    build_state_with_connector(ports, config, shutdown).await
}

/// The local hop of a node that supplies no connector: every capability
/// call that reaches the connector is refused.
async fn refusing_hop<S: Store + 'static>(
    store: &Arc<S>,
    diagnostics: Option<&Diagnostics<S>>,
    config: &ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
) -> Arc<crate::capability_channel::LocalCapabilityHop<S>> {
    let node = diagnostics.map(|context| NodeActor {
        node_id: context.node_id,
        incarnation: context.incarnation,
    });
    let clock = crate::capability_host::ClockProgress::start(store, shutdown.clone()).await;
    Arc::new(crate::capability_host::LocalCapabilityHop::new(
        store.clone(),
        node,
        clock,
        Arc::new(crate::capability_host::RefusingConnector),
        config.change_signal.clone(),
        shutdown,
    ))
}

async fn build_state_with_connector<S: Store + 'static>(
    ports: ApiPorts<S>,
    config: ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
) -> Result<Arc<State<S>>, ErrorCode> {
    let ApiPorts {
        store,
        diagnostics,
        capabilities,
    } = ports;
    if !config.limits.valid() {
        return Err(ErrorCode::InvalidRequest);
    }
    let limits = config.limits;
    let dummy = tokio::task::spawn_blocking(|| {
        PasswordHash::prepare("Canaveral unused dummy password for unknown accounts")
    })
    .await
    .map_err(|_| ErrorCode::Internal)?
    .map_err(|_| ErrorCode::Internal)?;
    let (local, remote) = match capabilities {
        CapabilityPorts::Channel { local, client } => (local, Some(client)),
        CapabilityPorts::Local { node, connector } => (
            crate::capability_channel::LocalCapabilityHop::start(
                store.clone(),
                node,
                connector,
                config.change_signal.clone(),
                shutdown.clone().ok_or(ErrorCode::Internal)?,
            )
            .await,
            None,
        ),
        CapabilityPorts::Refusing => (
            refusing_hop(&store, diagnostics.as_ref(), &config, shutdown.clone()).await,
            None,
        ),
    };
    let access_authority = local.authority.clone();
    let node = local.node;
    let capability_remote_files = remote
        .as_ref()
        .is_some_and(|client| client.has_data_route());
    let capabilities = Arc::new(crate::capability_host::remote::RoutingHop { local, remote });
    let (node_id, resolver) = diagnostics.as_ref().map_or_else(
        || {
            (
                crate::NodeIdentity::TRANSIENT_NODE_ID,
                Arc::new(hostname::SystemResolver) as Arc<dyn HostnameTxtResolver>,
            )
        },
        |local| (local.node_id, Arc::clone(&local.hostname_resolver)),
    );
    Ok(Arc::new(State {
        archive_failure: std::sync::Mutex::new(None),
        store,
        capabilities,
        capability_sockets: Arc::default(),
        access_authority,
        capability_node: node,
        capability_remote_files,
        diagnostics,
        config,
        dummy,
        sealer: Sealer::new().map_err(|e| e.0)?,
        rate: Arc::default(),
        shutdown,
        sign_in_slots: Arc::new(Semaphore::new(auth::SIGN_IN_SLOTS)),
        setup_slots: Arc::new(Semaphore::new(auth::SETUP_SLOTS)),
        watch_limits: watch::Admission::new(limits),
        proposals: Arc::new(Semaphore::new(limits.connections)),
        changes: RwLock::default(),
        hostname_verifier: hostname::Verifier::new(node_id, resolver),
    }))
}

async fn request_log(mut request: Request, next: Next, limits: Limits) -> Response {
    let request_id = Uuid::new_v4();
    request.extensions_mut().insert(limits);
    let mut response = match tokio::time::timeout(limits.request_timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_) => crate::ApiError(ErrorCode::RequestTimeout).into_response(),
    };
    if response.status() == StatusCode::REQUEST_TIMEOUT {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    tracing::info!(%request_id, status = response.status().as_u16(), "api request");
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    // A response identifier would make hidden-object responses distinguishable
    // byte for byte. Log identifiers are generated and kept server-side.
    response
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ids {
    node_id: Option<Uuid>,
    join_token_id: Option<Uuid>,
    request_id: Option<Uuid>,
    resource_id: Option<Uuid>,
    organisation_id: Option<Uuid>,
    organisation_member_id: Option<Uuid>,
    setup_id: Option<Uuid>,
    project_id: Option<Uuid>,
    project_member_id: Option<Uuid>,
    key_id: Option<Uuid>,
    session_id: Option<Uuid>,
    lease_id: Option<Uuid>,
    capability_operation: Option<String>,
}

fn required(id: Option<Uuid>) -> ApiResult<Uuid> {
    id.ok_or(ErrorCode::InvalidRequest.into())
}

impl Ids {
    fn organisation(&self) -> ApiResult<Uuid> {
        required(self.organisation_id)
    }

    fn project(&self) -> ApiResult<ProjectScope> {
        Ok(ProjectScope {
            organisation_id: self.organisation()?,
            project_id: required(self.project_id)?,
        })
    }
}

impl Endpoint {
    /// An anonymous caller sees 404 instead of 401 on these endpoints.
    fn hides_unauthenticated(self) -> bool {
        cluster::HIDES_UNAUTHENTICATED.contains(&self)
    }

    /// A request whose credentials cannot be read sees 404 on these endpoints.
    fn hides_authentication_failure(self) -> bool {
        cluster::HIDES_AUTHENTICATION_FAILURE.contains(&self)
            || identity::HIDES_AUTHENTICATION_FAILURE.contains(&self)
    }

    fn collection(self, ids: &Ids) -> ApiResult<Collection> {
        Ok(match self {
            Self::PermanentList(resource_kind)
            | Self::PermanentItem(resource_kind)
            | Self::PermanentManagement(resource_kind) => Collection::Permanent {
                project: ids.project()?,
                resource_kind,
            },
            Self::Volume
            | Self::Volumes
            | Self::VolumeRecovery
            | Self::ClearVolumeHold
            | Self::DiscardVolumeCopy => Collection::Volumes {
                project: ids.project()?,
            },
            Self::Node | Self::Nodes => Collection::Nodes,
            Self::JoinTokens => Collection::JoinTokens,
            Self::EphemeralRequest | Self::EphemeralRequests => Collection::Ephemeral {
                project: ids.project()?,
            },
            Self::Organisation | Self::Organisations => Collection::Organisations,
            Self::OrganisationMember | Self::OrganisationMembers => {
                Collection::OrganisationMembers {
                    organisation_id: ids.organisation()?,
                }
            }
            Self::Project | Self::Projects => Collection::Projects {
                organisation_id: ids.organisation()?,
            },
            Self::ProjectMember | Self::ProjectMembers => Collection::ProjectMembers {
                project: ids.project()?,
            },
            Self::Key | Self::Keys => Collection::ProjectKeys {
                project: ids.project()?,
            },
            Self::SetupCredential | Self::SetupCredentials => Collection::SetupCredentials {
                organisation_id: ids.organisation()?,
            },
            _ => return Err(ErrorCode::Internal.into()),
        })
    }

    fn object(self, ids: &Ids) -> ApiResult<Object> {
        let id = match self {
            Self::Volume
            | Self::VolumeRecovery
            | Self::ClearVolumeHold
            | Self::DiscardVolumeCopy
            | Self::PermanentItem(_)
            | Self::PermanentManagement(_) => ids.resource_id,
            Self::Node => ids.node_id,
            Self::EphemeralRequest => ids.request_id,
            Self::Organisation => ids.organisation_id,
            Self::OrganisationMember => ids.organisation_member_id,
            Self::Project => ids.project_id,
            Self::ProjectMember => ids.project_member_id,
            Self::Key => ids.key_id,
            Self::SetupCredential => ids.setup_id,
            _ => return Err(ErrorCode::Internal.into()),
        };
        Ok(Object {
            collection: self.collection(ids)?,
            id: required(id)?,
        })
    }
}

async fn dispatch<S: Store + 'static>(
    endpoint: Endpoint,
    expected: Method,
    AxumState(state): AxumState<Arc<State<S>>>,
    req: Request,
) -> ApiResult<Response> {
    if req.method() != expected {
        return Err(ErrorCode::MethodNotAllowed.into());
    }
    let (mut parts, body) = req.into_parts();
    if matches!(endpoint, Endpoint::Watch) {
        return watch::upgrade(state, parts).await;
    }
    if matches!(endpoint, Endpoint::LeaseKey | Endpoint::Access(_)) {
        return capabilities::dispatch(state, endpoint, parts, body).await;
    }
    let protected = expected != Method::GET;
    if protected {
        auth::origin(&parts.headers, &state.config.origin, false)?;
    }
    let credentials = auth::authenticate(&parts.headers).map_err(|error| {
        if endpoint.hides_authentication_failure() {
            ErrorCode::NotFound.into()
        } else {
            error
        }
    })?;
    if protected && credentials.cookie {
        auth::origin(&parts.headers, &state.config.origin, true)?;
    }
    let Path(ids) = Path::<Ids>::from_request_parts(&mut parts, &state)
        .await
        .map_err(|_| ErrorCode::InvalidRequest)?;

    // Work that needs the logical clock is refused while the store cannot
    // advance it. A read is refused at once. A command is refused only as new
    // work: a retry of an operation that already committed replays its
    // receipt first, as apply would.
    let clock_frozen = environment::requires_clock(endpoint, protected)
        && !state
            .store
            .ephemeral_clock_available()
            .await
            .map_err(crate::ApiError::from)?;
    if expected == Method::GET {
        if clock_frozen {
            return Err(ErrorCode::EphemeralClockUnavailable.into());
        }
        let mut response =
            get(&state, endpoint, &ids, credentials.actor, parts.uri.query()).await?;
        if environment::times_list(endpoint)
            || matches!(endpoint, Endpoint::JoinTokens | Endpoint::SetupCredentials)
        {
            timing_headers(&state, &mut response, None).await?;
        }
        return Ok(response);
    }
    if matches!(endpoint, Endpoint::ControlMembership) {
        cluster::require_membership_operator(&state, credentials.actor).await?;
    }
    let id = auth::single_header(&parts.headers, "operation-id", ErrorCode::InvalidRequest)?
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or(ErrorCode::InvalidRequest)?;
    if matches!(endpoint, Endpoint::ControlMembership) {
        return cluster::manage_membership(&state, id, Request::from_parts(parts, body)).await;
    }
    let if_match = if matches!(
        endpoint,
        Endpoint::PermanentManagement(_) | Endpoint::HostnameVerification
    ) || expected == Method::PATCH
        || (expected == Method::DELETE && !matches!(endpoint, Endpoint::Logout))
    {
        version(&parts.headers)?
    } else {
        None
    };
    let node = cluster::node(&state, endpoint, credentials.actor, &ids).await?;
    let request = Request::from_parts(parts, body);
    if matches!(endpoint, Endpoint::Login) {
        return identity::sign_in(&state, &credentials, &ids, request, id).await;
    }
    let (actor, mutation) = if matches!(endpoint, Endpoint::HostnameVerification) {
        let actor = credentials.actor;
        (
            actor,
            network::verify_hostname(&state, actor, &ids, if_match, id).await?,
        )
    } else if matches!(endpoint, Endpoint::Setup) {
        identity::redeem_setup(&state, request, credentials.actor).await?
    } else {
        (
            credentials.actor,
            input::mutation(endpoint, &expected, ids, node, request).await?,
        )
    };
    let fingerprint = input::fingerprint(&mutation, actor, if_match)?;
    let command = CommandV2 {
        actor,
        at: now(),
        operation: Some(Operation { id, fingerprint }),
        if_match,
        mutation,
    };
    let outcome = if clock_frozen {
        state
            .replay(command)
            .await?
            .ok_or(ErrorCode::EphemeralClockUnavailable)?
    } else {
        state.propose(command).await?
    };
    let (outcome, expiry) = match outcome {
        Applied::Timed {
            outcome,
            expires_at,
        } => (*outcome, Some(expires_at)),
        other => (other, None),
    };
    let outcome = match network::applied(outcome) {
        Ok(response) => return Ok(response),
        Err(outcome) => *outcome,
    };
    let outcome = match environment::applied(outcome) {
        Ok(response) => return Ok(response),
        Err(outcome) => *outcome,
    };
    match outcome {
        Applied::PermanentVersionConflict { version } => {
            let mut response = crate::ApiError(ErrorCode::VersionConflict).into_response();
            set_etag(&mut response, version);
            Ok(response)
        }
        Applied::PermanentReceipt { version } => {
            let status = if expected == Method::PUT {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let mut response = (status, Json(json!({ "version": version }))).into_response();
            set_etag(&mut response, version);
            Ok(response)
        }
        Applied::Resource(resource) => {
            let status = if expected == Method::PUT
                && !(environment::replies_ok(endpoint)
                    || matches!(endpoint, Endpoint::PermanentManagement(_)))
            {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            timed_resource_response(&state, status, resource, expiry).await
        }
        Applied::Empty => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            if matches!(endpoint, Endpoint::Logout) && credentials.cookie {
                response
                    .headers_mut()
                    .insert(header::SET_COOKIE, auth::cookie("", 0, state.config.secure));
            }
            if expiry.is_some() {
                timing_headers(&state, &mut response, expiry).await?;
            }
            Ok(response)
        }
        _ => Err(ErrorCode::Internal.into()),
    }
}

async fn timed_resource_response<S: Store>(
    state: &State<S>,
    status: StatusCode,
    resource: Resource,
    fallback: Option<Timestamp>,
) -> ApiResult<Response> {
    let expires_at = match &resource {
        Resource::Ephemeral(value) => Some(
            value
                .lease
                .map_or(value.spec.queue_deadline, |lease| lease.deadline),
        ),
        Resource::JoinToken(value) => Some(value.expires_at),
        Resource::SetupAudit(value) => Some(value.expires_at),
        _ => fallback,
    };
    let mut response = resource_response(status, resource)?;
    if expires_at.is_some() {
        timing_headers(state, &mut response, expires_at).await?;
    }
    Ok(response)
}

pub(crate) async fn timing_headers<S: Store>(
    state: &State<S>,
    response: &mut Response,
    expires_at: Option<Timestamp>,
) -> ApiResult<()> {
    let View::Clock(at) = state.read(Actor::Internal, QueryKind::Clock).await?.value else {
        return Err(ErrorCode::Internal.into());
    };
    response
        .headers_mut()
        .insert("canaveral-logical-time", header::HeaderValue::from(at));
    if let Some(expires_at) = expires_at {
        response.headers_mut().insert(
            "canaveral-expires-at",
            header::HeaderValue::from(expires_at),
        );
        response.headers_mut().insert(
            "canaveral-remaining-seconds",
            header::HeaderValue::from(expires_at.saturating_sub(at)),
        );
    }
    Ok(())
}

fn version(headers: &axum::http::HeaderMap) -> ApiResult<Option<u64>> {
    let bad = ErrorCode::InvalidRequest;
    let Some(value) = auth::single_header(headers, "if-match", bad)? else {
        return Ok(None);
    };
    let version = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| !s.starts_with('0') && s.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .ok_or(bad)?;
    Ok(Some(version))
}

fn source(request: &Request) -> IpAddr {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |info| {
            info.0.ip().to_canonical()
        })
}

pub(crate) async fn body<T: DeserializeOwned>(request: Request) -> ApiResult<T> {
    bounded_body(request, 16 * 1024).await
}

async fn bounded_body<T: DeserializeOwned>(request: Request, limit: usize) -> ApiResult<T> {
    let bytes = bounded_bytes(request, limit).await?;
    serde_json::from_slice(&bytes).map_err(|_| ErrorCode::InvalidRequest.into())
}

/// A JSON body within the limit and the body deadline, not yet decoded.
async fn bounded_bytes(request: Request, limit: usize) -> ApiResult<axum::body::Bytes> {
    let kind = auth::single_header(
        request.headers(),
        header::CONTENT_TYPE.as_str(),
        ErrorCode::UnsupportedMediaType,
    )?;
    if !kind
        .and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(ErrorCode::UnsupportedMediaType.into());
    }
    let wait = request
        .extensions()
        .get::<Limits>()
        .copied()
        .unwrap_or_default()
        .body_timeout;
    let bytes = tokio::time::timeout(wait, to_bytes(request.into_body(), limit))
        .await
        .map_err(|_| ErrorCode::RequestTimeout)?
        .map_err(|_| ErrorCode::PayloadTooLarge)?;
    Ok(bytes)
}

fn resource_response(status: StatusCode, resource: Resource) -> ApiResult<Response> {
    let version = resource.version();
    let body = resource.api_body().map_err(|_| ErrorCode::Internal)?;
    let mut response = (status, Json(body)).into_response();
    set_etag(&mut response, version);
    Ok(response)
}

fn set_etag(response: &mut Response, version: Version) {
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{version}\"")).expect("numeric version"),
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    cursor: Option<String>,
    #[serde(default = "page_size")]
    limit: u16,
}

fn page_size() -> u16 {
    DEFAULT_PAGE_SIZE
}

/// How an owner adapter answers a read.
enum Read {
    /// Read this query and shape its view in the shared code.
    Query(QueryKind),
    /// A page of the endpoint's collection, through the shared list code.
    List,
    /// The owner shaped the response itself.
    Response(Response),
}

async fn get<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    ids: &Ids,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Response> {
    let read = if let Some(read) = identity::query(state, endpoint, ids, actor, query).await? {
        read
    } else if let Some(read) = cluster::query(state, endpoint, ids, actor, query).await? {
        read
    } else if let Some(kind) = network::query(endpoint, ids)? {
        Read::Query(kind)
    } else if let Some(read) = storage::query(endpoint, ids)? {
        read
    } else if let Some(read) = compute::query(endpoint, ids)? {
        read
    } else if let Some(read) = container::query(state, endpoint, ids, actor, query).await? {
        read
    } else if let Some(read) = environment::query(endpoint, ids)? {
        read
    } else {
        match endpoint {
            Endpoint::OpenApi => {
                // The contract of this build, for the callers that may read their
                // own account: the same check as getMe, whose answer is dropped.
                state.read(actor, QueryKind::Me).await?;
                let mut response = crate::openapi::OPENAPI_JSON.into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                return Ok(response);
            }
            Endpoint::PermanentList(_) => Read::List,
            _ => Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?))),
        }
    };
    let kind = match read {
        Read::Query(kind) => kind,
        Read::List => return list(state, actor, endpoint.collection(ids)?, query).await,
        Read::Response(response) => return Ok(response),
    };
    let value = match network::response(state.read(actor, kind).await?.value) {
        Ok(response) => return Ok(response),
        Err(value) => *value,
    };
    match value {
        View::Resource(resource) => {
            timed_resource_response(state, StatusCode::OK, resource, None).await
        }
        View::Me(me) => Ok(Json(me).into_response()),
        View::VolumeRecovery(status) => Ok(Json(status).into_response()),
        View::NodeUsage(usage) => Ok(Json(usage).into_response()),
        View::JoinMaterial(mut material) => {
            if let Some(probe) = state
                .diagnostics
                .as_ref()
                .and_then(|config| config.join_material)
            {
                material = probe(&state.store).await?;
            } else if let Some(address) = state
                .diagnostics
                .as_ref()
                .and_then(|config| config.enrolment_address)
            {
                material.endpoints = vec![address];
            }
            if material.endpoints.is_empty() || material.authorities.is_empty() {
                return Err(ErrorCode::EnrolmentUnavailable.into());
            }
            Ok(Json(material).into_response())
        }
        View::Placement(explanation) => Ok(Json(explanation).into_response()),
        View::EphemeralPlacement(explanation) => Ok(Json(explanation).into_response()),
        View::EphemeralPolicy(policy) => Ok(Json(policy).into_response()),
        View::EphemeralQueue(summary) => Ok(Json(summary).into_response()),
        _ => Err(ErrorCode::Internal.into()),
    }
}

async fn list<S: Store>(
    state: &State<S>,
    actor: Actor,
    collection: Collection,
    query: Option<&str>,
) -> ApiResult<Response> {
    let List { cursor, limit } = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let owner = state.owner(actor).await?;
    let after = match cursor {
        Some(token) => match state.sealer.open(owner, &token)? {
            Position::List {
                collection: bound,
                after,
            } if bound == collection => Some(after),
            _ => return Err(ErrorCode::CursorExpired.into()),
        },
        None => None,
    };
    let snapshot = state
        .read(
            actor,
            QueryKind::List {
                collection,
                after,
                limit,
            },
        )
        .await?;
    let View::Page(page) = snapshot.value else {
        return Err(ErrorCode::Internal.into());
    };
    let next = page
        .next_after
        .map(|after| {
            state
                .sealer
                .seal(owner, Position::List { collection, after })
        })
        .transpose()?;
    let watch = page
        .watch
        .map(|(scope, grant)| {
            state.sealer.seal(
                owner,
                Position::Watch {
                    scope,
                    grant,
                    cursor: snapshot.cursor,
                },
            )
        })
        .transpose()?;
    let items = page
        .items
        .iter()
        .map(Resource::api_list_body)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ErrorCode::Internal)?;
    Ok(Json(json!({ "items": items, "nextCursor": next, "watchCursor": watch })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    async fn state() -> Arc<State<MemoryStore>> {
        build_state(
            Arc::new(MemoryStore::default()),
            ApiConfig {
                origin: "http://127.0.0.1".into(),
                secure: false,
                limits: Limits::default(),
                change_signal: ChangeSignal::default(),
            },
            None,
            None,
        )
        .await
        .unwrap()
    }

    fn config() -> ApiConfig {
        ApiConfig {
            origin: "http://127.0.0.1".into(),
            secure: false,
            limits: Limits::default(),
            change_signal: ChangeSignal::default(),
        }
    }

    #[tokio::test]
    async fn every_capability_ports_variant_builds_a_router() {
        // The channel variant needs a control node's credentials and a host
        // listener; the capability_host::remote tests build it through
        // router_with_capability_channel, which is a wrapper over build.
        let refusing = ApiPorts {
            store: Arc::new(MemoryStore::default()),
            diagnostics: None,
            capabilities: CapabilityPorts::Refusing,
        };
        let _router = build(refusing, config(), None).await.unwrap();
        let (_stop, shutdown) = tokio::sync::watch::channel(());
        let local = ApiPorts {
            store: Arc::new(MemoryStore::default()),
            diagnostics: None,
            capabilities: CapabilityPorts::Local {
                node: NodeActor {
                    node_id: Uuid::from_u128(1),
                    incarnation: 1,
                },
                connector: Arc::new(crate::capability_host::RefusingConnector),
            },
        };
        let _router = build(local, config(), Some(shutdown)).await.unwrap();
    }

    #[tokio::test]
    async fn a_local_connector_needs_a_shutdown_signal() {
        let local = ApiPorts {
            store: Arc::new(MemoryStore::default()),
            diagnostics: None,
            capabilities: CapabilityPorts::Local {
                node: NodeActor {
                    node_id: Uuid::from_u128(1),
                    incarnation: 1,
                },
                connector: Arc::new(crate::capability_host::RefusingConnector),
            },
        };
        assert!(matches!(
            build(local, config(), None).await,
            Err(ErrorCode::Internal)
        ));
    }

    #[tokio::test]
    async fn refusing_ports_name_the_refusing_connector() {
        // A lease check precedes the connector in an advertisement, and the
        // fixture store holds no lease, so the connector that the Refusing
        // variant installs is asked directly. The state builds without any
        // connector being supplied.
        let store = Arc::new(MemoryStore::default());
        let ports = ApiPorts {
            store: store.clone(),
            diagnostics: None,
            capabilities: CapabilityPorts::Refusing,
        };
        build_state_with_connector(ports, config(), None)
            .await
            .unwrap();
        // The same constructor the Refusing arm calls; the hop's own
        // connector is what answers.
        let hop = refusing_hop(&store, None, &config(), None).await;
        let target = LeaseTarget {
            scope: LeaseScope {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(1),
                    project_id: Uuid::from_u128(2),
                },
                request_id: Uuid::from_u128(3),
                lease_id: Uuid::from_u128(4),
            },
            node: NodeActor {
                node_id: Uuid::from_u128(5),
                incarnation: 1,
            },
        };
        let refusal = hop.connector.connect(target).await;
        assert_eq!(
            refusal.err().map(|code| code.code()),
            Some(ErrorCode::CapabilityUnavailable.code())
        );
    }

    #[tokio::test]
    async fn saturated_setup_pool_cannot_starve_sign_in_or_spend_account_budget() {
        let state = state().await;
        let account = Uuid::new_v4();
        let request = || {
            Request::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "accountId": account, "password": "test password", "delivery": "bearer",
                    })
                    .to_string(),
                ))
                .unwrap()
        };
        let source = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let busy = Arc::clone(&state.sign_in_slots)
            .acquire_many_owned(auth::SIGN_IN_SLOTS as u32)
            .await
            .unwrap();
        for _ in 0..6 {
            let error = auth::sign_in(&state, request(), source, Uuid::new_v4(), Uuid::new_v4())
                .await
                .err()
                .unwrap();
            assert_eq!(error.0, ErrorCode::Unavailable);
        }
        drop(busy);
        let _setup_busy = Arc::clone(&state.setup_slots)
            .acquire_many_owned(auth::SETUP_SLOTS as u32)
            .await
            .unwrap();
        assert_eq!(
            auth::sign_in(&state, request(), source, Uuid::new_v4(), Uuid::new_v4())
                .await
                .err()
                .unwrap()
                .0,
            ErrorCode::InvalidCredentials,
        );
        let body = json!({
            "token": CredentialKind::Setup.generate().unwrap(),
            "displayName": "Test person",
            "password": "a fixture password",
        });
        let setup = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        assert_eq!(
            identity::redeem(&state, setup, Actor::Anonymous, source)
                .await
                .err()
                .unwrap()
                .0,
            ErrorCode::InvalidCredentials
        );
    }

    #[test]
    fn bind_reports_missing_duplicate_unknown_and_misplaced_bindings() {
        let operations = &canaveral_api::OPERATIONS[..2];
        let (one, two) = (operations[0].id.as_str(), operations[1].id.as_str());
        let (owner_one, owner_two) = (operations[0].owner, operations[1].owner);
        let first = (one, Endpoint::Watch);
        let second = (two, Endpoint::Watch);
        let unbound = |operation_id, kind| Err(Unbound { operation_id, kind });
        assert_eq!(
            bind(operations, &[(owner_one, &[first])]),
            unbound(two, UnboundKind::Missing)
        );
        assert_eq!(
            bind(
                operations,
                &[(owner_one, &[first, second]), (owner_one, &[first])]
            ),
            unbound(one, UnboundKind::Duplicate)
        );
        assert_eq!(
            bind(
                operations,
                &[(owner_one, &[first, ("noSuchOperation", Endpoint::Watch)])]
            ),
            unbound("noSuchOperation", UnboundKind::Unknown)
        );
        assert_eq!(
            bind(operations, &[("noSuchOwner", &[first])]),
            unbound(one, UnboundKind::WrongOwner)
        );
        let groups: Vec<(&str, Vec<Binding>)> = if owner_one == owner_two {
            vec![(owner_one, vec![second, first])]
        } else {
            vec![(owner_one, vec![first]), (owner_two, vec![second])]
        };
        let groups: Vec<(&str, &[Binding])> = groups
            .iter()
            .map(|(owner, group)| (*owner, group.as_slice()))
            .collect();
        let bound = bind(operations, &groups).unwrap();
        assert_eq!(
            bound,
            vec![
                (&operations[0], Endpoint::Watch),
                (&operations[1], Endpoint::Watch)
            ]
        );
    }

    #[test]
    fn every_contract_operation_is_bound() {
        let bound = bind(canaveral_api::OPERATIONS, BINDINGS).unwrap();
        assert_eq!(bound.len(), canaveral_api::OPERATIONS.len());
    }

    /// Each owner group binds exactly the operations of its fragment, read
    /// from `api/<owner>.yaml`; `root` holds those of `api/root.yaml`.
    #[cfg(unix)]
    #[test]
    fn owner_groups_match_fragments() {
        use std::collections::BTreeSet;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../api");
        let mut fragments = BTreeSet::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let owner = path.file_stem().unwrap().to_str().unwrap().to_owned();
            if path.extension().is_none_or(|extension| extension != "yaml") || owner == "openapi" {
                continue;
            }
            let fragment: serde_json::Value =
                serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let operations: BTreeSet<&str> = fragment
                .get("paths")
                .and_then(serde_json::Value::as_object)
                .into_iter()
                .flat_map(|paths| paths.values())
                .filter_map(serde_json::Value::as_object)
                .flat_map(|methods| methods.values())
                .filter_map(|operation| operation.get("operationId")?.as_str())
                .collect();
            let group: BTreeSet<&str> = BINDINGS
                .iter()
                .filter(|(name, _)| *name == owner)
                .flat_map(|(_, group)| group.iter().map(|(operation_id, _)| *operation_id))
                .collect();
            assert_eq!(group, operations, "{owner}");
            fragments.insert(owner);
        }
        assert!(fragments.contains("root"));
        for (owner, _) in BINDINGS {
            assert!(fragments.contains(*owner), "{owner} has no fragment");
        }
    }

    fn all_ids() -> Ids {
        let id = |n| Some(Uuid::from_u128(n));
        Ids {
            node_id: id(1),
            join_token_id: id(2),
            request_id: id(3),
            resource_id: id(4),
            organisation_id: id(5),
            organisation_member_id: id(6),
            setup_id: id(7),
            project_id: id(8),
            project_member_id: id(9),
            key_id: id(10),
            session_id: id(11),
            lease_id: id(12),
            capability_operation: Some("files.read".into()),
        }
    }

    /// Whether `owner`'s adapter reads or decodes the endpoint of one bound
    /// operation. An error still counts: the adapter answered it.
    async fn adapter_serves(
        state: &State<MemoryStore>,
        owner: &str,
        operation_id: &str,
        endpoint: Endpoint,
    ) -> bool {
        let operation = canaveral_api::OPERATIONS
            .iter()
            .find(|operation| operation.id.as_str() == operation_id)
            .unwrap();
        let method = Method::from_bytes(operation.method.as_str().as_bytes()).unwrap();
        let ids = all_ids();
        let actor = Actor::Anonymous;
        if method == Method::GET {
            let read = match owner {
                "identity" => identity::query(state, endpoint, &ids, actor, None)
                    .await
                    .map(|read| read.is_some()),
                "cluster" => cluster::query(state, endpoint, &ids, actor, None)
                    .await
                    .map(|read| read.is_some()),
                "network" => network::query(endpoint, &ids).map(|read| read.is_some()),
                "storage" => storage::query(endpoint, &ids).map(|read| read.is_some()),
                "compute" => compute::query(endpoint, &ids).map(|read| read.is_some()),
                "container" => container::query(state, endpoint, &ids, actor, None)
                    .await
                    .map(|read| read.is_some()),
                "environment" => environment::query(endpoint, &ids).map(|read| read.is_some()),
                _ => unreachable!(),
            };
            return read.unwrap_or(true);
        }
        let request = Request::builder()
            .method(method.clone())
            .body(Body::empty())
            .unwrap();
        let decoded = match owner {
            "identity" => identity::mutation(endpoint, &method, &ids, request).await,
            "cluster" => cluster::mutation(endpoint, &method, &ids, None, request).await,
            "network" => network::mutation(endpoint, &method, &ids, request).await,
            "storage" => storage::mutation(endpoint, &method, &ids, request).await,
            "compute" => compute::mutation(endpoint, &method, &ids, request).await,
            "container" => container::mutation(endpoint, &method, &ids, request).await,
            "environment" => environment::mutation(endpoint, &method, &ids, request).await,
            _ => unreachable!(),
        };
        decoded.is_ok()
    }

    async fn adapter_serves_its_group(owner: &str, group: &[Binding], special: &[Endpoint]) {
        let state = state().await;
        for &(operation_id, endpoint) in group {
            let served = adapter_serves(&state, owner, operation_id, endpoint).await;
            assert!(
                served != special.contains(&endpoint),
                "{owner} {operation_id}: served by the adapter {served}"
            );
        }
    }

    #[tokio::test]
    async fn identity_adapter_serves_every_identity_operation() {
        adapter_serves_its_group("identity", identity::BINDINGS, identity::SPECIAL).await;
    }

    #[tokio::test]
    async fn cluster_adapter_serves_every_cluster_operation() {
        adapter_serves_its_group("cluster", cluster::BINDINGS, cluster::SPECIAL).await;
    }

    #[tokio::test]
    async fn network_adapter_serves_every_network_operation() {
        adapter_serves_its_group("network", network::BINDINGS, network::SPECIAL).await;
    }

    #[tokio::test]
    async fn storage_adapter_serves_every_storage_operation() {
        adapter_serves_its_group("storage", storage::BINDINGS, storage::SPECIAL).await;
    }

    #[tokio::test]
    async fn compute_adapter_serves_every_compute_operation() {
        adapter_serves_its_group("compute", compute::BINDINGS, compute::SPECIAL).await;
    }

    #[tokio::test]
    async fn container_adapter_serves_every_container_operation() {
        adapter_serves_its_group("container", container::BINDINGS, container::SPECIAL).await;
    }

    #[tokio::test]
    async fn environment_adapter_serves_every_environment_operation() {
        adapter_serves_its_group("environment", environment::BINDINGS, environment::SPECIAL).await;
    }

    fn group_ids(group: &[Binding]) -> Vec<&str> {
        let mut ids: Vec<&str> = group.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids
    }

    /// Each of these owners binds exactly the operations of its fragment and
    /// each one is a public route: the internal commands have no path.
    #[test]
    fn storage_compute_container_and_environment_bind_exactly_their_operations() {
        let expected: [(&[Binding], &[&str]); 4] = [
            (
                storage::BINDINGS,
                &[
                    "clearVolumeHold",
                    "createVolume",
                    "deleteVolume",
                    "discardVolumeCopy",
                    "getVolume",
                    "getVolumeRecovery",
                    "growVolume",
                    "listVolumes",
                ],
            ),
            (
                compute::BINDINGS,
                &[
                    "createVm", "deleteVm", "editVm", "getVm", "listVms", "manageVm",
                ],
            ),
            (
                container::BINDINGS,
                &[
                    "createService",
                    "deleteService",
                    "editService",
                    "getService",
                    "listServices",
                    "manageService",
                ],
            ),
            (
                environment::BINDINGS,
                &[
                    "cancelEphemeral",
                    "explainEphemeral",
                    "getEphemeral",
                    "getEphemeralQueue",
                    "getOrganisationEphemeralCeiling",
                    "getOrganisationEphemeralPolicy",
                    "getProjectEphemeralPolicy",
                    "listEphemeral",
                    "releaseEphemeral",
                    "renewEphemeral",
                    "setOrganisationEphemeralCeiling",
                    "setOrganisationEphemeralPolicy",
                    "setProjectEphemeralPolicy",
                    "submitEphemeral",
                ],
            ),
        ];
        for (group, operations) in expected {
            assert_eq!(group_ids(group), operations);
            for (operation_id, _) in group {
                assert!(
                    canaveral_api::OPERATIONS
                        .iter()
                        .any(|operation| operation.id.as_str() == *operation_id),
                    "{operation_id} has no route"
                );
            }
        }
    }
}
