//! The dialog that sends a change: a short form, and what became of it.
//!
//! The dialog hands the change to [`Mutations`], which keeps it: closing the
//! dialog never aborts a change, and what the change reads again afterwards
//! happens anyway. When the answer is lost, Try again sends the same change,
//! with the same operation ID and body, so the API does not make it twice.

use canaveral_sdk::Error;
use gpui_kit::{
    div, prelude::FluentBuilder as _, App, AppContext as _, Context, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
};

use crate::{
    api::{MutationId, MutationState, Mutations},
    kit::{self, Field},
    model::{
        errors::{self, Wording},
        text,
    },
};

/// One field of the form.
pub struct FieldSpec {
    pub id: &'static str,
    pub label: &'static str,
    /// Hides what is typed, as for a credential.
    pub secret: bool,
    /// What the field holds when the dialog opens, such as the current name.
    pub value: String,
}

/// Sends the change with what the fields hold, in order. A form that does
/// not check out gets its wording back, and nothing is sent.
pub type SendChange = Box<dyn Fn(&[String], &mut App) -> Result<MutationId, Wording>>;

/// A change to ask for.
pub struct Change {
    pub title: &'static str,
    pub intro: &'static str,
    pub fields: Vec<FieldSpec>,
    pub submit: &'static str,
    pub send: SendChange,
    /// The words for a failed change.
    pub describe: fn(&Error) -> Wording,
    /// Empties the fields after a refusal, as for a credential that does not
    /// work.
    pub clear_on_refusal: bool,
}

/// Where the dialog stands. A change that is done closes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// The person fills in the form. A refusal says why.
    Editing(Option<Wording>),
    /// Submit is disabled until the answer arrives.
    Sending,
    /// The answer was lost. Try again sends the same change.
    Uncertain(Wording),
}

pub struct ChangeDialog {
    title: &'static str,
    intro: &'static str,
    submit: &'static str,
    send: SendChange,
    describe: fn(&Error) -> Wording,
    clear_on_refusal: bool,
    fields: Vec<Field>,
    stage: Stage,
    mutation: Option<MutationId>,
    /// Runs once the change is done and the dialog has closed.
    on_done: Option<Done>,
    _subscriptions: Vec<Subscription>,
}

/// What happens once a change is done, such as showing a secret that it made.
pub type Done = Box<dyn FnOnce(&mut Window, &mut App)>;

/// Opens the dialog for `change`, with the focus in its first field.
pub fn open(change: Change, window: &mut Window, cx: &mut App) -> Entity<ChangeDialog> {
    open_then(change, None, window, cx)
}

/// Opens the dialog for `change`, as [`open`] does, and runs `on_done` once the
/// change is done and the dialog has closed. While the change is on its way,
/// the dialog cannot be closed, so that `on_done` is not lost.
pub fn open_then(
    change: Change,
    on_done: Option<Done>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    let title = change.title;
    let dialog = cx.new(|cx| ChangeDialog::new(change, on_done, window, cx));
    let weak = dialog.downgrade();
    kit::open_dialog_while(
        title,
        dialog.clone().into(),
        move |cx| {
            weak.upgrade()
                .is_none_or(|dialog| dialog.read(cx).can_close())
        },
        window,
        cx,
    );
    // Opening a dialog focuses only the dialog itself.
    if let Some(first) = dialog.read(cx).fields.first().cloned() {
        first.focus(window, cx);
    }
    dialog
}

impl ChangeDialog {
    fn new(
        change: Change,
        on_done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fields: Vec<_> = change
            .fields
            .iter()
            .map(|spec| {
                let field = Field::new(spec.id, spec.label, spec.secret, window, cx);
                if !spec.value.is_empty() {
                    field.set(&spec.value, window, cx);
                }
                field
            })
            .collect();
        let mut subscriptions: Vec<_> = fields
            .iter()
            .map(|field| field.on_submit(window, cx, |this, window, cx| this.submit(window, cx)))
            .collect();
        let mutations = Mutations::global(cx);
        subscriptions.push(cx.observe_in(&mutations, window, |this, _, window, cx| {
            this.mutation_changed(window, cx);
        }));
        // A dialog that closes forgets a change that has settled. One that is
        // on its way, or whose answer was lost and can be tried again, stays
        // in the store, so its outcome still lands.
        subscriptions.push(cx.on_release(|this, cx| this.forget_settled(cx)));
        Self {
            title: change.title,
            intro: change.intro,
            submit: change.submit,
            send: change.send,
            describe: change.describe,
            clear_on_refusal: change.clear_on_refusal,
            fields,
            stage: Stage::Editing(None),
            mutation: None,
            on_done,
            _subscriptions: subscriptions,
        }
    }

    pub fn title(&self) -> &'static str {
        self.title
    }

    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// Whether the person can close the dialog. Not while a change whose
    /// outcome only this dialog shows is on its way: the change would still
    /// be made, and what it made, such as a join string that exists only
    /// here, would be lost. A change whose answer was lost can be left: it
    /// is made again only by Try again, here.
    pub fn can_close(&self) -> bool {
        self.on_done.is_none() || self.stage != Stage::Sending
    }

    /// The change this dialog sent last, if any.
    pub fn mutation(&self) -> Option<MutationId> {
        self.mutation
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Editing(_)) {
            return;
        }
        // The change sent before has settled: a new one replaces it.
        self.forget_settled(cx);
        let values: Vec<_> = self.fields.iter().map(|field| field.value(cx)).collect();
        match (self.send)(&values, cx) {
            Ok(id) => {
                self.mutation = Some(id);
                self.stage = Stage::Sending;
            }
            Err(wording) => {
                self.stage = Stage::Editing(Some(wording));
                self.refused(window, cx);
            }
        }
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        let (Stage::Uncertain(_), Some(id)) = (&self.stage, self.mutation) else {
            return;
        };
        self.stage = Stage::Sending;
        Mutations::global(cx).update(cx, |mutations, cx| mutations.retry(id, cx));
        cx.notify();
    }

    fn mutation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.mutation else {
            return;
        };
        let state = Mutations::global(cx).read(cx).state(id).cloned();
        match state {
            Some(MutationState::Done(_)) => {
                self.forget_settled(cx);
                kit::close_dialog(window, cx);
                if let Some(on_done) = self.on_done.take() {
                    on_done(window, cx);
                }
            }
            Some(MutationState::Failed(error)) => {
                let wording = (self.describe)(&error);
                match &error {
                    Error::UncertainMutation(uncertain) if uncertain.can_retry() => {
                        self.stage = Stage::Uncertain(wording);
                    }
                    Error::UncertainMutation(_) => {
                        self.stage = Stage::Editing(Some(wording));
                    }
                    _ => {
                        self.stage = Stage::Editing(Some(wording));
                        self.refused(window, cx);
                    }
                }
            }
            Some(MutationState::Sending) => self.stage = Stage::Sending,
            None => self.stage = Stage::Editing(None),
        }
        cx.notify();
    }

    /// Removes the change this dialog sent from the store once it has settled,
    /// so that neither its body, such as a setup credential, nor its answer
    /// stays in memory. A change that is still on its way, or whose answer was
    /// lost and can be tried again, is kept.
    fn forget_settled(&mut self, cx: &mut App) {
        let Some(id) = self.mutation else {
            return;
        };
        let mutations = Mutations::global(cx);
        let settled = match mutations.read(cx).state(id) {
            Some(MutationState::Sending) => false,
            Some(MutationState::Failed(Error::UncertainMutation(uncertain))) => {
                !uncertain.can_retry()
            }
            Some(_) | None => true,
        };
        if settled {
            self.mutation = None;
            mutations.update(cx, |mutations, _| mutations.forget(id));
        }
    }

    /// After a refusal: empty the fields that should not be sent again, and
    /// put the focus back in the form.
    fn refused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clear_on_refusal {
            for field in &self.fields {
                field.clear(window, cx);
            }
        }
        if let Some(first) = self.fields.first() {
            first.focus(window, cx);
        }
    }
}

impl Render for ChangeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = match &self.stage {
            Stage::Editing(Some(wording)) | Stage::Uncertain(wording) => Some(wording.clone()),
            _ => None,
        };
        let sending = self.stage == Stage::Sending;
        let primary = if matches!(self.stage, Stage::Uncertain(_)) {
            kit::action(
                "retry",
                text::TRY_AGAIN,
                None,
                true,
                cx.listener(|this, _, _, cx| this.retry(cx)),
            )
            .into_any_element()
        } else {
            kit::action(
                "submit",
                if sending {
                    text::dialogs::SENDING
                } else {
                    self.submit
                },
                None,
                !sending,
                cx.listener(|this, _, window, cx| this.submit(window, cx)),
            )
            .into_any_element()
        };
        let cancel = kit::action(
            "cancel",
            text::CANCEL,
            None,
            self.can_close(),
            cx.listener(|this, _, window, cx| {
                if this.can_close() {
                    kit::close_dialog(window, cx);
                }
            }),
        )
        .into_any_element();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .px_4()
            .child(kit::paragraphs("intro", vec![self.intro.into()], cx))
            .children(self.fields.iter().map(|field| field.render(cx)))
            .when_some(problem, |this, wording| {
                this.child(kit::paragraphs(
                    "problem",
                    text::wording_paragraphs(&wording),
                    cx,
                ))
                .child(kit::announcement("problem-announcement", wording.what))
            })
            .child(kit::row("actions", vec![primary, cancel]))
    }
}

/// The words for a failed change that needs nothing special.
pub fn describe(error: &Error) -> Wording {
    errors::describe_change(error)
}
