//! Setting up an account on the Connection screen with a setup credential, as
//! `canaveral setup` and then `canaveral login` do, against a fake API.

mod common;

use canaveral_console::{
    api::Session,
    kit::Field,
    model::{errors, session as model, text},
    shell::Shell,
};
use canaveral_sdk::{
    generate_credential, setup_account_id, stored::ProfileName, testing::FakeResponse,
    CredentialKind, ErrorCode,
};
use common::{click, open, operations, settle, spoken, state, type_into, value, Fixture};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::json;

async fn opened(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let opened = open(cx, fixture.connection()).await;
    settle(cx);
    opened
}

fn fields(cx: &mut TestAppContext, shell: &Entity<Shell>) -> [Field; 4] {
    cx.update(|cx| shell.read(cx).connection().read(cx).setup_fields())
}

/// Opens the setup form, fills it in and chooses Set up account.
fn set_up(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
    credential: &str,
    password: &str,
    repeated: &str,
) {
    click(cx, window, "open-setup");
    let [credential_field, name, new_password, repetition] = fields(cx, shell);
    type_into(cx, window, &credential_field, credential);
    type_into(cx, window, &name, "Ada Example");
    type_into(cx, window, &new_password, password);
    type_into(cx, window, &repetition, repeated);
    click(cx, window, "set-up");
}

fn setup_credential() -> String {
    generate_credential(CredentialKind::Setup)
        .unwrap()
        .expose()
        .to_owned()
}

fn attempt(cx: &mut TestAppContext) -> model::Attempt {
    cx.update(|cx| Session::global(cx).read(cx).attempt().clone())
}

/// The secrets of the form are empty after every attempt.
fn secrets_are_cleared(cx: &mut TestAppContext, shell: &Entity<Shell>) {
    let [credential, _, password, repeated] = fields(cx, shell);
    for field in [credential, password, repeated] {
        assert_eq!(value(cx, &field), "");
    }
}

#[gpui_kit::test]
async fn a_new_account_is_set_up_and_signed_in(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    let credential = setup_credential();
    let account_id = setup_account_id(&credential).unwrap().to_string();
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::new(
            201,
            json!({
                "id": account_id, "createdAt": 1_765_756_800, "version": 1,
                "displayName": "Ada Example", "operator": false,
            }),
        ),
    );
    fixture.answer_sign_in();
    fixture.answer_me();
    set_up(
        cx,
        window,
        &shell,
        &credential,
        "correct horse",
        "correct horse",
    );

    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
    assert_eq!(
        operations(&fixture),
        ["redeemSetup", "signIn", "getMe", "listOrganisations"]
    );
    let requests = fixture.api.requests();
    assert_eq!(
        requests[0].body,
        json!({
            "token": credential, "displayName": "Ada Example", "password": "correct horse",
        })
    );
    assert_eq!(requests[1].body["accountId"], account_id.as_str());
    assert_eq!(requests[1].body["password"], "correct horse");
    let profile = fixture
        .profiles
        .get(&ProfileName::default_profile())
        .unwrap()
        .unwrap();
    assert_eq!(
        profile.account.map(|id| id.to_string()),
        Some(account_id.clone())
    );
    // The person learns the account ID they sign in with.
    let tree = spoken(cx, window);
    assert!(tree.contains(&text::new_account(&account_id)[0]), "{tree}");
    secrets_are_cleared(cx, &shell);
}

#[gpui_kit::test]
async fn mismatched_passwords_are_refused_before_sending(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    set_up(
        cx,
        window,
        &shell,
        &setup_credential(),
        "correct horse",
        "correct hose",
    );
    assert!(fixture.api.requests().is_empty());
    assert!(spoken(cx, window).contains(errors::PASSWORDS_DIFFER.what.as_ref()));
    secrets_are_cleared(cx, &shell);
}

#[gpui_kit::test]
async fn a_refused_credential_gets_the_apis_one_error(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    let refused = errors::code(&ErrorCode::InvalidCredentials);
    // Used, expired and unknown credentials all get the same answer.
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::problem(401, "invalid_credentials"),
    );
    set_up(
        cx,
        window,
        &shell,
        &setup_credential(),
        "correct horse",
        "correct horse",
    );
    assert_eq!(attempt(cx), model::Attempt::Failed(refused.clone()));
    assert_eq!(operations(&fixture), ["redeemSetup"]);
    assert!(spoken(cx, window).contains(refused.what.as_ref()));
    secrets_are_cleared(cx, &shell);

    // Text that is not a setup credential is refused the same way, unsent.
    click(cx, window, "cancel-setup");
    set_up(
        cx,
        window,
        &shell,
        "not a credential",
        "correct horse",
        "correct horse",
    );
    assert_eq!(attempt(cx), model::Attempt::Failed(refused));
    assert_eq!(operations(&fixture), ["redeemSetup"]);
    assert_eq!(
        state(cx),
        model::Session::SignedOut(model::SignedOut::NotSignedIn)
    );
}

#[gpui_kit::test]
async fn an_unknown_outcome_shows_the_account_id(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    let credential = setup_credential();
    let account_id = setup_account_id(&credential).unwrap().to_string();
    fixture.api.disconnect("redeemSetup");
    set_up(
        cx,
        window,
        &shell,
        &credential,
        "correct horse",
        "correct horse",
    );

    let expected = errors::setup_uncertain(&account_id);
    assert_eq!(attempt(cx), model::Attempt::Failed(expected.clone()));
    let tree = spoken(cx, window);
    assert!(tree.contains(expected.then.as_ref()), "{tree}");
    assert_eq!(operations(&fixture), ["redeemSetup"]);
}

#[gpui_kit::test]
async fn too_many_attempts_show_how_long_to_wait(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::problem(429, "rate_limited").header("Retry-After", "30"),
    );
    set_up(
        cx,
        window,
        &shell,
        &setup_credential(),
        "correct horse",
        "correct horse",
    );
    let model::Attempt::Failed(wording) = attempt(cx) else {
        panic!("{:?}", attempt(cx));
    };
    assert_eq!(wording.what, errors::code(&ErrorCode::RateLimited).what);
    assert_eq!(wording.then, "Try again in 30 seconds.");
}
