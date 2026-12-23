//! The nodes of the installation, the defaults for joining nodes, join
//! tokens and the control set. The API lets only an operator read any of
//! them, so the screen reads nothing for anyone else.

use std::{cell::RefCell, rc::Rc};

use canaveral_sdk::{
    types::{ControlSetReport, Id, JoinMaterial, JoinToken, JoinTokenState, Node, NodeDefaults},
    ErrorCode, Secret,
};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Membership, Session},
    kit::{self, ListRow},
    model::{
        errors,
        forms::{self, BudgetForm},
        route::Route,
        text::{self, cluster, nodes as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, FieldSpec},
    secret_dialog::{self, SecretDialog},
    Navigate,
};

/// The reads, made once an operator is signed in.
struct Reads {
    nodes: Entity<Live<Vec<Node>>>,
    defaults: Entity<Live<NodeDefaults>>,
    tokens: Entity<Live<Vec<JoinToken>>>,
    material: Entity<Live<JoinMaterial>>,
    control: Entity<Live<ControlSetReport>>,
    _observing: [Subscription; 5],
}

pub struct NodesScreen {
    session: Entity<Session>,
    navigate: Navigate,
    reads: Option<Reads>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    secret: Option<WeakEntity<SecretDialog>>,
    _session: Subscription,
}

/// A field of a change dialog.
fn field(id: &'static str, label: &'static str, value: String) -> FieldSpec {
    FieldSpec {
        id,
        label,
        secret: false,
        value,
    }
}

impl NodesScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| {
            this.start(cx);
            cx.notify();
        });
        let mut this = Self {
            session,
            navigate,
            reads: None,
            dialog: None,
            secret: None,
            _session: observing,
        };
        this.start(cx);
        this
    }

    /// Starts reading once an operator is signed in, as the Installation
    /// screen does. A sign-in of someone who is not an operator drops the
    /// reads before they read.
    fn start(&mut self, cx: &mut Context<Self>) {
        let operator = match self.session.read(cx).state().me() {
            Some(me) => me.account.operator,
            None => return,
        };
        if !operator {
            self.reads = None;
            return;
        }
        if self.reads.is_some() {
            return;
        }
        let nodes = live::nodes(cx);
        let defaults = live::node_defaults(cx);
        let tokens = live::join_tokens(cx);
        let material = live::join_material(cx);
        let control = live::control_set(cx);
        self.reads = Some(Reads {
            _observing: [
                cx.observe(&nodes, |_, _, cx| cx.notify()),
                cx.observe(&defaults, |_, _, cx| cx.notify()),
                cx.observe(&tokens, |_, _, cx| cx.notify()),
                cx.observe(&material, |_, _, cx| cx.notify()),
                cx.observe(&control, |_, _, cx| cx.notify()),
            ],
            nodes,
            defaults,
            tokens,
            material,
            control,
        });
    }

    pub fn nodes(&self) -> Option<&Entity<Live<Vec<Node>>>> {
        self.reads.as_ref().map(|reads| &reads.nodes)
    }

    pub fn defaults(&self) -> Option<&Entity<Live<NodeDefaults>>> {
        self.reads.as_ref().map(|reads| &reads.defaults)
    }

    pub fn tokens(&self) -> Option<&Entity<Live<Vec<JoinToken>>>> {
        self.reads.as_ref().map(|reads| &reads.tokens)
    }

    pub fn control(&self) -> Option<&Entity<Live<ControlSetReport>>> {
        self.reads.as_ref().map(|reads| &reads.control)
    }

    /// The change dialog, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// The dialog that shows a new join string, while it is open.
    pub fn secret(&self) -> Option<Entity<SecretDialog>> {
        self.secret.as_ref()?.upgrade()
    }

    fn open(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog =
            Some(change_dialog::open_versioned(change, Default::default(), window, cx).downgrade());
    }

    /// Opens the dialog that changes the defaults for joining nodes.
    pub fn change_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(defaults) = self.defaults().cloned() else {
            return;
        };
        let Some(current) = defaults.read(cx).state().loaded().cloned() else {
            return;
        };
        let entry = |pick: fn(&NodeDefaults) -> String| pick(&current);
        let change = Change {
            title: words::DEFAULTS_TITLE,
            intro: words::DEFAULTS_DIALOG_INTRO,
            fields: vec![
                field(
                    "default-roles",
                    words::ROLES,
                    entry(|defaults| forms::roles_entry(&defaults.roles)),
                ),
                field(
                    "default-permanent",
                    words::PERMANENT,
                    entry(|defaults| forms::amounts_entry(&defaults.budgets.permanent)),
                ),
                field(
                    "default-ephemeral",
                    words::EPHEMERAL,
                    entry(|defaults| forms::amounts_entry(&defaults.budgets.ephemeral)),
                ),
                field(
                    "default-headroom",
                    words::HEADROOM,
                    entry(|defaults| forms::amounts_entry(&defaults.budgets.headroom)),
                ),
            ],
            submit: words::SAVE,
            send: Box::new(move |values, cx| {
                let budgets = BudgetForm {
                    permanent: &values[1],
                    ephemeral: &values[2],
                    headroom: &values[3],
                };
                api::set_node_defaults(&defaults, &current, &values[0], &budgets, cx)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }

    /// Opens the dialog that makes a join token. Once it is made, the join
    /// string is shown once.
    pub fn new_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reads) = self.reads.as_ref() else {
            return;
        };
        let (material, tokens) = (reads.material.clone(), reads.tokens.clone());
        // The join string of the change sent last. The dialog owns it, so it
        // is gone, and wiped, when the dialog goes.
        let made: Rc<RefCell<Option<Secret>>> = Rc::default();
        let sent = made.clone();
        let change = Change {
            title: cluster::NEW_TOKEN_TITLE,
            intro: cluster::NEW_TOKEN_INTRO,
            fields: vec![
                field("token-name", cluster::TOKEN_NAME, String::new()),
                field("token-roles", cluster::TOKEN_ROLES, String::new()),
                field("token-lifetime", cluster::TOKEN_LIFETIME, String::new()),
            ],
            submit: cluster::CREATE_TOKEN,
            send: Box::new(move |values, cx| {
                let (id, join_string) = api::create_join_token(
                    &material, &tokens, &values[0], &values[1], &values[2], cx,
                )?;
                *sent.borrow_mut() = Some(join_string);
                Ok(id)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        let screen = cx.entity().downgrade();
        let shown: change_dialog::Done = Box::new(move |window, cx| {
            let Some(join_string) = made.borrow_mut().take() else {
                return;
            };
            let dialog = secret_dialog::open(cluster::JOIN_STRING_TITLE, join_string, window, cx);
            let _ = screen.update(cx, |this, _| this.secret = Some(dialog.downgrade()));
        });
        self.dialog = Some(change_dialog::open_then(change, Some(shown), window, cx).downgrade());
    }

    /// Opens the dialog that revokes a join token.
    pub fn revoke(&mut self, id: Id, version: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tokens) = self.tokens().cloned() else {
            return;
        };
        let change = Change {
            title: cluster::REVOKE_TITLE,
            intro: cluster::REVOKE_INTRO,
            fields: Vec::new(),
            submit: cluster::REVOKE,
            send: Box::new(move |_, cx| api::revoke_join_token(&tokens, id, version, cx)),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }

    /// Opens the dialog of a step of a control membership change.
    pub fn membership(&mut self, step: Membership, window: &mut Window, cx: &mut Context<Self>) {
        let Some(control) = self.control().cloned() else {
            return;
        };
        let Some(report) = control.read(cx).state().loaded().cloned() else {
            return;
        };
        let (title, intro, submit) = match step {
            Membership::Prepare(_) => (
                cluster::PREPARE_TITLE,
                cluster::PREPARE_INTRO,
                cluster::PREPARE_SUBMIT,
            ),
            Membership::Apply => (cluster::APPLY_TITLE, cluster::APPLY_INTRO, cluster::APPLY),
            Membership::Archive => (
                cluster::ARCHIVE_TITLE,
                cluster::ARCHIVE_INTRO,
                cluster::ARCHIVE_SUBMIT,
            ),
            Membership::Withdraw => (
                cluster::WITHDRAW_TITLE,
                cluster::WITHDRAW_INTRO,
                cluster::WITHDRAW,
            ),
        };
        let prepare = matches!(step, Membership::Prepare(_));
        let change = Change {
            title,
            intro,
            fields: if prepare {
                vec![field(
                    "membership-change",
                    cluster::CHANGE_JSON,
                    String::new(),
                )]
            } else {
                Vec::new()
            },
            submit,
            send: Box::new(move |values, cx| {
                let step = match &step {
                    Membership::Prepare(_) => Membership::Prepare(values[0].clone()),
                    step => step.clone(),
                };
                api::manage_control(&control, &report, step, cx)
            }),
            describe: |error| {
                if error.code() == Some(&ErrorCode::OperationConflict) {
                    errors::REOPEN_CHANGED
                } else {
                    change_dialog::describe(error)
                }
            },
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }

    fn nodes_part(&self, reads: &Reads, cx: &mut Context<Self>) -> AnyElement {
        let nodes = reads.nodes.clone();
        let navigate = self.navigate.clone();
        let list = kit::live(
            "nodes-data",
            reads.nodes.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| nodes.update(cx, |live, cx| live.reload(cx)),
            |items| {
                let rows = items
                    .iter()
                    .map(|node| {
                        let navigate = navigate.clone();
                        let route = Route::Node(node.id);
                        ListRow {
                            main: node.name.clone(),
                            beside: words::row_detail(node),
                            name: words::row_name(node),
                            current: false,
                            actions: vec![kit::action(
                                ElementId::Name(format!("open-{}", node.id).into()),
                                words::OPEN,
                                Some(words::open(&node.name)),
                                true,
                                move |_, window, cx| navigate(route, window, cx),
                            )
                            .into_any_element()],
                        }
                    })
                    .collect();
                kit::rows("nodes", words::LIST, rows, cx).into_any_element()
            },
            cx,
        );
        let navigate = self.navigate.clone();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(kit::action(
                "explain-placement",
                cluster::EXPLAIN_PLACEMENT,
                None,
                true,
                move |_, window, cx| navigate(Route::Placement, window, cx),
            ))
            .child(list)
            .into_any_element()
    }

    fn defaults_part(&self, reads: &Reads, cx: &mut Context<Self>) -> AnyElement {
        let defaults = reads.defaults.clone();
        kit::live(
            "defaults-data",
            reads.defaults.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_DEFAULTS,
                empty: Vec::new(),
            },
            move |_, _, cx| defaults.update(cx, |live, cx| live.reload(cx)),
            |defaults| {
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(kit::paragraphs(
                        "defaults-intro",
                        vec![words::DEFAULTS_INTRO.into()],
                        cx,
                    ))
                    .child(kit::fields(
                        "defaults-fields",
                        words::defaults(defaults),
                        cx,
                    ))
                    .child(kit::action(
                        "change-defaults",
                        words::CHANGE_DEFAULTS,
                        None,
                        true,
                        cx.listener(|this, _, window, cx| this.change_defaults(window, cx)),
                    ))
                    .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }

    fn tokens_part(&self, reads: &Reads, cx: &mut Context<Self>) -> AnyElement {
        let material = reads.material.clone();
        let addresses = kit::live(
            "material-data",
            reads.material.read(cx).state(),
            kit::LiveText {
                loading: text::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| material.update(cx, |live, cx| live.reload(cx)),
            |material| {
                kit::paragraphs(
                    "join-addresses",
                    vec![cluster::join_addresses(&material.endpoints)],
                    cx,
                )
                .into_any_element()
            },
            cx,
        );
        let tokens = reads.tokens.clone();
        let list = kit::live(
            "tokens-data",
            reads.tokens.read(cx).state(),
            kit::LiveText {
                loading: cluster::LOADING_TOKENS,
                empty: vec![cluster::TOKENS_EMPTY.into()],
            },
            move |_, _, cx| tokens.update(cx, |live, cx| live.reload(cx)),
            |items| {
                let rows = items
                    .iter()
                    .map(|token| {
                        let (id, version) = (token.id, token.version);
                        let actions = if token.state == JoinTokenState::Available {
                            vec![kit::action(
                                ElementId::Name(format!("revoke-{id}").into()),
                                cluster::REVOKE,
                                Some(cluster::revoke(token)),
                                true,
                                cx.listener(move |this, _, window, cx| {
                                    this.revoke(id, version, window, cx)
                                }),
                            )
                            .into_any_element()]
                        } else {
                            Vec::new()
                        };
                        ListRow {
                            main: cluster::token_name(token),
                            beside: cluster::token_detail(token),
                            name: cluster::token_row_name(token),
                            current: false,
                            actions,
                        }
                    })
                    .collect();
                kit::rows("tokens", cluster::TOKENS, rows, cx).into_any_element()
            },
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(addresses)
            .child(kit::action(
                "new-token",
                cluster::NEW_TOKEN,
                None,
                true,
                cx.listener(|this, _, window, cx| this.new_token(window, cx)),
            ))
            .child(list)
            .into_any_element()
    }

    fn control_part(&self, reads: &Reads, cx: &mut Context<Self>) -> AnyElement {
        let control = reads.control.clone();
        kit::live(
            "control-data",
            reads.control.read(cx).state(),
            kit::LiveText {
                loading: cluster::LOADING_CONTROL,
                empty: Vec::new(),
            },
            move |_, _, cx| control.update(cx, |live, cx| live.reload(cx)),
            |report| {
                let step = |id: &'static str, label: &'static str, step: Membership| {
                    kit::action(
                        id,
                        label,
                        None,
                        true,
                        cx.listener(move |this, _, window, cx| {
                            this.membership(step.clone(), window, cx)
                        }),
                    )
                    .into_any_element()
                };
                let pending = match cluster::pending(report) {
                    None => div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(kit::paragraphs(
                            "no-pending",
                            vec![cluster::NO_PENDING.into()],
                            cx,
                        ))
                        .child(step(
                            "prepare",
                            cluster::PREPARE,
                            Membership::Prepare(String::new()),
                        )),
                    Some(fields) => {
                        let waiting = report.pending.as_ref().expect("a waiting change");
                        let mut actions = vec![step("apply", cluster::APPLY, Membership::Apply)];
                        if waiting.checkpoint_required.is_some() {
                            actions.push(step("archive", cluster::ARCHIVE, Membership::Archive));
                        }
                        if waiting.joint_revision.is_none() {
                            actions.push(step("withdraw", cluster::WITHDRAW, Membership::Withdraw));
                        }
                        div()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(kit::fields("pending-fields", fields, cx))
                            .child(kit::row("membership-actions", actions))
                    }
                };
                let awaiting: Vec<_> = report
                    .awaiting_confirmation
                    .iter()
                    .map(|item| {
                        let (node, detail) = cluster::awaiting(item);
                        ListRow {
                            name: format!("{node}, {detail}"),
                            main: node,
                            beside: detail,
                            current: false,
                            actions: Vec::new(),
                        }
                    })
                    .collect();
                let progress: Vec<_> = report
                    .progress
                    .iter()
                    .map(|item| {
                        let (node, detail) = cluster::progress(item);
                        ListRow {
                            name: format!("{node}, {detail}"),
                            main: node,
                            beside: detail,
                            current: false,
                            actions: Vec::new(),
                        }
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(kit::paragraphs(
                        "control-intro",
                        vec![cluster::CONTROL_INTRO.into()],
                        cx,
                    ))
                    .child(kit::fields(
                        "control-fields",
                        cluster::committed(report),
                        cx,
                    ))
                    .child(kit::section(
                        "pending",
                        cluster::PENDING_SECTION,
                        pending,
                        cx,
                    ))
                    .child(if awaiting.is_empty() {
                        kit::paragraphs("awaiting", vec![cluster::NONE_AWAITING.into()], cx)
                            .into_any_element()
                    } else {
                        kit::rows("awaiting", cluster::AWAITING, awaiting, cx).into_any_element()
                    })
                    .when(!progress.is_empty(), |this| {
                        this.child(kit::rows("progress", cluster::PROGRESS, progress, cx))
                    })
                    .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }
}

impl Render for NodesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        let operator = me.account.operator;
        let Some(reads) = self.reads.as_ref().filter(|_| operator) else {
            return kit::paragraphs("operator-only", words::operator_only(), cx).into_any_element();
        };
        let nodes = self.nodes_part(reads, cx);
        let defaults = self.defaults_part(reads, cx);
        let tokens = self.tokens_part(reads, cx);
        let control = self.control_part(reads, cx);
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::section("nodes-section", words::LIST, nodes, cx))
            .child(kit::section(
                "defaults",
                words::DEFAULTS_SECTION,
                defaults,
                cx,
            ))
            .child(kit::section(
                "join-tokens",
                cluster::JOIN_SECTION,
                tokens,
                cx,
            ))
            .child(kit::section(
                "control",
                cluster::CONTROL_SECTION,
                control,
                cx,
            ))
            .into_any_element()
    }
}
