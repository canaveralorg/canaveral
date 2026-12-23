//! Data that a screen reads from the API, as a GPUI entity.
//!
//! A [`Live`] refreshes while its screen retains it and the session is valid.
//! A newer read replaces an older one: dropping the older task aborts its
//! request (see [`crate::bridge`]).

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use canaveral_sdk::{
    collect_pages,
    types::{
        ControlSetReport, DatabaseResource, EphemeralPlacement, EphemeralPolicy, EphemeralQueue,
        EphemeralRequest, GrantCandidate, HostnameStatus, Id, IngressStatus, Installation,
        InstallationDiagnostics, JoinMaterial, JoinToken, Node, NodeDefaults, NodeUsage,
        Organisation, OrganisationListItem, OrganisationMember, PlacementExplanation, Project,
        ProjectKey, ProjectMember, RouteResource, SetupAudit, VmResource,
    },
    Call, CanaveralClient, Error, ErrorCode, ExplainPlacementBucket, ExplainPlacementOptions,
    InvalidResponseError, ListGrantCandidatesOptions, ListOptions,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use serde_json::Value;

use super::{expired, Session};
use crate::{
    bridge,
    model::{
        databases::ServiceName,
        errors,
        forms::{Bucket, PlacementQuery},
        live::LiveState,
    },
};

type Answer<T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send>>;
type Read<T> = Arc<dyn Fn(&CanaveralClient) -> Answer<T> + Send + Sync>;

/// Wait between successful reads, or before the first retry.
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(15);

/// Reconnect after transient errors, doubling the delay up to one minute.
/// The SDK parses and bounds the server's Retry-After header.
#[derive(Default)]
pub(super) struct Refresh {
    failures: u32,
    server_wait: bool,
}

impl Refresh {
    pub(super) fn next<T>(&mut self, answer: &Result<T, Error>) -> Option<Duration> {
        self.server_wait = false;
        match answer {
            Ok(_) => {
                self.failures = 0;
                Some(REFRESH_INTERVAL)
            }
            Err(error) if !expired(error) && error.is_transient() => {
                let backoff = REFRESH_INTERVAL * (1 << self.failures);
                self.failures = (self.failures + 1).min(2);
                let retry_after = error.retry_after();
                self.server_wait = retry_after.is_some_and(|delay| !delay.is_zero());
                Some(backoff.max(retry_after.unwrap_or_default()))
            }
            Err(_) => None,
        }
    }

    pub(super) fn can_reload(&self) -> bool {
        !self.server_wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_backoff_caps_resets_and_stops_for_permanent_failures() {
        let mut refresh = Refresh::default();
        let unavailable = Err::<(), _>(invalid(503));
        for seconds in [15, 30, 60, 60] {
            assert_eq!(
                refresh.next(&unavailable),
                Some(Duration::from_secs(seconds))
            );
        }
        assert_eq!(refresh.next(&Ok(())), Some(REFRESH_INTERVAL));
        assert_eq!(refresh.next(&unavailable), Some(REFRESH_INTERVAL));
        assert_eq!(refresh.next(&Err::<(), _>(invalid(401))), None);
        assert_eq!(refresh.next(&Err::<(), _>(invalid(403))), None);
    }
}

/// One piece of data that a screen shows, and where its read stands.
pub struct Live<T> {
    session: Entity<Session>,
    read: Read<T>,
    is_empty: fn(&T) -> bool,
    state: LiveState<T>,
    /// The sign-in that the state belongs to. See [`Session::epoch`].
    epoch: Option<u64>,
    /// The pending read or the wait before the next one.
    reading: Option<Task<()>>,
    refresh: Refresh,
    _session: Subscription,
}

impl<T: Send + 'static> Live<T> {
    /// Reads with `read` whenever someone signs in. `is_empty` says when an
    /// answer has nothing to show.
    fn new(read: Read<T>, is_empty: fn(&T) -> bool, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| this.session_changed(cx));
        let mut this = Self {
            session,
            read,
            is_empty,
            state: LiveState::SignedOut,
            epoch: None,
            reading: None,
            refresh: Refresh::default(),
            _session: observing,
        };
        this.session_changed(cx);
        this
    }

    /// One call, whose answer is the data.
    fn call<R: Send + 'static>(
        call: impl Fn(&CanaveralClient) -> Call<R> + Send + Sync + 'static,
        decode: fn(Value) -> Option<T>,
        is_empty: fn(&T) -> bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let read: Read<T> = Arc::new(move |client| {
            let call = call(client);
            Box::pin(async move {
                let response = call.await?;
                let status = response.status;
                decode(response.data).ok_or_else(|| invalid(status))
            })
        });
        Self::new(read, is_empty, cx)
    }

    pub fn state(&self) -> &LiveState<T> {
        &self.state
    }

    /// Reads again, for Try again or after a change. Nothing happens while
    /// nobody is signed in.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.refresh.can_reload() {
            self.read(true, cx);
        }
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let epoch = self.session.read(cx).epoch();
        if epoch == self.epoch {
            return;
        }
        self.epoch = epoch;
        self.refresh = Refresh::default();
        if epoch.is_some() {
            self.read(true, cx);
        } else {
            self.reading = None;
            self.state = LiveState::SignedOut;
            cx.notify();
        }
    }

    fn read(&mut self, foreground: bool, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let Some(epoch) = session.epoch().filter(|epoch| Some(*epoch) == self.epoch) else {
            return;
        };
        let client = session.client.as_ref().expect("a signed-in client");
        let answer = bridge::run(cx, (self.read)(client));
        if foreground {
            self.state = LiveState::Loading;
            cx.notify();
        }
        // Replaces, and so aborts, a read that is still on its way.
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let delay = this.update(cx, |this, cx| {
                if this.session.read(cx).epoch() != Some(epoch) {
                    return None;
                }
                if let Some(error) = answer.as_ref().err().filter(|error| expired(error)) {
                    this.session
                        .update(cx, |session, cx| session.report(error, cx));
                    return None;
                }
                let delay = this.refresh.next(&answer);
                this.state = LiveState::answered(
                    answer.map_err(|error| errors::describe(&error)),
                    this.is_empty,
                );
                cx.notify();
                delay
            });
            let Ok(Some(delay)) = delay else {
                return;
            };
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.read(false, cx);
            });
        }));
    }
}

/// An answer that does not match the contract.
fn invalid(status: u16) -> Error {
    Error::InvalidResponse(InvalidResponseError {
        status,
        retry_after: None,
    })
}

/// Every page of a list, read with `page` for a cursor. The data is the items
/// in order; an empty list is [`LiveState::Empty`].
fn pages<T: Send + 'static, R: 'static>(
    page: impl Fn(&CanaveralClient, Option<String>) -> Call<R> + Send + Sync + 'static,
    decode: fn(Value) -> Option<T>,
    cx: &mut Context<Live<Vec<T>>>,
) -> Live<Vec<T>> {
    let page = Arc::new(page);
    let read: Read<Vec<T>> = Arc::new(move |client| {
        let client = client.clone();
        let page = page.clone();
        Box::pin(async move {
            let collected = collect_pages(move |cursor| page(&client, cursor)).await?;
            collected
                .items
                .into_iter()
                .map(|item| decode(item).ok_or_else(|| invalid(200)))
                .collect()
        })
    });
    Live::new(read, Vec::is_empty, cx)
}

/// The organisations that the account can see, shared by every screen that
/// lists them, so a change reloads them once.
struct Organisations(Entity<Live<Vec<OrganisationListItem>>>);

impl Global for Organisations {}

/// The organisations the account can see: `listOrganisations`, every page.
/// The first call creates it; later calls share it.
pub fn organisations(cx: &mut App) -> Entity<Live<Vec<OrganisationListItem>>> {
    if let Some(Organisations(live)) = cx.try_global::<Organisations>() {
        return live.clone();
    }
    let live = cx.new(|cx| {
        pages(
            |client, cursor| {
                client.list_organisations(ListOptions {
                    cursor,
                    limit: None,
                })
            },
            |item| serde_json::from_value::<OrganisationListItem>(item).ok(),
            cx,
        )
    });
    cx.set_global(Organisations(live.clone()));
    live
}

/// Reads the shared organisations again, if a screen has read them.
pub(super) fn reload_organisations(cx: &mut App) {
    if let Some(Organisations(live)) = cx.try_global::<Organisations>() {
        live.clone().update(cx, |live, cx| live.reload(cx));
    }
}

/// The installation: `getInstallation`.
pub fn installation(cx: &mut App) -> Entity<Live<Installation>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_installation(),
            |value| serde_json::from_value::<Installation>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// What the control node that answers says about itself:
/// `getInstallationDiagnostics`.
pub fn diagnostics(cx: &mut App) -> Entity<Live<InstallationDiagnostics>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_installation_diagnostics(),
            |value| serde_json::from_value::<InstallationDiagnostics>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// One organisation: `getOrganisation`.
pub fn organisation(id: Id, cx: &mut App) -> Entity<Live<Organisation>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_organisation(id),
            |value| serde_json::from_value::<Organisation>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// The nodes of the installation, shared by every screen that lists them, so
/// a change reloads them once.
struct Nodes(Entity<Live<Vec<Node>>>);

impl Global for Nodes {}

/// The nodes of the installation: `listNodes`, every page. The first call
/// creates it; later calls share it.
pub fn nodes(cx: &mut App) -> Entity<Live<Vec<Node>>> {
    if let Some(Nodes(live)) = cx.try_global::<Nodes>() {
        return live.clone();
    }
    let live = cx.new(|cx| {
        pages(
            |client, cursor| {
                client.list_nodes(ListOptions {
                    cursor,
                    limit: None,
                })
            },
            |item| serde_json::from_value::<Node>(item).ok(),
            cx,
        )
    });
    cx.set_global(Nodes(live.clone()));
    live
}

/// Reads the shared nodes again, if a screen has read them.
pub(super) fn reload_nodes(cx: &mut App) {
    if let Some(Nodes(live)) = cx.try_global::<Nodes>() {
        live.clone().update(cx, |live, cx| live.reload(cx));
    }
}

/// One node: `getNode`.
pub fn node(id: Id, cx: &mut App) -> Entity<Live<Node>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_node(id),
            |value| serde_json::from_value::<Node>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// What a node's budgets hold and what is reserved in them: `getNodeUsage`.
pub fn node_usage(id: Id, cx: &mut App) -> Entity<Live<NodeUsage>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_node_usage(id),
            |value| serde_json::from_value::<NodeUsage>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// The roles and budgets that joining nodes get: `getNodeDefaults`.
pub fn node_defaults(cx: &mut App) -> Entity<Live<NodeDefaults>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_node_defaults(),
            |value| serde_json::from_value::<NodeDefaults>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// The join tokens: `listJoinTokens`, every page.
pub fn join_tokens(cx: &mut App) -> Entity<Live<Vec<JoinToken>>> {
    cx.new(|cx| {
        pages(
            |client, cursor| {
                client.list_join_tokens(ListOptions {
                    cursor,
                    limit: None,
                })
            },
            |item| serde_json::from_value::<JoinToken>(item).ok(),
            cx,
        )
    })
}

/// What a join string carries besides its token: `getJoinMaterial`.
pub fn join_material(cx: &mut App) -> Entity<Live<JoinMaterial>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_join_material(),
            |value| serde_json::from_value::<JoinMaterial>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// The committed control set and the members' confirmations:
/// `getControlSet`.
pub fn control_set(cx: &mut App) -> Entity<Live<ControlSetReport>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_control_set(),
            |value| serde_json::from_value::<ControlSetReport>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// Where the installation would place a request like `query`, and why:
/// `explainPlacement`. It reads at once, and reserves nothing.
pub fn placement(query: PlacementQuery, cx: &mut App) -> Entity<Live<PlacementExplanation>> {
    cx.new(|cx| {
        Live::call(
            move |client| {
                client.explain_placement(ExplainPlacementOptions {
                    architecture: query.architecture.clone(),
                    role: query.role.clone(),
                    bucket: match query.bucket {
                        Bucket::Permanent => ExplainPlacementBucket::Permanent,
                        Bucket::Ephemeral => ExplainPlacementBucket::Ephemeral,
                    },
                    cpu_millicores: query.amounts.cpu_millicores,
                    memory_bytes: query.amounts.memory_bytes,
                    disk_bytes: query.amounts.disk_bytes,
                    gpu_memory_bytes: query.amounts.gpu_memory_bytes,
                    organisation_id: query.organisation,
                    workload_kind: None,
                    preemptible: None,
                    failover: Some(query.failover),
                    required_node: query.required_node,
                    excluded_nodes: Vec::new(),
                })
            },
            |value| serde_json::from_value::<PlacementExplanation>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// Reads a value of the contract from JSON.
fn decode<T: Decode>(value: Value) -> Option<T> {
    T::decode(value)
}

/// A generated type that a [`Live`] reads.
trait Decode: Sized {
    fn decode(value: Value) -> Option<Self>;
}

macro_rules! decode {
    ($($type:ty),*) => {$(
        impl Decode for $type {
            fn decode(value: Value) -> Option<Self> {
                serde_json::from_value(value).ok()
            }
        }
    )*};
}

decode!(
    OrganisationMember,
    SetupAudit,
    Project,
    ProjectMember,
    GrantCandidate,
    ProjectKey,
    VmResource,
    RouteResource,
    EphemeralRequest,
    EphemeralPlacement,
    EphemeralPolicy,
    EphemeralQueue,
    IngressStatus,
    DatabaseResource
);

/// A service of a project, by its ID and name only. A service whose spec this
/// version cannot read in full is still one that a database can be connected
/// to, so the rest of it is not decoded.
impl Decode for ServiceName {
    fn decode(value: Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.parse().ok()?;
        let name = value.get("spec")?.get("name")?.as_str()?.to_owned();
        Some(Self { id, name })
    }
}

/// Every page of a list of `T`, read with `page` for a list option.
fn list<T: Decode + Send + 'static, R: 'static>(
    page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    cx: &mut App,
) -> Entity<Live<Vec<T>>> {
    cx.new(|cx| {
        pages(
            move |client, cursor| {
                page(
                    client,
                    ListOptions {
                        cursor,
                        limit: None,
                    },
                )
            },
            decode::<T>,
            cx,
        )
    })
}

/// One thing of type `T`, read with `call`.
fn one<T: Decode + Send + 'static, R: Send + 'static>(
    call: impl Fn(&CanaveralClient) -> Call<R> + Send + Sync + 'static,
    cx: &mut App,
) -> Entity<Live<T>> {
    cx.new(|cx| Live::call(call, decode::<T>, |_| false, cx))
}

/// The members of an organisation: `listOrganisationMembers`, every page.
pub fn organisation_members(
    organisation: Id,
    cx: &mut App,
) -> Entity<Live<Vec<OrganisationMember>>> {
    list(
        move |client, page| client.list_organisation_members(organisation, page),
        cx,
    )
}

/// The setup credentials issued in an organisation: `listSetupAudit`, every
/// page.
pub fn setup_audit(organisation: Id, cx: &mut App) -> Entity<Live<Vec<SetupAudit>>> {
    list(
        move |client, page| client.list_setup_audit(organisation, page),
        cx,
    )
}

/// One setup credential of the audit: `getSetupAudit`.
pub fn setup_audit_record(organisation: Id, setup: Id, cx: &mut App) -> Entity<Live<SetupAudit>> {
    one(
        move |client| client.get_setup_audit(organisation, setup),
        cx,
    )
}

/// The projects of the organisation that a screen shows last, shared by the
/// Projects screen and a project's own, so a change reloads them once.
struct Projects(Id, Entity<Live<Vec<Project>>>);

impl Global for Projects {}

/// The projects of an organisation that the account can see:
/// `listProjects`, every page. The projects of the organisation asked for
/// last are shared; another organisation replaces them.
pub fn projects(organisation: Id, cx: &mut App) -> Entity<Live<Vec<Project>>> {
    if let Some(Projects(kept, live)) = cx.try_global::<Projects>() {
        if *kept == organisation {
            return live.clone();
        }
    }
    let live = list(
        move |client, page| client.list_projects(organisation, page),
        cx,
    );
    cx.set_global(Projects(organisation, live.clone()));
    live
}

/// Reads the projects of `organisation` again, if a screen has read them.
pub fn reload_projects(organisation: Id, cx: &mut App) {
    if let Some(Projects(kept, live)) = cx.try_global::<Projects>() {
        if *kept == organisation {
            live.clone().update(cx, |live, cx| live.reload(cx));
        }
    }
}

/// One project: `getProject`.
pub fn project(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Project>> {
    one(move |client| client.get_project(organisation, project), cx)
}

/// Who has access to a project: `listProjectMembers`, every page.
pub fn project_members(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<ProjectMember>>> {
    list(
        move |client, page| client.list_project_members(organisation, project, page),
        cx,
    )
}

/// The members of the organisation who can be given access to a project:
/// `listGrantCandidates`, every page.
pub fn grant_candidates(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<GrantCandidate>>> {
    list(
        move |client, page| {
            client.list_grant_candidates(
                project,
                ListGrantCandidatesOptions {
                    organisation_id: organisation,
                    cursor: page.cursor,
                    limit: page.limit,
                },
            )
        },
        cx,
    )
}

/// The keys of a project: `listProjectKeys`, every page.
pub fn project_keys(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<ProjectKey>>> {
    list(
        move |client, page| client.list_project_keys(organisation, project, page),
        cx,
    )
}

/// One key of a project: `getProjectKey`.
pub fn project_key(
    organisation: Id,
    project: Id,
    key: Id,
    cx: &mut App,
) -> Entity<Live<ProjectKey>> {
    one(
        move |client| client.get_project_key(organisation, project, key),
        cx,
    )
}

/// A permanent resource as read, with its spec as the API sent it. The typed
/// resource drops fields that this version does not know; a change builds on
/// `spec`, so it never drops them.
#[derive(Clone, Debug, PartialEq)]
pub struct WithSpec<T> {
    pub resource: T,
    /// The resource's `spec`, every field kept.
    pub spec: Value,
}

macro_rules! with_spec {
    ($($type:ty),*) => {$(
        impl Decode for WithSpec<$type> {
            fn decode(value: Value) -> Option<Self> {
                let spec = value.get("spec")?.clone();
                Some(Self {
                    resource: serde_json::from_value(value).ok()?,
                    spec,
                })
            }
        }
    )*};
}

with_spec!(VmResource, RouteResource);

/// The list of `T` of the project that a screen shows last, shared by the
/// list's screen and the screen of one item, so a change reloads it once.
struct ProjectList<T>(Id, Id, Entity<Live<Vec<T>>>);

impl<T: 'static> Global for ProjectList<T> {}

/// Every page of a list of `T` of a project, shared: the list of the project
/// asked for last is kept, and another project replaces it.
fn project_list<T: Decode + Send + 'static, R: 'static>(
    organisation: Id,
    project: Id,
    page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    cx: &mut App,
) -> Entity<Live<Vec<T>>> {
    shared_project_list(organisation, project, |cx| list(page, cx), cx)
}

fn shared_project_list<T: 'static>(
    organisation: Id,
    project: Id,
    create: impl FnOnce(&mut App) -> Entity<Live<Vec<T>>>,
    cx: &mut App,
) -> Entity<Live<Vec<T>>> {
    if let Some(ProjectList(kept, kept_project, live)) = cx.try_global::<ProjectList<T>>() {
        if (*kept, *kept_project) == (organisation, project) {
            return live.clone();
        }
    }
    let live = create(cx);
    cx.set_global(ProjectList(organisation, project, live.clone()));
    live
}

/// Reads the shared list of `T` of a project again, if a screen has read it.
fn reload_project_list<T: Send + 'static>(organisation: Id, project: Id, cx: &mut App) {
    if let Some(ProjectList(kept, kept_project, live)) = cx.try_global::<ProjectList<T>>() {
        if (*kept, *kept_project) == (organisation, project) {
            live.clone().update(cx, |live, cx| live.reload(cx));
        }
    }
}

/// The virtual machines of a project: `listVms`, every page, shared.
pub fn vms(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<VmResource>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_vms(organisation, project, page),
        cx,
    )
}

/// One virtual machine: `getVm`.
pub fn vm(
    organisation: Id,
    project: Id,
    vm: Id,
    cx: &mut App,
) -> Entity<Live<WithSpec<VmResource>>> {
    one(move |client| client.get_vm(organisation, project, vm), cx)
}

/// Reads the virtual machines of a project again.
pub fn reload_vms(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<VmResource>(organisation, project, cx);
}

/// The routes of a project: `listRoutes`, every page, shared.
pub fn routes(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<RouteResource>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_routes(organisation, project, page),
        cx,
    )
}

/// One route: `getRoute`.
pub fn route(
    organisation: Id,
    project: Id,
    route: Id,
    cx: &mut App,
) -> Entity<Live<WithSpec<RouteResource>>> {
    one(
        move |client| client.get_route(organisation, project, route),
        cx,
    )
}

/// The hostname claim of an HTTPS route, its proof and its certificate:
/// `getHostname`. A route without a claim reads as `None`, which is empty.
pub fn hostname(
    organisation: Id,
    project: Id,
    route: Id,
    cx: &mut App,
) -> Entity<Live<Option<HostnameStatus>>> {
    let read: Read<Option<HostnameStatus>> = Arc::new(move |client| {
        let call = client.get_hostname(organisation, project, route);
        Box::pin(async move {
            match call.await {
                Ok(response) => {
                    let status = response.status;
                    serde_json::from_value(response.data)
                        .map(Some)
                        .map_err(|_| invalid(status))
                }
                Err(error) if error.code() == Some(&ErrorCode::NotFound) => Ok(None),
                Err(error) => Err(error),
            }
        })
    });
    cx.new(|cx| Live::new(read, Option::is_none, cx))
}

/// The TCP publication of a route: `getIngressPublication`.
pub fn publication(
    organisation: Id,
    project: Id,
    route: Id,
    cx: &mut App,
) -> Entity<Live<IngressStatus>> {
    one(
        move |client| client.get_ingress_publication(organisation, project, route),
        cx,
    )
}

/// How many ephemeral requests wait in the installation, for an operator:
/// `getEphemeralQueue`.
pub fn ephemeral_queue(cx: &mut App) -> Entity<Live<EphemeralQueue>> {
    one(|client| client.get_ephemeral_queue(), cx)
}

/// Reads the routes of a project again.
pub fn reload_routes(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<RouteResource>(organisation, project, cx);
}

/// The ephemeral requests of a project: `listEphemeral`, every page, shared.
pub fn ephemeral_requests(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<EphemeralRequest>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_ephemeral(organisation, project, page),
        cx,
    )
}

/// Reads the ephemeral requests of a project again.
pub fn reload_ephemeral_requests(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<EphemeralRequest>(organisation, project, cx);
}

/// One ephemeral request: `getEphemeral`.
pub fn ephemeral_request(
    organisation: Id,
    project: Id,
    request: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralRequest>> {
    one(
        move |client| client.get_ephemeral(organisation, project, request),
        cx,
    )
}

/// What holds an ephemeral request back, if anything: `explainEphemeral`.
pub fn ephemeral_placement(
    organisation: Id,
    project: Id,
    request: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPlacement>> {
    one(
        move |client| client.explain_ephemeral(organisation, project, request),
        cx,
    )
}

/// The ephemeral policy of a project, for its owner:
/// `getProjectEphemeralPolicy`.
pub fn project_ephemeral_policy(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPolicy>> {
    one(
        move |client| client.get_project_ephemeral_policy(organisation, project),
        cx,
    )
}

/// The ephemeral policy of an organisation, for its owner:
/// `getOrganisationEphemeralPolicy`.
pub fn organisation_ephemeral_policy(
    organisation: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPolicy>> {
    one(
        move |client| client.get_organisation_ephemeral_policy(organisation),
        cx,
    )
}

/// The ceiling that an operator sets on an organisation's ephemeral policy:
/// `getOrganisationEphemeralCeiling`.
pub fn organisation_ephemeral_ceiling(
    organisation: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPolicy>> {
    one(
        move |client| client.get_organisation_ephemeral_ceiling(organisation),
        cx,
    )
}

/// The managed databases of a project: `listDatabases`, every page, shared.
pub fn databases(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<DatabaseResource>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_databases(organisation, project, page),
        cx,
    )
}

/// Reads the databases of a project again.
pub fn reload_databases(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<DatabaseResource>(organisation, project, cx);
}

/// The services of a project, by name, that a database can be connected to:
/// `listServices`, every page, shared.
pub fn services(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<ServiceName>>> {
    shared_project_list(
        organisation,
        project,
        |cx| {
            cx.new(|cx| {
                let read: Read<Vec<ServiceName>> = Arc::new(move |client| {
                    let client = client.clone();
                    Box::pin(async move {
                        let pages = collect_pages(move |cursor| {
                            client.list_services(
                                organisation,
                                project,
                                ListOptions {
                                    cursor,
                                    limit: None,
                                },
                            )
                        })
                        .await?;
                        let mut services = Vec::new();
                        for item in pages.items {
                            match item.get("state").and_then(Value::as_str) {
                                Some("desired") => services
                                    .push(ServiceName::decode(item).ok_or_else(|| invalid(200))?),
                                Some("deleting") => continue,
                                _ => return Err(invalid(200)),
                            }
                        }
                        // Compare names across all pages before building either the picker or the rows.
                        ServiceName::disambiguate(&mut services);
                        Ok(services)
                    })
                });
                Live::new(read, Vec::is_empty, cx)
            })
        },
        cx,
    )
}

/// Reads the services of a project again.
pub fn reload_services(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<ServiceName>(organisation, project, cx);
}
