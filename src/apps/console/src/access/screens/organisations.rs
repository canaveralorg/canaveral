//! The organisations the account can see, and a new one for an operator.

use canaveral_sdk::types::OrganisationListItem;
use gpui_kit::{
    div, prelude::FluentBuilder as _, Context, ElementId, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, ListRow},
    model::{route::Route, text, text::organisations as words},
};

use super::{
    change_dialog::{self, Change, ChangeDialog, FieldSpec},
    Navigate,
};

pub struct OrganisationsScreen {
    session: Entity<Session>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl OrganisationsScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisations = live::organisations(cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&organisations, |_, _, cx| cx.notify()),
            ],
            session,
            organisations,
            navigate,
            dialog: None,
        }
    }

    pub fn organisations(&self) -> &Entity<Live<Vec<OrganisationListItem>>> {
        &self.organisations
    }

    /// The dialog that creates an organisation, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Opens the dialog that creates an organisation. The API lets only an
    /// operator create one.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = Change {
            title: words::NEW,
            intro: words::NEW_INTRO,
            fields: vec![
                FieldSpec {
                    id: "organisation-name",
                    label: text::NAME,
                    secret: false,
                    value: String::new(),
                },
                FieldSpec {
                    id: "first-owner",
                    label: words::FIRST_OWNER,
                    secret: false,
                    value: String::new(),
                },
            ],
            submit: words::CREATE,
            send: Box::new(|values, cx| api::create_organisation(&values[0], &values[1], cx)),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.dialog = Some(change_dialog::open(change, window, cx).downgrade());
    }
}

impl Render for OrganisationsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        let operator = me.account.operator;
        let organisations = self.organisations.clone();
        let navigate = self.navigate.clone();
        let list = kit::live(
            "organisations-data",
            self.organisations.read(cx).state(),
            kit::LiveText {
                loading: text::LOADING_ORGANISATIONS,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| organisations.update(cx, |live, cx| live.reload(cx)),
            |items| {
                let rows = items
                    .iter()
                    .map(|item| {
                        let navigate = navigate.clone();
                        let route = Route::Organisation(item.id);
                        ListRow {
                            main: item.name.clone(),
                            beside: words::row_detail(item),
                            name: words::row_name(item),
                            current: false,
                            actions: vec![kit::action(
                                ElementId::Name(format!("open-{}", item.id).into()),
                                words::OPEN,
                                Some(words::open(&item.name)),
                                true,
                                move |_, window, cx| navigate(route, window, cx),
                            )
                            .into_any_element()],
                        }
                    })
                    .collect();
                kit::rows("organisations", words::LIST, rows, cx).into_any_element()
            },
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w_128()
            .when(operator, |this| {
                this.child(kit::action(
                    "new-organisation",
                    words::NEW,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create(window, cx)),
                ))
            })
            .child(list)
            .into_any_element()
    }
}
