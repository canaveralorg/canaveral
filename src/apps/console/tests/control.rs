//! The defaults for joining nodes, a node's identity and the control set,
//! against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{
        errors,
        route::Route,
        text::{cluster, nodes as words},
    },
    screens::change_dialog::{ChangeDialog, Stage},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, ErrorCode};
use common::{
    click, click_far, dialog_open, open, operations, retype, settle, spoken, visit, Fixture,
    NODE_ONE, NODE_TWO,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{json, Value};

async fn on_nodes(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    pending: Value,
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_operator();
    fixture.answer_nodes_with(pending);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    (window, shell)
}

/// Whether the control set that the screen read has a change waiting.
fn fixture_has_waiting(shell: &Entity<Shell>, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen
            .control()
            .and_then(|live| live.read(cx).state().loaded().cloned())
            .is_some_and(|report| report.pending.is_some())
    })
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.dialog().expect("the dialog is open")
    })
}

fn fields(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Vec<canaveral_console::kit::Field> {
    let dialog = dialog(cx, shell);
    cx.update(|cx| dialog.read(cx).fields().to_vec())
}

fn stage(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Stage {
    let dialog = dialog(cx, shell);
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rev()
        .find(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation} in {:?}", operations(fixture)))
}

fn position(index: u64, term: u64) -> Value {
    json!({ "index": index, "term": term, "leader": NODE_ONE })
}

const OPERATION: &str = "9c000000-0000-4000-8000-000000000001";

/// A change of voters that waits for a checkpoint, before its joint step.
fn waiting() -> Value {
    json!({
        "kind": "transition_voters", "nodes": [NODE_ONE, NODE_TWO],
        "operationId": OPERATION, "intentPosition": position(413, 2),
        "expectedRevision": position(412, 2), "jointRevision": null,
        "checkpointRequired": position(410, 2),
    })
}

#[gpui_kit::test]
async fn an_operator_reads_and_sets_the_defaults(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture, Value::Null).await;
    let tree = spoken(cx, window);
    for expected in [
        words::DEFAULTS_INTRO,
        "container",
        "2 CPUs, 4.0 GiB memory, 50.0 GiB disk, 0 bytes GPU memory",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    click_far(cx, window, "change-defaults");
    let fields = fields(cx, &shell);
    assert_eq!(common::value(cx, &fields[0]), "container");
    retype(cx, window, &fields[0], "vm, container");
    retype(cx, window, &fields[1], "8000, 16 GiB, 200 GiB, 0");
    let mut changed = common::node_defaults();
    changed["version"] = json!(3);
    fixture
        .api
        .reply("setNodeDefaults", FakeResponse::new(200, changed.clone()));
    fixture
        .api
        .reply("getNodeDefaults", FakeResponse::new(200, changed));
    click(cx, window, "submit");

    let set = request(&fixture, "setNodeDefaults");
    assert_eq!(set.expected_version, Some(2));
    let mut budgets = common::budgets();
    budgets["permanent"] = json!({
        "cpuMillicores": 8000, "memoryBytes": 16_u64 << 30, "diskBytes": 200_u64 << 30,
        "gpuMemoryBytes": 0,
    });
    assert_eq!(
        set.body,
        json!({ "roles": { "control": false, "host": ["vm", "container"] }, "budgets": budgets })
    );
    assert!(!dialog_open(cx, window));
    assert_eq!(
        operations(&fixture)
            .iter()
            .filter(|operation| *operation == "getNodeDefaults")
            .count(),
        2
    );
}

#[gpui_kit::test]
async fn an_operator_rotates_a_node_identity(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_node();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let node = Route::Node(NODE_ONE.parse().unwrap());
    visit(cx, window, &shell, node);
    click(cx, window, "rotate");
    let screen = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .node(NODE_ONE.parse().unwrap())
            .unwrap()
            .clone()
    });
    let dialog = cx.update(|cx| screen.read(cx).dialog().unwrap());
    let fields = cx.update(|cx| dialog.read(cx).fields().to_vec());
    assert_eq!(common::value(cx, &fields[0]), "mesh-key-one");
    assert!(spoken(cx, window).contains(words::ROTATE_INTRO));

    retype(cx, window, &fields[0], "mesh-key-two");
    retype(cx, window, &fields[1], "192.0.2.11:7000, 192.0.2.12:7000");
    fixture.api.reply(
        "rotateNodeIdentity",
        FakeResponse::problem(409, "node_identity_in_use"),
    );
    click(cx, window, "submit");
    assert_eq!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Editing(Some(errors::code(&ErrorCode::NodeIdentityInUse)))
    );
    let rotation = request(&fixture, "rotateNodeIdentity");
    assert_eq!(rotation.expected_version, Some(5));
    assert_eq!(
        rotation.body,
        json!({
            "meshPublicKey": "mesh-key-two",
            "endpoints": ["192.0.2.11:7000", "192.0.2.12:7000"],
        })
    );

    retype(cx, window, &fields[0], " ");
    click(cx, window, "submit");
    assert_eq!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Editing(Some(errors::MESH_KEY_MISSING))
    );
}

#[gpui_kit::test]
async fn the_control_set_shows_voters_and_members_awaiting_confirmation(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_nodes(cx, &fixture, Value::Null).await;
    let tree = spoken(cx, window);
    for expected in [
        cluster::CONTROL_INTRO,
        cluster::NO_PENDING,
        cluster::PREPARE,
        // The voters, and the leader.
        NODE_ONE,
        "Entry 412, term 2",
        // Node Two last confirmed an older control set.
        &format!("{NODE_TWO}, Last confirmed entry 40, term 1"),
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(r#""label": "Apply""#), "{tree}");
}

#[gpui_kit::test]
async fn a_prepare_is_sent_against_the_committed_control_set(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture, Value::Null).await;
    click_far(cx, window, "prepare");
    let field = fields(cx, &shell)[0].clone();
    retype(cx, window, &field, "{not json");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHANGE_NOT_JSON))
    );

    let change = json!({ "RemoveLearner": { "identity": {
        "epoch": 3, "incarnation": 1, "installation_id": "1a000000-0000-4000-8000-000000000001",
        "node_id": NODE_TWO,
    } } });
    retype(cx, window, &field, &change.to_string());
    fixture.api.reply(
        "manageControlMembership",
        FakeResponse::new(
            200,
            json!({ "operationId": OPERATION, "position": position(413, 2) }),
        ),
    );
    fixture.api.reply(
        "getControlSet",
        FakeResponse::new(200, common::control_set(waiting())),
    );
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    click(cx, window, "submit");
    let prepare = request(&fixture, "manageControlMembership");
    assert_eq!(
        prepare.body,
        json!({ "action": "prepare", "expectedRevision": position(412, 2), "change": change })
    );
    assert!(prepare.operation_id.is_some());
    assert!(!dialog_open(cx, window));
    // The waiting change shows, with its steps.
    let tree = spoken(cx, window);
    for expected in [
        "Change the voters",
        "Entry 413, term 2",
        OPERATION,
        cluster::APPLY,
        cluster::ARCHIVE,
        cluster::WITHDRAW,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn each_step_of_a_waiting_change_sends_its_own_body(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture, waiting()).await;
    assert!(fixture_has_waiting(&shell, cx));
    for (step, intro, body) in [
        (
            "apply",
            cluster::APPLY_INTRO,
            json!({ "action": "apply", "expectedRevision": position(412, 2) }),
        ),
        (
            "archive",
            cluster::ARCHIVE_INTRO,
            json!({ "action": "archive", "position": position(410, 2) }),
        ),
        (
            "withdraw",
            cluster::WITHDRAW_INTRO,
            json!({ "action": "withdraw", "intentPosition": position(413, 2) }),
        ),
    ] {
        click_far(cx, window, step);
        assert!(spoken(cx, window).contains(intro), "{step}");
        fixture.api.reply(
            "manageControlMembership",
            FakeResponse::new(
                200,
                json!({ "operationId": OPERATION, "position": position(414, 2) }),
            ),
        );
        fixture.api.reply(
            "getControlSet",
            FakeResponse::new(200, common::control_set(waiting())),
        );
        fixture
            .api
            .reply("listNodes", FakeResponse::new(200, common::nodes()));
        click(cx, window, "submit");
        let sent = request(&fixture, "manageControlMembership");
        assert_eq!(sent.body, body, "{step}");
        // Every step of a change reuses its operation ID.
        assert_eq!(
            sent.operation_id.map(|id| id.to_string()).as_deref(),
            Some(OPERATION),
            "{step}"
        );
        assert!(!dialog_open(cx, window), "{step}");
    }
}

#[gpui_kit::test]
async fn an_open_confirmation_keeps_the_operation_it_showed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture, waiting()).await;
    click_far(cx, window, "apply");

    let newer = "9c000000-0000-4000-8000-000000000002";
    let mut pending = waiting();
    pending["operationId"] = json!(newer);
    pending["expectedRevision"] = position(417, 2);
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::operator()));
    fixture.answer_nodes_with(pending.clone());
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(15));
    settle(cx);
    assert!(spoken(cx, window).contains(newer));

    fixture.api.reply(
        "manageControlMembership",
        FakeResponse::problem(409, "operation_conflict"),
    );
    fixture.api.reply(
        "getControlSet",
        FakeResponse::new(200, common::control_set(pending)),
    );
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    click(cx, window, "submit");
    let sent = request(&fixture, "manageControlMembership");
    assert_eq!(sent.operation_id.unwrap().to_string(), OPERATION);
    assert_eq!(
        sent.body,
        json!({ "action": "apply", "expectedRevision": position(412, 2) })
    );
    assert_eq!(stage(cx, &shell), Stage::Stale);
}

#[gpui_kit::test]
async fn a_refused_step_is_worded(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_nodes(cx, &fixture, waiting()).await;
    for code in [
        "control_checkpoint_required",
        "control_membership_required",
        "stale_incarnation",
    ] {
        click_far(cx, window, "apply");
        fixture
            .api
            .reply("manageControlMembership", FakeResponse::problem(409, code));
        click(cx, window, "submit");
        let wording = errors::code(&ErrorCode::from(code));
        assert_eq!(stage(cx, &shell), Stage::Editing(Some(wording.clone())));
        let tree = spoken(cx, window);
        assert!(tree.contains(wording.what.as_ref()), "{tree}");
        click(cx, window, "cancel");
    }
}
