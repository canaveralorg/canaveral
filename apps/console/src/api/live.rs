//! Data that a screen reads from the API, as a GPUI entity.
//!
//! A [`Live`] reads when someone signs in, clears when they sign out or switch
//! profiles, and reads again when the person chooses Try again. It never tries
//! again by itself. A newer read replaces an older one: dropping the older
//! task aborts its request (see [`crate::bridge`]). It does not follow changes
//! yet; the screens read once.

use std::{future::Future, pin::Pin, sync::Arc};

use canaveral_sdk::{
    collect_pages,
    types::{
        ControlSetReport, GrantCandidate, Id, Installation, InstallationDiagnostics, JoinMaterial,
        JoinToken, Node, NodeDefaults, NodeUsage, Organisation, OrganisationListItem,
        OrganisationMember, PlacementExplanation, Project, ProjectKey, ProjectMember, SetupAudit,
    },
    Call, CanaveralClient, Error, ExplainPlacementBucket, ExplainPlacementOptions,
    InvalidResponseError, ListGrantCandidatesOptions, ListOptions,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use serde_json::Value;

use super::Session;
use crate::{
    bridge,
    model::{
        errors,
        forms::{Bucket, PlacementQuery},
        live::LiveState,
    },
};

type Answer<T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send>>;
type Read<T> = Arc<dyn Fn(&CanaveralClient) -> Answer<T> + Send + Sync>;

/// One piece of data that a screen shows, and where its read stands.
pub struct Live<T> {
    session: Entity<Session>,
    read: Read<T>,
    is_empty: fn(&T) -> bool,
    state: LiveState<T>,
    /// The sign-in that the state belongs to. See [`Session::epoch`].
    epoch: Option<u64>,
    /// The read on its way. Dropping it aborts the request.
    reading: Option<Task<()>>,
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
        if self.epoch.is_some() {
            self.read(cx);
        }
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let epoch = self.session.read(cx).epoch();
        if epoch == self.epoch {
            return;
        }
        self.epoch = epoch;
        if epoch.is_some() {
            self.read(cx);
        } else {
            self.reading = None;
            self.state = LiveState::SignedOut;
            cx.notify();
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.session.read(cx).client.clone() else {
            return;
        };
        let answer = bridge::run(cx, (self.read)(&client));
        let session = self.session.clone();
        self.state = LiveState::Loading;
        // Replaces, and so aborts, a read that is still on its way.
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                let answer = answer.map_err(|error| {
                    // An expired session ends everywhere.
                    session.update(cx, |session, cx| session.report(&error, cx));
                    errors::describe(&error)
                });
                this.state = LiveState::answered(answer, this.is_empty);
                cx.notify();
            });
        }));
        cx.notify();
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
    ProjectKey
);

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
