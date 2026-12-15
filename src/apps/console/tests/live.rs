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

/// One poll of the profiles: the clock moves on a second.
fn poll(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
}

#[gpui_kit::test]
async fn a_read_loads_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(operations(&fixture), ["getMe"]);
    visit(cx, window, &shell, Route::Account);
    visit(cx, window, &shell, Route::Organisations);
    visit(cx, window, &shell, Route::Account);
    // Both screens share one read, and a visit does not read again.
    assert!(matches!(organisations_state(cx), LiveState::Loaded(items) if items.len() == 2));
    assert_eq!(operations(&fixture), ["getMe", "listOrganisations"]);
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
    poll(cx);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert_eq!(organisations_state(cx), LiveState::SignedOut);
    assert!(!spoken(cx, window).contains("Example Lab"));

    // `canaveral login`: the screen reads again by itself.
    fixture.answer_me();
    fixture.save_session_for(&origin);
    poll(cx);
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
    // Not tried again by itself.
    cx.executor().advance_clock(Duration::from_secs(5));
    settle(cx);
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
async fn an_expired_answer_ends_the_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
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
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Installation);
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
