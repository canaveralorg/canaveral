//! Signing in and out on the Connection screen, against a fake API and
//! profiles in a folder of their own. The Console writes the same files as
//! the command line tool.

mod common;

use canaveral_console::model::{
    errors,
    session::{self as model, SignedOut},
    text,
};
use canaveral_console::{kit::Field, shell::Shell};
use canaveral_sdk::{
    stored::{ProfileName, StoreError},
    testing::FakeResponse,
    ErrorCode,
};
use common::{click, field, open, operations, settle, spoken, state, type_into, Fixture, ADA};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
};
use serde_json::Value;

/// Opens the window on the fixture and waits for the session.
async fn opened(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let opened = open(cx, fixture.connection()).await;
    settle(cx);
    opened
}

/// Types an account ID and a password, then chooses Sign in.
fn sign_in(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
    account_id: &str,
    password: &str,
) {
    let [id_field, password_field] = field_pair(cx, shell);
    type_into(cx, window, &id_field, account_id);
    type_into(cx, window, &password_field, password);
    click(cx, window, "sign-in");
}

fn field_pair(cx: &mut TestAppContext, shell: &Entity<Shell>) -> [Field; 2] {
    let id = field(cx, shell, |screen| screen.sign_in_fields()[0].clone());
    let password = field(cx, shell, |screen| screen.sign_in_fields()[1].clone());
    [id, password]
}

fn password_value(cx: &mut TestAppContext, shell: &Entity<Shell>) -> String {
    let password = field(cx, shell, |screen| screen.sign_in_fields()[1].clone());
    cx.update(|cx| password.value(cx))
}

#[gpui_kit::test]
async fn signing_in_saves_the_profile_and_the_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    fixture.answer_sign_in();
    fixture.answer_me();
    sign_in(cx, window, &shell, ADA, "correct horse");

    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
    assert_eq!(
        operations(&fixture),
        ["signIn", "getMe", "listOrganisations"]
    );
    let sign_in = &fixture.api.requests()[0];
    assert_eq!(sign_in.body["delivery"], "bearer");
    assert_eq!(sign_in.body["accountId"], ADA);
    assert_eq!(sign_in.body["password"], "correct horse");
    assert!(sign_in.operation_id.is_some());

    // The files of the command line tool: the profile and its session.
    let origin = fixture.api.client().origin().clone();
    let profile = fixture
        .profiles
        .get(&ProfileName::default_profile())
        .unwrap()
        .expect("the profile is saved");
    assert_eq!(profile.origin, origin);
    assert_eq!(
        profile.account.map(|id| id.to_string()).as_deref(),
        Some(ADA)
    );
    assert_eq!(profile.ca_certificate, None);
    assert!(fixture.store.load(&origin).is_ok());
    assert_eq!(password_value(cx, &shell), "");
    assert!(spoken(cx, window).contains(text::SIGN_OUT));

    // The poll sees the change and connects to the same session.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
}

#[gpui_kit::test]
async fn a_wrong_password_says_so_and_keeps_the_person_signed_out(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    fixture
        .api
        .reply("signIn", FakeResponse::problem(401, "invalid_credentials"));
    sign_in(cx, window, &shell, ADA, "wrong");

    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    let wording = errors::code(&ErrorCode::InvalidCredentials);
    assert!(spoken(cx, window).contains(wording.what.as_ref()));
    assert_eq!(password_value(cx, &shell), "");
    assert_eq!(operations(&fixture), ["signIn"]);
    assert_eq!(
        fixture
            .profiles
            .get(&ProfileName::default_profile())
            .unwrap(),
        None
    );
    assert_eq!(
        fixture
            .store
            .load(fixture.api.client().origin())
            .unwrap_err(),
        StoreError::NotSignedIn
    );
}

#[gpui_kit::test]
async fn an_unreachable_installation_fails_the_sign_in_without_writing(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    fixture.api.disconnect("signIn");
    sign_in(cx, window, &shell, ADA, "correct horse");

    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    let tree = spoken(cx, window);
    assert!(
        tree.contains("The Console could not reach the installation."),
        "{tree}"
    );
    assert_eq!(password_value(cx, &shell), "");
    assert_eq!(
        fixture
            .profiles
            .get(&ProfileName::default_profile())
            .unwrap(),
        None
    );
    assert!(fixture.store.load(fixture.api.client().origin()).is_err());
    // A person tries again, and that works. The account ID is still there.
    fixture.answer_sign_in();
    fixture.answer_me();
    let [_, password] = field_pair(cx, &shell);
    type_into(cx, window, &password, "correct horse");
    click(cx, window, "sign-in");
    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
}

#[gpui_kit::test]
async fn an_account_id_that_is_not_one_is_refused_before_sending(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    sign_in(cx, window, &shell, "ada@example.com", "correct horse");

    assert!(fixture.api.requests().is_empty());
    let tree = spoken(cx, window);
    assert!(
        tree.contains(errors::ACCOUNT_ID_INVALID.then.as_ref()),
        "{tree}"
    );
    assert_eq!(password_value(cx, &shell), "");
}

#[gpui_kit::test]
async fn signing_out_forgets_the_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = opened(cx, &fixture).await;
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    fixture
        .api
        .reply("signOut", FakeResponse::new(204, Value::Null));
    click(cx, window, "sign-out");

    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert_eq!(
        operations(&fixture),
        ["getMe", "listOrganisations", "signOut"]
    );
    assert_eq!(
        fixture
            .store
            .load(fixture.api.client().origin())
            .unwrap_err(),
        StoreError::NotSignedIn
    );
}

#[gpui_kit::test]
async fn a_session_the_api_no_longer_knows_is_signed_out_too(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = opened(cx, &fixture).await;
    fixture
        .api
        .reply("signOut", FakeResponse::problem(401, "unauthenticated"));
    click(cx, window, "sign-out");
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert!(fixture.store.load(fixture.api.client().origin()).is_err());
}

#[gpui_kit::test]
async fn signing_out_keeps_a_newer_sign_in_by_another_program(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = opened(cx, &fixture).await;
    // `canaveral login` in a terminal, before the Console polls.
    let origin = fixture.api.client().origin().clone();
    fixture.save_session_for(&origin);
    let newer = fixture.store.load(&origin).unwrap();
    fixture
        .api
        .reply("signOut", FakeResponse::new(204, Value::Null));
    fixture.answer_me();
    click(cx, window, "sign-out");

    assert_eq!(fixture.store.load(&origin).unwrap(), newer);
    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
    assert_eq!(
        operations(&fixture),
        [
            "getMe",
            "listOrganisations",
            "signOut",
            "getMe",
            "listOrganisations"
        ]
    );
}

#[gpui_kit::test]
async fn a_refused_sign_out_keeps_the_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = opened(cx, &fixture).await;
    fixture
        .api
        .reply("signOut", FakeResponse::problem(503, "unavailable"));
    click(cx, window, "sign-out");
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert!(fixture.store.load(fixture.api.client().origin()).is_ok());
    let wording = errors::code(&ErrorCode::Unavailable);
    assert!(spoken(cx, window).contains(wording.what.as_ref()));
}

#[gpui_kit::test]
async fn the_form_works_from_the_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, _) = opened(cx, &fixture).await;
    // Each field is read out with its name.
    let tree = spoken(cx, window);
    for name in [text::ACCOUNT_ID, text::PASSWORD] {
        assert!(tree.contains(&format!(r#""label": "{name}""#)), "{tree}");
    }
    assert!(tree.contains(r#""role": "PasswordInput""#), "{tree}");
    fixture.answer_sign_in();
    fixture.answer_me();
    // The form is the first stop on the screen; Enter in it signs in.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("tab", cx);
        window.input(ADA, cx);
        window.press("tab", cx);
        window.input("correct horse", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx);
    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
    assert_eq!(fixture.api.requests()[0].body["password"], "correct horse");
}
