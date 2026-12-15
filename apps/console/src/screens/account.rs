//! The signed-in account and its organisations. Read-only for now.

use std::collections::HashMap;

use canaveral_sdk::types::Id;
use gpui_kit::{
    div, prelude::FluentBuilder as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window,
};

use crate::{
    api::Session,
    kit,
    model::{
        account::membership_rows,
        errors::{self, Wording},
        format, text,
    },
};

/// The organisation names, which the account's memberships refer to by ID.
#[derive(Clone, Debug, PartialEq)]
pub enum Names {
    /// Not signed in, so nothing to load.
    Idle,
    Loading,
    Loaded(HashMap<Id, String>),
    Failed(Wording),
}

pub struct AccountScreen {
    session: Entity<Session>,
    names: Names,
    loading: Option<Task<()>>,
    _session: Subscription,
}

impl AccountScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| this.session_changed(cx));
        let mut this = Self {
            session,
            names: Names::Idle,
            loading: None,
            _session: observing,
        };
        this.session_changed(cx);
        this
    }

    pub fn names(&self) -> &Names {
        &self.names
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let signed_in = self.session.read(cx).state().me().is_some();
        match (signed_in, &self.names) {
            (true, Names::Idle) => self.load(cx),
            (false, _) => {
                self.names = Names::Idle;
                self.loading = None;
            }
            _ => {}
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(names) = self.session.read(cx).organisation_names(cx) else {
            return;
        };
        self.names = Names::Loading;
        let session = self.session.clone();
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = names.await;
            let _ = this.update(cx, |this, cx| {
                this.names = match result {
                    Ok(names) => Names::Loaded(names),
                    Err(error) => {
                        session.update(cx, |session, cx| session.report(&error, cx));
                        Names::Failed(errors::describe(&error))
                    }
                };
                this.loading = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for AccountScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let Some(me) = session.state().me().cloned() else {
            let state = session.state().clone();
            let session = self.session.clone();
            return div()
                .flex()
                .flex_col()
                .gap_4()
                .child(kit::paragraphs(
                    "unavailable",
                    text::account_unavailable(&state),
                    cx,
                ))
                .when(state.can_retry(), move |this| {
                    this.child(kit::button(
                        "try-again",
                        text::TRY_AGAIN,
                        move |_, _, cx| {
                            session.update(cx, |session, cx| session.connect(cx));
                        },
                    ))
                })
                .into_any_element();
        };
        let account = &me.account;
        let operator = if account.operator {
            text::YES
        } else {
            text::NO
        };
        let details = kit::fields(
            "details",
            vec![
                (text::NAME, account.display_name.clone()),
                (text::OPERATOR, operator.into()),
                (text::CREATED, format::date(account.created_at)),
                (text::ACCOUNT_ID, account.id.to_string()),
            ],
            cx,
        );
        let organisations = match &self.names {
            Names::Idle | Names::Loading => {
                kit::paragraphs("loading", vec![text::LOADING_ORGANISATIONS.into()], cx)
                    .into_any_element()
            }
            Names::Loaded(_) if me.memberships.is_empty() => {
                kit::paragraphs("empty", vec![text::NO_ORGANISATIONS.into()], cx).into_any_element()
            }
            Names::Loaded(names) => {
                let rows = membership_rows(&me, names)
                    .into_iter()
                    .map(|row| (row.organisation, text::role(&row.role)))
                    .collect();
                kit::list("memberships", text::ORGANISATIONS_SECTION, rows, cx).into_any_element()
            }
            Names::Failed(wording) => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::paragraphs(
                    "failed",
                    text::wording_paragraphs(wording),
                    cx,
                ))
                .child(kit::button(
                    "reload",
                    text::TRY_AGAIN,
                    cx.listener(|this, _, _, cx| this.load(cx)),
                ))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::section("account", text::ACCOUNT_SECTION, details, cx))
            .child(kit::section(
                "organisations",
                text::ORGANISATIONS_SECTION,
                organisations,
                cx,
            ))
            .into_any_element()
    }
}
