//! The dialogs that send a change or show a secret once, against a fake API:
//! the account's name as the example.

mod common;

use canaveral_console::{
    api::{MutationState, Mutations},
    model::{errors, route::Route, text},
    screens::{
        change_dialog::{ChangeDialog, Stage},
        secret_dialog,
    },
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, Secret};
use common::{
    click, dialog_open, focused, open, operations, press, retype, settle, spoken, visit, Fixture,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
};
use serde_json::{json, Value};

/// Ada Example, signed in, on the Account screen.
async fn on_account(cx: &mut TestAppContext) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Account);
    (fixture, window, shell)
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    cx.update(|cx| {
        let account = shell.read(cx).account().unwrap().read(cx);
        account.dialog().expect("a dialog is open")
    })
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

/// Opens the name dialog and types `name` into it.
fn rename_to(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
    name: &str,
) -> Entity<ChangeDialog> {
    click(cx, window, "change-name");
    let dialog = dialog(cx, shell);
    let field = cx.update(|cx| dialog.read(cx).fields()[0].clone());
    retype(cx, window, &field, name);
    dialog
}

/// Ada's account after a change: a new name and version.
fn renamed(name: &str, version: u64) -> Value {
    let mut me = common::me();
    me["account"]["displayName"] = json!(name);
    me["account"]["version"] = json!(version);
    me
}

fn edits(fixture: &Fixture) -> Vec<canaveral_sdk::testing::FakeRequest> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation == "editMe")
        .collect()
}

#[gpui_kit::test]
async fn a_dialog_takes_the_focus_and_escape_gives_it_back(cx: &mut TestAppContext) {
    let (_fixture, window, _shell) = on_account(cx).await;
    // The person reaches "Change name" from the keyboard.
    for _ in 0..30 {
        if focused(cx, window) == text::account::CHANGE_NAME {
            break;
        }
        press(cx, window, &["tab"]);
    }
    assert_eq!(focused(cx, window), text::account::CHANGE_NAME);
    press(cx, window, &["enter"]);
    assert!(dialog_open(cx, window));
    assert_eq!(focused(cx, window), text::NAME);

    press(cx, window, &["escape"]);
    assert!(!dialog_open(cx, window));
    assert_eq!(focused(cx, window), text::account::CHANGE_NAME);
}

#[gpui_kit::test]
async fn a_new_name_is_sent_on_the_version_read_and_shown_everywhere(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_account(cx).await;
    let dialog = rename_to(cx, window, &shell, "  Ada Lovelace ");
    fixture.api.reply(
        "editMe",
        FakeResponse::new(200, renamed("Ada Lovelace", 5)["account"].clone()),
    );
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, renamed("Ada Lovelace", 5)));
    click(cx, window, "submit");

    let sent = edits(&fixture);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].expected_version, Some(4));
    assert_eq!(sent[0].body, json!({ "displayName": "Ada Lovelace" }));
    assert!(sent[0].operation_id.is_some());
    assert!(cx.update(|cx| dialog.read(cx).mutation()).is_none());
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("Signed in as Ada Lovelace"), "{tree}");
    assert!(!tree.contains("Ada Example"), "{tree}");
    assert_eq!(
        operations(&fixture),
        ["getMe", "listOrganisations", "editMe", "getMe"]
    );
}

#[gpui_kit::test]
async fn a_change_on_an_old_version_says_so_and_reads_again(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_account(cx).await;
    let dialog = rename_to(cx, window, &shell, "Ada Lovelace");
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, renamed("Ada Byron", 5)));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(15));
    settle(cx);
    assert!(spoken(cx, window).contains("Signed in as Ada Byron"));
    fixture
        .api
        .reply("editMe", FakeResponse::problem(412, "version_conflict"));
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, renamed("Ada Byron", 5)));
    click(cx, window, "submit");

    assert_eq!(stage(cx, &dialog), Stage::Stale);
    assert_eq!(edits(&fixture)[0].expected_version, Some(4));
    assert!(dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(
        tree.contains(errors::REOPEN_CHANGED.then.as_ref()),
        "{tree}"
    );
    // Reopen from the refreshed account before submitting another change.
    assert!(tree.contains("Signed in as Ada Byron"), "{tree}");
    press(cx, window, &["escape"]);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert!(!dialog_open(cx, window));
    rename_to(cx, window, &shell, "Ada Lovelace");
    fixture.api.reply(
        "editMe",
        FakeResponse::new(200, renamed("Ada Lovelace", 6)["account"].clone()),
    );
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, renamed("Ada Lovelace", 6)));
    click(cx, window, "submit");
    let sent = edits(&fixture);
    assert_eq!(sent[1].expected_version, Some(5));
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_lost_answer_is_tried_again_as_the_same_change(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_account(cx).await;
    let dialog = rename_to(cx, window, &shell, "Ada Lovelace");
    // The SDK tries once by itself; both answers are lost.
    fixture.api.disconnect("editMe");
    fixture.api.disconnect("editMe");
    click(cx, window, "submit");
    let Stage::Uncertain(wording) = stage(cx, &dialog) else {
        panic!("{:?}", stage(cx, &dialog));
    };
    assert!(spoken(cx, window).contains(wording.what.as_ref()));

    fixture.api.reply(
        "editMe",
        FakeResponse::new(200, renamed("Ada Lovelace", 5)["account"].clone()),
    );
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, renamed("Ada Lovelace", 5)));
    click(cx, window, "retry");
    assert!(!dialog_open(cx, window));
    let sent = edits(&fixture);
    assert_eq!(sent.len(), 3);
    for request in &sent[1..] {
        assert_eq!(request.operation_id, sent[0].operation_id);
        assert_eq!(request.body, sent[0].body);
        assert_eq!(request.expected_version, Some(4));
    }
}

#[gpui_kit::test]
async fn closing_the_dialog_while_sending_keeps_the_outcome(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_account(cx).await;
    let dialog = rename_to(cx, window, &shell, "Ada Lovelace");
    let answer = fixture.api.reply_later("editMe");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("submit", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(stage(cx, &dialog), Stage::Sending);
    let id = cx.update(|cx| dialog.read(cx).mutation()).unwrap();
    drop(dialog);
    // The submit button cannot be used twice.
    cx.update_window(window, |_, window, cx| {
        canaveral_console::kit::close_dialog(window, cx)
    })
    .unwrap();
    assert!(!dialog_open(cx, window));

    fixture
        .api
        .reply("getMe", FakeResponse::new(200, renamed("Ada Lovelace", 5)));
    answer.send(FakeResponse::new(
        200,
        renamed("Ada Lovelace", 5)["account"].clone(),
    ));
    settle(cx);
    let outcome = cx.update(|cx| Mutations::global(cx).read(cx).state(id).cloned());
    assert!(
        matches!(outcome, Some(MutationState::Done(ref data)) if data["displayName"] == "Ada Lovelace"),
        "{outcome:?}"
    );
    assert!(spoken(cx, window).contains("Signed in as Ada Lovelace"));
}

#[gpui_kit::test]
async fn every_control_of_a_dialog_is_read_out(cx: &mut TestAppContext) {
    let (_fixture, window, _shell) = on_account(cx).await;
    click(cx, window, "change-name");
    let tree = spoken(cx, window);
    for expected in [
        r#""role": "Dialog""#,
        text::account::CHANGE_NAME_TITLE,
        text::account::CHANGE_NAME_INTRO,
        text::NAME,
        text::account::SAVE,
        text::CANCEL,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_secret_is_shown_once_copied_and_forgotten(cx: &mut TestAppContext) {
    let (_fixture, window, _shell) = on_account(cx).await;
    let secret = common::setup_credential();
    let shown = secret.clone();
    let dialog = cx
        .update_window(window, move |_, window, cx| {
            secret_dialog::open("Setup credential", Secret::new(shown), window, cx)
        })
        .unwrap();
    assert!(dialog_open(cx, window));
    let tree = spoken(cx, window);
    for expected in [
        secret.as_str(),
        "Setup credential",
        text::dialogs::SHOWN_ONCE,
        text::dialogs::COPY,
        text::dialogs::SAVED_IT,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // Only "I have saved it" closes it.
    press(cx, window, &["escape"]);
    assert!(dialog_open(cx, window));

    click(cx, window, "copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(secret.as_str()));
    assert!(spoken(cx, window).contains(text::dialogs::COPIED));

    click(cx, window, "saved");
    assert!(!dialog_open(cx, window));
    assert!(!cx.update(|cx| dialog.read(cx).holds_secret()));
    assert!(!spoken(cx, window).contains(secret.as_str()));
}

#[gpui_kit::test]
async fn a_settled_change_is_forgotten(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_account(cx).await;
    let dialog = rename_to(cx, window, &shell, "Ada Lovelace");
    fixture
        .api
        .reply("editMe", FakeResponse::problem(403, "forbidden"));
    click(cx, window, "submit");
    let refused = cx.update(|cx| dialog.read(cx).mutation()).expect("sent");
    let kept = |cx: &mut TestAppContext, id| {
        cx.update(|cx| Mutations::global(cx).read(cx).state(id).is_some())
    };
    assert!(kept(cx, refused));

    // The next change replaces the refused one, and is forgotten once done.
    let answer = fixture.api.reply_later("editMe");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("submit", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!kept(cx, refused));
    let done = cx.update(|cx| dialog.read(cx).mutation()).expect("sent");
    assert!(kept(cx, done));
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, renamed("Ada Lovelace", 6)));
    answer.send(FakeResponse::new(
        200,
        renamed("Ada Lovelace", 6)["account"].clone(),
    ));
    settle(cx);
    assert!(!dialog_open(cx, window));
    assert!(!kept(cx, done));
    assert!(spoken(cx, window).contains("Signed in as Ada Lovelace"));
}

#[gpui_kit::test]
async fn a_lost_answer_stays_to_be_tried_again_after_the_dialog_closes(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_account(cx).await;
    let dialog = rename_to(cx, window, &shell, "Ada Lovelace");
    fixture.api.disconnect("editMe");
    fixture.api.disconnect("editMe");
    click(cx, window, "submit");
    assert!(matches!(stage(cx, &dialog), Stage::Uncertain(_)));
    let id = cx.update(|cx| dialog.read(cx).mutation()).unwrap();
    drop(dialog);
    press(cx, window, &["escape"]);
    settle(cx);
    assert!(!dialog_open(cx, window));
    // The outcome is unknown, so the change is kept with its operation ID.
    assert!(cx.update(|cx| Mutations::global(cx).read(cx).may_have_committed(id)));
}
