//! Data that screens read, against a fake API: when it is read, cleared and
//! read again.

mod common;

use std::time::Duration;

use canaveral_console::{
    api::{live, Session},
    bridge,
    model::{
        errors,
        live::LiveState,
        route::Route,
        session::{self as model, SignedOut},
    },
};
use canaveral_sdk::{testing::FakeResponse, ErrorCode};
use common::{
    click_within, open, operations, organisations_state, settle, spoken, state, visit, Fixture,
};
use gpui_kit::{test::TestWindowExt as _, AppContext as _, TestAppContext};

fn advance(cx: &mut TestAppContext, seconds: u64) {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    settle(cx);
}

#[gpui_kit::test]
async fn visited_screens_share_a_read_and_refresh_remote_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(operations(&fixture), ["getMe"]);
    visit(cx, window, &shell, Route::Account);
    visit(cx, window, &shell, Route::Organisations);
    visit(cx, window, &shell, Route::Account);
    // Both screens share one read, and navigating does not start another.
    assert!(matches!(organisations_state(cx), LiveState::Loaded(items) if items.len() == 2));
    assert_eq!(operations(&fixture), ["getMe", "listOrganisations"]);

    let mut me = common::me();
    me["account"]["displayName"] = "New Account Name".into();
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, serde_json::json!({ "items": [], "nextCursor": null })),
    );
    advance(cx, 15);
    assert_eq!(organisations_state(cx), LiveState::Empty);
    assert!(spoken(cx, window).contains("New Account Name"));
    assert_eq!(operations(&fixture).len(), 4);
}

#[gpui_kit::test]
async fn signing_out_clears_and_signing_in_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));

    // `canaveral logout` in a terminal.
    let origin = fixture.api.client().origin().clone();
    let credentials = fixture.store.load(&origin).unwrap();
    assert!(fixture.store.forget(&credentials).unwrap());
    advance(cx, 1);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert_eq!(organisations_state(cx), LiveState::SignedOut);
    assert!(!spoken(cx, window).contains("Example Lab"));

    // `canaveral login`: the screen reads again by itself.
    fixture.answer_me();
    fixture.save_session_for(&origin);
    advance(cx, 1);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));
    assert_eq!(
        operations(&fixture),
        ["getMe", "listOrganisations", "getMe", "listOrganisations"]
    );
}

#[gpui_kit::test]
async fn a_failed_read_says_why_and_try_again_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(503, "unavailable"),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    let wording = errors::code(&ErrorCode::Unavailable);
    assert_eq!(organisations_state(cx), LiveState::Failed(wording.clone()));
    let tree = spoken(cx, window);
    assert!(tree.contains(wording.what.as_ref()), "{tree}");
    // A failure is left visible during backoff.
    advance(cx, 5);
    assert_eq!(operations(&fixture), ["getMe", "listOrganisations"]);

    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    click_within(cx, window, "organisations-data", "reload");
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));
    assert!(spoken(cx, window).contains("Example Works"));
}

#[gpui_kit::test]
async fn a_refresh_failure_clears_old_data_and_automatically_recovers(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    assert!(spoken(cx, window).contains("Example Works"));

    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(429, "rate_limited").header("Retry-After", "25"),
    );
    advance(cx, 15);
    assert!(matches!(organisations_state(cx), LiveState::Failed(_)));
    let tree = spoken(cx, window);
    assert!(!tree.contains("Example Works"));
    assert!(tree.contains("Try again in 25 seconds."), "{tree}");
    click_within(cx, window, "organisations-data", "reload");
    assert_eq!(operations(&fixture).len(), 4);

    fixture.answer_me();
    advance(cx, 24);
    assert!(matches!(organisations_state(cx), LiveState::Failed(_)));
    advance(cx, 1);
    assert!(spoken(cx, window).contains("Example Works"));
    assert_eq!(operations(&fixture).len(), 6);
}

#[gpui_kit::test]
async fn a_session_check_clears_old_data_and_reconnects(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Account);
    assert!(spoken(cx, window).contains("Ada Example"));

    fixture.api.disconnect("getMe");
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    advance(cx, 15);
    assert!(matches!(state(cx), model::Session::ConnectionLost(_)));
    assert_eq!(organisations_state(cx), LiveState::SignedOut);
    assert!(!spoken(cx, window).contains("Ada Example"));

    visit(cx, window, &shell, Route::Connection);
    fixture.api.disconnect("getMe");
    common::click(cx, window, "try-again");
    assert!(matches!(state(cx), model::Session::ConnectionLost(_)));
    let failed = operations(&fixture);
    fixture.answer_me();
    advance(cx, 29);
    assert_eq!(operations(&fixture), failed);
    advance(cx, 1);
    visit(cx, window, &shell, Route::Account);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert!(spoken(cx, window).contains("Ada Example"));
}

#[gpui_kit::test]
async fn a_saved_session_recovers_when_the_installation_is_down_at_startup(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    fixture.api.disconnect("getMe");
    let (_window, _) = open(cx, fixture.connection()).await;
    settle(cx);
    assert!(matches!(state(cx), model::Session::ConnectionLost(_)));

    fixture.answer_me();
    advance(cx, 15);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert_eq!(operations(&fixture), ["getMe", "getMe"]);
}

#[gpui_kit::test]
async fn an_expired_answer_ends_the_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::operator()));
    fixture.api.reply(
        "getInstallation",
        FakeResponse::new(200, common::installation()),
    );
    fixture.api.reply(
        "getInstallationDiagnostics",
        FakeResponse::new(200, common::diagnostics()),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Installation);
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::operator()));
    fixture.api.reply(
        "getInstallation",
        FakeResponse::problem(401, "unauthenticated"),
    );
    fixture.api.reply(
        "getInstallationDiagnostics",
        FakeResponse::new(200, common::diagnostics()),
    );
    advance(cx, 15);
    assert_eq!(state(cx), model::Session::Expired);
    // Every read of the ended session is gone, also the one that succeeded.
    let installation = cx.update(|cx| {
        let screen = shell.read(cx).screens().installation().unwrap().read(cx);
        (
            screen.installation().unwrap().read(cx).state().clone(),
            screen.diagnostics().unwrap().read(cx).state().clone(),
        )
    });
    assert_eq!(installation, (LiveState::SignedOut, LiveState::SignedOut));
    let completed = operations(&fixture);
    advance(cx, 120);
    assert_eq!(operations(&fixture), completed);
}

#[gpui_kit::test]
async fn a_profile_switch_drops_the_old_result(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Account);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));

    // Leave a refresh of the first profile in flight through the switch.
    let old = fixture.api.reply_later("listOrganisations");
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    cx.executor().advance_clock(Duration::from_secs(15));
    for _ in 0..5_000 {
        cx.run_until_parked();
        if operations(&fixture).len() == 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(operations(&fixture).len(), 4);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));

    // The other profile's installation has not answered yet.
    let answer = fixture.api.reply_later("getMe");
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("work", cx))
    });
    cx.run_until_parked();
    assert_eq!(organisations_state(cx), LiveState::SignedOut);
    assert!(!spoken(cx, window).contains("Example Lab"));

    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, serde_json::json!({ "items": [], "nextCursor": null })),
    );
    answer.send(FakeResponse::new(200, common::me()));
    settle(cx);
    // The other installation's account sees no organisation.
    assert_eq!(organisations_state(cx), LiveState::Empty);
    old.send(FakeResponse::problem(401, "unauthenticated"));
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert_eq!(organisations_state(cx), LiveState::Empty);
}

#[gpui_kit::test]
async fn a_newer_read_replaces_an_older_one(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    // The first read never answers.
    fixture.api.hang("listOrganisations");
    let (window, shell) = open(cx, fixture.connection()).await;
    cx.run_until_parked();
    visit_without_waiting(cx, window, &shell);
    assert_eq!(organisations_state(cx), LiveState::Loading);

    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    let organisations = cx.update(live::organisations);
    organisations.update(cx, |live, cx| live.reload(cx));
    // `settle` waits for every request: the first one was aborted.
    settle(cx);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));
    assert_eq!(cx.update(|cx| bridge::pending(cx)), 0);
}

/// Goes to the Account screen without waiting for the SDK.
fn visit_without_waiting(
    cx: &mut TestAppContext,
    window: gpui_kit::AnyWindowHandle,
    shell: &gpui_kit::Entity<canaveral_console::shell::Shell>,
) {
    for _ in 0..100 {
        if matches!(state(cx), model::Session::SignedIn(_)) {
            break;
        }
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(1));
    }
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Account, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}
