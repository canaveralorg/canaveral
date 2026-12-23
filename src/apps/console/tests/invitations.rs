//! Accepting an invitation on the Account screen. The tests use a fake API
//! by default and can also run against a disposable local daemon.

mod common;
#[cfg(feature = "daemon-integration")]
#[path = "invitations/installed.rs"]
mod installed;

use canaveral_console::{
    model::{errors, route::Route, session as model, text},
    screens::change_dialog::{ChangeDialog, Stage},
    shell::Shell,
};
use canaveral_sdk::testing::FakeResponse;
use common::{
    click, dialog_open, open, operations, retype, settle, spoken, state, value, visit, Fixture,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::json;

/// Ada Example, signed in, with the invitation dialog open and `credential`
/// typed into it.
async fn accepting(
    cx: &mut TestAppContext,
    credential: &str,
) -> (
    Fixture,
    AnyWindowHandle,
    Entity<Shell>,
    Entity<ChangeDialog>,
) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Account);
    let dialog = open_invitation_dialog(cx, window, &shell, credential);
    (fixture, window, shell, dialog)
}

fn open_invitation_dialog(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
    credential: &str,
) -> Entity<ChangeDialog> {
    click(cx, window, "accept-invitation");
    let dialog = cx.update(|cx| {
        let account = shell.read(cx).account().unwrap().read(cx);
        account.dialog().expect("the dialog is open")
    });
    let field = cx.update(|cx| dialog.read(cx).fields()[0].clone());
    retype(cx, window, &field, credential);
    dialog
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn redeemed(fixture: &Fixture) -> usize {
    operations(fixture)
        .iter()
        .filter(|operation| *operation == "redeemSetup")
        .count()
}

/// Ada Example after joining Example Studio.
fn joined() -> (serde_json::Value, serde_json::Value) {
    let studio = "7e000000-0000-4000-8000-000000000003";
    let mut me = common::me();
    me["memberships"].as_array_mut().unwrap().push(json!({
        "id": "6a1b2c3d-0000-4000-8000-000000000009", "createdAt": 1_765_756_800,
        "version": 1, "organisationId": studio, "accountId": common::ADA,
        "displayName": "Ada Example", "role": "member",
    }));
    let mut organisations = common::organisations();
    organisations["items"].as_array_mut().unwrap().push(json!({
        "id": studio, "name": "Example Studio", "state": "active", "createdAt": 1,
        "version": 1, "ownerSetup": "complete", "memberCount": 2, "projectCount": 0,
    }));
    (me, organisations)
}

#[gpui_kit::test]
async fn accepting_sends_only_the_credential_and_shows_the_new_organisation(
    cx: &mut TestAppContext,
) {
    let credential = common::setup_credential();
    let (fixture, window, _shell, _dialog) = accepting(cx, &format!(" {credential}\n")).await;
    let (me, organisations) = joined();
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::new(201, common::me()["account"].clone()),
    );
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture
        .api
        .reply("listOrganisations", FakeResponse::new(200, organisations));
    click(cx, window, "submit");

    let requests = fixture.api.requests();
    let redeem = requests
        .iter()
        .find(|request| request.operation == "redeemSetup")
        .unwrap();
    assert_eq!(redeem.body, json!({ "token": credential }));
    let mut after: Vec<_> = operations(&fixture)[3..].to_vec();
    after.sort();
    assert_eq!(after, ["getMe", "listOrganisations"]);
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("Example Studio, Member"), "{tree}");
}

#[gpui_kit::test]
async fn a_refused_credential_says_so_and_is_cleared(cx: &mut TestAppContext) {
    let (fixture, window, _shell, dialog) = accepting(cx, &common::setup_credential()).await;
    // Used, expired, unknown and new-account credentials get one refusal.
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::problem(401, "invalid_credentials"),
    );
    click(cx, window, "submit");

    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::INVITATION_REFUSED))
    );
    assert!(dialog_open(cx, window));
    let field = cx.update(|cx| dialog.read(cx).fields()[0].clone());
    assert_eq!(value(cx, &field), "");
    assert!(spoken(cx, window).contains(errors::INVITATION_REFUSED.what.as_ref()));
    // The refusal is about the credential, not the session.
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert_eq!(redeemed(&fixture), 1);
}

#[gpui_kit::test]
async fn text_that_is_not_a_credential_is_not_sent(cx: &mut TestAppContext) {
    let (fixture, window, _shell, dialog) = accepting(cx, "not a credential").await;
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::INVITATION_REFUSED))
    );
    assert_eq!(redeemed(&fixture), 0);
}

#[gpui_kit::test]
async fn a_rate_limit_says_how_long_to_wait(cx: &mut TestAppContext) {
    let (fixture, window, _shell, dialog) = accepting(cx, &common::setup_credential()).await;
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::problem(429, "rate_limited").header("Retry-After", "30"),
    );
    click(cx, window, "submit");
    let Stage::Editing(Some(wording)) = stage(cx, &dialog) else {
        panic!("{:?}", stage(cx, &dialog));
    };
    assert_eq!(wording.then, "Try again in 30 seconds.");
}

#[gpui_kit::test]
async fn a_lost_answer_reads_the_account_again(cx: &mut TestAppContext) {
    let (fixture, window, _shell, dialog) = accepting(cx, &common::setup_credential()).await;
    let (me, organisations) = joined();
    fixture.api.disconnect("redeemSetup");
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture
        .api
        .reply("listOrganisations", FakeResponse::new(200, organisations));
    click(cx, window, "submit");

    // The API keeps no receipt of a setup, so the SDK cannot send it again as
    // itself. The Console reads the account again instead.
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::CHANGE_UNCERTAIN))
    );
    assert_eq!(redeemed(&fixture), 1);
    let tree = spoken(cx, window);
    assert!(tree.contains("Example Studio, Member"), "{tree}");
    assert!(
        tree.contains(errors::CHANGE_UNCERTAIN.what.as_ref()),
        "{tree}"
    );
    assert!(tree.contains(text::account::ACCEPT));
}

#[gpui_kit::test]
async fn a_refused_credential_is_forgotten_when_the_dialog_closes(cx: &mut TestAppContext) {
    let (fixture, window, _shell, dialog) = accepting(cx, &common::setup_credential()).await;
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::problem(401, "invalid_credentials"),
    );
    click(cx, window, "submit");
    let id = cx.update(|cx| dialog.read(cx).mutation()).expect("sent");
    let kept = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            canaveral_console::api::Mutations::global(cx)
                .read(cx)
                .state(id)
                .is_some()
        })
    };
    assert!(kept(cx));

    // Cancel closes the dialog; the change that carried the credential goes
    // with it.
    drop(dialog);
    click(cx, window, "cancel");
    settle(cx);
    assert!(!dialog_open(cx, window));
    assert!(!kept(cx), "the store keeps the credential");
}
