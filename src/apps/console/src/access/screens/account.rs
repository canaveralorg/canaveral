//! The signed-in account and its organisations. The account comes from the
//! session's `getMe`, the organisations' names from the shared list.

use canaveral_sdk::types::OrganisationListItem;
use gpui_kit::{
    div, App, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit,
    model::{
        account::{membership_rows, organisation_names},
        errors, format, text,
    },
};

use super::change_dialog::{self, Change, ChangeDialog, FieldSpec};

pub struct AccountScreen {
    session: Entity<Session>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    /// The dialog this screen opened last, while it is open.
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: Vec<Subscription>,
}

impl AccountScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisations = live::organisations(cx);
        let observing = vec![
            cx.observe(&session, |_, _, cx| cx.notify()),
            cx.observe(&organisations, |_, _, cx| cx.notify()),
        ];
        Self {
            session,
            organisations,
            dialog: None,
            _observing: observing,
        }
    }

    /// The organisations, whose names the memberships show.
    pub fn organisations(&self) -> &Entity<Live<Vec<OrganisationListItem>>> {
        &self.organisations
    }

    /// The dialog this screen opened, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Opens the dialog that changes the account's name.
    pub fn change_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(me) = self.session.read(cx).state().me() else {
            return;
        };
        let version = me.account.version;
        let change = Change {
            title: text::account::CHANGE_NAME_TITLE,
            intro: text::account::CHANGE_NAME_INTRO,
            fields: vec![FieldSpec {
                id: "display-name",
                label: text::NAME,
                secret: false,
                value: me.account.display_name.clone(),
            }],
            submit: text::account::SAVE,
            send: Box::new(move |values, cx| api::edit_me(version, &values[0], cx)),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.dialog =
            Some(change_dialog::open_versioned(change, Default::default(), window, cx).downgrade());
    }

    /// Opens the dialog that accepts an invitation with a setup credential.
    pub fn accept_invitation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = Change {
            title: text::account::ACCEPT_INVITATION,
            intro: text::account::ACCEPT_INVITATION_INTRO,
            fields: vec![FieldSpec {
                id: "credential",
                label: text::SETUP_CREDENTIAL,
                secret: true,
                value: String::new(),
            }],
            submit: text::account::ACCEPT,
            send: Box::new(|values, cx| api::accept_invitation(&values[0], cx)),
            describe: errors::describe_invitation,
            clear_on_refusal: true,
        };
        self.open(change, window, cx);
    }

    fn open(&mut self, change: Change, window: &mut Window, cx: &mut App) {
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
    }
}

impl Render for AccountScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me().cloned() else {
            let session = self.session.read(cx);
            let state = session.state();
            let retry = self.session.clone();
            return kit::signed_out(
                text::account_unavailable(state),
                state.can_retry(),
                move |_, _, cx| retry.update(cx, |session, cx| session.retry_connection(cx)),
                cx,
            )
            .into_any_element();
        };
        let account = &me.account;
        let operator = if account.operator {
            text::YES
        } else {
            text::NO
        };
        let details = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(kit::fields(
                "details",
                vec![
                    (text::NAME, account.display_name.clone()),
                    (text::OPERATOR, operator.into()),
                    (text::CREATED, format::date(account.created_at)),
                    (text::ACCOUNT_ID, account.id.to_string()),
                ],
                cx,
            ))
            .child(kit::row(
                "account-actions",
                vec![
                    kit::action(
                        "change-name",
                        text::account::CHANGE_NAME,
                        None,
                        true,
                        cx.listener(|this, _, window, cx| this.change_name(window, cx)),
                    )
                    .into_any_element(),
                    kit::action(
                        "accept-invitation",
                        text::account::ACCEPT_INVITATION,
                        None,
                        true,
                        cx.listener(|this, _, window, cx| this.accept_invitation(window, cx)),
                    )
                    .into_any_element(),
                ],
            ));
        let organisations = self.organisations.clone();
        let list = kit::live(
            "organisations-list",
            self.organisations.read(cx).state(),
            kit::LiveText {
                loading: text::LOADING_ORGANISATIONS,
                empty: vec![text::NO_ORGANISATIONS.into()],
            },
            move |_, _, cx| organisations.update(cx, |live, cx| live.reload(cx)),
            |items| {
                if me.memberships.is_empty() {
                    return kit::paragraphs("empty", vec![text::NO_ORGANISATIONS.into()], cx)
                        .into_any_element();
                }
                let rows = membership_rows(&me, &organisation_names(items))
                    .into_iter()
                    .map(|row| (row.organisation, text::role(&row.role)))
                    .collect();
                kit::list("memberships", text::ORGANISATIONS_SECTION, rows, cx).into_any_element()
            },
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::section("account", text::ACCOUNT_SECTION, details, cx))
            .child(kit::section(
                "organisations",
                text::ORGANISATIONS_SECTION,
                list,
                cx,
            ))
            .into_any_element()
    }
}
