//! The keys of a project, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{route::Route, text, text::projects as words},
    screens::{change_dialog::Stage, project::ProjectScreen},
    shell::Shell,
};
use canaveral_sdk::testing::{FakeRequest, FakeResponse};
use common::{click, dialog_open, open, retype, settle, spoken, visit, Fixture, KEY, LAB, PROJECT};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{json, Value};

/// Ada Example on the screen of Example Website.
async fn on_website(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    visit(cx, window, &shell, Route::Projects);
    click(cx, window, format!("open-{PROJECT}"));
    settle(cx);
    (window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ProjectScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project(LAB.parse().unwrap(), PROJECT.parse().unwrap())
            .expect("the project is on screen")
            .clone()
    })
}

fn requests(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation == operation)
        .collect()
}

fn key(id: &str, name: &str, actions: Value) -> Value {
    json!({
        "id": id, "name": name, "createdAt": 1_765_843_200, "version": 1,
        "actions": actions, "project": { "organisationId": LAB, "projectId": PROJECT },
    })
}

/// Opens the dialog for a new key named `name` that may read the project.
fn new_key(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
    name: &str,
) -> Entity<canaveral_console::screens::change_dialog::ChangeDialog> {
    click(cx, window, "new-key");
    let screen = screen(cx, shell);
    let dialog = cx.update(|cx| screen.read(cx).dialog().expect("the dialog is open"));
    let field = cx.update(|cx| dialog.read(cx).fields()[0].clone());
    retype(cx, window, &field, name);
    click(cx, window, "key-may-read");
    dialog
}

#[gpui_kit::test]
async fn a_new_key_is_registered_then_shown_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_project();
    let (window, shell) = on_website(cx, &fixture).await;
    new_key(cx, window, &shell, "CI");
    let tree = spoken(cx, window);
    for expected in [
        words::NEW_KEY_INTRO,
        words::KEY_ACTIONS,
        r#""label": "Read the project""#,
        r#""label": "Request ephemeral machines""#,
        r#""label": "Change permanent workloads""#,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    let created = key(
        "4b000000-0000-4000-8000-000000000002",
        "CI",
        json!(["project:read"]),
    );
    fixture
        .api
        .reply("createProjectKey", FakeResponse::new(201, created.clone()));
    let mut keys = common::project_keys();
    keys["items"].as_array_mut().unwrap().push(created);
    fixture
        .api
        .reply("listProjectKeys", FakeResponse::new(200, keys));
    click(cx, window, "submit");

    // The body holds what the contract's request asks for, and nothing
    // else: the name, what the key may do and the key itself, which the
    // installation keeps only as what it needs to check it.
    let sent = requests(&fixture, "createProjectKey");
    assert_eq!(sent.len(), 1);
    let body = sent[0].body.as_object().unwrap();
    let mut fields: Vec<_> = body.keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["actions", "name", "token"]);
    assert_eq!(body["name"], "CI");
    assert_eq!(body["actions"], json!(["project:read"]));
    let shown = body["token"].as_str().unwrap().to_owned();
    assert!(shown.starts_with("cnv_key_"), "{shown}");
    assert!(sent[0].operation_id.is_some());

    let tree = spoken(cx, window);
    for expected in [shown.as_str(), words::KEY_SHOWN, text::dialogs::SHOWN_ONCE] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    click(cx, window, "copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(shown.as_str()));
    click(cx, window, "saved");
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(!tree.contains(shown.as_str()));
    assert!(
        tree.contains("CI, Created 16 December 2025, Read the project"),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn a_lost_answer_sends_the_same_key_again_before_showing_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_project();
    let (window, shell) = on_website(cx, &fixture).await;
    let dialog = new_key(cx, window, &shell, "CI");
    fixture.api.disconnect("createProjectKey");
    fixture.api.disconnect("createProjectKey");
    click(cx, window, "submit");
    assert!(matches!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Uncertain(_)
    ));
    let lost = requests(&fixture, "createProjectKey");
    let key_text = lost[0].body["token"].as_str().unwrap().to_owned();
    // The outcome is unknown, so the key is not shown.
    assert!(!spoken(cx, window).contains(key_text.as_str()));

    fixture.api.reply(
        "createProjectKey",
        FakeResponse::new(
            201,
            key(
                "4b000000-0000-4000-8000-000000000002",
                "CI",
                json!(["project:read"]),
            ),
        ),
    );
    fixture.api.reply(
        "listProjectKeys",
        FakeResponse::new(200, common::project_keys()),
    );
    click(cx, window, "retry");
    let sent = requests(&fixture, "createProjectKey");
    assert!(sent.len() > lost.len());
    for request in &sent {
        assert_eq!(request.operation_id, lost[0].operation_id);
        assert_eq!(request.body, lost[0].body);
        assert_eq!(request.path, lost[0].path);
    }
    assert!(spoken(cx, window).contains(key_text.as_str()));
    click(cx, window, "saved");
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_refused_key_is_never_shown(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_project();
    let (window, shell) = on_website(cx, &fixture).await;
    let dialog = new_key(cx, window, &shell, "CI");
    fixture.api.reply(
        "createProjectKey",
        FakeResponse::problem(409, "already_exists"),
    );
    click(cx, window, "submit");
    let key_text = requests(&fixture, "createProjectKey")[0].body["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(matches!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Editing(Some(_))
    ));
    assert!(!spoken(cx, window).contains(key_text.as_str()));
}

#[gpui_kit::test]
async fn a_key_is_revoked(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_project();
    let (window, _) = on_website(cx, &fixture).await;
    click(cx, window, format!("revoke-{KEY}"));
    let tree = spoken(cx, window);
    assert!(tree.contains(words::REVOKE_INTRO), "{tree}");
    fixture
        .api
        .reply("deleteProjectKey", FakeResponse::new(204, Value::Null));
    fixture.api.reply(
        "listProjectKeys",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    click(cx, window, "submit");
    let revoke = &requests(&fixture, "deleteProjectKey")[0];
    assert!(revoke.path.ends_with(KEY));
    assert_eq!(revoke.expected_version, Some(2));
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains(words::KEYS_EMPTY));
}

#[gpui_kit::test]
async fn a_project_without_keys_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, common::project()));
    fixture.answer_project_access();
    fixture.api.reply(
        "listProjectKeys",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    let (window, _) = on_website(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(words::KEYS_EMPTY), "{tree}");
    assert!(tree.contains(words::NEW_KEY), "{tree}");
}

#[gpui_kit::test]
async fn a_key_shows_its_details(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_project();
    let (window, _) = on_website(cx, &fixture).await;
    fixture.api.reply(
        "getProjectKey",
        FakeResponse::new(200, common::project_keys()["items"][0].clone()),
    );
    click(cx, window, format!("key-details-{KEY}"));
    settle(cx);
    assert!(requests(&fixture, "getProjectKey")[0].path.ends_with(KEY));
    let tree = spoken(cx, window);
    for expected in [
        words::KEY_SECTION,
        "Read the project, Change permanent workloads",
        KEY,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}
