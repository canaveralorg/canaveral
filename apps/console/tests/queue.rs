//! The Queue screens, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{errors, route::Route, text::queue as words},
    screens::{
        change_dialog::{ChangeDialog, Stage},
        ephemeral::EphemeralScreen,
    },
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id, ErrorCode};
use common::{
    click, dialog_open, open, operations, retype, settle, spoken, visit, Fixture, LAB, LEASED,
    PROJECT, WAITING,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::json;

const DOCS: &str = "9b000000-0000-4000-8000-000000000002";
const WORKS: &str = "7e000000-0000-4000-8000-000000000002";

/// Ada Example, signed in, as an operator or not, on the Queue screen, which
/// shows the requests of Example Website.
async fn on_queue(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    operator: bool,
) -> (AnyWindowHandle, Entity<Shell>) {
    let me = if operator {
        common::operator()
    } else {
        common::me()
    };
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_queue(operator);
    visit(cx, window, &shell, Route::Queue);
    (window, shell)
}

/// Ada Example on the screen of one request of Example Website.
async fn on_request(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    request: &str,
    answer: serde_json::Value,
    fits: bool,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_queue(cx, fixture, false).await;
    answer_request(fixture, answer, fits);
    click(cx, window, format!("open-{request}"));
    settle(cx);
    (window, shell)
}

/// What the screen of a request reads, once each.
fn answer_request(fixture: &Fixture, answer: serde_json::Value, fits: bool) {
    fixture
        .api
        .reply("getEphemeral", FakeResponse::new(200, answer));
    let placement = if fits {
        json!({ "fits": true, "reason": null })
    } else {
        json!({ "fits": false, "reason": "ephemeral_quota" })
    };
    fixture
        .api
        .reply("explainEphemeral", FakeResponse::new(200, placement));
}

/// What a change of a request reads again, once each.
fn answer_reload(fixture: &Fixture, answer: serde_json::Value) {
    answer_request(fixture, answer, true);
    fixture.api.reply(
        "listEphemeral",
        FakeResponse::new(200, common::ephemeral_requests()),
    );
}

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>, request: &str) -> Entity<ChangeDialog> {
    let screen: Entity<EphemeralScreen> = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .ephemeral(id(LAB), id(PROJECT), id(request))
            .expect("the request is on screen")
            .clone()
    });
    cx.update(|cx| screen.read(cx).dialog().expect("a dialog is open"))
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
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

#[gpui_kit::test]
async fn an_operator_sees_the_installation_queue_and_the_ceiling(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_queue(cx, &fixture, true).await;
    assert_eq!(count(&fixture, "getEphemeralQueue"), 1);
    assert!(request(&fixture, "getOrganisationEphemeralCeiling")
        .path
        .contains(LAB));
    let tree = spoken(cx, window);
    for expected in [
        words::INSTALLATION_SECTION,
        &words::waiting(3),
        words::CEILING,
        words::ORGANISATION_POLICY,
        words::PROJECT_POLICY,
        words::POLICY_READ_ONLY,
        // The ceiling's own numbers, beside the policies'.
        "9 at most",
        "6 at most",
        "4 at most",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_project_lists_its_requests_and_its_policies(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_queue(cx, &fixture, false).await;
    // Someone who is not an operator reads neither the installation's queue
    // nor the ceiling, and is told so.
    assert_eq!(count(&fixture, "getEphemeralQueue"), 0);
    assert_eq!(count(&fixture, "getOrganisationEphemeralCeiling"), 0);
    let list = request(&fixture, "listEphemeral");
    assert!(list.path.contains(LAB) && list.path.contains(PROJECT));
    let tree = spoken(cx, window);
    for expected in [
        words::OPERATOR_ONLY,
        "Linux sandbox example/ci, Waiting",
        "Linux sandbox example/db, Ready",
        "lease until 15 December 2025, 01:03 UTC",
        "Open request Linux sandbox example/ci",
        words::PROJECT_POLICY,
        // Ada Example owns Example Lab, so she reads its policy too.
        words::ORGANISATION_POLICY,
        "2 hours",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(words::CEILING), "{tree}");

    // A project without requests says so.
    fixture.api.reply(
        "listEphemeral",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    fixture.api.reply(
        "getProjectEphemeralPolicy",
        FakeResponse::new(200, common::ephemeral_policy(1)),
    );
    fixture.api.reply(
        "getOrganisationEphemeralPolicy",
        FakeResponse::new(200, common::ephemeral_policy(6)),
    );
    click(cx, window, format!("project-{DOCS}"));
    settle(cx);
    assert!(request(&fixture, "listEphemeral").path.contains(DOCS));
    assert!(spoken(cx, window).contains(words::EMPTY));
}

#[gpui_kit::test]
async fn a_member_of_an_organisation_does_not_read_its_policy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_queue(cx, &fixture, false).await;
    assert_eq!(count(&fixture, "getOrganisationEphemeralPolicy"), 1);
    fixture.api.reply(
        "listProjects",
        FakeResponse::new(
            200,
            json!({ "items": [ { "id": DOCS, "name": "Example Tools", "createdAt": 1,
                                 "version": 1,
                                 "project": { "organisationId": WORKS, "projectId": DOCS } } ],
                    "nextCursor": null }),
        ),
    );
    fixture.api.reply(
        "listEphemeral",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    // Only a project owner may read the project's policy; the refusal is
    // worded where the policy would be.
    fixture.api.reply(
        "getProjectEphemeralPolicy",
        FakeResponse::problem(403, "forbidden"),
    );
    click(cx, window, format!("organisation-{WORKS}"));
    settle(cx);
    assert_eq!(count(&fixture, "getOrganisationEphemeralPolicy"), 1);
    let tree = spoken(cx, window);
    assert!(!tree.contains(words::ORGANISATION_POLICY), "{tree}");
    assert!(
        tree.contains(&*errors::code(&ErrorCode::Forbidden).what),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn a_request_shows_its_lease_and_what_holds_it_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, LEASED, common::leased_request(), true).await;
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::Ephemeral(id(LAB), id(PROJECT), id(LEASED))
    );
    assert!(request(&fixture, "explainEphemeral").path.contains(LEASED));
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Ephemeral request""#,
        "It fits: nothing holds this request back.",
        words::LEASE_SECTION,
        "15 December 2025, 01:03 UTC",
        "example/db, from the installation",
        words::RENEW,
        words::RELEASE,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // A request that holds a lease no longer waits, so it cannot be
    // cancelled.
    assert!(!tree.contains(words::CANCEL), "{tree}");
}

#[gpui_kit::test]
async fn a_waiting_request_says_why_and_is_cancelled(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, WAITING, common::waiting_request(), false).await;
    let tree = spoken(cx, window);
    for expected in [words::NO_LEASE, "quota is used up", words::CANCEL] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(words::RENEW), "{tree}");

    click(cx, window, "cancel-request");
    let dialog = dialog(cx, &shell, WAITING);
    fixture.api.reply(
        "cancelEphemeral",
        FakeResponse::problem(409, "ephemeral_transition"),
    );
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::code(&ErrorCode::EphemeralTransition)))
    );
    let mut cancelled = common::waiting_request();
    cancelled["state"] = json!("cancelled");
    fixture
        .api
        .reply("cancelEphemeral", FakeResponse::new(200, cancelled.clone()));
    answer_reload(&fixture, cancelled);
    click(cx, window, "submit");
    let cancel = request(&fixture, "cancelEphemeral");
    assert!(cancel.path.ends_with(&format!("{WAITING}/cancel")));
    assert_eq!(cancel.body, json!({ "generation": 2 }));
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "getEphemeral"), 2);
    assert!(spoken(cx, window).contains("Cancelled"));
}

#[gpui_kit::test]
async fn a_lease_is_renewed_and_released(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, LEASED, common::leased_request(), true).await;
    click(cx, window, "renew");
    let renew = dialog(cx, &shell, LEASED);
    let lifetime = cx.update(|cx| renew.read(cx).fields()[0].clone());
    retype(cx, window, &lifetime, "soon");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &renew),
        Stage::Editing(Some(errors::SECONDS_INVALID))
    );
    retype(cx, window, &lifetime, "600");
    fixture.api.reply(
        "renewEphemeral",
        FakeResponse::problem(409, "ephemeral_intent_conflict"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "renewEphemeral").body,
        json!({ "generation": 2, "ttlSeconds": 600 })
    );
    assert_eq!(
        stage(cx, &renew),
        Stage::Editing(Some(errors::code(&ErrorCode::EphemeralIntentConflict)))
    );
    fixture.api.reply(
        "renewEphemeral",
        FakeResponse::new(200, common::leased_request()),
    );
    answer_reload(&fixture, common::leased_request());
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));

    click(cx, window, "release");
    fixture.api.reply(
        "releaseEphemeral",
        FakeResponse::new(200, common::leased_request()),
    );
    answer_reload(&fixture, common::leased_request());
    click(cx, window, "submit");
    let release = request(&fixture, "releaseEphemeral");
    assert!(release.path.ends_with(&format!("{LEASED}/release")));
    assert_eq!(release.body, json!({ "generation": 2 }));
    assert!(!dialog_open(cx, window));
}
