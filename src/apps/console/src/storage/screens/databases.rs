//! The managed databases of a project. The screen first offers the
//! organisations and their projects, then lists the databases of the project
//! chosen: each one's engine and the service it is connected to, by name. It
//! creates a PostgreSQL or SQLite database, and connects one to a service of
//! the same project or disconnects it.
//!
//! A connection is saved intent, and the screen says so: it shows what the
//! API keeps, never whether the database runs or the service uses it, and no
//! credential.

use std::rc::Rc;

use canaveral_sdk::types::{DatabaseResource, Id};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, ListRow},
    model::{
        databases::{self, ServiceName},
        live::LiveState,
        text::databases as words,
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Form},
    permanent::field,
    scope::ProjectChoice,
};

/// The project chosen, its databases and the services they can be connected
/// to.
struct Chosen {
    key: (Id, Id),
    databases: Entity<Live<Vec<DatabaseResource>>>,
    services: Entity<Live<Vec<ServiceName>>>,
    _observing: [Subscription; 2],
}

pub struct DatabasesScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    chosen: Option<Chosen>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

/// What a change of a database reads again: the project's databases.
type Reload = Rc<dyn Fn(&mut App)>;

fn reload_databases(organisation: Id, project: Id) -> Reload {
    Rc::new(move |cx| live::reload_databases(organisation, project, cx))
}

impl DatabasesScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = cx.new(ProjectChoice::new);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&choice, |this, _, cx| this.follow(cx)),
            ],
            session,
            choice,
            chosen: None,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// The databases of the project chosen.
    pub fn databases(&self) -> Option<&Entity<Live<Vec<DatabaseResource>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.databases)
    }

    /// The services of the project chosen, by name.
    pub fn services(&self) -> Option<&Entity<Live<Vec<ServiceName>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.services)
    }

    /// The dialog that creates, connects or disconnects a database, while it
    /// is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads the databases and services of the project chosen, once it
    /// changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let databases = live::databases(organisation, project, cx);
            let services = live::services(organisation, project, cx);
            Chosen {
                key,
                _observing: [
                    cx.observe(&databases, |_, _, cx| cx.notify()),
                    cx.observe(&services, |_, _, cx| cx.notify()),
                ],
                databases,
                services,
            }
        });
        cx.notify();
    }

    /// Reads the databases and the services again. A read that is on its way
    /// is replaced.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        chosen.databases.update(cx, |live, cx| live.reload(cx));
        chosen.services.update(cx, |live, cx| live.reload(cx));
    }

    /// The database `id` as it was read, and the services as they were read,
    /// if they have been.
    fn read(&self, id: Id, cx: &App) -> Option<(DatabaseResource, Option<Vec<ServiceName>>)> {
        let chosen = self.chosen.as_ref()?;
        let database = chosen
            .databases
            .read(cx)
            .state()
            .loaded()?
            .iter()
            .find(|database| database.id == id)?
            .clone();
        let services = loaded_services(chosen.services.read(cx).state());
        Some((database, services))
    }

    /// Opens the dialog that creates a database.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let reload = reload_databases(organisation, project);
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            vec![field("database-name", words::DATABASE_NAME, String::new())],
            words::CREATE,
            Box::new(move |values, cx| {
                let entry = databases::database(&values.text[0], values.choices[0])?;
                let reload = reload.clone();
                api::create_database(organisation, project, &entry, move |cx| reload(cx), cx)
            }),
        );
        let form = Form {
            choices: vec![ChoiceSpec {
                id: "database-engine",
                name: words::ENGINE,
                options: words::engine_options(),
                selected: Some(0),
            }],
            ..Form::default()
        };
        let dialog = change_dialog::open_form(change, form, None, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that connects database `id` to a service of the
    /// project, the one it is connected to chosen first. It needs the
    /// services read.
    pub fn connect(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let Some((database, Some(services))) = self.read(id, cx) else {
            return;
        };
        if services.is_empty() {
            return;
        }
        let current = database.service_id;
        let selected = current
            .and_then(|current| services.iter().position(|service| service.id == current))
            .or(Some(0));
        let options = services
            .iter()
            .map(|service| (format!("service-{}", service.id), service.name.clone()))
            .collect();
        let reload = reload_databases(organisation, project);
        let version = database.version;
        let change = Change::new(
            words::CONNECT_TITLE,
            words::CONNECT_INTRO,
            Vec::new(),
            words::CONNECT,
            Box::new(move |values, cx| {
                let service = databases::binding(values.choices[0], &services, current)?;
                let reload = reload.clone();
                api::bind_database(
                    (organisation, project, id),
                    version,
                    Some(service),
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        let form = Form {
            choices: vec![ChoiceSpec {
                id: "database-service",
                name: words::SERVICE,
                options,
                selected,
            }],
            ..Form::default()
        };
        let dialog = change_dialog::open_versioned(change, form, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that disconnects database `id` from its service.
    pub fn disconnect(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let Some((database, _)) = self.read(id, cx) else {
            return;
        };
        if database.service_id.is_none() {
            return;
        }
        let reload = reload_databases(organisation, project);
        let version = database.version;
        let change = Change::new(
            words::DISCONNECT_TITLE,
            words::DISCONNECT_INTRO,
            Vec::new(),
            words::DISCONNECT,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::bind_database(
                    (organisation, project, id),
                    version,
                    None,
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        let dialog = change_dialog::open_versioned(change, Form::default(), window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Chosen {
            databases,
            services,
            ..
        } = self.chosen.as_ref()?;
        let names = loaded_services(services.read(cx).state());
        // Connecting needs a service to choose.
        let can_connect = names.as_ref().is_some_and(|names| !names.is_empty());
        let this = cx.entity().downgrade();
        let actions = kit::row(
            "database-actions",
            vec![
                kit::action(
                    "new-database",
                    words::NEW,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "refresh-databases",
                    words::REFRESH,
                    Some(words::REFRESH_NAME.into()),
                    true,
                    cx.listener(|this, _, _, cx| this.refresh(cx)),
                )
                .into_any_element(),
            ],
        );
        let reload_services = services.clone();
        let services_state = kit::live(
            "services-data",
            services.read(cx).state(),
            kit::LiveText {
                loading: words::SERVICES_LOADING,
                empty: vec![words::NO_SERVICE.into()],
            },
            move |_, _, cx| reload_services.update(cx, |live, cx| live.reload(cx)),
            |_| div().into_any_element(),
            cx,
        );
        let reload = databases.clone();
        let list = kit::live(
            "databases-data",
            databases.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into(), words::EMPTY_THEN.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |databases| {
                let rows = databases
                    .iter()
                    .map(|database| row(database, names.as_deref(), can_connect, &this))
                    .collect();
                kit::rows("databases", words::LIST, rows, cx).into_any_element()
            },
            cx,
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::note(
                    "database-intent",
                    vec![words::INTENT.into(), words::INTENT_THEN.into()],
                    cx,
                ))
                .child(actions)
                .child(services_state)
                .child(list)
                .into_any_element(),
        )
    }
}

/// The services, once they have been read: none is a read that found none.
fn loaded_services(state: &LiveState<Vec<ServiceName>>) -> Option<Vec<ServiceName>> {
    match state {
        LiveState::Loaded(services) => Some(services.clone()),
        LiveState::Empty => Some(Vec::new()),
        _ => None,
    }
}

/// The row of one database, with Connect or Change service, and Disconnect
/// while it is connected.
fn row(
    database: &DatabaseResource,
    services: Option<&[ServiceName]>,
    can_connect: bool,
    this: &WeakEntity<DatabasesScreen>,
) -> ListRow {
    let id = database.id;
    let connected = database.service_id.is_some();
    let connect = if connected {
        words::CHANGE_SERVICE
    } else {
        words::CONNECT
    };
    let on_connect = this.clone();
    let mut actions = vec![kit::action(
        ElementId::Name(format!("connect-{id}").into()),
        connect,
        Some(words::action_name(connect, database)),
        can_connect,
        move |_, window, cx| {
            let _ = on_connect.update(cx, |this, cx| this.connect(id, window, cx));
        },
    )
    .into_any_element()];
    if connected {
        let on_disconnect = this.clone();
        actions.push(
            kit::action(
                ElementId::Name(format!("disconnect-{id}").into()),
                words::DISCONNECT,
                Some(words::action_name(words::DISCONNECT, database)),
                true,
                move |_, window, cx| {
                    let _ = on_disconnect.update(cx, |this, cx| this.disconnect(id, window, cx));
                },
            )
            .into_any_element(),
        );
    }
    ListRow {
        main: database.spec.name.clone(),
        beside: words::row_detail(database, services),
        name: words::row_name(database, services),
        current: false,
        actions,
    }
}

impl Render for DatabasesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let list = self.list(cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w_128()
            .child(self.choice.clone())
            .children(list)
            .into_any_element()
    }
}
