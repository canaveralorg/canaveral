//! Screens that show data from the API. A screen gets it from
//! [`crate::api`] and renders it with [`crate::kit`].
//!
//! [`Screens`] keeps one entity per route, created on its first visit,
//! so a screen that is never opened reads nothing. Of the organisations it
//! keeps only the last one visited, and so of the projects: the list and that
//! one do not read again as the person goes back and forth, and one left for
//! another reads nothing more. The same holds for the nodes, the virtual
//! machines, the ephemeral requests and the routes. The Databases screen
//! has no screen of one database: its changes are made from the list.

#[path = "../access/screens/account.rs"]
pub mod account;
pub mod change_dialog;
#[path = "../access/screens/connection.rs"]
pub mod connection;
#[path = "../storage/screens/databases.rs"]
pub mod databases;
#[path = "../compute/screens/ephemeral.rs"]
pub mod ephemeral;
#[path = "../cluster/screens/installation.rs"]
pub mod installation;
#[path = "../cluster/screens/node.rs"]
pub mod node;
#[path = "../cluster/screens/nodes.rs"]
pub mod nodes;
#[path = "../access/screens/organisation.rs"]
pub mod organisation;
#[path = "../access/screens/organisations.rs"]
pub mod organisations;
#[path = "../compute/screens/permanent.rs"]
pub mod permanent;
#[path = "../cluster/screens/placement.rs"]
pub mod placement;
#[path = "../access/screens/project.rs"]
pub mod project;
#[path = "../access/screens/projects.rs"]
pub mod projects;
#[path = "../compute/screens/queue.rs"]
pub mod queue;
#[path = "../networking/screens/route.rs"]
pub mod route;
#[path = "../networking/screens/routes.rs"]
pub mod routes;
#[path = "../access/screens/scope.rs"]
pub mod scope;
#[path = "../access/screens/secret_dialog.rs"]
pub mod secret_dialog;
#[path = "../compute/screens/vm.rs"]
pub mod vm;
#[path = "../compute/screens/vms.rs"]
pub mod vms;

use std::rc::Rc;

use canaveral_sdk::types::Id;
use gpui_kit::{AnyElement, App, AppContext as _, Context, Entity, IntoElement as _, Window};

use crate::{
    api::Session,
    kit,
    model::{route::Route, text},
};

use self::{
    account::AccountScreen, connection::ConnectionScreen, databases::DatabasesScreen,
    ephemeral::EphemeralScreen, installation::InstallationScreen, node::NodeScreen,
    nodes::NodesScreen, organisation::OrganisationScreen, organisations::OrganisationsScreen,
    placement::PlacementScreen, project::ProjectScreen, projects::ProjectsScreen,
    queue::QueueScreen, route::RouteScreen, routes::RoutesScreen, vm::VmScreen, vms::VmsScreen,
};

/// Goes to a screen, as the navigation does.
pub type Navigate = Rc<dyn Fn(Route, &mut Window, &mut App)>;

/// The screens that are built, each made on its first visit.
pub struct Screens {
    navigate: Navigate,
    connection: Entity<ConnectionScreen>,
    account: Option<Entity<AccountScreen>>,
    installation: Option<Entity<InstallationScreen>>,
    organisations: Option<Entity<OrganisationsScreen>>,
    /// The last organisation visited.
    organisation: Option<(Id, Entity<OrganisationScreen>)>,
    nodes: Option<Entity<NodesScreen>>,
    /// The last node visited.
    node: Option<(Id, Entity<NodeScreen>)>,
    placement: Option<Entity<PlacementScreen>>,
    projects: Option<Entity<ProjectsScreen>>,
    /// The last project visited, with its organisation.
    project: Option<((Id, Id), Entity<ProjectScreen>)>,
    vms: Option<Entity<VmsScreen>>,
    /// The last virtual machine visited, with its organisation and project.
    vm: Option<((Id, Id, Id), Entity<VmScreen>)>,
    queue: Option<Entity<QueueScreen>>,
    /// The last ephemeral request visited.
    ephemeral: Option<((Id, Id, Id), Entity<EphemeralScreen>)>,
    routes: Option<Entity<RoutesScreen>>,
    /// The last route visited.
    route: Option<((Id, Id, Id), Entity<RouteScreen>)>,
    databases: Option<Entity<DatabasesScreen>>,
}

impl Screens {
    /// The Connection screen is made at once: it is where the window opens.
    pub fn new<V: 'static>(navigate: Navigate, window: &mut Window, cx: &mut Context<V>) -> Self {
        Self {
            navigate,
            connection: cx.new(|cx| ConnectionScreen::new(window, cx)),
            account: None,
            installation: None,
            organisations: None,
            organisation: None,
            nodes: None,
            node: None,
            placement: None,
            projects: None,
            project: None,
            vms: None,
            vm: None,
            queue: None,
            ephemeral: None,
            routes: None,
            route: None,
            databases: None,
        }
    }

    /// The screen of `route`, made now if this is its first visit.
    pub fn content(&mut self, route: Route, cx: &mut App) -> AnyElement {
        match route {
            Route::Connection => self.connection.clone().into_any_element(),
            Route::Account => self
                .account
                .get_or_insert_with(|| cx.new(AccountScreen::new))
                .clone()
                .into_any_element(),
            Route::Installation => self
                .installation
                .get_or_insert_with(|| cx.new(InstallationScreen::new))
                .clone()
                .into_any_element(),
            Route::Organisations => {
                let navigate = self.navigate.clone();
                self.organisations
                    .get_or_insert_with(|| cx.new(|cx| OrganisationsScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Organisation(id) => {
                // Another organisation replaces the one kept, which stops
                // reading.
                if self
                    .organisation
                    .as_ref()
                    .is_none_or(|(kept, _)| *kept != id)
                {
                    self.organisation = Some((id, cx.new(|cx| OrganisationScreen::new(id, cx))));
                }
                let (_, screen) = self.organisation.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Nodes => {
                let navigate = self.navigate.clone();
                self.nodes
                    .get_or_insert_with(|| cx.new(|cx| NodesScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Node(id) => {
                // Another node replaces the one kept, which stops reading.
                if self.node.as_ref().is_none_or(|(kept, _)| *kept != id) {
                    self.node = Some((id, cx.new(|cx| NodeScreen::new(id, cx))));
                }
                let (_, screen) = self.node.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Placement => self
                .placement
                .get_or_insert_with(|| cx.new(PlacementScreen::new))
                .clone()
                .into_any_element(),
            Route::Projects => {
                let navigate = self.navigate.clone();
                self.projects
                    .get_or_insert_with(|| cx.new(|cx| ProjectsScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Project(organisation, project) => {
                // Another project replaces the one kept, which stops reading.
                let key = (organisation, project);
                if self.project.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let navigate = self.navigate.clone();
                    let screen =
                        cx.new(|cx| ProjectScreen::new(organisation, project, navigate, cx));
                    self.project = Some((key, screen));
                }
                let (_, screen) = self.project.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::VirtualMachines => {
                let navigate = self.navigate.clone();
                self.vms
                    .get_or_insert_with(|| cx.new(|cx| VmsScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Vm(organisation, project, id) => {
                // Another virtual machine replaces the one kept.
                let key = (organisation, project, id);
                if self.vm.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let navigate = self.navigate.clone();
                    let screen =
                        cx.new(|cx| VmScreen::new(organisation, project, id, navigate, cx));
                    self.vm = Some((key, screen));
                }
                let (_, screen) = self.vm.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Queue => {
                let navigate = self.navigate.clone();
                self.queue
                    .get_or_insert_with(|| cx.new(|cx| QueueScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Ephemeral(organisation, project, id) => {
                // Another request replaces the one kept.
                let key = (organisation, project, id);
                if self.ephemeral.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let screen = cx.new(|cx| EphemeralScreen::new(organisation, project, id, cx));
                    self.ephemeral = Some((key, screen));
                }
                let (_, screen) = self.ephemeral.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Routes => {
                let navigate = self.navigate.clone();
                self.routes
                    .get_or_insert_with(|| cx.new(|cx| RoutesScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::RouteDetail(organisation, project, id) => {
                // Another route replaces the one kept.
                let key = (organisation, project, id);
                if self.route.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let navigate = self.navigate.clone();
                    let screen =
                        cx.new(|cx| RouteScreen::new(organisation, project, id, navigate, cx));
                    self.route = Some((key, screen));
                }
                let (_, screen) = self.route.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Databases => self
                .databases
                .get_or_insert_with(|| cx.new(DatabasesScreen::new))
                .clone()
                .into_any_element(),
        }
    }

    pub fn queue(&self) -> Option<&Entity<QueueScreen>> {
        self.queue.as_ref()
    }

    /// The screen of an ephemeral request, if it is the one kept.
    pub fn ephemeral(
        &self,
        organisation: Id,
        project: Id,
        id: Id,
    ) -> Option<&Entity<EphemeralScreen>> {
        self.ephemeral
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project, id))
            .map(|(_, screen)| screen)
    }

    pub fn routes(&self) -> Option<&Entity<RoutesScreen>> {
        self.routes.as_ref()
    }

    /// The screen of a route, if it is the one kept.
    pub fn route(&self, organisation: Id, project: Id, id: Id) -> Option<&Entity<RouteScreen>> {
        self.route
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project, id))
            .map(|(_, screen)| screen)
    }

    pub fn databases(&self) -> Option<&Entity<DatabasesScreen>> {
        self.databases.as_ref()
    }

    pub fn connection(&self) -> &Entity<ConnectionScreen> {
        &self.connection
    }

    /// The Account screen, once it has been visited.
    pub fn account(&self) -> Option<&Entity<AccountScreen>> {
        self.account.as_ref()
    }

    pub fn installation(&self) -> Option<&Entity<InstallationScreen>> {
        self.installation.as_ref()
    }

    pub fn organisations(&self) -> Option<&Entity<OrganisationsScreen>> {
        self.organisations.as_ref()
    }

    pub fn nodes(&self) -> Option<&Entity<NodesScreen>> {
        self.nodes.as_ref()
    }

    /// The screen of node `id`, if it is the one kept.
    pub fn node(&self, id: Id) -> Option<&Entity<NodeScreen>> {
        self.node
            .as_ref()
            .filter(|(kept, _)| *kept == id)
            .map(|(_, screen)| screen)
    }

    pub fn placement(&self) -> Option<&Entity<PlacementScreen>> {
        self.placement.as_ref()
    }

    pub fn projects(&self) -> Option<&Entity<ProjectsScreen>> {
        self.projects.as_ref()
    }

    /// The screen of project `project` of `organisation`, if it is the one
    /// kept.
    pub fn project(&self, organisation: Id, project: Id) -> Option<&Entity<ProjectScreen>> {
        self.project
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project))
            .map(|(_, screen)| screen)
    }

    pub fn vms(&self) -> Option<&Entity<VmsScreen>> {
        self.vms.as_ref()
    }

    /// The screen of a virtual machine, if it is the one kept.
    pub fn vm(&self, organisation: Id, project: Id, id: Id) -> Option<&Entity<VmScreen>> {
        self.vm
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project, id))
            .map(|(_, screen)| screen)
    }

    /// The screen of organisation `id`, if it is the one kept.
    pub fn organisation(&self, id: Id) -> Option<&Entity<OrganisationScreen>> {
        self.organisation
            .as_ref()
            .filter(|(kept, _)| *kept == id)
            .map(|(_, screen)| screen)
    }
}

/// What a screen that reads from the API shows while nobody is signed in,
/// with Try again when connecting again could help.
fn signed_out(session: &Entity<Session>, cx: &App) -> AnyElement {
    let state = session.read(cx).state();
    let session = session.clone();
    kit::signed_out(
        text::unavailable(state),
        state.can_retry(),
        move |_, _, cx| session.update(cx, |session, cx| session.retry_connection(cx)),
        cx,
    )
    .into_any_element()
}
