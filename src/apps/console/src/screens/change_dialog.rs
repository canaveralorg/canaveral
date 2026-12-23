//! The dialog that sends a change: a short form, and what became of it.
//!
//! The dialog hands the change to [`Mutations`], which keeps it: closing the
//! dialog never aborts a change, and what the change reads again afterwards
//! happens anyway. When the answer is lost, Try again sends the same change,
//! with the same operation ID and body, so the API does not make it twice.
//!
//! A change that issues a credential, such as a setup credential or a project
//! key, shows it once in the one-time credential dialog with [`revealing`],
//! and only after the API has answered that it is done: a refused change, or
//! one whose outcome stays unknown, never shows a credential that the API may
//! not know.

use std::{cell::RefCell, ops::Deref, rc::Rc};

use canaveral_sdk::{Error, ErrorCode, Secret};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, AppContext as _, Context, Entity,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window,
};

use super::secret_dialog;
use crate::{
    api::{MutationId, MutationState, Mutations, Session},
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

/// One choice of the form, such as a role.
pub struct ChoiceSpec {
    pub id: &'static str,
    pub name: &'static str,
    /// Each option's id and words.
    pub options: Vec<(String, String)>,
    /// The option chosen when the dialog opens, such as the current role.
    pub selected: Option<usize>,
}

/// A box of the form to tick, such as one thing that a key may do.
pub struct CheckSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub checked: bool,
}

/// Help shown for the current choice selections, when relevant.
pub type ChoiceHelp = fn(&[ChoiceSpec], &App) -> Option<AnyElement>;

/// What a form has besides its text fields: choices, and boxes to tick under
/// a name.
#[derive(Default)]
pub struct Form {
    pub choices: Vec<ChoiceSpec>,
    pub checks: (&'static str, Vec<CheckSpec>),
    pub choice_help: Option<ChoiceHelp>,
}

/// What the form holds when it is sent: what the fields hold, in order, which
/// it also reads as, then the option chosen of each choice and each box.
pub struct Values {
    pub text: Vec<String>,
    pub choices: Vec<Option<usize>>,
    pub checks: Vec<bool>,
}

impl Deref for Values {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.text
    }
}

/// Sends the change with what the form holds. A form that does not check
/// out gets its wording back, and nothing is sent.
pub type SendChange = Box<dyn Fn(&Values, &mut App) -> Result<MutationId, Wording>>;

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

impl Change {
    /// A change whose failures are worded by [`describe`] and whose fields
    /// are kept after a refusal.
    pub fn new(
        title: &'static str,
        intro: &'static str,
        fields: Vec<FieldSpec>,
        submit: &'static str,
        send: SendChange,
    ) -> Self {
        Self {
            title,
            intro,
            fields,
            submit,
            send,
            describe,
            clear_on_refusal: false,
        }
    }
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
    /// A fixed version is stale. Close and reopen from the refreshed row.
    Stale,
}

pub struct ChangeDialog {
    fixed_version: bool,
    title: &'static str,
    intro: &'static str,
    submit: &'static str,
    send: SendChange,
    describe: fn(&Error) -> Wording,
    clear_on_refusal: bool,
    fields: Vec<Field>,
    choices: Vec<ChoiceSpec>,
    choice_help: Option<ChoiceHelp>,
    checks: (&'static str, Vec<CheckSpec>),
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
    open_form(change, Form::default(), on_done, window, cx)
}

/// The send closure captures a single revision. After a conflict only
/// reopening the form can supply a fresh revision and confirmation.
pub fn open_versioned(
    mut change: Change,
    form: Form,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    let session = Session::global(cx);
    let epoch = session.read(cx).epoch();
    let send = change.send;
    change.send = Box::new(move |values, cx| {
        if session.read(cx).epoch() != epoch {
            return Err(errors::REOPEN_CHANGED);
        }
        send(values, cx)
    });
    let dialog = open_form(change, form, None, window, cx);
    dialog.update(cx, |dialog, _| dialog.fixed_version = true);
    dialog
}

/// Opens the dialog for `change` with the choices and boxes of `form`, as
/// [`open_then`] does.
pub fn open_form(
    change: Change,
    form: Form,
    on_done: Option<Done>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    let title = change.title;
    let dialog = cx.new(|cx| ChangeDialog::new(change, form, on_done, window, cx));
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
        form: Form,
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
            fixed_version: false,
            title: change.title,
            intro: change.intro,
            submit: change.submit,
            send: change.send,
            describe: change.describe,
            clear_on_refusal: change.clear_on_refusal,
            fields,
            choices: form.choices,
            choice_help: form.choice_help,
            checks: form.checks,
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

    /// Chooses option `index` of choice `choice`, as a click on it does.
    pub fn choose(&mut self, choice: usize, index: usize, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Editing(_)) {
            return;
        }
        if let Some(spec) = self.choices.get_mut(choice) {
            spec.selected = Some(index);
            cx.notify();
        }
    }

    /// Ticks or clears box `check`, as a click on it does.
    pub fn tick(&mut self, check: usize, checked: bool, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Editing(_)) {
            return;
        }
        if let Some(spec) = self.checks.1.get_mut(check) {
            spec.checked = checked;
            cx.notify();
        }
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
        let values = Values {
            text: self.fields.iter().map(|field| field.value(cx)).collect(),
            choices: self.choices.iter().map(|choice| choice.selected).collect(),
            checks: self.checks.1.iter().map(|check| check.checked).collect(),
        };
        match (self.send)(&values, cx) {
            Ok(id) => {
                self.mutation = Some(id);
                self.stage = Stage::Sending;
            }
            Err(wording) if self.fixed_version && wording == errors::REOPEN_CHANGED => {
                self.stage = Stage::Stale;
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
                kit::close_dialog(window, cx);
                if let Some(on_done) = self.on_done.take() {
                    on_done(window, cx);
                }
                // After `on_done`, which may read the answer's headers.
                self.forget_settled(cx);
            }
            Some(MutationState::Failed(error)) => {
                let wording = (self.describe)(&error);
                match &error {
                    _ if self.fixed_version
                        && (error.code() == Some(&ErrorCode::VersionConflict)
                            || wording == errors::REOPEN_CHANGED) =>
                    {
                        self.stage = Stage::Stale;
                    }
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
            Stage::Stale => Some(errors::REOPEN_CHANGED),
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
                matches!(self.stage, Stage::Editing(_)),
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
        let entity = cx.entity().downgrade();
        let choices: Vec<_> = self
            .choices
            .iter()
            .enumerate()
            .map(|(choice, spec)| {
                let entity = entity.clone();
                kit::choice(
                    spec.id,
                    spec.name,
                    spec.options.clone(),
                    spec.selected,
                    move |option, _, cx| {
                        let _ = entity.update(cx, |this, cx| this.choose(choice, option, cx));
                    },
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let (checks_name, checks) = &self.checks;
        let checks: Vec<_> = checks
            .iter()
            .enumerate()
            .map(|(check, spec)| {
                let entity = entity.clone();
                kit::check(spec.id, spec.label, spec.checked, move |checked, _, cx| {
                    let _ = entity.update(cx, |this, cx| this.tick(check, checked, cx));
                })
                .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .px_4()
            .child(kit::paragraphs("intro", vec![self.intro.into()], cx))
            .children(self.fields.iter().map(|field| field.render(cx)))
            .children(choices)
            .children(self.choice_help.and_then(|help| help(&self.choices, cx)))
            .when(!checks.is_empty(), |this| {
                this.child(kit::group("checks", checks_name, checks, cx))
            })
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

/// A change that issues a credential, shown once under `title` when the
/// change is done, with when it expires if the answer says so. `send` returns
/// the change and its credential. Give the returned [`Done`] to
/// [`open_then`] or [`open_form`]. The dialog keeps the credential of the
/// change sent last, so a refused change or one whose outcome stays unknown
/// never shows it, and drops it when it closes; [`Secret`] wipes its memory.
pub fn revealing(
    title: &'static str,
    send: impl Fn(&Values, &mut App) -> Result<(MutationId, Secret), Wording> + 'static,
) -> (SendChange, Done) {
    let made: Rc<RefCell<Option<(MutationId, Secret)>>> = Rc::default();
    let sent = made.clone();
    let send: SendChange = Box::new(move |values, cx| {
        // A new change replaces the credential of the one sent before.
        *sent.borrow_mut() = None;
        let (id, secret) = send(values, cx)?;
        *sent.borrow_mut() = Some((id, secret));
        Ok(id)
    });
    let shown: Done = Box::new(move |window, cx| {
        let Some((id, secret)) = made.borrow_mut().take() else {
            return;
        };
        let expires_at = Mutations::global(cx).read(cx).expires_at(id);
        secret_dialog::open_with(title, secret, text::dialogs::expiry(expires_at), window, cx);
    });
    (send, shown)
}
