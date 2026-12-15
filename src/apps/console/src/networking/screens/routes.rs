//! The routes of a project. The screen first offers the organisations and
//! their projects, then lists the routes of the project chosen: where each
//! listens, where it sends, its state and its publication. It creates one
//! from a form or from JSON.

use canaveral_sdk::types::{Id, RouteResource};
use gpui_kit::{
    div, AnyElement, AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, Session},
    kit::{self, ListRow},
    model::{
        route::Route,
        specs::{self, RouteFill, RouteForm},
        text,
        text::{permanent as shared, routes as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, FieldSpec, Form, Values},
    permanent::{self, field},
    scope::ProjectChoice,
    Navigate,
};

/// The project chosen, and its routes.
struct Chosen {
    key: (Id, Id),
    routes: Entity<Live<Vec<RouteResource>>>,
    _observing: Subscription,
}

pub struct RoutesScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    chosen: Option<Chosen>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl RoutesScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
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
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// The routes of the project chosen.
    pub fn routes(&self) -> Option<&Entity<Live<Vec<RouteResource>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.routes)
    }

    /// The dialog that creates a route, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads the routes of the project chosen, once it changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let routes = live::routes(organisation, project, cx);
            Chosen {
                key,
                _observing: cx.observe(&routes, |_, _, cx| cx.notify()),
                routes,
            }
        });
        cx.notify();
    }

    /// Opens the dialog that creates a route from its form.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let reload = permanent::reload_list(Kind::Route, organisation, project);
        let fill = RouteFill {
            name: String::new(),
            listener: Some(0),
            address: String::new(),
            backend: Some(0),
            target: String::new(),
            port: String::new(),
            audience: Some(0),
        };
        let form = route_choices(&fill);
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            route_fields(fill),
            shared::CREATE,
            Box::new(move |values, cx| {
                let entry = specs::route(&route_form(values))?;
                let reload = reload.clone();
                api::create_route(organisation, project, &entry, move |cx| reload(cx), cx)
            }),
        );
        let dialog = change_dialog::open_form(change, form, None, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that creates a route from JSON.
    pub fn create_from_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let change = permanent::create_from_json(Kind::Route, words::NEW_JSON_TITLE, key);
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Chosen { key, routes, .. } = self.chosen.as_ref()?;
        let (organisation, project) = *key;
        let reload = routes.clone();
        let navigate = self.navigate.clone();
        let actions = kit::row(
            "route-actions",
            vec![
                kit::action(
                    "new-route",
                    words::NEW,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "new-route-json",
                    shared::NEW_JSON,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create_from_json(window, cx)),
                )
                .into_any_element(),
            ],
        );
        let list = kit::live(
            "routes-data",
            routes.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |routes| {
                let rows = routes
                    .iter()
                    .map(|route| {
                        let navigate = navigate.clone();
                        let to = Route::RouteDetail(organisation, project, route.id);
                        ListRow {
                            main: route.spec.name.clone(),
                            beside: words::row_detail(route),
                            name: words::row_name(route),
                            current: false,
                            actions: vec![kit::action(
                                ElementId::Name(format!("open-{}", route.id).into()),
                                shared::OPEN,
                                Some(words::open(route)),
                                true,
                                move |_, window, cx| navigate(to, window, cx),
                            )
                            .into_any_element()],
                        }
                    })
                    .collect();
                kit::rows("routes", words::LIST, rows, cx).into_any_element()
            },
            cx,
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(actions)
                .child(list)
                .into_any_element(),
        )
    }
}

/// The text fields of the form of a route, in order.
pub(super) fn route_fields(fill: RouteFill) -> Vec<FieldSpec> {
    vec![
        field("route-name", text::NAME, fill.name),
        field("route-address", words::ADDRESS, fill.address),
        field("route-target", words::TARGET, fill.target),
        field("route-port", words::PORT, fill.port),
    ]
}

/// The choices of the form of a route: where it listens, where it sends and
/// who may reach it.
pub(super) fn route_choices(fill: &RouteFill) -> Form {
    Form {
        choices: vec![
            ChoiceSpec {
                id: "route-listener",
                name: words::LISTENER,
                options: vec![
                    ("listener-https".into(), words::HTTPS.into()),
                    ("listener-tcp".into(), words::TCP.into()),
                ],
                selected: fill.listener,
            },
            ChoiceSpec {
                id: "route-backend",
                name: words::BACKEND,
                options: vec![
                    ("backend-service".into(), words::SERVICE.into()),
                    ("backend-environment".into(), words::ENVIRONMENT.into()),
                ],
                selected: fill.backend,
            },
            ChoiceSpec {
                id: "route-audience",
                name: words::AUDIENCE,
                options: words::audience_options(),
                selected: fill.audience,
            },
        ],
        ..Form::default()
    }
}

/// What the form of a route holds, to check.
pub(super) fn route_form(values: &Values) -> RouteForm<'_> {
    RouteForm {
        name: &values.text[0],
        address: &values.text[1],
        target: &values.text[2],
        port: &values.text[3],
        listener: values.choices[0],
        backend: values.choices[1],
        audience: values.choices[2],
    }
}

impl Render for RoutesScreen {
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
