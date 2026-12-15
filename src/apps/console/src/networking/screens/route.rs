//! One route, reached from the Routes screen: its spec under plain labels,
//! its edit, management and deletion, and what it publishes. An HTTPS route
//! has a hostname claim, with the TXT record that proves it, verification and
//! withdrawal; a TCP route has a publication, which is reserved and
//! withdrawn.

use std::rc::Rc;

use canaveral_sdk::types::{HostnameState, HostnameStatus, Id, IngressStatus, RouteResource};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, Session, WithSpec},
    kit,
    model::{
        route::Route,
        specs,
        text::{permanent as shared, routes as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, Done, Form},
    permanent::{self, field, Reload},
    routes::{route_choices, route_fields, route_form},
    Navigate,
};

/// What the route publishes, read once its listener is known.
enum Ingress {
    Hostname(Entity<Live<Option<HostnameStatus>>>),
    Publication(Entity<Live<IngressStatus>>),
}

pub struct RouteScreen {
    organisation: Id,
    project: Id,
    id: Id,
    session: Entity<Session>,
    route: Entity<Live<WithSpec<RouteResource>>>,
    ingress: Option<Ingress>,
    _ingress_observing: Option<Subscription>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl RouteScreen {
    pub fn new(
        organisation: Id,
        project: Id,
        id: Id,
        navigate: Navigate,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let route = live::route(organisation, project, id, cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&route, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
            ],
            organisation,
            project,
            id,
            session,
            route,
            ingress: None,
            _ingress_observing: None,
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn route(&self) -> &Entity<Live<WithSpec<RouteResource>>> {
        &self.route
    }

    /// The hostname claim of an HTTPS route, once the route is read.
    pub fn hostname(&self) -> Option<&Entity<Live<Option<HostnameStatus>>>> {
        match &self.ingress {
            Some(Ingress::Hostname(live)) => Some(live),
            _ => None,
        }
    }

    /// The publication of a TCP route, once the route is read.
    pub fn publication(&self) -> Option<&Entity<Live<IngressStatus>>> {
        match &self.ingress {
            Some(Ingress::Publication(live)) => Some(live),
            _ => None,
        }
    }

    /// The dialog that changes the route, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads what the route publishes once its listener is known, and again
    /// when an edit changes it.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(https) = self
            .route
            .read(cx)
            .state()
            .loaded()
            .map(|read| words::is_https(&read.resource))
        else {
            return;
        };
        let place = (self.organisation, self.project, self.id);
        match (&self.ingress, https) {
            (Some(Ingress::Hostname(_)), true) | (Some(Ingress::Publication(_)), false) => {}
            (_, true) => {
                let hostname = live::hostname(place.0, place.1, place.2, cx);
                let observing = cx.observe(&hostname, |_, _, cx| cx.notify());
                self.ingress = Some(Ingress::Hostname(hostname));
                self._ingress_observing = Some(observing);
            }
            (_, false) => {
                let publication = live::publication(place.0, place.1, place.2, cx);
                let observing = cx.observe(&publication, |_, _, cx| cx.notify());
                self.ingress = Some(Ingress::Publication(publication));
                self._ingress_observing = Some(observing);
            }
        }
    }

    fn open(
        &mut self,
        change: Change,
        form: Form,
        done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = change_dialog::open_form(change, form, done, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    fn place(&self) -> api::Place {
        (self.organisation, self.project, self.id)
    }

    /// Reads the route again, the list it is in and what it publishes.
    fn reload(&self) -> Reload {
        let (organisation, project, route) = (self.organisation, self.project, self.route.clone());
        let hostname = self.hostname().cloned();
        let publication = self.publication().cloned();
        Rc::new(move |cx| {
            route.update(cx, |live, cx| live.reload(cx));
            live::reload_routes(organisation, project, cx);
            if let Some(hostname) = &hostname {
                hostname.update(cx, |live, cx| live.reload(cx));
            }
            if let Some(publication) = &publication {
                publication.update(cx, |live, cx| live.reload(cx));
            }
        })
    }

    fn loaded(&self, cx: &Context<Self>) -> Option<WithSpec<RouteResource>> {
        self.route.read(cx).state().loaded().cloned()
    }

    /// Opens the form that edits the route, filled in as it was read.
    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let fill = specs::route_fill(&read.resource.spec);
        let form = route_choices(&fill);
        let (place, version, reload) = (self.place(), read.resource.version, self.reload());
        let spec = read.spec;
        let change = Change::new(
            words::EDIT_TITLE,
            words::EDIT_INTRO,
            route_fields(fill),
            shared::SAVE,
            Box::new(move |values, cx| {
                let entry = specs::route(&route_form(values))?;
                let reload = reload.clone();
                api::edit_route(place, version, &spec, &entry, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that edits the spec as JSON.
    pub fn edit_as_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let change = permanent::edit_as_json(
            Kind::Route,
            words::EDIT_JSON_TITLE,
            self.place(),
            read.resource.version,
            api::spec_text(&read.spec),
            self.reload(),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that changes who manages the route.
    pub fn manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, form) = permanent::manage(
            Kind::Route,
            self.place(),
            read.resource.version,
            self.reload(),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that deletes the route, then goes back to the list.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, done) = permanent::delete(
            Kind::Route,
            (words::DELETE_TITLE, words::DELETE_INTRO),
            self.place(),
            read.resource.version,
            self.reload(),
            (self.navigate.clone(), Route::Routes),
        );
        self.open(change, Form::default(), Some(done), window, cx);
    }

    /// Opens the dialog that claims the route's hostname, on the route's
    /// generation.
    pub fn claim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (place, generation, reload) = (self.place(), read.resource.generation, self.reload());
        let change = Change::new(
            words::CLAIM_TITLE,
            words::CLAIM_INTRO,
            vec![field("claim-nodes", words::NODES, String::new())],
            words::CLAIM,
            Box::new(move |values, cx| {
                let nodes = specs::nodes(&values.text[0])?;
                let reload = reload.clone();
                api::claim_hostname(place, generation, nodes, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// The claim that was read, if any.
    fn claim_read(&self, cx: &Context<Self>) -> Option<HostnameStatus> {
        self.hostname()?
            .read(cx)
            .state()
            .loaded()
            .cloned()
            .flatten()
    }

    /// Opens the dialog that verifies the hostname, on the claim's generation.
    pub fn verify(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = self.claim_read(cx) else {
            return;
        };
        let (place, reload) = (self.place(), self.reload());
        let change = Change::new(
            words::VERIFY_TITLE,
            words::VERIFY_INTRO,
            Vec::new(),
            words::VERIFY,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::verify_hostname(place, status.generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that withdraws the hostname claim.
    pub fn withdraw_hostname(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = self.claim_read(cx) else {
            return;
        };
        let (place, reload) = (self.place(), self.reload());
        let change = Change::new(
            words::WITHDRAW_HOSTNAME_TITLE,
            words::WITHDRAW_HOSTNAME_INTRO,
            Vec::new(),
            words::WITHDRAW,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::withdraw_hostname(place, status.generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that publishes the TCP port, on the route's
    /// generation.
    pub fn publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (place, generation, reload) = (self.place(), read.resource.generation, self.reload());
        let change = Change::new(
            words::PUBLISH_TITLE,
            words::PUBLISH_INTRO,
            vec![field("publish-binds", words::BINDS, String::new())],
            words::PUBLISH,
            Box::new(move |values, cx| {
                let binds = specs::binds(&values.text[0])?;
                let reload = reload.clone();
                api::publish(place, generation, binds, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that withdraws the publication, on the claim's
    /// generation.
    pub fn withdraw_publication(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self
            .publication()
            .and_then(|live| live.read(cx).state().loaded())
            .and_then(|status| status.claim_generation)
        else {
            return;
        };
        let (place, reload) = (self.place(), self.reload());
        let change = Change::new(
            words::WITHDRAW_PUBLICATION_TITLE,
            words::WITHDRAW_PUBLICATION_INTRO,
            Vec::new(),
            words::WITHDRAW,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::withdraw_publication(place, generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    fn actions(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
        kit::row(
            "route-changes",
            vec![
                kit::action(
                    "edit",
                    shared::EDIT,
                    Some(shared::edit_name(name)),
                    true,
                    cx.listener(|this, _, window, cx| this.edit(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "edit-json",
                    shared::EDIT_JSON,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.edit_as_json(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "manage",
                    shared::MANAGE,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.manage(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "delete",
                    shared::DELETE,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.delete(window, cx)),
                )
                .into_any_element(),
            ],
        )
        .into_any_element()
    }

    fn hostname_section(
        &self,
        hostname: &Entity<Live<Option<HostnameStatus>>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = hostname.read(cx).state().loaded().cloned().flatten();
        let answered = hostname.read(cx).state().has_answered();
        let mut buttons = Vec::new();
        match &status {
            None if answered => buttons.push(
                kit::action(
                    "claim",
                    words::CLAIM,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.claim(window, cx)),
                )
                .into_any_element(),
            ),
            Some(status) => {
                let open = !matches!(
                    status.state,
                    HostnameState::Withdrawing | HostnameState::Released
                );
                if open {
                    buttons.push(
                        kit::action(
                            "verify",
                            words::VERIFY,
                            None,
                            true,
                            cx.listener(|this, _, window, cx| this.verify(window, cx)),
                        )
                        .into_any_element(),
                    );
                    buttons.push(
                        kit::action(
                            "withdraw-hostname",
                            words::WITHDRAW_HOSTNAME,
                            None,
                            true,
                            cx.listener(|this, _, window, cx| this.withdraw_hostname(window, cx)),
                        )
                        .into_any_element(),
                    );
                }
            }
            None => {}
        }
        let reload = hostname.clone();
        let content = kit::live(
            "hostname-data",
            hostname.read(cx).state(),
            kit::LiveText {
                loading: words::HOSTNAME_LOADING,
                empty: vec![words::NO_HOSTNAME.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |status| {
                let Some(status) = status else {
                    return div().into_any_element();
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when(status.state == HostnameState::Pending, |this| {
                        this.child(kit::note("proof", words::proof(status), cx))
                    })
                    .child(kit::fields("hostname-fields", words::hostname(status), cx))
                    .into_any_element()
            },
            cx,
        );
        kit::section(
            "hostname",
            words::HOSTNAME_SECTION,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .when(!buttons.is_empty(), |this| {
                    this.child(kit::row("hostname-actions", buttons))
                })
                .child(content),
            cx,
        )
        .into_any_element()
    }

    fn publication_section(
        &self,
        publication: &Entity<Live<IngressStatus>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = publication.read(cx).state().loaded().cloned();
        let mut buttons = Vec::new();
        if let Some(status) = &status {
            buttons.push(match status.claim_generation {
                None => kit::action(
                    "publish",
                    words::PUBLISH,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.publish(window, cx)),
                )
                .into_any_element(),
                Some(_) => kit::action(
                    "withdraw-publication",
                    words::WITHDRAW_PUBLICATION,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.withdraw_publication(window, cx)),
                )
                .into_any_element(),
            });
        }
        let reload = publication.clone();
        let content = kit::live(
            "publication-data",
            publication.read(cx).state(),
            kit::LiveText {
                loading: words::PUBLICATION_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |status| {
                kit::fields("publication-fields", words::publication(status), cx).into_any_element()
            },
            cx,
        );
        kit::section(
            "publication",
            words::PUBLICATION_SECTION,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .when(!buttons.is_empty(), |this| {
                    this.child(kit::row("publication-actions", buttons))
                })
                .child(content),
            cx,
        )
        .into_any_element()
    }
}

impl Render for RouteScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let name = self
            .route
            .read(cx)
            .state()
            .loaded()
            .map(|read| read.resource.spec.name.clone());
        let actions = name.map(|name| self.actions(&name, cx));
        let ingress = match &self.ingress {
            Some(Ingress::Hostname(hostname)) => Some(self.hostname_section(&hostname.clone(), cx)),
            Some(Ingress::Publication(publication)) => {
                Some(self.publication_section(&publication.clone(), cx))
            }
            None => None,
        };
        let route = self.route.clone();
        let details = kit::live(
            "route-data",
            self.route.read(cx).state(),
            kit::LiveText {
                loading: words::ROUTE_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| route.update(cx, |live, cx| live.reload(cx)),
            |read| {
                kit::fields("route-fields", words::details(&read.resource), cx).into_any_element()
            },
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(kit::section(
                "details",
                words::DETAILS_SECTION,
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(actions)
                    .child(details),
                cx,
            ))
            .children(ingress)
            .into_any_element()
    }
}
