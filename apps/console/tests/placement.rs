//! The Placement screen, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{errors, route::Route, text::cluster},
    screens::placement::PlacementScreen,
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, ErrorCode};
use common::{
    click, click_far, open, operations, press, retype, settle, spoken, visit, Fixture, NODE_ONE,
    NODE_TWO,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{json, Value};

async fn on_placement(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_operator();
    fixture.answer_nodes();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    // The Nodes screen leads here.
    click(cx, window, "explain-placement");
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Placement);
    spoken(cx, window);
    (window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<PlacementScreen> {
    cx.update(|cx| shell.read(cx).screens().placement().unwrap().clone())
}

/// Fills the form, field by field, in its order.
fn fill(cx: &mut TestAppContext, window: AnyWindowHandle, shell: &Entity<Shell>, values: &[&str]) {
    let screen = screen(cx, shell);
    let fields = cx.update(|cx| screen.read(cx).fields().to_vec());
    assert_eq!(fields.len(), 10);
    for (field, value) in fields.iter().zip(values) {
        retype(cx, window, field, value);
    }
}

fn amounts(cpu: u64, memory: u64) -> Value {
    json!({ "cpuMillicores": cpu, "memoryBytes": memory, "diskBytes": 0, "gpuMemoryBytes": 0 })
}

fn place(node: &str) -> Value {
    json!({
        "kind": "place", "node": { "nodeId": node, "incarnation": 1 },
        "resources": amounts(2000, 4 << 30), "borrowed": amounts(0, 0),
        "expectedRevision": 12,
    })
}

fn blocked(reason: &str) -> Value {
    json!({ "kind": "blocked", "reason": reason })
}

#[gpui_kit::test]
async fn a_query_is_sent_as_the_contract_encodes_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(&cluster::placement_intro()[1]), "{tree}");
    let organisation = "7e000000-0000-4000-8000-000000000001";
    fill(
        cx,
        window,
        &shell,
        &[
            "aarch64",
            "vm",
            "Ephemeral",
            "2000",
            "4 GiB",
            "20 GiB",
            "0",
            organisation,
            "yes",
            NODE_TWO,
        ],
    );
    fixture.api.reply(
        "explainPlacement",
        FakeResponse::new(
            200,
            json!({
                "decision": place(NODE_TWO),
                "nodes": [
                    { "node": { "nodeId": NODE_ONE, "incarnation": 1 },
                      "decision": blocked("node_affinity_mismatch") },
                    { "node": { "nodeId": NODE_TWO, "incarnation": 1 },
                      "decision": place(NODE_TWO) },
                ],
            }),
        ),
    );
    // Enter in a field asks, as Explain does.
    press(cx, window, &["enter"]);

    let asked = fixture
        .api
        .requests()
        .into_iter()
        .find(|request| request.operation == "explainPlacement")
        .unwrap();
    let mut query = asked.query.clone();
    query.sort();
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    let mut expected = vec![
        pair("architecture", "aarch64"),
        pair("role", "vm"),
        pair("bucket", "ephemeral"),
        pair("cpuMillicores", "2000"),
        pair("memoryBytes", "4294967296"),
        pair("diskBytes", "21474836480"),
        pair("gpuMemoryBytes", "0"),
        pair("organisationId", organisation),
        pair("failover", "true"),
        pair("requiredNode", NODE_TWO),
    ];
    expected.sort();
    assert_eq!(query, expected);

    let tree = spoken(cx, window);
    let mismatch = errors::code(&ErrorCode::NodeAffinityMismatch);
    for expected in [
        format!("The installation would place it on node {NODE_TWO}."),
        format!("{NODE_ONE}, Would not take it. {}", mismatch.what),
        format!(
            "{NODE_TWO}, Would take it: 2 CPUs, 4.0 GiB memory, 0 bytes disk, 0 bytes GPU memory."
        ),
    ] {
        assert!(tree.contains(&expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn no_node_selected_says_why(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    fill(
        cx,
        window,
        &shell,
        &[
            "x86_64",
            "container",
            "permanent",
            "64000",
            "1 TiB",
            "0",
            "0",
        ],
    );
    fixture.api.reply(
        "explainPlacement",
        FakeResponse::new(
            200,
            json!({
                "decision": blocked("no_eligible_node"),
                "nodes": [
                    { "node": { "nodeId": NODE_ONE, "incarnation": 1 },
                      "decision": blocked("insufficient_cpu") },
                ],
            }),
        ),
    );
    click_far(cx, window, "explain");
    let tree = spoken(cx, window);
    for expected in [
        format!(
            "No node would take it. {}",
            errors::code(&ErrorCode::NoEligibleNode).what
        ),
        format!(
            "{NODE_ONE}, Would not take it. {}",
            errors::code(&ErrorCode::InsufficientCpu).what
        ),
    ] {
        assert!(tree.contains(&expected), "lacks {expected}: {tree}");
    }
    let asked = fixture
        .api
        .requests()
        .into_iter()
        .find(|request| request.operation == "explainPlacement")
        .unwrap();
    // Without them, the optional parameters keep the API's defaults.
    assert!(asked
        .query
        .iter()
        .all(|(name, _)| !["organisationId", "requiredNode"].contains(&name.as_str())));
}

#[gpui_kit::test]
async fn the_form_is_checked_before_anything_is_sent(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    for (values, wording) in [
        (
            vec!["", "vm", "permanent", "1", "0", "0", "0"],
            errors::ARCHITECTURE_INVALID,
        ),
        (
            vec!["x86_64", "gpu", "permanent", "1", "0", "0", "0"],
            errors::ROLE_INVALID,
        ),
        (
            vec!["x86_64", "vm", "later", "1", "0", "0", "0"],
            errors::BUCKET_INVALID,
        ),
        (
            vec!["x86_64", "vm", "permanent", "two", "0", "0", "0"],
            errors::CPU_INVALID,
        ),
        (
            vec!["x86_64", "vm", "permanent", "1", "4 GB", "0", "0"],
            errors::SIZE_INVALID,
        ),
    ] {
        fill(cx, window, &shell, &values);
        click_far(cx, window, "explain");
        let screen = screen(cx, &shell);
        assert_eq!(
            cx.update(|cx| screen.read(cx).problem().cloned()),
            Some(wording.clone())
        );
        assert!(spoken(cx, window).contains(wording.what.as_ref()));
    }
    assert!(!operations(&fixture).contains(&"explainPlacement".to_owned()));
}
