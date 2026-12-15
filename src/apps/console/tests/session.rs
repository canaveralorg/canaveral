//! The session, the Account screen and changes, against a fake API. The SDK's
//! own runtime carries every request, as in the application.

mod common;

use std::{
    cell::Cell,
    future,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

use canaveral_console::{
    api::{self, Connection, MutationState, Mutations, Session, Settings},
    bridge,
    model::{
        errors,
        live::LiveState,
        route::Route,
        session::{self as model, SignedOut},
        text,
    },
    shell::Shell,
};
use canaveral_sdk::{
    generate_credential,
    stored::{Profile, ProfileName, SessionStore},
    testing::FakeResponse,
    types::OrganisationListItem,
    ApiOrigin, Body, ClientOptions, ConfigError, CredentialKind, Credentials, Error, ErrorCode,
};
use common::{open, settle, Fixture};
use gpui_kit::{
    div, test::TestWindowExt as _, AppContext as _, Context, Entity, IntoElement, Render,
    TestAppContext, VisualTestContext, Window,
};
use serde_json::json;

fn state(cx: &mut TestAppContext) -> model::Session {
    cx.update(|cx| Session::global(cx).read(cx).state().clone())
}

/// The organisations that the Account screen read.
fn organisations(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
) -> LiveState<Vec<OrganisationListItem>> {
    cx.update(|cx| {
        let account = shell
            .read(cx)
            .account()
            .expect("the Account screen was visited");
        account.read(cx).organisations().read(cx).state().clone()
    })
}

/// Goes to the Account screen, which reads the organisations on its first
/// visit.
fn visit_account(
    cx: &mut TestAppContext,
    window: gpui_kit::AnyWindowHandle,
    shell: &Entity<Shell>,
) {
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Account, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx);
}

/// The text a screen reader gets for the whole window.
fn spoken(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) -> String {
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.debug_a11y_tree_json().unwrap()
    })
    .unwrap()
}

#[gpui_kit::test]
async fn the_session_of_the_command_line_tool_signs_the_console_in(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);

    let model::Session::SignedIn(me) = state(cx) else {
        panic!("not signed in: {:?}", state(cx));
    };
    assert_eq!(me.account.display_name, "Ada Example");
    // A screen reads only once it is visited.
    assert_eq!(common::operations(&fixture), ["getMe"]);
    visit_account(cx, window, &shell);
    let LiveState::Loaded(items) = organisations(cx, &shell) else {
        panic!("the organisations did not load");
    };
    assert_eq!(items.len(), 2);
    assert_eq!(common::operations(&fixture), ["getMe", "listOrganisations"]);
    // Read-only: the session file is still the tool's.
    assert!(fixture.store.load(fixture.api.client().origin()).is_ok());
}

#[gpui_kit::test]
async fn the_account_screen_shows_who_is_signed_in(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit_account(cx, window, &shell);
    let tree = spoken(cx, window);
    for expected in [
        "Signed in as Ada Example",
        "Ada Example",
        "15 December 2025",
        text::OPERATOR,
        "Example Lab, Owner",
        "Example Works, Member",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn an_account_without_organisations_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut me = common::me();
    me["memberships"] = json!([]);
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit_account(cx, window, &shell);
    assert!(spoken(cx, window).contains(text::NO_ORGANISATIONS));
}

#[gpui_kit::test]
async fn a_failed_list_shows_why_and_loads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(503, "unavailable"),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit_account(cx, window, &shell);
    let expected = errors::code(&ErrorCode::Unavailable);
    assert_eq!(
        organisations(cx, &shell),
        LiveState::Failed(expected.clone())
    );
    // The session itself is fine.
    assert!(matches!(state(cx), model::Session::SignedIn(_)));

    assert!(spoken(cx, window).contains(expected.what.as_ref()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("reload", cx);
    })
    .unwrap();
    settle(cx);
    assert!(matches!(organisations(cx, &shell), LiveState::Loaded(_)));
}

#[gpui_kit::test]
async fn nobody_signed_in_means_signed_out(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert!(fixture.api.requests().is_empty(), "signed out asks nothing");
}

#[gpui_kit::test]
async fn a_session_for_another_installation_is_not_used(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_session_for(&ApiOrigin::new("http://127.0.0.1:9".parse().unwrap()).unwrap());
    open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(
        state(cx),
        model::Session::SignedOut(SignedOut::OtherInstallation)
    );
    assert!(fixture.api.requests().is_empty());
}

#[gpui_kit::test]
async fn an_expired_session_can_be_tried_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::problem(401, "unauthenticated"));
    let (window, _) = open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(state(cx), model::Session::Expired);

    // The person signs in again with the command line tool.
    fixture.answer_me();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("try-again", cx);
    })
    .unwrap();
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
}

#[gpui_kit::test]
async fn a_list_refused_for_an_expired_session_ends_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(401, "unauthenticated"),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit_account(cx, window, &shell);
    assert_eq!(state(cx), model::Session::Expired);
    // The screen forgets what it read for the ended session.
    assert_eq!(organisations(cx, &shell), LiveState::SignedOut);
}

#[gpui_kit::test]
async fn an_unreachable_installation_loses_the_connection(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.disconnect("getMe");
    open(cx, fixture.connection()).await;
    settle(cx);
    let model::Session::ConnectionLost(wording) = state(cx) else {
        panic!("{:?}", state(cx));
    };
    assert_eq!(
        wording.what,
        "The Console could not reach the installation."
    );
}

fn address(cx: &mut TestAppContext) -> String {
    cx.update(|cx| Session::global(cx).read(cx).address().to_owned())
}

fn profile(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| Session::global(cx).read(cx).profile().map(str::to_owned))
}

/// One poll of the profiles: the clock moves on a second.
fn poll(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
}

/// A profile with this origin and certificate authority, and no session.
fn save_profile(fixture: &Fixture, name: &str, origin: &str, ca_certificate: Option<&[u8]>) {
    fixture
        .profiles
        .save(&Profile {
            name: ProfileName::new(name).unwrap(),
            origin: ApiOrigin::new(origin.parse().unwrap()).unwrap(),
            account: None,
            ca_certificate: ca_certificate.map(<[u8]>::to_vec),
        })
        .unwrap();
}

/// Starts a session without a window, again for each connection.
fn start(cx: &mut TestAppContext, connection: Connection) {
    cx.executor().allow_parking();
    cx.update(|cx| api::init(connection, cx));
    settle(cx);
}

/// Settings that keep to the fixture's own profiles.
fn settings(fixture: &Fixture) -> Settings {
    Settings {
        profiles_root: Some(fixture.profiles.root().to_owned()),
        ..Settings::default()
    }
}

#[gpui_kit::test]
async fn a_named_profile_supplies_its_origin_and_its_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.answer_me();
    let origin = fixture.api.client().origin().clone();
    save_profile(&fixture, "work", &origin.to_string(), None);
    let work = ProfileName::new("work").unwrap();
    let token = generate_credential(CredentialKind::Session).unwrap();
    fixture
        .profiles
        .session(&work)
        .save(&origin, token.expose())
        .unwrap();
    let connection = Connection::profile(fixture.api.client(), fixture.profiles.clone(), work);
    open(cx, connection).await;
    settle(cx);

    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
    assert_eq!(profile(cx).as_deref(), Some("work"));
    assert_eq!(address(cx), origin.to_string());
    // The profile `default` has no session; nothing was read from it.
    assert_eq!(
        fixture.store.load(&origin).unwrap_err(),
        canaveral_sdk::stored::StoreError::NotSignedIn
    );
}

#[gpui_kit::test]
async fn the_settings_choose_origin_and_ca_in_order(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    save_profile(&fixture, "work", "http://127.0.0.1:9", None);
    save_profile(
        &fixture,
        "secure",
        "https://canaveral.example",
        Some(b"not a certificate"),
    );
    save_profile(&fixture, "bare", "https://canaveral.example", None);
    let named = |name: &str| Settings {
        profile: Some(name.into()),
        ..settings(&fixture)
    };
    let missing = fixture.folder().join("missing.pem");
    let cases = [
        // The settings' origin beats the profile's.
        (
            Settings {
                api: Some("http://127.0.0.1:7".into()),
                ..named("work")
            },
            "http://127.0.0.1:7",
            model::Session::SignedOut(SignedOut::NotSignedIn),
        ),
        // The profile's origin beats the local default, for `default` too.
        (
            named("work"),
            "http://127.0.0.1:9",
            model::Session::SignedOut(SignedOut::NotSignedIn),
        ),
        // A profile that does not exist yet has the local default.
        (
            named("other"),
            "http://127.0.0.1:8080",
            model::Session::SignedOut(SignedOut::NotSignedIn),
        ),
        // The profile's certificate authority lets an https address be used...
        (
            named("secure"),
            "https://canaveral.example",
            model::Session::SignedOut(SignedOut::NotSignedIn),
        ),
        // ...unless the settings name one.
        (
            Settings {
                ca_certificate: Some(missing),
                ..named("secure")
            },
            "http://127.0.0.1:8080",
            model::Session::SignedOut(SignedOut::Unusable(
                errors::store(canaveral_sdk::stored::StoreError::UnreadableCaCertificate).unwrap(),
            )),
        ),
        // Without either, an https address cannot be used.
        (
            named("bare"),
            "http://127.0.0.1:8080",
            model::Session::SignedOut(SignedOut::Unusable(errors::config(
                ConfigError::CaCertificateRequired,
            ))),
        ),
    ];
    for (settings, shown, expected) in cases {
        start(cx, Connection::from_settings(settings));
        // An unusable profile keeps the address shown before it was read.
        assert_eq!((address(cx), state(cx)), (shown.to_owned(), expected));
    }
    // The profile `default` uses its recorded origin as well, unlike the
    // command line tool.
    save_profile(&fixture, "default", "http://127.0.0.1:9", None);
    start(cx, Connection::from_settings(settings(&fixture)));
    assert_eq!(address(cx), "http://127.0.0.1:9");
    assert_eq!(profile(cx).as_deref(), Some("default"));
}

#[gpui_kit::test]
async fn a_session_file_and_a_profile_together_are_unusable(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let connection = Connection::from_settings(Settings {
        session_file: Some(fixture.store.path().to_owned()),
        profile: Some("default".into()),
        ..settings(&fixture)
    });
    open(cx, connection).await;
    settle(cx);
    assert_eq!(
        state(cx),
        model::Session::SignedOut(SignedOut::Unusable(errors::SESSION_FILE_AND_PROFILE))
    );
    assert!(fixture.api.requests().is_empty());
}

#[gpui_kit::test]
async fn an_invalid_profile_name_is_unusable(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let connection = Connection::from_settings(Settings {
        profile: Some("Not A Name".into()),
        ..settings(&fixture)
    });
    open(cx, connection).await;
    settle(cx);
    assert_eq!(
        state(cx),
        model::Session::SignedOut(SignedOut::Unusable(
            errors::store(canaveral_sdk::stored::StoreError::InvalidProfileName).unwrap()
        ))
    );
    assert_eq!(profile(cx), None);
}

#[gpui_kit::test]
async fn a_sign_in_by_another_program_is_noticed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.answer_me();
    open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    poll(cx);
    assert!(fixture.api.requests().is_empty(), "nothing changed");

    // `canaveral login` in a terminal.
    fixture.save_session_for(fixture.api.client().origin());
    poll(cx);
    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
}

#[gpui_kit::test]
async fn a_sign_out_by_another_program_is_noticed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    open(cx, fixture.connection()).await;
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));

    // `canaveral logout` in a terminal.
    let origin = fixture.api.client().origin().clone();
    let credentials = fixture.store.load(&origin).unwrap();
    assert!(fixture.store.forget(&credentials).unwrap());
    poll(cx);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
}

#[gpui_kit::test]
async fn a_lone_session_file_is_not_polled(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.answer_me();
    let store = SessionStore::new(fixture.folder().join("session.json"));
    open(cx, Connection::new(fixture.api.client(), store.clone())).await;
    settle(cx);
    assert_eq!(profile(cx), None);

    store
        .save(
            fixture.api.client().origin(),
            generate_credential(CredentialKind::Session)
                .unwrap()
                .expose(),
        )
        .unwrap();
    // A change to the profiles is not looked for either.
    fixture.save_session_for(fixture.api.client().origin());
    poll(cx);
    poll(cx);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert!(fixture.api.requests().is_empty());
}

/// A view that sends a change when it opens, like a dialog.
struct Dialog;

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui_kit::test]
async fn closing_a_view_after_sending_keeps_the_outcome(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    // The first answer is lost. The SDK tries again by itself, after the view
    // that sent the change has closed.
    fixture.api.disconnect("editMe");
    fixture.api.reply(
        "editMe",
        FakeResponse::new(200, json!({ "displayName": "Ada" })),
    );
    let call = fixture
        .api
        .client()
        .edit_me(4, Body::raw(json!({ "displayName": "Ada" })));
    let sent = Rc::new(Cell::new(None));
    let slot = sent.clone();
    let dialog = cx
        .update(move |cx| {
            gpui_kit::open_window(Default::default(), cx, move |_, cx| {
                cx.new(move |cx: &mut Context<Dialog>| {
                    let mutations = Mutations::global(cx);
                    slot.set(Some(mutations.update(cx, |store, cx| store.send(call, cx))));
                    Dialog
                })
            })
        })
        .await
        .unwrap()
        .0;
    cx.update_window(dialog, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.windows().contains(&dialog));

    settle(cx);
    let id = sent.get().unwrap();
    let outcome = cx.update(|cx| Mutations::global(cx).read(cx).state(id).cloned());
    assert!(
        matches!(outcome, Some(MutationState::Done(ref data)) if data["displayName"] == "Ada"),
        "{outcome:?}"
    );
    let requests = fixture.api.requests();
    let edits: Vec<_> = requests
        .iter()
        .filter(|r| r.operation == "editMe")
        .collect();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].operation_id, edits[1].operation_id);
    assert_eq!(edits[0].body, edits[1].body);
}

#[gpui_kit::test]
async fn a_change_with_an_unknown_outcome_is_sent_again_as_itself(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
    let client = fixture.api.client_with(ClientOptions {
        mutation_retries: 0,
        ..ClientOptions::new(origin, Credentials::anonymous())
    });
    fixture.api.disconnect("editMe");
    let call = client.edit_me(4, Body::raw(json!({ "displayName": "Ada" })));
    let mutations = cx.update(|cx| Mutations::global(cx));
    let id = mutations.update(cx, |store, cx| store.send(call, cx));
    settle(cx);
    let failed = cx.update(|cx| mutations.read(cx).state(id).cloned());
    let Some(MutationState::Failed(error @ Error::UncertainMutation(_))) = failed else {
        panic!("{failed:?}");
    };
    assert_eq!(
        errors::describe(&error).then,
        "Try again. The Console sends the same change, so it is not made twice."
    );
    assert!(cx.update(|cx| mutations.read(cx).may_have_committed(id)));

    fixture.api.reply(
        "editMe",
        FakeResponse::new(200, json!({ "displayName": "Ada" })),
    );
    mutations.update(cx, |store, cx| store.retry(id, cx));
    settle(cx);
    let done = cx.update(|cx| mutations.read(cx).state(id).cloned());
    assert!(matches!(done, Some(MutationState::Done(_))), "{done:?}");
    let requests = fixture.api.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].operation_id, requests[1].operation_id);
    assert_eq!(requests[0].body, requests[1].body);
}

#[gpui_kit::test]
async fn dropping_a_task_aborts_its_request(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let guard = SetOnDrop(dropped.clone());
    let task = cx.update(|cx| {
        bridge::run(cx, async move {
            let _guard = guard;
            future::pending::<()>().await
        })
    });
    assert_eq!(cx.update(|cx| bridge::pending(cx)), 1);
    drop(task);
    // GPUI drops a cancelled task's future when its executor next runs.
    cx.run_until_parked();
    for _ in 0..2_000 {
        if dropped.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(dropped.load(Ordering::SeqCst), "the future still runs");
    assert_eq!(cx.update(|cx| bridge::pending(cx)), 0);
}
