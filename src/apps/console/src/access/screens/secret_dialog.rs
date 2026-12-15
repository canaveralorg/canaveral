//! The dialog that shows a credential once, such as a setup credential, a
//! project key or a join string. The API does not show it again, so the
//! dialog closes only when the person says they have saved it, and then
//! forgets it.

use canaveral_sdk::Secret;
use gpui_kit::{
    div, prelude::FluentBuilder as _, App, AppContext as _, Context, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Window,
};

use crate::{kit, model::text};

pub struct SecretDialog {
    /// Cleared when the dialog closes. [`Secret`] wipes its memory.
    secret: Option<Secret>,
    /// What else to know about it, such as when it expires.
    details: Vec<String>,
    copied: bool,
}

/// Shows `secret` in a dialog named `title`, which only "I have saved it"
/// closes.
pub fn open(
    title: &'static str,
    secret: Secret,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SecretDialog> {
    open_with(title, secret, Vec::new(), window, cx)
}

/// Shows `secret` as [`open`] does, with `details` below it, such as when it
/// expires.
pub fn open_with(
    title: &'static str,
    secret: Secret,
    details: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SecretDialog> {
    let dialog = cx.new(|_| SecretDialog {
        secret: Some(secret),
        details,
        copied: false,
    });
    kit::open_dialog(title, dialog.clone().into(), false, window, cx);
    dialog
}

impl SecretDialog {
    /// Whether the dialog still holds the secret.
    pub fn holds_secret(&self) -> bool {
        self.secret.is_some()
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(secret) = &self.secret {
            kit::copy(secret.expose(), cx);
            self.copied = true;
            cx.notify();
        }
    }

    fn saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.secret = None;
        kit::close_dialog(window, cx);
        cx.notify();
    }
}

impl Render for SecretDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self
            .secret
            .as_ref()
            .map(|secret| secret.expose().to_owned())
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .px_4()
            .child(kit::note(
                "warning",
                vec![text::dialogs::SHOWN_ONCE.into()],
                cx,
            ))
            .child(kit::paragraphs("secret", vec![shown], cx))
            .when(!self.details.is_empty(), |this| {
                this.child(kit::paragraphs("details", self.details.clone(), cx))
            })
            .child(kit::row(
                "actions",
                vec![
                    kit::action(
                        "copy",
                        text::dialogs::COPY,
                        None,
                        self.secret.is_some(),
                        cx.listener(|this, _, _, cx| this.copy(cx)),
                    )
                    .into_any_element(),
                    kit::action(
                        "saved",
                        text::dialogs::SAVED_IT,
                        None,
                        true,
                        cx.listener(|this, _, window, cx| this.saved(window, cx)),
                    )
                    .into_any_element(),
                ],
            ))
            .when(self.copied, |this| {
                this.child(kit::announcement("copied", text::dialogs::COPIED))
            })
    }
}
