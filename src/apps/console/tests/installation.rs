//! The Installation screen, with a fake API and an opt-in local daemon.

mod common;
#[cfg(feature = "daemon-integration")]
#[path = "installation/installed.rs"]
mod installed;

use canaveral_console::{
    model::{errors, route::Route, session as model, text, text::installation as words},
    screens::change_dialog::Stage,
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, ErrorCode};
use common::{
    click, click_within, dialog_open, open, operations, retype, settle, spoken, state, visit,
    Fixture,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{json, Value};

async fn on_installation(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Installation);
    (window, shell)
}

fn renamed(name: &str, version: u64) -> Value {
    let mut installation = common::installation();
    installation["name"] = json!(name);
    installation["version"] = json!(version);
    installation
}

#[gpui_kit::test]
async fn an_operator_sees_the_settings_and_the_diagnostics(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let (window, _) = on_installation(cx, &fixture).await;
    let tree = spoken(cx, window);
    for expected in [
        "Example Installation",
        "1a000000-0000-4000-8000-000000000001",
        "15 December 2025",
        words::REVISION,
        words::RENAME,
        words::DIAGNOSTICS_INTRO,
        "4d000000-0000-4000-8000-000000000001",
        "Control, Host",
        "0.10.0",
        "1 day 2 hours",
        "2.0 MiB",
        "412",
        "Not held",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    let mut asked = operations(&fixture);
    asked.sort();
    assert_eq!(
        asked,
        ["getInstallation", "getInstallationDiagnostics", "getMe"]
    );
}

#[gpui_kit::test]
async fn only_an_operator_reads_the_installation(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_installation(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(&words::operator_only()[0]), "{tree}");
    assert!(!tree.contains(words::RENAME), "{tree}");
    assert_eq!(operations(&fixture), ["getMe"]);
}

#[gpui_kit::test]
async fn a_refused_read_says_why_and_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::operator()));
    fixture
        .api
        .reply("getInstallation", FakeResponse::problem(503, "unavailable"));
    fixture.api.reply(
        "getInstallationDiagnostics",
        FakeResponse::new(200, common::diagnostics()),
    );
    let (window, _) = on_installation(cx, &fixture).await;
    let wording = errors::code(&ErrorCode::Unavailable);
    let tree = spoken(cx, window);
    assert!(tree.contains(wording.what.as_ref()), "{tree}");
    // The other read stands on its own.
    assert!(tree.contains("Control, Host"), "{tree}");
    assert!(matches!(state(cx), model::Session::SignedIn(_)));

    fixture.api.reply(
        "getInstallation",
        FakeResponse::new(200, common::installation()),
    );
    click_within(cx, window, "settings-data", "reload");
    assert!(spoken(cx, window).contains("Example Installation"));
}

#[gpui_kit::test]
async fn an_operator_renames_the_installation(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let (window, shell) = on_installation(cx, &fixture).await;
    click(cx, window, "rename");
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().installation().unwrap().read(cx);
        screen.dialog().expect("the dialog is open")
    });
    let field = cx.update(|cx| dialog.read(cx).fields()[0].clone());
    // The field starts with the current name.
    assert_eq!(common::value(cx, &field), "Example Installation");
    retype(cx, window, &field, "Example Cluster");
    fixture.api.reply(
        "editInstallation",
        FakeResponse::new(200, renamed("Example Cluster", 4)),
    );
    fixture.api.reply(
        "getInstallation",
        FakeResponse::new(200, renamed("Example Cluster", 4)),
    );
    click(cx, window, "submit");

    let requests = fixture.api.requests();
    let edit = requests
        .iter()
        .find(|request| request.operation == "editInstallation")
        .unwrap();
    assert_eq!(edit.expected_version, Some(3));
    assert_eq!(edit.body, json!({ "name": "Example Cluster" }));
    assert!(edit.operation_id.is_some());
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Example Cluster"));
}

#[gpui_kit::test]
async fn a_rename_on_an_old_version_says_so_and_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let (window, shell) = on_installation(cx, &fixture).await;
    click(cx, window, "rename");
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().installation().unwrap().read(cx);
        screen.dialog().unwrap()
    });
    fixture.api.reply(
        "editInstallation",
        FakeResponse::problem(412, "version_conflict"),
    );
    fixture.api.reply(
        "getInstallation",
        FakeResponse::new(200, renamed("Example Fleet", 4)),
    );
    click(cx, window, "submit");
    assert_eq!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Stale
    );
    let tree = spoken(cx, window);
    assert!(tree.contains("Example Fleet"), "{tree}");
    assert!(
        tree.contains(errors::REOPEN_CHANGED.then.as_ref()),
        "{tree}"
    );
    assert!(tree.contains(text::account::SAVE));
}

#[gpui_kit::test]
async fn switching_to_a_non_operator_drops_the_reads(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    fixture.answer_operator();
    let (window, shell) = on_installation(cx, &fixture).await;
    assert!(spoken(cx, window).contains("Example Installation"));

    // Ada Example again, now without the operator role.
    fixture.answer_me();
    visit(cx, window, &shell, Route::Connection);
    let index = common::profiles(cx)
        .iter()
        .position(|row| row.name == "work")
        .expect("work is listed");
    click(cx, window, ("use", index));
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    visit(cx, window, &shell, Route::Installation);

    let tree = spoken(cx, window);
    assert!(tree.contains(&words::operator_only()[0]), "{tree}");
    assert!(!tree.contains("Example Installation"), "{tree}");
    let screen = cx.update(|cx| {
        let screen = shell.read(cx).screens().installation().unwrap().read(cx);
        screen.installation().is_none() && screen.diagnostics().is_none()
    });
    assert!(screen, "the operator's reads are kept");
    let reads = operations(&fixture)
        .iter()
        .filter(|operation| operation.starts_with("getInstallation"))
        .count();
    assert_eq!(reads, 2, "{:?}", operations(&fixture));
}
