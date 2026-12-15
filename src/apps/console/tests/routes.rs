//! The Routes screens, a route's hostname claim and its TCP publication,
//! against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{
        errors,
        route::Route,
        text::{permanent as shared, routes as words},
    },
    screens::{change_dialog::ChangeDialog, change_dialog::Stage, route::RouteScreen},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id, ErrorCode};
use common::{
    click, dialog_open, open, operations, retype, settle, spoken, visit, Fixture, DATABASE, LAB,
    LEASED, NODE_ONE, PROJECT, SERVICE, WEB,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{json, Value};

/// Ada Example, signed in, on the Routes screen, which shows the routes of
/// Example Website.
async fn on_routes(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_routes();
    visit(cx, window, &shell, Route::Routes);
    (window, shell)
}

/// Ada Example on the screen of a route, which reads `route` and then what it
/// publishes: `ingress` answers `operation`.
async fn on_route(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    (id, route): (&str, Value),
    (operation, ingress): (&str, FakeResponse),
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_routes(cx, fixture).await;
    fixture.api.reply("getRoute", FakeResponse::new(200, route));
    fixture.api.reply(operation, ingress);
    click(cx, window, format!("open-{id}"));
    settle(cx);
    (window, shell)
}

async fn on_web(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    hostname: FakeResponse,
) -> (AnyWindowHandle, Entity<Shell>) {
    on_route(cx, fixture, (WEB, common::web()), ("getHostname", hostname)).await
}

async fn on_database(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    publication: Value,
) -> (AnyWindowHandle, Entity<Shell>) {
    on_route(
        cx,
        fixture,
        (DATABASE, common::database()),
        ("getIngressPublication", FakeResponse::new(200, publication)),
    )
    .await
}

/// What a change of a route reads again, once each.
fn answer_reload(fixture: &Fixture, route: Value, (operation, ingress): (&str, FakeResponse)) {
    fixture.api.reply("getRoute", FakeResponse::new(200, route));
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    fixture.api.reply(operation, ingress);
}

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn route_screen(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    route: &str,
) -> Entity<RouteScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .route(id(LAB), id(PROJECT), id(route))
            .expect("the route is on screen")
            .clone()
    })
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>, route: &str) -> Entity<ChangeDialog> {
    let screen = route_screen(cx, shell, route);
    cx.update(|cx| screen.read(cx).dialog().expect("a dialog is open"))
}

fn list_dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    cx.update(|cx| {
        let screen = shell.read(cx).screens().routes().unwrap().read(cx);
        screen.dialog().expect("a dialog is open")
    })
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn field(
    cx: &mut TestAppContext,
    dialog: &Entity<ChangeDialog>,
    index: usize,
) -> canaveral_console::kit::Field {
    cx.update(|cx| dialog.read(cx).fields()[index].clone())
}

fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rfind(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation}"))
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|sent| *sent == operation)
        .count()
}

fn refused(code: ErrorCode) -> Stage {
    Stage::Editing(Some(errors::code(&code)))
}

#[gpui_kit::test]
async fn the_routes_of_a_project_are_listed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_routes(cx, &fixture).await;
    let list = request(&fixture, "listRoutes");
    assert!(list.path.contains(LAB) && list.path.contains(PROJECT));
    let tree = spoken(cx, window);
    for expected in [
        &format!(
            "Example Web, HTTPS app.example.com, to service {SERVICE}, port http, Desired, not published"
        ),
        &format!(
            "Example Database, TCP port 5432, to ephemeral request {LEASED}, port 5432, Desired, serving"
        ),
        "Open route Example Web",
        words::NEW,
        shared::NEW_JSON,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn an_https_route_shows_its_claim_and_the_proof_it_needs(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_web(cx, &fixture, FakeResponse::new(200, common::hostname())).await;
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::RouteDetail(id(LAB), id(PROJECT), id(WEB))
    );
    // An HTTPS route has no TCP publication to read.
    assert_eq!(count(&fixture, "getIngressPublication"), 0);
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Route""#,
        "Anyone",
        "Publish a TXT record named _canaveral.app.example.com with the value proof-example-1, then choose Verify.",
        "Pending: waiting for its proof",
        "Not requested",
        words::VERIFY,
        words::WITHDRAW_HOSTNAME,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(words::CLAIM), "{tree}");
}

#[gpui_kit::test]
async fn a_hostname_is_claimed_verified_and_withdrawn(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    // A route without a claim reads as having none.
    let (window, shell) = on_web(cx, &fixture, FakeResponse::problem(404, "not_found")).await;
    assert!(spoken(cx, window).contains(words::NO_HOSTNAME));

    click(cx, window, "claim");
    let claim = dialog(cx, &shell, WEB);
    let nodes = field(cx, &claim, 0);
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &claim),
        Stage::Editing(Some(errors::NODES_MISSING))
    );
    retype(cx, window, &nodes, NODE_ONE);
    fixture.api.reply(
        "claimHostname",
        FakeResponse::problem(409, "hostname_unavailable"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "claimHostname").body,
        json!({ "nodes": [NODE_ONE], "routeGeneration": 3 })
    );
    assert_eq!(stage(cx, &claim), refused(ErrorCode::HostnameUnavailable));
    fixture
        .api
        .reply("claimHostname", FakeResponse::new(200, common::hostname()));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::new(200, common::hostname())),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("_canaveral.app.example.com"));

    // Verify on the claim's generation; each is a new observation.
    click(cx, window, "verify");
    let verify = dialog(cx, &shell, WEB);
    fixture.api.reply(
        "verifyHostname",
        FakeResponse::problem(429, "hostname_verification_limited"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "verifyHostname").expected_version,
        Some(4)
    );
    assert_eq!(
        stage(cx, &verify),
        refused(ErrorCode::HostnameVerificationLimited)
    );
    let mut verified = common::hostname();
    verified["state"] = json!("verified");
    verified["verification"] = json!({
        "generation": 4, "observedAt": 1_765_757_000, "result": "matched",
        "verifier": { "nodeId": NODE_ONE, "incarnation": 1 },
    });
    fixture
        .api
        .reply("verifyHostname", FakeResponse::new(200, verified.clone()));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::new(200, verified)),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("the record matched"));

    click(cx, window, "withdraw-hostname");
    fixture
        .api
        .reply("withdrawHostname", FakeResponse::new(204, Value::Null));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::problem(404, "not_found")),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "withdrawHostname").expected_version,
        Some(4)
    );
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains(words::NO_HOSTNAME));
}

#[gpui_kit::test]
async fn a_tcp_publication_is_withdrawn_and_published(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_database(cx, &fixture, common::publication()).await;
    assert_eq!(count(&fixture, "getHostname"), 0);
    let tree = spoken(cx, window);
    for expected in ["Serving", "it serves", words::WITHDRAW_PUBLICATION] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    // Withdrawal is on the claim's generation, not the route's.
    click(cx, window, "withdraw-publication");
    let inert = json!({ "routeId": DATABASE, "state": "inert", "reason": "publication_required",
                        "port": null, "claimGeneration": null });
    fixture
        .api
        .reply("withdrawIngress", FakeResponse::new(204, Value::Null));
    answer_reload(
        &fixture,
        common::database(),
        ("getIngressPublication", FakeResponse::new(200, inert)),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "withdrawIngress").expected_version,
        Some(6)
    );
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Not published"));

    // Publishing is on the route's generation, with binds grouped by node.
    click(cx, window, "publish");
    let publish = dialog(cx, &shell, DATABASE);
    let binds = field(cx, &publish, 0);
    retype(cx, window, &binds, "192.0.2.1");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &publish),
        Stage::Editing(Some(errors::BINDS_INVALID))
    );
    retype(
        cx,
        window,
        &binds,
        &format!("{NODE_ONE}@192.0.2.9, {NODE_ONE}@192.0.2.1"),
    );
    fixture.api.reply(
        "publishIngress",
        FakeResponse::problem(409, "ingress_port_taken"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "publishIngress").body,
        json!({ "binds": [ { "nodeId": NODE_ONE, "addresses": ["192.0.2.1", "192.0.2.9"] } ],
                "routeGeneration": 2 })
    );
    assert_eq!(stage(cx, &publish), refused(ErrorCode::IngressPortTaken));
    fixture.api.reply(
        "publishIngress",
        FakeResponse::new(200, common::publication()),
    );
    answer_reload(
        &fixture,
        common::database(),
        (
            "getIngressPublication",
            FakeResponse::new(200, common::publication()),
        ),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_route_is_created_from_the_form_and_from_json(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_routes(cx, &fixture).await;
    click(cx, window, "new-route");
    let dialog = list_dialog(cx, &shell);
    for (index, text) in ["Example Shell", "2222", LEASED, "22"]
        .into_iter()
        .enumerate()
    {
        let field = field(cx, &dialog, index);
        retype(cx, window, &field, text);
    }
    click(cx, window, "listener-tcp");
    click(cx, window, "backend-environment");
    click(cx, window, "audience-project_members");
    fixture
        .api
        .reply("createRoute", FakeResponse::new(201, common::database()));
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    click(cx, window, "submit");
    let create = request(&fixture, "createRoute");
    assert_eq!(
        create.body,
        json!({ "spec": {
            "name": "Example Shell", "schemaVersion": 1,
            "workload": { "kind": "route", "config": {
                "listener": { "kind": "tcp", "port": 2222 },
                "backend": { "kind": "environment", "requestId": LEASED, "port": 22 },
                "audience": "project_members",
            } },
        } })
    );
    assert!(!dialog_open(cx, window));

    click(cx, window, "new-route-json");
    let dialog = list_dialog(cx, &shell);
    let spec = common::web()["spec"].clone();
    let json_field = field(cx, &dialog, 0);
    // A spec of another kind is refused before sending.
    retype(
        cx,
        window,
        &json_field,
        &common::builder()["spec"].to_string(),
    );
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SPEC_UNKNOWN))
    );
    retype(cx, window, &json_field, &spec.to_string());
    fixture
        .api
        .reply("createRoute", FakeResponse::new(201, common::web()));
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "createRoute").body,
        json!({ "spec": spec })
    );
    assert_eq!(count(&fixture, "createRoute"), 2);
}

#[gpui_kit::test]
async fn a_route_edited_meanwhile_is_read_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_web(cx, &fixture, FakeResponse::new(200, common::hostname())).await;
    click(cx, window, "edit");
    let edit = dialog(cx, &shell, WEB);
    let port = field(cx, &edit, 3);
    retype(cx, window, &port, "https");
    fixture
        .api
        .reply("editRoute", FakeResponse::problem(412, "version_conflict"));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::new(200, common::hostname())),
    );
    click(cx, window, "submit");
    let sent = request(&fixture, "editRoute");
    assert_eq!(sent.expected_version, Some(2));
    let config = &sent.body["spec"]["workload"]["config"];
    assert_eq!(config["backend"]["port"], "https");
    assert_eq!(config["listener"]["hostname"], "app.example.com");
    assert_eq!(
        stage(cx, &edit),
        Stage::Editing(Some(errors::CHANGED_MEANWHILE))
    );
    assert_eq!(count(&fixture, "getRoute"), 2);
}

#[gpui_kit::test]
async fn a_route_is_managed_and_its_deletion_refused_while_published(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_database(cx, &fixture, common::publication()).await;
    click(cx, window, "manage");
    click(cx, window, "manager-direct");
    fixture
        .api
        .reply("manageRoute", FakeResponse::new(200, common::database()));
    answer_reload(
        &fixture,
        common::database(),
        (
            "getIngressPublication",
            FakeResponse::new(200, common::publication()),
        ),
    );
    click(cx, window, "submit");
    let manage = request(&fixture, "manageRoute");
    assert_eq!(manage.expected_version, Some(5));
    assert_eq!(manage.body, json!({ "manager": { "kind": "direct" } }));
    assert!(!dialog_open(cx, window));

    click(cx, window, "delete");
    let delete = dialog(cx, &shell, DATABASE);
    fixture.api.reply(
        "deleteRoute",
        FakeResponse::problem(409, "ingress_withdrawal_pending"),
    );
    click(cx, window, "submit");
    assert_eq!(request(&fixture, "deleteRoute").expected_version, Some(5));
    assert_eq!(
        stage(cx, &delete),
        refused(ErrorCode::IngressWithdrawalPending)
    );
    assert!(spoken(cx, window).contains(&*errors::code(&ErrorCode::IngressWithdrawalPending).what));
}
