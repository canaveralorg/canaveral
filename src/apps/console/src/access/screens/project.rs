//! One project, reached from the Projects screen: its details, rename and
//! deletion, who has access to it and in which role, and its keys.

use std::rc::Rc;

use canaveral_sdk::types::{
    GrantCandidate, Id, KeyAction, Project, ProjectKey, ProjectMember, ProjectRole,
};
use gpui_kit::{
    div, prelude::FluentBuilder as _, App, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, ListRow},
    model::{
        errors::{self, Wording},
        format,
        route::Route,
        text,
        text::projects as words,
    },
};

use super::{
    change_dialog::{
        self, Change, ChangeDialog, CheckSpec, ChoiceSpec, Done, FieldSpec, Form, Values,
    },
    Navigate,
};

pub struct ProjectScreen {
    organisation: Id,
    id: Id,
    session: Entity<Session>,
    project: Entity<Live<Project>>,
    members: Entity<Live<Vec<ProjectMember>>>,
    candidates: Entity<Live<Vec<GrantCandidate>>>,
    keys: Entity<Live<Vec<ProjectKey>>>,
    /// The key whose details are open.
    key: Option<(Id, Entity<Live<ProjectKey>>, Subscription)>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 5],
}

/// Opens a dialog about one person's access.
type MemberDialog =
    fn(&mut ProjectScreen, &ProjectMember, &mut Window, &mut Context<ProjectScreen>);

impl ProjectScreen {
    pub fn new(organisation: Id, id: Id, navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let project = live::project(organisation, id, cx);
        let members = live::project_members(organisation, id, cx);
        let candidates = live::grant_candidates(organisation, id, cx);
        let keys = live::project_keys(organisation, id, cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&project, |_, _, cx| cx.notify()),
                cx.observe(&members, |_, _, cx| cx.notify()),
                cx.observe(&candidates, |_, _, cx| cx.notify()),
                cx.observe(&keys, |_, _, cx| cx.notify()),
            ],
            organisation,
            id,
            session,
            project,
            members,
            candidates,
            keys,
            key: None,
            navigate,
            dialog: None,
        }
    }

    pub fn project(&self) -> &Entity<Live<Project>> {
        &self.project
    }

    pub fn members(&self) -> &Entity<Live<Vec<ProjectMember>>> {
        &self.members
    }

    pub fn keys(&self) -> &Entity<Live<Vec<ProjectKey>>> {
        &self.keys
    }

    /// The details of the key that are open.
    pub fn key(&self) -> Option<&Entity<Live<ProjectKey>>> {
        self.key.as_ref().map(|(_, key, _)| key)
    }

    /// The dialog that changes something, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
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

    /// Reads the project again, and the list it is in.
    fn reload_project(&self) -> Rc<dyn Fn(&mut App)> {
        let (organisation, project) = (self.organisation, self.project.clone());
        Rc::new(move |cx| {
            project.update(cx, |live, cx| live.reload(cx));
            live::reload_projects(organisation, cx);
        })
    }

    /// Reads again who has access, and who can get it.
    fn reload_access(&self) -> Rc<dyn Fn(&mut App)> {
        let (members, candidates) = (self.members.clone(), self.candidates.clone());
        Rc::new(move |cx| {
            members.update(cx, |live, cx| live.reload(cx));
            candidates.update(cx, |live, cx| live.reload(cx));
        })
    }

    /// Reads the keys again.
    fn reload_keys(&self) -> Rc<dyn Fn(&mut App)> {
        let keys = self.keys.clone();
        Rc::new(move |cx| keys.update(cx, |live, cx| live.reload(cx)))
    }

    /// The project's version, once it has been read.
    fn version(&self, cx: &App) -> Option<(String, u64)> {
        let project = self.project.read(cx).state().loaded()?;
        Some((project.name.clone(), project.version))
    }

    /// Opens the dialog that renames the project.
    pub fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, version)) = self.version(cx) else {
            return;
        };
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_project());
        let change = Change::new(
            words::RENAME,
            words::RENAME_INTRO,
            vec![FieldSpec {
                id: "project-name",
                label: text::NAME,
                secret: false,
                value: name,
            }],
            words::SAVE,
            Box::new(move |values, cx| {
                let reload = reload.clone();
                api::rename_project(
                    organisation,
                    id,
                    version,
                    &values.text[0],
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that deletes the project. Once it is done, the
    /// Console goes back to the projects.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, version)) = self.version(cx) else {
            return;
        };
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_project());
        let navigate = self.navigate.clone();
        let change = Change {
            describe: errors::describe_project_deletion,
            ..Change::new(
                words::DELETE_TITLE,
                words::DELETE_INTRO,
                Vec::new(),
                words::DELETE_SUBMIT,
                Box::new(move |_, cx| {
                    let reload = reload.clone();
                    api::delete_project(organisation, id, version, move |cx| reload(cx), cx)
                }),
            )
        };
        let back: Done = Box::new(move |window, cx| navigate(Route::Projects, window, cx));
        self.open(change, Form::default(), Some(back), window, cx);
    }

    /// Opens the dialog that gives a member of the organisation access.
    pub fn grant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(candidates) = self.candidates.read(cx).state().loaded().cloned() else {
            return;
        };
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_access());
        let ids: Vec<_> = candidates
            .iter()
            .map(|candidate| candidate.membership_id)
            .collect();
        let form = Form {
            choices: vec![
                ChoiceSpec {
                    id: "grant-candidate",
                    name: words::MEMBER,
                    options: candidates
                        .iter()
                        .map(|candidate| {
                            (
                                format!("candidate-{}", candidate.membership_id),
                                words::candidate(candidate),
                            )
                        })
                        .collect(),
                    selected: None,
                },
                role_choice(None),
            ],
            ..Form::default()
        };
        let change = Change::new(
            words::GRANT,
            words::ROLE_INTRO,
            Vec::new(),
            words::GRANT,
            Box::new(move |values, cx| {
                let member = values.choices[0]
                    .and_then(|index| ids.get(index).copied())
                    .ok_or(errors::CHOICE_MISSING)?;
                let role = chosen_role(values, 1)?;
                let reload = reload.clone();
                api::grant_access(organisation, id, member, role, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that changes someone's role in the project.
    pub fn change_role(
        &mut self,
        member: &ProjectMember,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_access());
        let (member_id, version) = (member.id, member.version);
        let current = words::ASSIGNABLE_ROLES
            .iter()
            .position(|role| *role == member.role);
        let change = Change {
            describe: errors::describe_project_access_change,
            ..Change::new(
                words::CHANGE_ROLE,
                words::ROLE_INTRO,
                Vec::new(),
                words::SAVE,
                Box::new(move |values, cx| {
                    let role = chosen_role(values, 0)?;
                    let reload = reload.clone();
                    api::change_access_role(
                        organisation,
                        id,
                        member_id,
                        version,
                        role,
                        move |cx| reload(cx),
                        cx,
                    )
                }),
            )
        };
        let form = Form {
            choices: vec![role_choice(current)],
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that takes someone's access away.
    pub fn remove(&mut self, member: &ProjectMember, window: &mut Window, cx: &mut Context<Self>) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_access());
        let (member_id, version) = (member.id, member.version);
        let change = Change {
            describe: errors::describe_project_access_change,
            ..Change::new(
                words::REMOVE_TITLE,
                words::REMOVE_INTRO,
                Vec::new(),
                words::REMOVE_SUBMIT,
                Box::new(move |_, cx| {
                    let reload = reload.clone();
                    api::remove_access(
                        organisation,
                        id,
                        member_id,
                        version,
                        move |cx| reload(cx),
                        cx,
                    )
                }),
            )
        };
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that creates a key, which shows it once after the
    /// installation has registered it.
    pub fn new_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_keys());
        let form = Form {
            checks: (
                words::KEY_ACTIONS,
                words::ACTIONS
                    .iter()
                    .zip([
                        "key-may-read",
                        "key-may-use-ephemeral",
                        "key-may-write-permanent",
                    ])
                    .map(|(action, id)| CheckSpec {
                        id,
                        label: words::action(action),
                        checked: false,
                    })
                    .collect(),
            ),
            ..Form::default()
        };
        let (send, shown) = change_dialog::revealing(words::KEY_SHOWN, move |values, cx| {
            let actions: Vec<KeyAction> = words::ACTIONS
                .iter()
                .zip(&values.checks)
                .filter(|(_, checked)| **checked)
                .map(|(action, _)| action.clone())
                .collect();
            let reload = reload.clone();
            api::create_key(
                organisation,
                id,
                &values.text[0],
                actions,
                move |cx| reload(cx),
                cx,
            )
        });
        let change = Change::new(
            words::NEW_KEY,
            words::NEW_KEY_INTRO,
            vec![FieldSpec {
                id: "key-name",
                label: words::KEY_NAME,
                secret: false,
                value: String::new(),
            }],
            words::KEY_CREATE,
            send,
        );
        self.open(change, form, Some(shown), window, cx);
    }

    /// Opens the dialog that revokes a key, which says that programs using
    /// it stop working.
    pub fn revoke(&mut self, key: &ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_keys());
        let (key_id, version) = (key.id, key.version);
        let shown = self
            .key
            .as_ref()
            .filter(|(kept, ..)| *kept == key_id)
            .map(|(_, live, _)| live.clone());
        let change = Change::new(
            words::REVOKE_TITLE,
            words::REVOKE_INTRO,
            Vec::new(),
            words::REVOKE_SUBMIT,
            Box::new(move |_, cx| {
                let (reload, shown) = (reload.clone(), shown.clone());
                api::revoke_key(
                    organisation,
                    id,
                    key_id,
                    version,
                    move |cx| {
                        reload(cx);
                        if let Some(shown) = &shown {
                            shown.update(cx, |live, cx| live.reload(cx));
                        }
                    },
                    cx,
                )
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the details of a key: `getProjectKey`.
    pub fn show_key(&mut self, key: Id, cx: &mut Context<Self>) {
        if self.key.as_ref().is_some_and(|(kept, ..)| *kept == key) {
            return;
        }
        let live = live::project_key(self.organisation, self.id, key, cx);
        let observing = cx.observe(&live, |_, _, cx| cx.notify());
        self.key = Some((key, live, observing));
        cx.notify();
    }

    fn details(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let project = self.project.clone();
        let loaded = self.project.read(cx).state().loaded().is_some();
        let details = kit::live(
            "project-data",
            self.project.read(cx).state(),
            kit::LiveText {
                loading: words::PROJECT_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| project.update(cx, |live, cx| live.reload(cx)),
            |project| {
                kit::fields(
                    "project-fields",
                    vec![
                        (text::NAME, project.name.clone()),
                        (text::CREATED, format::date(project.created_at)),
                        (words::PROJECT_ID, project.id.to_string()),
                        (
                            words::ORGANISATION_ID,
                            project.project.organisation_id.to_string(),
                        ),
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
            .when(loaded, |this| {
                this.child(kit::row(
                    "project-actions",
                    vec![
                        kit::action(
                            "rename-project",
                            words::RENAME,
                            None,
                            true,
                            cx.listener(|this, _, window, cx| this.rename(window, cx)),
                        )
                        .into_any_element(),
                        kit::action(
                            "delete-project",
                            words::DELETE,
                            None,
                            true,
                            cx.listener(|this, _, window, cx| this.delete(window, cx)),
                        )
                        .into_any_element(),
                    ],
                ))
            });
        kit::section("project", words::DETAILS_SECTION, content, cx).into_any_element()
    }

    fn access(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let members = self.members.clone();
        let this = cx.entity().downgrade();
        let list = kit::live(
            "grants-data",
            self.members.read(cx).state(),
            kit::LiveText {
                loading: words::GRANTS_LOADING,
                empty: vec![words::GRANTS_EMPTY.into()],
            },
            move |_, _, cx| members.update(cx, |live, cx| live.reload(cx)),
            |members| {
                let rows = members
                    .iter()
                    .map(|member| ListRow {
                        main: member.display_name.clone(),
                        beside: words::role(&member.role).into(),
                        name: words::grant_row(member),
                        current: false,
                        actions: vec![
                            member_action(
                                &this,
                                "grant-role",
                                words::CHANGE_ROLE,
                                words::change_role_name(member),
                                member,
                                Self::change_role,
                            ),
                            member_action(
                                &this,
                                "grant-remove",
                                words::REMOVE,
                                words::remove_name(member),
                                member,
                                Self::remove,
                            ),
                        ],
                    })
                    .collect();
                kit::rows("grants", words::GRANTS_LIST, rows, cx).into_any_element()
            },
            cx,
        );
        let candidates = self.candidates.clone();
        let grant = kit::live(
            "candidates-data",
            self.candidates.read(cx).state(),
            kit::LiveText {
                loading: words::CANDIDATES_LOADING,
                empty: vec![words::CANDIDATES_EMPTY.into()],
            },
            move |_, _, cx| candidates.update(cx, |live, cx| live.reload(cx)),
            |_| {
                kit::action(
                    "grant-access",
                    words::GRANT,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.grant(window, cx)),
                )
                .into_any_element()
            },
            cx,
        );
        let content = div().flex().flex_col().gap_3().child(grant).child(list);
        kit::section("access", words::GRANTS_SECTION, content, cx).into_any_element()
    }

    fn keys_section(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let keys = self.keys.clone();
        let this = cx.entity().downgrade();
        let list = kit::live(
            "keys-data",
            self.keys.read(cx).state(),
            kit::LiveText {
                loading: words::KEYS_LOADING,
                empty: vec![words::KEYS_EMPTY.into()],
            },
            move |_, _, cx| keys.update(cx, |live, cx| live.reload(cx)),
            |keys| {
                let rows = keys
                    .iter()
                    .map(|key| {
                        let (details, revoke) = (this.clone(), this.clone());
                        let (key_id, revoked) = (key.id, key.clone());
                        ListRow {
                            main: key.name.clone(),
                            beside: words::key_detail(key),
                            name: words::key_row(key),
                            current: false,
                            actions: vec![
                                kit::action(
                                    ElementId::Name(format!("key-details-{key_id}").into()),
                                    words::KEY_DETAILS,
                                    Some(words::key_details_name(key)),
                                    true,
                                    move |_, _, cx| {
                                        let _ = details
                                            .update(cx, |this, cx| this.show_key(key_id, cx));
                                    },
                                )
                                .into_any_element(),
                                kit::action(
                                    ElementId::Name(format!("revoke-{key_id}").into()),
                                    words::REVOKE,
                                    Some(words::revoke_name(key)),
                                    true,
                                    move |_, window, cx| {
                                        let _ = revoke.update(cx, |this, cx| {
                                            this.revoke(&revoked, window, cx)
                                        });
                                    },
                                )
                                .into_any_element(),
                            ],
                        }
                    })
                    .collect();
                kit::rows("keys", words::KEYS_LIST, rows, cx).into_any_element()
            },
            cx,
        );
        let shown = self.key.as_ref().map(|(_, key, _)| {
            let reload = key.clone();
            kit::section(
                "key",
                words::KEY_SECTION,
                kit::live(
                    "key-data",
                    key.read(cx).state(),
                    kit::LiveText {
                        loading: words::KEY_LOADING,
                        empty: Vec::new(),
                    },
                    move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                    |key| {
                        kit::fields(
                            "key-fields",
                            vec![
                                (text::NAME, key.name.clone()),
                                (words::KEY_ACTIONS, words::actions(&key.actions)),
                                (text::CREATED, format::date(key.created_at)),
                                (words::KEY_ID, key.id.to_string()),
                            ],
                            cx,
                        )
                        .into_any_element()
                    },
                    cx,
                ),
                cx,
            )
            .into_any_element()
        });
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::action(
                "new-key",
                words::NEW_KEY,
                None,
                true,
                cx.listener(|this, _, window, cx| this.new_key(window, cx)),
            ))
            .child(list)
            .children(shown);
        kit::section("keys-section", words::KEYS_SECTION, content, cx).into_any_element()
    }
}

/// The choice of a role in the project, with `current` chosen.
fn role_choice(current: Option<usize>) -> ChoiceSpec {
    ChoiceSpec {
        id: "project-role",
        name: words::ROLE,
        options: words::ASSIGNABLE_ROLES
            .iter()
            .map(|role| {
                (
                    format!("project-role-{}", role.as_str()),
                    words::role(role).to_owned(),
                )
            })
            .collect(),
        selected: current,
    }
}

fn chosen_role(values: &Values, choice: usize) -> Result<ProjectRole, Wording> {
    values.choices[choice]
        .and_then(|index| words::ASSIGNABLE_ROLES.get(index).cloned())
        .ok_or(errors::CHOICE_MISSING)
}

/// A button of a row of access that opens a dialog about it.
fn member_action(
    screen: &WeakEntity<ProjectScreen>,
    id: &str,
    label: &'static str,
    name: String,
    member: &ProjectMember,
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

impl Render for ProjectScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(self.details(cx))
            .child(self.access(cx))
            .child(self.keys_section(cx))
            .into_any_element()
    }
}
