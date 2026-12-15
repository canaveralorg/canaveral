//! The projects of one organisation. Projects belong to an organisation, so
//! the screen first offers the organisations the account can see, then lists
//! the projects of the one chosen. An owner of the organisation creates one.

use canaveral_sdk::types::{Id, OrganisationListItem, OrganisationRole, Project};
use gpui_kit::{
    div, prelude::FluentBuilder as _, App, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, ListRow},
    model::{route::Route, text, text::projects as words},
};

use super::{
    change_dialog::{self, Change, ChangeDialog, FieldSpec},
    Navigate,
};

/// The organisation chosen, and its projects.
struct Chosen {
    organisation: Id,
    projects: Entity<Live<Vec<Project>>>,
    _observing: Subscription,
}

pub struct ProjectsScreen {
    session: Entity<Session>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    /// The organisation chosen, and its projects.
    chosen: Option<Chosen>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl ProjectsScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisations = live::organisations(cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&organisations, |this, _, cx| {
                    this.choose_first(cx);
                    cx.notify();
                }),
            ],
            session,
            organisations,
            chosen: None,
            navigate,
            dialog: None,
        };
        this.choose_first(cx);
        this
    }

    pub fn organisations(&self) -> &Entity<Live<Vec<OrganisationListItem>>> {
        &self.organisations
    }

    /// The organisation chosen, if any.
    pub fn organisation(&self) -> Option<Id> {
        self.chosen.as_ref().map(|chosen| chosen.organisation)
    }

    /// The projects of the organisation chosen.
    pub fn projects(&self) -> Option<&Entity<Live<Vec<Project>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.projects)
    }

    /// The dialog that creates a project, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Chooses the first organisation once they are read, unless the one
    /// chosen is still there.
    fn choose_first(&mut self, cx: &mut Context<Self>) {
        let Some(items) = self.organisations.read(cx).state().loaded() else {
            return;
        };
        let kept = self.organisation();
        if kept.is_some_and(|kept| items.iter().any(|item| item.id == kept)) {
            return;
        }
        if let Some(first) = items.first().map(|item| item.id) {
            self.choose(first, cx);
        }
    }

    /// Lists the projects of `organisation`.
    pub fn choose(&mut self, organisation: Id, cx: &mut Context<Self>) {
        if self.organisation() == Some(organisation) {
            return;
        }
        let projects = live::projects(organisation, cx);
        let observing = cx.observe(&projects, |_, _, cx| cx.notify());
        self.chosen = Some(Chosen {
            organisation,
            projects,
            _observing: observing,
        });
        cx.notify();
    }

    /// Whether the signed-in account owns `organisation`: only an owner
    /// creates a project in it.
    fn owns(&self, organisation: Id, cx: &App) -> bool {
        self.session.read(cx).state().me().is_some_and(|me| {
            me.memberships.iter().any(|membership| {
                membership.organisation_id == organisation
                    && membership.role == OrganisationRole::Owner
            })
        })
    }

    /// Opens the dialog that creates a project in the organisation chosen.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(organisation) = self.organisation() else {
            return;
        };
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            vec![FieldSpec {
                id: "project-name",
                label: text::NAME,
                secret: false,
                value: String::new(),
            }],
            words::CREATE,
            Box::new(move |values, cx| {
                api::create_project(
                    organisation,
                    &values.text[0],
                    move |cx| live::reload_projects(organisation, cx),
                    cx,
                )
            }),
        );
        self.dialog = Some(change_dialog::open(change, window, cx).downgrade());
    }

    fn choice(
        &self,
        items: &[OrganisationListItem],
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let ids: Vec<_> = items.iter().map(|item| item.id).collect();
        let selected = self
            .organisation()
            .and_then(|chosen| ids.iter().position(|id| *id == chosen));
        let this = cx.entity().downgrade();
        kit::choice(
            "organisation-choice",
            words::ORGANISATION,
            items
                .iter()
                .map(|item| (format!("organisation-{}", item.id), item.name.clone()))
                .collect(),
            selected,
            move |index, _, cx| {
                if let Some(id) = ids.get(index).copied() {
                    let _ = this.update(cx, |this, cx| this.choose(id, cx));
                }
            },
            cx,
        )
        .into_any_element()
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let Chosen {
            organisation,
            projects,
            ..
        } = self.chosen.as_ref()?;
        let organisation = *organisation;
        let reload = projects.clone();
        let navigate = self.navigate.clone();
        Some(
            kit::live(
                "projects-data",
                projects.read(cx).state(),
                kit::LiveText {
                    loading: words::LOADING,
                    empty: vec![words::EMPTY.into()],
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |projects| {
                    let rows = projects
                        .iter()
                        .map(|project| {
                            let navigate = navigate.clone();
                            let route = Route::Project(organisation, project.id);
                            ListRow {
                                main: project.name.clone(),
                                beside: words::row_detail(project),
                                name: words::row_name(project),
                                current: false,
                                actions: vec![kit::action(
                                    ElementId::Name(format!("open-{}", project.id).into()),
                                    words::OPEN,
                                    Some(words::open(project)),
                                    true,
                                    move |_, window, cx| navigate(route, window, cx),
                                )
                                .into_any_element()],
                            }
                        })
                        .collect();
                    kit::rows("projects", words::LIST, rows, cx).into_any_element()
                },
                cx,
            )
            .into_any_element(),
        )
    }
}

impl Render for ProjectsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let organisations = self.organisations.clone();
        let items = self.organisations.read(cx).state().loaded().cloned();
        let Some(items) = items else {
            return kit::live(
                "organisations-data",
                self.organisations.read(cx).state(),
                kit::LiveText {
                    loading: text::LOADING_ORGANISATIONS,
                    empty: vec![words::NO_ORGANISATION.into()],
                },
                move |_, _, cx| organisations.update(cx, |live, cx| live.reload(cx)),
                |_| div().into_any_element(),
                cx,
            )
            .into_any_element();
        };
        let owner = self
            .organisation()
            .is_some_and(|organisation| self.owns(organisation, cx));
        let choice = self.choice(&items, cx);
        let list = self.list(cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w_128()
            .child(choice)
            .when(owner, |this| {
                this.child(kit::action(
                    "new-project",
                    words::NEW,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create(window, cx)),
                ))
            })
            .children(list)
            .into_any_element()
    }
}
