//! Where the installation would place a request, reached from the Nodes
//! screen. The form is checked before anything is sent; the answer lists
//! each node's decision and the node chosen, if any. Nothing is reserved.

use canaveral_sdk::types::PlacementExplanation;
use gpui_kit::{
    div, prelude::FluentBuilder as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window,
};

use crate::{
    api::{live, Live, Session},
    kit::{self, Field, ListRow},
    model::{
        errors::Wording,
        forms::{self, PlacementForm},
        text::{self, cluster, nodes as words},
    },
};

/// The fields of the form, in order, made on the first draw.
const FIELDS: [(&str, &str); 10] = [
    ("architecture", cluster::ARCHITECTURE),
    ("role", cluster::ROLE),
    ("bucket", cluster::BUCKET),
    ("cpu", cluster::CPU),
    ("memory", cluster::MEMORY),
    ("disk", cluster::DISK),
    ("gpu-memory", cluster::GPU_MEMORY),
    ("organisation", cluster::ORGANISATION),
    ("failover", cluster::FAILOVER),
    ("required-node", cluster::REQUIRED_NODE),
];

struct Form {
    fields: Vec<Field>,
    _submit: Vec<Subscription>,
}

pub struct PlacementScreen {
    session: Entity<Session>,
    form: Option<Form>,
    /// Why the form was not sent.
    problem: Option<Wording>,
    answer: Option<(Entity<Live<PlacementExplanation>>, Subscription)>,
    _session: Subscription,
}

impl PlacementScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        Self {
            _session: cx.observe(&session, |_, _, cx| cx.notify()),
            session,
            form: None,
            problem: None,
            answer: None,
        }
    }

    /// The fields of the form, once it has been drawn.
    pub fn fields(&self) -> &[Field] {
        self.form.as_ref().map_or(&[], |form| &form.fields)
    }

    /// Why the form was not sent, if it was not.
    pub fn problem(&self) -> Option<&Wording> {
        self.problem.as_ref()
    }

    /// The last answer, once the form has been sent.
    pub fn answer(&self) -> Option<&Entity<Live<PlacementExplanation>>> {
        self.answer.as_ref().map(|(answer, _)| answer)
    }

    fn form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            return;
        }
        let fields: Vec<_> = FIELDS
            .iter()
            .map(|(id, label)| Field::new(id, label, false, window, cx))
            .collect();
        let submit = fields
            .iter()
            .map(|field| field.on_submit(window, cx, |this, window, cx| this.explain(window, cx)))
            .collect();
        self.form = Some(Form {
            fields,
            _submit: submit,
        });
    }

    /// Checks the form and, if it checks out, asks the installation. A newer
    /// question replaces the older one and its answer.
    pub fn explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        let values: Vec<_> = form.fields.iter().map(|field| field.value(cx)).collect();
        let checked = forms::placement(&PlacementForm {
            architecture: &values[0],
            role: &values[1],
            bucket: &values[2],
            cpu_millicores: &values[3],
            memory: &values[4],
            disk: &values[5],
            gpu_memory: &values[6],
            organisation: &values[7],
            failover: &values[8],
            required_node: &values[9],
        });
        match checked {
            Ok(query) => {
                self.problem = None;
                let answer = live::placement(query, cx);
                let observing = cx.observe(&answer, |_, _, cx| cx.notify());
                self.answer = Some((answer, observing));
            }
            Err(wording) => {
                self.problem = Some(wording);
                if let Some(first) = form.fields.first() {
                    first.focus(window, cx);
                }
            }
        }
        cx.notify();
    }
}

impl Render for PlacementScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        if !me.account.operator {
            return kit::paragraphs("operator-only", words::operator_only(), cx).into_any_element();
        }
        self.form(window, cx);
        let answer = self.answer.as_ref().map(|(answer, _)| {
            let reload = answer.clone();
            kit::live(
                "placement-data",
                answer.read(cx).state(),
                kit::LiveText {
                    loading: cluster::LOADING_PLACEMENT,
                    empty: Vec::new(),
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |explanation| {
                    let rows: Vec<_> = explanation
                        .nodes
                        .iter()
                        .map(|item| {
                            let node = item.node.node_id.to_string();
                            let decision = cluster::decision(&item.decision);
                            ListRow {
                                name: format!("{node}, {decision}"),
                                main: node,
                                beside: decision,
                                current: false,
                                actions: Vec::new(),
                            }
                        })
                        .collect();
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(kit::paragraphs(
                            "selected",
                            vec![cluster::selected(explanation)],
                            cx,
                        ))
                        .child(if rows.is_empty() {
                            kit::paragraphs("decisions", vec![cluster::NO_NODES.into()], cx)
                                .into_any_element()
                        } else {
                            kit::rows("decisions", cluster::DECISIONS, rows, cx).into_any_element()
                        })
                        .into_any_element()
                },
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(kit::paragraphs(
                "placement-intro",
                cluster::placement_intro(),
                cx,
            ))
            .children(self.fields().iter().map(|field| field.render(cx)))
            .when_some(self.problem.clone(), |this, wording| {
                this.child(kit::paragraphs(
                    "problem",
                    text::wording_paragraphs(&wording),
                    cx,
                ))
                .child(kit::announcement("problem-announcement", wording.what))
            })
            .child(kit::action(
                "explain",
                cluster::EXPLAIN,
                None,
                true,
                cx.listener(|this, _, window, cx| this.explain(window, cx)),
            ))
            .children(answer)
            .into_any_element()
    }
}
