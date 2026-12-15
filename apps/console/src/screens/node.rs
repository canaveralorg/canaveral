//! One node, reached from the Nodes screen: every field of it, its capacity,
//! and the changes an operator can make to it.

use canaveral_sdk::types::{Id, Node, NodeUsage};
use gpui_kit::{
    div, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit,
    model::{
        forms::{self, BudgetForm},
        text::nodes as words,
    },
};

use super::change_dialog::{self, Change, ChangeDialog, FieldSpec};

/// The reads, made once an operator is signed in.
struct Reads {
    node: Entity<Live<Node>>,
    usage: Entity<Live<NodeUsage>>,
    _observing: [Subscription; 2],
}

pub struct NodeScreen {
    session: Entity<Session>,
    id: Id,
    reads: Option<Reads>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _session: Subscription,
}

fn field(id: &'static str, label: &'static str, value: String) -> FieldSpec {
    FieldSpec {
        id,
        label,
        secret: false,
        value,
    }
}

impl NodeScreen {
    pub fn new(id: Id, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| {
            this.start(cx);
            cx.notify();
        });
        let mut this = Self {
            session,
            id,
            reads: None,
            dialog: None,
            _session: observing,
        };
        this.start(cx);
        this
    }

    /// Starts reading once an operator is signed in, as the Nodes screen does.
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
        let node = live::node(self.id, cx);
        let usage = live::node_usage(self.id, cx);
        self.reads = Some(Reads {
            _observing: [
                cx.observe(&node, |_, _, cx| cx.notify()),
                cx.observe(&usage, |_, _, cx| cx.notify()),
            ],
            node,
            usage,
        });
    }

    pub fn node(&self) -> Option<&Entity<Live<Node>>> {
        self.reads.as_ref().map(|reads| &reads.node)
    }

    pub fn usage(&self) -> Option<&Entity<Live<NodeUsage>>> {
        self.reads.as_ref().map(|reads| &reads.usage)
    }

    /// The change dialog, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn open(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = Some(change_dialog::open(change, window, cx).downgrade());
    }

    /// Opens the dialog that edits the node's name, roles and budgets. It
    /// starts with what the node has.
    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(live), Some(usage)) = (self.node().cloned(), self.usage().cloned()) else {
            return;
        };
        let node = live.read(cx).state().loaded().cloned();
        let entry = |pick: fn(&Node) -> String| node.as_ref().map(pick).unwrap_or_default();
        let change = Change {
            title: words::EDIT_TITLE,
            intro: words::EDIT_INTRO,
            fields: vec![
                field("node-name", words::NAME, entry(|node| node.name.clone())),
                field(
                    "node-roles",
                    words::ROLES,
                    entry(|node| forms::roles_entry(&node.cluster.roles)),
                ),
                field(
                    "node-permanent",
                    words::PERMANENT,
                    entry(|node| forms::amounts_entry(&node.cluster.budgets.permanent)),
                ),
                field(
                    "node-ephemeral",
                    words::EPHEMERAL,
                    entry(|node| forms::amounts_entry(&node.cluster.budgets.ephemeral)),
                ),
                field(
                    "node-headroom",
                    words::HEADROOM,
                    entry(|node| forms::amounts_entry(&node.cluster.budgets.headroom)),
                ),
            ],
            submit: words::SAVE,
            send: Box::new(move |values, cx| {
                let budgets = BudgetForm {
                    permanent: &values[2],
                    ephemeral: &values[3],
                    headroom: &values[4],
                };
                api::edit_node(&live, &usage, &values[0], &values[1], &budgets, cx)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }

    /// Opens the dialog that replaces the node's public identity. It starts
    /// with the node's current key and endpoints.
    pub fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.node().cloned() else {
            return;
        };
        let identity = live
            .read(cx)
            .state()
            .loaded()
            .map(|node| node.cluster.identity.clone());
        let change = Change {
            title: words::ROTATE_TITLE,
            intro: words::ROTATE_INTRO,
            fields: vec![
                field(
                    "mesh-key",
                    words::MESH_KEY,
                    identity
                        .as_ref()
                        .map(|identity| identity.mesh_public_key.clone())
                        .unwrap_or_default(),
                ),
                field(
                    "endpoints",
                    words::ENDPOINTS,
                    identity
                        .map(|identity| identity.endpoints.join(", "))
                        .unwrap_or_default(),
                ),
            ],
            submit: words::ROTATE_SUBMIT,
            send: Box::new(move |values, cx| {
                api::rotate_identity(&live, &values[0], &values[1], cx)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }

    /// Opens the dialog that removes the node, with its reservations where
    /// `force`.
    pub fn remove(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.node().cloned() else {
            return;
        };
        let (title, intro, submit) = if force {
            (
                words::FORCE_REMOVE_TITLE,
                words::FORCE_REMOVE_INTRO,
                words::FORCE_REMOVE,
            )
        } else {
            (words::REMOVE_TITLE, words::REMOVE_INTRO, words::REMOVE)
        };
        let change = Change {
            title,
            intro,
            fields: Vec::new(),
            submit,
            send: Box::new(move |_, cx| api::remove_node(&live, force, cx)),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }
}

impl Render for NodeScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        let operator = me.account.operator;
        let Some(reads) = self.reads.as_ref().filter(|_| operator) else {
            return kit::paragraphs("operator-only", words::operator_only(), cx).into_any_element();
        };
        let node = reads.node.clone();
        let details = kit::live(
            "node-data",
            reads.node.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_NODE,
                empty: Vec::new(),
            },
            move |_, _, cx| node.update(cx, |live, cx| live.reload(cx)),
            |node| {
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(kit::row(
                        "node-actions",
                        vec![
                            kit::action(
                                "edit",
                                words::EDIT,
                                None,
                                true,
                                cx.listener(|this, _, window, cx| this.edit(window, cx)),
                            )
                            .into_any_element(),
                            kit::action(
                                "rotate",
                                words::ROTATE,
                                None,
                                true,
                                cx.listener(|this, _, window, cx| this.rotate(window, cx)),
                            )
                            .into_any_element(),
                            kit::action(
                                "remove",
                                words::REMOVE,
                                None,
                                true,
                                cx.listener(|this, _, window, cx| this.remove(false, window, cx)),
                            )
                            .into_any_element(),
                            kit::action(
                                "force-remove",
                                words::FORCE_REMOVE,
                                None,
                                true,
                                cx.listener(|this, _, window, cx| this.remove(true, window, cx)),
                            )
                            .into_any_element(),
                        ],
                    ))
                    .child(kit::fields("node-fields", words::fields(node), cx))
                    .into_any_element()
            },
            cx,
        );
        let usage = reads.usage.clone();
        let capacity = kit::live(
            "usage-data",
            reads.usage.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_USAGE,
                empty: Vec::new(),
            },
            move |_, _, cx| usage.update(cx, |live, cx| live.reload(cx)),
            |usage| kit::fields("usage-fields", words::usage(usage), cx).into_any_element(),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::section("details", words::DETAILS_SECTION, details, cx))
            .child(kit::section(
                "capacity",
                words::CAPACITY_SECTION,
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(kit::paragraphs(
                        "capacity-intro",
                        vec![words::CAPACITY_INTRO.into()],
                        cx,
                    ))
                    .child(capacity),
                cx,
            ))
            .into_any_element()
    }
}
