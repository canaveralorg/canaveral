//! One organisation, reached from the list: its details, and for an owner its
//! members, their setup credentials and the audit of those credentials. An
//! operator issues the first owner's setup credential here.

use std::rc::Rc;

use canaveral_sdk::{
    types::{Id, Organisation, OrganisationMember, OrganisationRole, OwnerSetup, SetupAudit},
    Secret,
};
use gpui_kit::{
    div, prelude::FluentBuilder as _, App, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, MutationId, Session},
    kit::{self, ListRow},
    model::{
        errors::{self, Wording},
        format, text,
        text::{members as words, organisations},
    },
};

use super::change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Done, Form, Values};

/// What only an owner of the organisation reads, made once one is signed in
/// and the organisation has been read.
struct Owner {
    members: Entity<Live<Vec<OrganisationMember>>>,
    audit: Entity<Live<Vec<SetupAudit>>>,
    _observing: [Subscription; 2],
}

/// Opens a dialog about one member.
type MemberDialog =
    fn(&mut OrganisationScreen, &OrganisationMember, &mut Window, &mut Context<OrganisationScreen>);

pub struct OrganisationScreen {
    id: Id,
    session: Entity<Session>,
    organisation: Entity<Live<Organisation>>,
    owner: Option<Owner>,
    /// The setup credential of the audit whose details are open.
    record: Option<(Id, Entity<Live<SetupAudit>>, Subscription)>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl OrganisationScreen {
    pub fn new(id: Id, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisation = live::organisation(id, cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
                cx.observe(&organisation, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
            ],
            id,
            session,
            organisation,
            owner: None,
            record: None,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn organisation(&self) -> &Entity<Live<Organisation>> {
        &self.organisation
    }

    /// The members, while an owner of the organisation is signed in.
    pub fn members(&self) -> Option<&Entity<Live<Vec<OrganisationMember>>>> {
        self.owner.as_ref().map(|owner| &owner.members)
    }

    /// The setup audit, while an owner of the organisation is signed in.
    pub fn audit(&self) -> Option<&Entity<Live<Vec<SetupAudit>>>> {
        self.owner.as_ref().map(|owner| &owner.audit)
    }

    /// The details of the setup credential that are open.
    pub fn record(&self) -> Option<&Entity<Live<SetupAudit>>> {
        self.record.as_ref().map(|(_, record, _)| record)
    }

    /// The dialog that changes something, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Whether the signed-in account owns this organisation.
    fn is_owner(&self, cx: &App) -> bool {
        self.session.read(cx).state().me().is_some_and(|me| {
            me.memberships.iter().any(|membership| {
                membership.organisation_id == self.id && membership.role == OrganisationRole::Owner
            })
        })
    }

    /// Reads the members and the audit once an owner is signed in and the
    /// organisation has been read: the API lets only an owner read them, so
    /// nothing is read for anyone else. Someone who is not an owner drops
    /// them, so no owner's data stays behind.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.session.read(cx).state().me().is_none() {
            return;
        }
        if !self.is_owner(cx) {
            self.owner = None;
            self.record = None;
            return;
        }
        if self.owner.is_some() || self.organisation.read(cx).state().loaded().is_none() {
            return;
        }
        let members = live::organisation_members(self.id, cx);
        let audit = live::setup_audit(self.id, cx);
        self.owner = Some(Owner {
            _observing: [
                cx.observe(&members, |_, _, cx| cx.notify()),
                cx.observe(&audit, |_, _, cx| cx.notify()),
            ],
            members,
            audit,
        });
    }

    /// Reads again what a change to the members can change: the members, the
    /// audit, the organisation's counts and the signed-in account's own
    /// memberships.
    fn reload(&self) -> Rc<dyn Fn(&mut App)> {
        let organisation = self.organisation.clone();
        let reads = self
            .owner
            .as_ref()
            .map(|owner| (owner.members.clone(), owner.audit.clone()));
        let session = self.session.clone();
        Rc::new(move |cx| {
            organisation.update(cx, |live, cx| live.reload(cx));
            if let Some((members, audit)) = &reads {
                members.update(cx, |live, cx| live.reload(cx));
                audit.update(cx, |live, cx| live.reload(cx));
            }
            session.update(cx, |session, cx| session.refresh_me(cx));
        })
    }

    fn open(
        &mut self,
        change: Change,
        form: Form,
        on_done: Option<Done>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dialog = change_dialog::open_form(change, form, on_done, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens a dialog whose change issues a setup credential, shown once when
    /// it is done.
    fn open_revealing(
        &mut self,
        (title, intro, submit): (&'static str, &'static str, &'static str),
        form: Form,
        send: impl Fn(&Values, &mut App) -> Result<(MutationId, Secret), Wording> + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (send, shown) = change_dialog::revealing(words::SETUP_CREDENTIAL, send);
        let change = Change::new(title, intro, Vec::new(), submit, send);
        self.open(change, form, Some(shown), window, cx);
    }

    /// Opens the dialog that adds a member with a setup credential.
    pub fn add_member(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (id, reload) = (self.id, self.reload());
        let form = Form {
            choices: vec![role_choice(None)],
            ..Form::default()
        };
        self.open_revealing(
            (words::ADD, words::ADD_INTRO, words::ADD_SUBMIT),
            form,
            move |values, cx| {
                let role = chosen_role(values)?;
                let reload = reload.clone();
                api::add_member(id, role, move |cx| reload(cx), cx)
            },
            window,
            cx,
        );
    }

    /// Opens the dialog that changes a member's role.
    pub fn change_role(
        &mut self,
        member: &OrganisationMember,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, reload) = (self.id, self.reload());
        let (member_id, version) = (member.id, member.version);
        let current = words::ROLES.iter().position(|role| *role == member.role);
        let change = Change {
            describe: errors::describe_member_change,
            ..Change::new(
                words::CHANGE_ROLE,
                words::CHANGE_ROLE_INTRO,
                Vec::new(),
                words::SAVE,
                Box::new(move |values, cx| {
                    let role = chosen_role(values)?;
                    let reload = reload.clone();
                    api::change_member_role(id, member_id, version, role, move |cx| reload(cx), cx)
                }),
            )
        };
        let form = Form {
            choices: vec![role_choice(current)],
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that removes a member, which says what that means.
    pub fn remove(
        &mut self,
        member: &OrganisationMember,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, reload) = (self.id, self.reload());
        let (member_id, version) = (member.id, member.version);
        let change = Change {
            describe: errors::describe_member_change,
            ..Change::new(
                words::REMOVE_TITLE,
                words::REMOVE_INTRO,
                Vec::new(),
                words::REMOVE_SUBMIT,
                Box::new(move |_, cx| {
                    let reload = reload.clone();
                    api::remove_member(id, member_id, version, move |cx| reload(cx), cx)
                }),
            )
        };
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that issues a new setup credential to a member whose
    /// setup is pending.
    pub fn new_setup(
        &mut self,
        member: &OrganisationMember,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, reload) = (self.id, self.reload());
        let member_id = member.id;
        self.open_revealing(
            (words::NEW_SETUP, words::NEW_SETUP_INTRO, words::ISSUE),
            Form::default(),
            move |_, cx| {
                let reload = reload.clone();
                api::issue_setup(id, member_id, move |cx| reload(cx), cx)
            },
            window,
            cx,
        );
    }

    /// Opens the dialog that issues the first owner's setup credential, for
    /// an operator.
    pub fn first_owner_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (id, reload) = (self.id, self.reload());
        self.open_revealing(
            (
                words::FIRST_OWNER_SETUP,
                words::FIRST_OWNER_SETUP_INTRO,
                words::ISSUE,
            ),
            Form::default(),
            move |_, cx| {
                let reload = reload.clone();
                api::issue_first_owner_setup(id, move |cx| reload(cx), cx)
            },
            window,
            cx,
        );
    }

    /// Opens the details of one setup credential of the audit:
    /// `getSetupAudit`.
    pub fn show_record(&mut self, setup: Id, cx: &mut Context<Self>) {
        if self
            .record
            .as_ref()
            .is_some_and(|(kept, ..)| *kept == setup)
        {
            return;
        }
        let record = live::setup_audit_record(self.id, setup, cx);
        let observing = cx.observe(&record, |_, _, cx| cx.notify());
        self.record = Some((setup, record, observing));
        cx.notify();
    }

    fn details(&self, operator: bool, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let organisation = self.organisation.clone();
        let pending = self
            .organisation
            .read(cx)
            .state()
            .loaded()
            .is_some_and(|organisation| organisation.owner_setup == OwnerSetup::Pending);
        let details = kit::live(
            "organisation-data",
            self.organisation.read(cx).state(),
            kit::LiveText {
                loading: organisations::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| organisation.update(cx, |live, cx| live.reload(cx)),
            |organisation| {
                kit::fields(
                    "organisation-fields",
                    vec![
                        (text::NAME, organisation.name.clone()),
                        (
                            organisations::STATE,
                            organisations::state(&organisation.state).into(),
                        ),
                        (
                            organisations::OWNER_SETUP,
                            organisations::owner_setup(&organisation.owner_setup).into(),
                        ),
                        (
                            organisations::MEMBERS,
                            organisation.member_count.to_string(),
                        ),
                        (
                            organisations::PROJECTS,
                            organisation.project_count.to_string(),
                        ),
                        (text::CREATED, format::date(organisation.created_at)),
                        (organisations::ORGANISATION_ID, organisation.id.to_string()),
                    ],
                    cx,
                )
                .into_any_element()
            },
            cx,
        );
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(details)
            // Only an operator issues the first owner's setup, and only while
            // the organisation has none.
            .when(operator && pending, |this| {
                this.child(kit::action(
                    "first-owner-setup",
                    words::FIRST_OWNER_SETUP,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.first_owner_setup(window, cx)),
                ))
            });
        kit::section("organisation", organisations::DETAILS_SECTION, content, cx).into_any_element()
    }

    fn members_section(&self, owner: &Owner, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let members = owner.members.clone();
        let this = cx.entity().downgrade();
        let list = kit::live(
            "members-data",
            owner.members.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| members.update(cx, |live, cx| live.reload(cx)),
            |members| {
                let rows = members
                    .iter()
                    .map(|member| {
                        let mut actions = vec![
                            member_action(
                                &this,
                                "change-role",
                                words::CHANGE_ROLE,
                                words::change_role_name(member),
                                member,
                                Self::change_role,
                            ),
                            member_action(
                                &this,
                                "remove",
                                words::REMOVE,
                                words::remove_name(member),
                                member,
                                Self::remove,
                            ),
                        ];
                        if words::pending(member) {
                            actions.push(member_action(
                                &this,
                                "new-setup",
                                words::NEW_SETUP,
                                words::new_setup_name(member),
                                member,
                                Self::new_setup,
                            ));
                        }
                        ListRow {
                            main: words::name(member),
                            beside: words::row_detail(member),
                            name: words::row_name(member),
                            current: false,
                            actions,
                        }
                    })
                    .collect();
                kit::rows("members", words::LIST, rows, cx).into_any_element()
            },
            cx,
        );
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::action(
                "add-member",
                words::ADD,
                None,
                true,
                cx.listener(|this, _, window, cx| this.add_member(window, cx)),
            ))
            .child(list);
        kit::section("members-section", words::SECTION, content, cx).into_any_element()
    }

    fn audit_section(&self, owner: &Owner, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let audit = owner.audit.clone();
        let known: Vec<_> = owner
            .members
            .read(cx)
            .state()
            .loaded()
            .cloned()
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let list = kit::live(
            "audit-data",
            owner.audit.read(cx).state(),
            kit::LiveText {
                loading: words::AUDIT_LOADING,
                empty: vec![words::AUDIT_EMPTY.into()],
            },
            move |_, _, cx| audit.update(cx, |live, cx| live.reload(cx)),
            |records| {
                let rows = records
                    .iter()
                    .map(|record| {
                        let this = this.clone();
                        let setup = record.id;
                        ListRow {
                            main: words::audit_for(record, &known),
                            beside: words::audit_detail(record, &known),
                            name: words::audit_row(record, &known),
                            current: false,
                            actions: vec![kit::action(
                                ElementId::Name(format!("audit-details-{setup}").into()),
                                words::AUDIT_DETAILS,
                                Some(words::audit_details_name(record, &known)),
                                true,
                                move |_, _, cx| {
                                    let _ = this.update(cx, |this, cx| this.show_record(setup, cx));
                                },
                            )
                            .into_any_element()],
                        }
                    })
                    .collect();
                kit::rows("audit", words::AUDIT_LIST, rows, cx).into_any_element()
            },
            cx,
        );
        let record = self.record.as_ref().map(|(_, record, _)| {
            let reload = record.clone();
            kit::section(
                "audit-record",
                words::AUDIT_RECORD_SECTION,
                kit::live(
                    "audit-record-data",
                    record.read(cx).state(),
                    kit::LiveText {
                        loading: words::AUDIT_RECORD_LOADING,
                        empty: Vec::new(),
                    },
                    move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                    |record| {
                        let mut fields = vec![
                            (words::ISSUED_FOR, words::audit_for(record, &known)),
                            (words::ISSUED_BY, words::audit_by(record, &known)),
                            (words::ISSUED, format::moment(record.created_at)),
                            (words::EXPIRES, format::moment(record.expires_at)),
                            (words::OUTCOME, words::outcome(record, &known)),
                        ];
                        if let Some(note) = &record.note {
                            fields.push((words::NOTE, note.clone()));
                        }
                        fields.push((words::SETUP_ID, record.id.to_string()));
                        kit::fields("audit-record-fields", fields, cx).into_any_element()
                    },
                    cx,
                ),
                cx,
            )
            .into_any_element()
        });
        let content = div().flex().flex_col().gap_3().child(list).children(record);
        kit::section("audit-section", words::AUDIT_SECTION, content, cx).into_any_element()
    }
}

/// The choice of a role in the organisation, with `current` chosen.
fn role_choice(current: Option<usize>) -> ChoiceSpec {
    ChoiceSpec {
        id: "organisation-role",
        name: words::ROLE,
        options: words::ROLES
            .iter()
            .map(|role| {
                (
                    format!("organisation-role-{}", role.as_str()),
                    words::role(role).to_owned(),
                )
            })
            .collect(),
        selected: current,
    }
}

fn chosen_role(values: &Values) -> Result<OrganisationRole, Wording> {
    values.choices[0]
        .and_then(|index| words::ROLES.get(index).cloned())
        .ok_or(errors::CHOICE_MISSING)
}

/// A button of a member's row that opens a dialog about them.
fn member_action(
    screen: &WeakEntity<OrganisationScreen>,
    id: &str,
    label: &'static str,
    name: String,
    member: &OrganisationMember,
    open: MemberDialog,
) -> gpui_kit::AnyElement {
    let screen = screen.clone();
    let member = member.clone();
    kit::action(
        ElementId::Name(format!("{id}-{}", member.id).into()),
        label,
        Some(name),
        true,
        move |_, window, cx| {
            let _ = screen.update(cx, |screen, cx| open(screen, &member, window, cx));
        },
    )
    .into_any_element()
}

impl Render for OrganisationScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        let operator = me.account.operator;
        let details = self.details(operator, cx);
        let rest: Vec<gpui_kit::AnyElement> = match self.owner.as_ref() {
            Some(owner) => vec![
                self.members_section(owner, cx),
                self.audit_section(owner, cx),
            ],
            // An owner's reads start once the organisation has been read.
            None if self.is_owner(cx) => Vec::new(),
            None => vec![kit::section(
                "members-section",
                words::SECTION,
                kit::paragraphs("owners-only", vec![words::OWNERS_ONLY.into()], cx),
                cx,
            )
            .into_any_element()],
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(details)
            .children(rest)
            .into_any_element()
    }
}
