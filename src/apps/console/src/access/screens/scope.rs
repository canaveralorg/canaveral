//! The choice of an organisation and one of its projects, which the screens
//! of a project's workloads start with. The first of each is chosen once they
//! are read, and kept while it is still there. A screen observes the choice
//! and reads what belongs to the project chosen.

use canaveral_sdk::types::{Id, OrganisationListItem, Project};
use gpui_kit::{
    div, AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window,
};

use crate::{
    api::{live, Live},
    kit,
    model::{live::LiveState, text, text::permanent as words},
};

/// The projects of the organisation chosen.
struct Projects {
    organisation: Id,
    live: Entity<Live<Vec<Project>>>,
    _observing: Subscription,
}

pub struct ProjectChoice {
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    projects: Option<Projects>,
    project: Option<Id>,
    _observing: Subscription,
}

impl ProjectChoice {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let organisations = live::organisations(cx);
        let mut this = Self {
            _observing: cx.observe(&organisations, |this, _, cx| {
                this.choose_first_organisation(cx);
                cx.notify();
            }),
            organisations,
            projects: None,
            project: None,
        };
        this.choose_first_organisation(cx);
        this
    }

    /// The organisation chosen, if any.
    pub fn organisation(&self) -> Option<Id> {
        self.projects.as_ref().map(|projects| projects.organisation)
    }

    /// The organisation and the project chosen, once both are.
    pub fn chosen(&self) -> Option<(Id, Id)> {
        Some((self.organisation()?, self.project?))
    }

    fn choose_first_organisation(&mut self, cx: &mut Context<Self>) {
        let Some(items) = self.organisations.read(cx).state().loaded() else {
            return;
        };
        let kept = self.organisation();
        if kept.is_some_and(|kept| items.iter().any(|item| item.id == kept)) {
            return;
        }
        if let Some(first) = items.first().map(|item| item.id) {
            self.choose_organisation(first, cx);
        }
    }

    /// Lists the projects of `organisation`, and chooses the first.
    pub fn choose_organisation(&mut self, organisation: Id, cx: &mut Context<Self>) {
        if self.organisation() == Some(organisation) {
            return;
        }
        let projects = live::projects(organisation, cx);
        let observing = cx.observe(&projects, |this, _, cx| {
            this.choose_first_project(cx);
            cx.notify();
        });
        self.projects = Some(Projects {
            organisation,
            live: projects,
            _observing: observing,
        });
        self.project = None;
        self.choose_first_project(cx);
        cx.notify();
    }

    fn choose_first_project(&mut self, cx: &mut Context<Self>) {
        let Some(projects) = &self.projects else {
            return;
        };
        let items = match projects.live.read(cx).state() {
            LiveState::Loaded(items) => items.clone(),
            LiveState::Empty => Vec::new(),
            _ => return,
        };
        if self
            .project
            .is_some_and(|kept| items.iter().any(|item| item.id == kept))
        {
            return;
        }
        self.project = items.first().map(|item| item.id);
        cx.notify();
    }

    /// Chooses a project of the organisation chosen.
    pub fn choose_project(&mut self, project: Id, cx: &mut Context<Self>) {
        if self.project != Some(project) {
            self.project = Some(project);
            cx.notify();
        }
    }

    fn organisation_choice(
        &self,
        items: &[OrganisationListItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                    let _ = this.update(cx, |this, cx| this.choose_organisation(id, cx));
                }
            },
            cx,
        )
        .into_any_element()
    }

    fn project_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let projects = self.projects.as_ref()?;
        let reload = projects.live.clone();
        let this = cx.entity().downgrade();
        let chosen = self.project;
        Some(
            kit::live(
                "projects-data",
                projects.live.read(cx).state(),
                kit::LiveText {
                    loading: words::LOADING_PROJECTS,
                    empty: vec![words::NO_PROJECT.into()],
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |items| {
                    let ids: Vec<_> = items.iter().map(|item| item.id).collect();
                    let selected =
                        chosen.and_then(|chosen| ids.iter().position(|id| *id == chosen));
                    kit::choice(
                        "project-choice",
                        words::PROJECT,
                        items
                            .iter()
                            .map(|item| (format!("project-{}", item.id), item.name.clone()))
                            .collect(),
                        selected,
                        move |index, _, cx| {
                            if let Some(id) = ids.get(index).copied() {
                                let _ = this.update(cx, |this, cx| this.choose_project(id, cx));
                            }
                        },
                        cx,
                    )
                    .into_any_element()
                },
                cx,
            )
            .into_any_element(),
        )
    }
}

impl Render for ProjectChoice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self.organisations.read(cx).state().loaded().cloned();
        let Some(items) = items else {
            let organisations = self.organisations.clone();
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
        let organisations = self.organisation_choice(&items, cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(organisations)
            .children(self.project_choice(cx))
            .into_any_element()
    }
}
