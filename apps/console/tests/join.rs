//! Join tokens on the Nodes screen, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{route::Route, text::cluster},
    screens::change_dialog::Stage,
    shell::Shell,
};
use canaveral_sdk::{compose_join_string, testing::FakeResponse, JoinMaterial};
use common::{
    click, click_far, dialog_open, open, operations, retype, settle, spoken, visit, Fixture,
    NODE_TWO, RACK_TOKEN,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
};
use serde_json::json;

async fn on_nodes(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_operator();
    fixture.answer_nodes();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    (window, shell)
}

fn reads(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|asked| *asked == operation)
        .count()
}

#[gpui_kit::test]
async fn the_tokens_are_listed_with_what_the_schema_has(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_nodes(cx, &fixture).await;
    let tree = spoken(cx, window);
    for expected in [
        "A join string sends a node to 192.0.2.10:7443.",
        "Rack two, Available · vm · expires 16 December 2025",
        &format!(
            "{}, Used · the default roles · expires 16 December 2025 · used by node {NODE_TWO}",
            cluster::UNNAMED
        ),
        "Revoke join token Rack two",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // A used token cannot be revoked.
    assert!(
        !tree.contains(&format!("Revoke join token {}", cluster::UNNAMED)),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn a_new_token_shows_its_join_string_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture).await;
    click_far(cx, window, "new-token");
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.dialog().expect("the dialog is open")
    });
    let fields = cx.update(|cx| dialog.read(cx).fields().to_vec());
    retype(cx, window, &fields[0], "Rack three");
    retype(cx, window, &fields[1], "vm");
    retype(cx, window, &fields[2], "3600");
    let id = "3b000000-0000-4000-8000-000000000003";
    fixture.api.reply(
        "createJoinToken",
        FakeResponse::new(
            201,
            json!({
                "id": id, "name": "Rack three", "createdAt": 1_765_756_800,
                "expiresAt": 1_765_760_400, "roles": { "control": false, "host": ["vm"] },
                "state": "available", "usedBy": null, "version": 1,
            }),
        ),
    );
    fixture.api.reply(
        "listJoinTokens",
        FakeResponse::new(200, common::join_tokens()),
    );
    click(cx, window, "submit");

    let create = fixture
        .api
        .requests()
        .into_iter()
        .find(|request| request.operation == "createJoinToken")
        .unwrap();
    let token = create.body["token"].as_str().unwrap().to_owned();
    assert_eq!(
        create.body,
        json!({
            "token": token, "name": "Rack three",
            "roles": { "control": false, "host": ["vm"] }, "ttlSeconds": 3600,
        })
    );
    assert!(create.operation_id.is_some());
    assert_eq!(reads(&fixture, "listJoinTokens"), 2);

    // The join string is the one the command line tool composes from the
    // same material and token.
    let material: JoinMaterial = serde_json::from_value(common::join_material()).unwrap();
    let expected = compose_join_string(material, &token).unwrap();
    let secret = cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.secret().expect("the join string is shown")
    });
    assert!(dialog_open(cx, window));
    assert!(cx.update(|cx| secret.read(cx).holds_secret()));
    let tree = spoken(cx, window);
    assert!(tree.contains(expected.expose()), "{tree}");
    assert!(tree.contains(cluster::JOIN_STRING_TITLE), "{tree}");

    click(cx, window, "saved");
    assert!(!dialog_open(cx, window));
    assert!(!cx.update(|cx| secret.read(cx).holds_secret()));
    assert!(!spoken(cx, window).contains(expected.expose()));
}

#[gpui_kit::test]
async fn a_new_token_on_its_way_keeps_its_dialog_open(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture).await;
    click_far(cx, window, "new-token");
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.dialog().expect("the dialog is open")
    });
    let fields = cx.update(|cx| dialog.read(cx).fields().to_vec());
    retype(cx, window, &fields[0], "Rack three");
    let answer = fixture.api.reply_later("createJoinToken");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("submit", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Sending
    );
    assert!(!cx.update(|cx| dialog.read(cx).can_close()));

    // Neither Cancel nor Escape closes it: the token is made anyway, and its
    // join string would be lost.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("cancel", cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(dialog_open(cx, window));
    assert_eq!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Sending
    );

    fixture.api.reply(
        "listJoinTokens",
        FakeResponse::new(200, common::join_tokens()),
    );
    answer.send(FakeResponse::new(
        201,
        json!({
            "id": "3b000000-0000-4000-8000-000000000003", "name": "Rack three",
            "createdAt": 1_765_756_800, "expiresAt": 1_765_760_400,
            "roles": { "control": false, "host": ["vm"] },
            "state": "available", "usedBy": null, "version": 1,
        }),
    ));
    settle(cx);
    let secret = cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.secret().expect("the join string is shown")
    });
    assert!(cx.update(|cx| secret.read(cx).holds_secret()));
    assert!(spoken(cx, window).contains(cluster::JOIN_STRING_TITLE));
}

#[gpui_kit::test]
async fn a_new_token_checks_its_fields_first(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture).await;
    click_far(cx, window, "new-token");
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.dialog().unwrap()
    });
    let fields = cx.update(|cx| dialog.read(cx).fields().to_vec());
    retype(cx, window, &fields[2], "an hour");
    click(cx, window, "submit");
    assert_eq!(reads(&fixture, "createJoinToken"), 0);
    let tree = spoken(cx, window);
    assert!(
        tree.contains(
            canaveral_console::model::errors::LIFETIME_INVALID
                .what
                .as_ref()
        ),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn an_operator_revokes_a_token(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_nodes(cx, &fixture).await;
    click_far(cx, window, format!("revoke-{RACK_TOKEN}"));
    assert!(spoken(cx, window).contains(cluster::REVOKE_INTRO));
    fixture
        .api
        .reply("revokeJoinToken", FakeResponse::new(204, json!(null)));
    let mut revoked = common::join_tokens();
    revoked["items"][0]["state"] = json!("revoked");
    fixture
        .api
        .reply("listJoinTokens", FakeResponse::new(200, revoked));
    click(cx, window, "submit");

    let revoke = fixture
        .api
        .requests()
        .into_iter()
        .find(|request| request.operation == "revokeJoinToken")
        .unwrap();
    assert_eq!(revoke.path, format!("/join-tokens/{RACK_TOKEN}"));
    assert_eq!(revoke.expected_version, Some(1));
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("Rack two, Revoked"), "{tree}");
    assert!(!tree.contains("Revoke join token Rack two"), "{tree}");
}
