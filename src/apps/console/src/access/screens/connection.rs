//! The Connection screen: where the Console is signed in, signing in and out,
//! the profiles and setting up an account.

use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, Context, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
};

use crate::{
    api::Session,
    kit::{self, Field, ListRow},
    model::{
        errors::Wording,
        forms,
        session::{Attempt, ProfileRow},
        text,
    },
};

pub struct ConnectionScreen {
    session: Entity<Session>,
    account_id: Field,
    password: Field,
    profile_name: Field,
    address: Field,
    ca_certificate: Field,
    credential: Field,
    display_name: Field,
    new_password: Field,
    repeated: Field,
    /// What a form refused before sending anything. The next attempt clears it.
    refused: Option<Wording>,
    /// Whether the form for a new profile is open.
    adding: bool,
    /// Whether the form for a new account is open.
    setting_up: bool,
    /// The profile whose removal waits for the person to confirm it.
    removing: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl ConnectionScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let field = |id, label, secret, window: &mut Window, cx: &mut Context<Self>| {
            Field::new(id, label, secret, window, cx)
        };
        let account_id = field("account-id", text::ACCOUNT_ID, false, window, cx);
        let password = field("password", text::PASSWORD, true, window, cx);
        let profile_name = field("profile-name", text::PROFILE_NAME, false, window, cx);
        let address = field("address", text::ADDRESS, false, window, cx);
        let ca_certificate = field(
            "ca-certificate",
            text::CA_CERTIFICATE_FILE,
            false,
            window,
            cx,
        );
        let credential = field("setup-credential", text::SETUP_CREDENTIAL, true, window, cx);
        let display_name = field("display-name", text::DISPLAY_NAME, false, window, cx);
        let new_password = field("new-password", text::NEW_PASSWORD, true, window, cx);
        let repeated = field("repeated-password", text::REPEAT_PASSWORD, true, window, cx);
        // Enter submits the form that the field is in.
        let mut subscriptions = vec![cx.observe(&session, |this, _, cx| this.session_changed(cx))];
        for field in [&account_id, &password] {
            subscriptions
                .push(field.on_submit(window, cx, |this, window, cx| this.sign_in(window, cx)));
        }
        for field in [&profile_name, &address, &ca_certificate] {
            subscriptions.push(field.on_submit(window, cx, |this, _, cx| this.add_profile(cx)));
        }
        for field in [&credential, &display_name, &new_password, &repeated] {
            subscriptions
                .push(field.on_submit(window, cx, |this, window, cx| this.set_up(window, cx)));
        }
        Self {
            session,
            account_id,
            password,
            profile_name,
            address,
            ca_certificate,
            credential,
            display_name,
            new_password,
            repeated,
            refused: None,
            adding: false,
            setting_up: false,
            removing: None,
            _subscriptions: subscriptions,
        }
    }

    /// The account ID and password of the sign-in form.
    pub fn sign_in_fields(&self) -> [Field; 2] {
        [self.account_id.clone(), self.password.clone()]
    }

    /// The new profile's name, address and certificate authority.
    pub fn profile_fields(&self) -> [Field; 3] {
        [
            self.profile_name.clone(),
            self.address.clone(),
            self.ca_certificate.clone(),
        ]
    }

    /// The setup credential, name, password and its repetition.
    pub fn setup_fields(&self) -> [Field; 4] {
        [
            self.credential.clone(),
            self.display_name.clone(),
            self.new_password.clone(),
            self.repeated.clone(),
        ]
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        // A new profile was saved and is in use: its form is done.
        if self.adding
            && !session.attempt().is_sending()
            && session.profile() == Some(self.profile_name.value(cx).trim())
        {
            self.adding = false;
        }
        if session.state().me().is_some() {
            self.setting_up = false;
        }
        cx.notify();
    }

    /// Signs in with the account ID and password in the form. The password is
    /// cleared at once, whatever happens next.
    pub fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let account_id = forms::account_id(&self.account_id.value(cx));
        let password = self.password.value(cx);
        self.password.clear(window, cx);
        self.refused = None;
        match account_id {
            Ok(account_id) => self.session.update(cx, |session, cx| {
                session.sign_in(account_id, password, cx);
            }),
            Err(wording) => self.refused = Some(wording),
        }
        cx.notify();
    }

    fn add_profile(&mut self, cx: &mut Context<Self>) {
        let [name, address, ca_certificate] = self.profile_fields().map(|field| field.value(cx));
        self.refused = None;
        self.session.update(cx, |session, cx| {
            session.add_profile(name, address, ca_certificate, cx);
        });
        cx.notify();
    }

    /// Sets up an account with the setup form. Its secrets are cleared at
    /// once, whatever happens next.
    pub fn set_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let [credential, display_name, password, repeated] =
            self.setup_fields().map(|field| field.value(cx));
        for field in [&self.credential, &self.new_password, &self.repeated] {
            field.clear(window, cx);
        }
        self.refused = None;
        match forms::new_account(&display_name, &password, &repeated) {
            Ok(()) => self.session.update(cx, |session, cx| {
                session.set_up(credential, display_name, password, cx);
            }),
            Err(wording) => self.refused = Some(wording),
        }
        cx.notify();
    }

    fn problem(&self, cx: &App) -> Option<Wording> {
        self.refused
            .clone()
            .or_else(|| match self.session.read(cx).attempt() {
                Attempt::Failed(wording) => Some(wording.clone()),
                _ => None,
            })
    }

    fn sign_in_form(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let form = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.account_id.render(cx))
            .child(self.password.render(cx))
            .child(kit::action(
                "sign-in",
                if sending {
                    text::SIGNING_IN
                } else {
                    text::SIGN_IN
                },
                None,
                !sending,
                cx.listener(|this, _, window, cx| this.sign_in(window, cx)),
            ));
        kit::section("sign-in-form", text::SIGN_IN_SECTION, form, cx).into_any_element()
    }

    fn profiles(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<ProfileRow> = self.session.read(cx).profiles().to_vec();
        let list = if rows.is_empty() {
            kit::paragraphs("no-profiles", vec![text::NO_PROFILES.into()], cx).into_any_element()
        } else {
            let rows = rows
                .iter()
                .enumerate()
                .map(|(index, row)| self.profile_row(index, row, sending, cx))
                .collect();
            kit::rows("profile-list", text::PROFILES_SECTION, rows, cx).into_any_element()
        };
        let confirm = self.removing.as_ref().and_then(|name| {
            let row = rows.iter().find(|row| &row.name == name)?;
            let removing = row.name.clone();
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(kit::paragraphs("confirm", text::confirm_removal(row), cx))
                    .child(kit::row(
                        "confirm-actions",
                        vec![
                            kit::action(
                                "confirm-remove",
                                text::REMOVE,
                                Some(text::remove_profile(&row.name)),
                                !sending,
                                cx.listener(move |this, _, _, cx| {
                                    this.removing = None;
                                    let name = removing.clone();
                                    this.session.update(cx, |session, cx| {
                                        session.remove_profile(&name, cx);
                                    });
                                }),
                            )
                            .into_any_element(),
                            kit::action(
                                "cancel-remove",
                                text::CANCEL,
                                None,
                                true,
                                cx.listener(|this, _, _, cx| {
                                    this.removing = None;
                                    cx.notify();
                                }),
                            )
                            .into_any_element(),
                        ],
                    )),
            )
        });
        let add = if self.adding {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .children(self.profile_fields().map(|field| field.render(cx)))
                .child(kit::row(
                    "add-actions",
                    vec![
                        kit::action(
                            "save-profile",
                            text::SAVE_PROFILE,
                            None,
                            !sending,
                            cx.listener(|this, _, _, cx| this.add_profile(cx)),
                        )
                        .into_any_element(),
                        kit::action(
                            "cancel-profile",
                            text::CANCEL,
                            None,
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.adding = false;
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                    ],
                ))
                .into_any_element()
        } else {
            kit::action(
                "add-profile",
                text::ADD_PROFILE,
                None,
                true,
                cx.listener(|this, _, window, cx| {
                    this.adding = true;
                    this.profile_name.focus(window, cx);
                    cx.notify();
                }),
            )
            .into_any_element()
        };
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(list)
            .children(confirm)
            .child(add);
        kit::section("profiles", text::PROFILES_SECTION, content, cx).into_any_element()
    }

    fn profile_row(
        &self,
        index: usize,
        row: &ProfileRow,
        sending: bool,
        cx: &mut Context<Self>,
    ) -> ListRow {
        let mut actions = Vec::new();
        if !row.current {
            let name = row.name.clone();
            actions.push(
                kit::action(
                    ("use", index),
                    text::USE,
                    Some(text::use_profile(&row.name)),
                    !sending,
                    cx.listener(move |this, _, _, cx| {
                        this.removing = None;
                        this.session
                            .update(cx, |session, cx| session.choose_profile(&name, cx));
                    }),
                )
                .into_any_element(),
            );
        }
        let name = row.name.clone();
        actions.push(
            kit::action(
                ("remove", index),
                text::REMOVE,
                Some(text::remove_profile(&row.name)),
                !sending,
                cx.listener(move |this, _, _, cx| {
                    this.removing = Some(name.clone());
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
        ListRow {
            main: row.name.clone(),
            beside: text::profile_detail(row),
            name: text::profile_row(row),
            current: row.current,
            actions,
        }
    }

    fn setup_form(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let content = if self.setting_up {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::paragraphs(
                    "setup-intro",
                    vec![text::SETUP_INTRO.into()],
                    cx,
                ))
                .children(self.setup_fields().map(|field| field.render(cx)))
                .child(kit::row(
                    "setup-actions",
                    vec![
                        kit::action(
                            "set-up",
                            text::SET_UP,
                            None,
                            !sending,
                            cx.listener(|this, _, window, cx| this.set_up(window, cx)),
                        )
                        .into_any_element(),
                        kit::action(
                            "cancel-setup",
                            text::CANCEL,
                            None,
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.setting_up = false;
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                    ],
                ))
                .into_any_element()
        } else {
            kit::action(
                "open-setup",
                text::SETUP_SECTION,
                None,
                true,
                cx.listener(|this, _, window, cx| {
                    this.setting_up = true;
                    this.credential.focus(window, cx);
                    cx.notify();
                }),
            )
            .into_any_element()
        };
        kit::section("setup", text::SETUP_SECTION, content, cx).into_any_element()
    }
}

impl Render for ConnectionScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let state = session.state().clone();
        let paragraphs = text::connection(&state, session.address(), session.profile());
        let new_account = session.new_account();
        let sending = session.attempt().is_sending();
        let uses_profiles = session.uses_profiles();
        let problem = self.problem(cx);
        let signed_in = state.me().is_some();
        let can_sign_in = state.can_sign_in();
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(kit::paragraphs("connection", paragraphs, cx))
            .when_some(new_account, |this, account_id| {
                this.child(kit::paragraphs(
                    "new-account",
                    text::new_account(&account_id),
                    cx,
                ))
            })
            .when_some(problem, |this, wording| {
                this.child(kit::paragraphs(
                    "problem",
                    text::wording_paragraphs(&wording),
                    cx,
                ))
                .child(kit::announcement("problem-said", wording.what.to_string()))
            })
            .when(signed_in, |this| {
                this.child(kit::action(
                    "sign-out",
                    if sending {
                        text::SIGNING_OUT
                    } else {
                        text::SIGN_OUT
                    },
                    None,
                    !sending,
                    cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |session, cx| session.sign_out(cx));
                    }),
                ))
            })
            .when(can_sign_in, |this| {
                this.child(self.sign_in_form(sending, cx))
            })
            .when(state.can_retry(), |this| {
                this.child(kit::button(
                    "try-again",
                    text::TRY_AGAIN,
                    cx.listener(|this, _, _, cx| {
                        this.session
                            .update(cx, |session, cx| session.retry_connection(cx));
                    }),
                ))
            })
            .when(uses_profiles, |this| this.child(self.profiles(sending, cx)))
            .when(can_sign_in, |this| this.child(self.setup_form(sending, cx)))
    }
}
