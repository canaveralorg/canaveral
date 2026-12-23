//! The Nodes and Node screens, with a fake API and an opt-in local daemon.

mod common;
#[cfg(feature = "daemon-integration")]
#[path = "nodes/revocation.rs"]
mod revocation;

use canaveral_console::{
    model::{errors, route::Route, text::nodes as words},
    screens::{change_dialog::Stage, node::NodeScreen},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, ErrorCode};
use common::{
    click, dialog_open, open, operations, press, retype, settle, spoken, visit, Fixture, NODE_ONE,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::json;

fn node_one() -> Route {
    Route::Node(NODE_ONE.parse().unwrap())
}

async fn on_nodes(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    (window, shell)
}

async fn on_node_one(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_operator();
    fixture.answer_node();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, node_one());
    (window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<NodeScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .node(NODE_ONE.parse().unwrap())
            .unwrap()
            .clone()
    })
}

fn stage(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Stage {
    let screen = screen(cx, shell);
    cx.update(|cx| {
        let dialog = screen.read(cx).dialog().expect("the dialog is open");
        dialog.read(cx).stage().clone()
    })
}

/// How often `operation` was sent.
fn reads(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|asked| *asked == operation)
        .count()
}

/// The request of `operation`, the last one sent.
fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rev()
        .find(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation} in {:?}", operations(fixture)))
}

#[gpui_kit::test]
async fn an_operator_lists_the_nodes_and_opens_one(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_nodes();
    let (window, shell) = on_nodes(cx, &fixture).await;
    let tree = spoken(cx, window);
    for expected in [
        "Node One, Active · control, vm, container · aarch64",
        "Node Two, Active · vm, container · aarch64",
        &words::open("Node One"),
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    fixture.answer_node();
    click(cx, window, format!("open-{NODE_ONE}"));
    // The new screen reads once it is drawn.
    spoken(cx, window);
    settle(cx);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), node_one());
    let tree = spoken(cx, window);
    for expected in [
        NODE_ONE,
        "Debian 12",
        "16.0 GiB",
        "100.0 GiB free of 200.0 GiB",
        "Shared by every organisation",
        "mesh-key-one",
        "192.0.2.10:7000",
        "4 CPUs, 8.0 GiB memory, 100.0 GiB disk, 0 bytes GPU memory",
        // The capacity, each budget beside its use.
        "1.5 CPUs reserved of 4 CPUs, 2.5 CPUs free",
        "2.0 GiB reserved of 8.0 GiB, 6.0 GiB free",
        "0 bytes reserved of 4.0 GiB, 4.0 GiB free",
        words::CAPACITY_INTRO,
        words::EDIT,
        words::ROTATE,
        words::FORCE_REMOVE,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn only_an_operator_reads_the_nodes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_nodes(cx, &fixture).await;
    for route in [Route::Nodes, node_one(), Route::Placement] {
        visit(cx, window, &shell, route);
        let tree = spoken(cx, window);
        assert!(tree.contains(&words::operator_only()[0]), "{tree}");
        for action in [words::EDIT, words::REMOVE, words::OPEN, "Explain"] {
            assert!(!tree.contains(&format!(r#""label": "{action}""#)), "{tree}");
        }
    }
    assert_eq!(operations(&fixture), ["getMe"]);
}

#[gpui_kit::test]
async fn an_edit_sends_only_what_changed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    click(cx, window, "edit");
    let fields = {
        let screen = screen(cx, &shell);
        cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields().to_vec())
    };
    // The fields start with what the node has.
    let values: Vec<_> = fields
        .iter()
        .map(|field| common::value(cx, field))
        .collect();
    assert_eq!(
        values,
        [
            "Node One",
            "control, vm, container",
            "4000, 8 GiB, 100 GiB, 0 bytes",
            "2000, 4 GiB, 50 GiB, 0 bytes",
            "500, 1 GiB, 10 GiB, 0 bytes",
        ]
    );

    // Nothing changed is refused before anything is sent.
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::NOTHING_CHANGED))
    );

    retype(cx, window, &fields[0], "Rack One");
    retype(cx, window, &fields[1], "control, container, browser");
    let mut renamed = common::node(NODE_ONE, "Rack One", true);
    renamed["version"] = json!(6);
    fixture
        .api
        .reply("editNode", FakeResponse::new(200, renamed.clone()));
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, renamed));
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::new(200, common::node_usage()));
    let usage_reads = reads(&fixture, "getNodeUsage");
    // Enter in a field sends the form, as Submit does.
    press(cx, window, &["enter"]);
    // The Capacity section reports the budgets, so it is read again too.
    assert_eq!(reads(&fixture, "getNodeUsage"), usage_reads + 1);

    let edit = request(&fixture, "editNode");
    assert_eq!(edit.path, format!("/nodes/{NODE_ONE}"));
    assert_eq!(edit.expected_version, Some(5));
    assert_eq!(
        edit.body,
        json!({
            "name": "Rack One",
            "roles": { "control": true, "host": ["container", "browser"] },
        })
    );
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Rack One"));
}

#[gpui_kit::test]
async fn an_edit_on_an_old_version_says_so_and_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    click(cx, window, "edit");
    let name = {
        let screen = screen(cx, &shell);
        cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[0].clone())
    };
    retype(cx, window, &name, "Rack One");
    fixture.answer_operator();
    let mut changed = common::node(NODE_ONE, "Rack Nine", true);
    changed["version"] = json!(6);
    changed["cluster"]["budgets"]["permanent"]["cpuMillicores"] = json!(5000);
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, changed.clone()));
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::new(200, common::node_usage()));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(15));
    settle(cx);
    assert!(spoken(cx, window).contains("Rack Nine"));
    fixture
        .api
        .reply("editNode", FakeResponse::problem(412, "version_conflict"));
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, changed));
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::new(200, common::node_usage()));
    click(cx, window, "submit");
    assert_eq!(stage(cx, &shell), Stage::Stale);
    let sent = request(&fixture, "editNode");
    assert_eq!(sent.expected_version, Some(5));
    assert_eq!(sent.body, json!({ "name": "Rack One" }));
    assert!(spoken(cx, window).contains("Rack Nine"));

    // Taking away a role that work uses is refused, in words.
    common::press(cx, window, &["escape"]);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert!(!dialog_open(cx, window));
    click(cx, window, "edit");
    let roles = {
        let screen = screen(cx, &shell);
        cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[1].clone())
    };
    retype(cx, window, &roles, "control");
    fixture.api.reply(
        "editNode",
        FakeResponse::problem(409, "role_has_reservations"),
    );
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::code(&ErrorCode::RoleHasReservations)))
    );
    // A role the API does not define is refused before anything is sent.
    retype(cx, window, &roles, "control, gpu");
    let sent = operations(&fixture).len();
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::ROLES_INVALID))
    );
    assert_eq!(operations(&fixture).len(), sent);
}

#[gpui_kit::test]
async fn a_removal_says_why_it_was_refused(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    for code in [
        "node_has_reservations",
        "node_has_direct_reservations",
        "last_control_node",
    ] {
        click(cx, window, "remove");
        fixture
            .api
            .reply("removeNode", FakeResponse::problem(409, code));
        click(cx, window, "submit");
        assert_eq!(
            stage(cx, &shell),
            Stage::Editing(Some(errors::code(&ErrorCode::from(code))))
        );
        let removal = request(&fixture, "removeNode");
        assert_eq!(removal.expected_version, Some(5));
        assert_eq!(removal.query, [("force".to_owned(), "false".to_owned())]);
        let tree = spoken(cx, window);
        let wording = errors::code(&ErrorCode::from(code));
        assert!(tree.contains(wording.what.as_ref()), "{tree}");
        click(cx, window, "cancel");
    }

    // Removal with reservations says so, and then reads the node again.
    click(cx, window, "force-remove");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::FORCE_REMOVE_INTRO), "{tree}");
    fixture
        .api
        .reply("removeNode", FakeResponse::new(204, json!(null)));
    let mut removed = common::node(NODE_ONE, "Node One", true);
    removed["cluster"]["state"] = json!("removed");
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, removed));
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    click(cx, window, "submit");
    let removal = request(&fixture, "removeNode");
    assert_eq!(removal.query, [("force".to_owned(), "true".to_owned())]);
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Removed"));
}
