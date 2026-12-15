//! The queue of ephemeral requests. An operator sees how many requests wait
//! in the installation; everyone chooses an organisation and a project and
//! sees its requests, and the policies that bound them, read only: the
//! project's for its owner, the organisation's for an owner of it and the
//! organisation's ceiling for an operator.

use canaveral_sdk::types::{
    EphemeralPolicy, EphemeralQueue, EphemeralRequest, Id, OrganisationRole,
};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
};

use crate::{
    api::{live, Live, Session},
    kit::{self, ListRow},
    model::{route::Route, text::queue as words},
};

use super::{scope::ProjectChoice, Navigate};

/// What is read for the project chosen.
struct Chosen {
    key: (Id, Id),
    requests: Entity<Live<Vec<EphemeralRequest>>>,
    project_policy: Entity<Live<EphemeralPolicy>>,
    /// For an owner of the organisation.
    organisation_policy: Option<Entity<Live<EphemeralPolicy>>>,
    /// For an operator.
    ceiling: Option<Entity<Live<EphemeralPolicy>>>,
    _observing: Vec<Subscription>,
}

pub struct QueueScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    /// How many requests wait in the installation, for an operator.
    queue: Option<(Entity<Live<EphemeralQueue>>, Subscription)>,
    chosen: Option<Chosen>,
    navigate: Navigate,
    _observing: [Subscription; 2],
}

impl QueueScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = cx.new(ProjectChoice::new);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
                cx.observe(&choice, |this, _, cx| this.follow(cx)),
            ],
            session,
            choice,
            queue: None,
            chosen: None,
            navigate,
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// How many requests wait in the installation, once an operator is
    /// signed in.
    pub fn queue(&self) -> Option<&Entity<Live<EphemeralQueue>>> {
        self.queue.as_ref().map(|(queue, _)| queue)
    }

    /// The requests of the project chosen.
    pub fn requests(&self) -> Option<&Entity<Live<Vec<EphemeralRequest>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.requests)
    }

    fn operator(&self, cx: &App) -> bool {
        self.session
            .read(cx)
            .state()
            .me()
            .is_some_and(|me| me.account.operator)
    }

    fn owns(&self, organisation: Id, cx: &App) -> bool {
        self.session.read(cx).state().me().is_some_and(|me| {
            me.memberships.iter().any(|membership| {
                membership.organisation_id == organisation
                    && membership.role == OrganisationRole::Owner
            })
        })
    }

    /// Reads what the signed-in account may see: the installation's queue
    /// once an operator is signed in, and what belongs to the project chosen
    /// once it changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.operator(cx) && self.queue.is_none() {
            let queue = live::ephemeral_queue(cx);
            let observing = cx.observe(&queue, |_, _, cx| cx.notify());
            self.queue = Some((queue, observing));
        }
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let requests = live::ephemeral_requests(organisation, project, cx);
            let project_policy = live::project_ephemeral_policy(organisation, project, cx);
            let organisation_policy = self
                .owns(organisation, cx)
                .then(|| live::organisation_ephemeral_policy(organisation, cx));
            let ceiling = self
                .operator(cx)
                .then(|| live::organisation_ephemeral_ceiling(organisation, cx));
            let mut observing = vec![
                cx.observe(&requests, |_, _, cx| cx.notify()),
                cx.observe(&project_policy, |_, _, cx| cx.notify()),
            ];
            for policy in organisation_policy.iter().chain(&ceiling) {
                observing.push(cx.observe(policy, |_, _, cx| cx.notify()));
            }
            Chosen {
                key,
                requests,
                project_policy,
                organisation_policy,
                ceiling,
                _observing: observing,
            }
        });
        cx.notify();
    }

    fn installation(&self, cx: &mut Context<Self>) -> AnyElement {
        let content = match &self.queue {
            Some((queue, _)) if self.operator(cx) => {
                let reload = queue.clone();
                kit::live(
                    "queue-data",
                    queue.read(cx).state(),
                    kit::LiveText {
                        loading: words::QUEUE_LOADING,
                        empty: Vec::new(),
                    },
                    move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                    |queue| {
                        kit::paragraphs("waiting", vec![words::waiting(queue.waiting)], cx)
                            .into_any_element()
                    },
                    cx,
                )
                .into_any_element()
            }
            _ => kit::paragraphs("operator-only", vec![words::OPERATOR_ONLY.into()], cx)
                .into_any_element(),
        };
        kit::section(
            "installation-queue",
            words::INSTALLATION_SECTION,
            content,
            cx,
        )
        .into_any_element()
    }

    fn list(&self, chosen: &Chosen, cx: &mut Context<Self>) -> AnyElement {
        let (organisation, project) = chosen.key;
        let reload = chosen.requests.clone();
        let navigate = self.navigate.clone();
        kit::live(
            "requests-data",
            chosen.requests.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |requests| {
                let rows = requests
                    .iter()
                    .map(|request| {
                        let navigate = navigate.clone();
                        let to = Route::Ephemeral(organisation, project, request.id);
                        ListRow {
                            main: words::row_main(request),
                            beside: words::row_detail(request),
                            name: words::row_name(request),
                            current: false,
                            actions: vec![kit::action(
                                ElementId::Name(format!("open-{}", request.id).into()),
                                words::OPEN,
                                Some(words::open(request)),
                                true,
                                move |_, window, cx| navigate(to, window, cx),
                            )
                            .into_any_element()],
                        }
                    })
                    .collect();
                kit::rows("requests", words::LIST, rows, cx).into_any_element()
            },
            cx,
        )
        .into_any_element()
    }

    fn policies(&self, chosen: &Chosen, cx: &mut Context<Self>) -> AnyElement {
        let mut parts =
            vec![
                kit::paragraphs("policy-read-only", vec![words::POLICY_READ_ONLY.into()], cx)
                    .into_any_element(),
            ];
        let policies = [
            (
                "project-policy",
                words::PROJECT_POLICY,
                Some(&chosen.project_policy),
            ),
            (
                "organisation-policy",
                words::ORGANISATION_POLICY,
                chosen.organisation_policy.as_ref(),
            ),
            ("ceiling", words::CEILING, chosen.ceiling.as_ref()),
        ];
        for (id, title, policy) in policies {
            let Some(policy) = policy else {
                continue;
            };
            let reload = policy.clone();
            let content = kit::live(
                "policy-data",
                policy.read(cx).state(),
                kit::LiveText {
                    loading: words::POLICY_LOADING,
                    empty: Vec::new(),
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |policy| kit::fields("policy-fields", words::policy(policy), cx).into_any_element(),
                cx,
            );
            parts.push(kit::section(id, title, content, cx).into_any_element());
        }
        kit::section(
            "policies",
            words::POLICY_SECTION,
            div().flex().flex_col().gap_4().children(parts),
            cx,
        )
        .into_any_element()
    }
}

impl Render for QueueScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let installation = self.installation(cx);
        let chosen = self.chosen.take();
        let project = chosen.as_ref().map(|chosen| {
            let list = self.list(chosen, cx);
            let policies = self.policies(chosen, cx);
            (list, policies)
        });
        self.chosen = chosen;
        let mut content = div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w_128()
            .child(installation)
            .child(self.choice.clone());
        if let Some((list, policies)) = project {
            content = content.child(list).child(policies);
        }
        content.into_any_element()
    }
}
