//! The session, the Account screen and changes, against a fake API. The SDK's
//! own runtime carries every request, as in the application.

mod common;

use std::{
    cell::Cell,
    future,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

use canaveral_console::{
    api::{MutationState, Mutations, Session},
    bridge,
    model::{
        errors,
        session::{self as model, SignedOut},
        text,
    },
    screens::account::Names,
    shell::Shell,
};
use canaveral_sdk::{
    testing::FakeResponse, ApiOrigin, ClientOptions, Credentials, Error, ErrorCode,
};
use common::{open, settle, Fixture};
use gpui_kit::{
    div, test::TestWindowExt as _, AppContext as _, Context, Entity, IntoElement, Render,
    TestAppContext, VisualTestContext, Window,
};
use serde_json::json;

fn state(cx: &mut TestAppContext) -> model::Session {
    cx.update(|cx| Session::global(cx).read(cx).state().clone())
}

fn names(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Names {
    cx.update(|cx| shell.read(cx).account().read(cx).names().clone())
}

/// The text a screen reader gets for the whole window.
fn spoken(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) -> String {
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.debug_a11y_tree_json().unwrap()
    })
    .unwrap()
}

#[gpui_kit::test]
async fn the_session_of_the_command_line_tool_signs_the_console_in(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (_, shell) = open(cx, fixture.connection()).await;
    settle(cx);

    let model::Session::SignedIn(me) = state(cx) else {
        panic!("not signed in: {:?}", state(cx));
    };
    assert_eq!(me.account.display_name, "Ada Example");
    let Names::Loaded(names) = names(cx, &shell) else {
        panic!("the organisations did not load");
    };
    assert_eq!(names.len(), 2);
    let asked: Vec<_> = fixture
        .api
        .requests()
        .into_iter()
        .map(|r| r.operation)
        .collect();
    assert_eq!(asked, ["getMe", "listOrganisations"]);
    // Read-only: the session file is still the tool's.
    assert!(fixture.store.load(fixture.api.client().origin()).is_ok());
}

#[gpui_kit::test]
async fn the_account_screen_shows_who_is_signed_in(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.go_to(canaveral_console::model::route::Route::Account, window, cx)
        });
    })
    .unwrap();
    let tree = spoken(cx, window);
    for expected in [
        "Signed in as Ada Example",
        "Ada Example",
        "15 December 2025",
        text::OPERATOR,
        "Example Lab, Owner",
        "Example Works, Member",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn an_account_without_organisations_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut me = common::me();
    me["memberships"] = json!([]);
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.go_to(canaveral_console::model::route::Route::Account, window, cx)
        });
    })
    .unwrap();
    assert!(spoken(cx, window).contains(text::NO_ORGANISATIONS));
}

#[gpui_kit::test]
async fn a_failed_list_shows_why_and_loads_again(cx: &mut TestAppContext) {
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
    let expected = errors::code(&ErrorCode::Unavailable);
    assert_eq!(names(cx, &shell), Names::Failed(expected.clone()));
    // The session itself is fine.
    assert!(matches!(state(cx), model::Session::SignedIn(_)));

    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.go_to(canaveral_console::model::route::Route::Account, window, cx)
        });
    })
    .unwrap();
    assert!(spoken(cx, window).contains(expected.what.as_ref()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("reload", cx);
    })
    .unwrap();
    settle(cx);
    assert!(matches!(names(cx, &shell), Names::Loaded(_)));
}

#[gpui_kit::test]
async fn nobody_signed_in_means_signed_out(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert!(fixture.api.requests().is_empty(), "signed out asks nothing");
}

#[gpui_kit::test]
async fn a_session_for_another_installation_is_not_used(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_session_for(&ApiOrigin::new("http://127.0.0.1:9".parse().unwrap()).unwrap());
    open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(
        state(cx),
        model::Session::SignedOut(SignedOut::OtherInstallation)
    );
    assert!(fixture.api.requests().is_empty());
}

#[gpui_kit::test]
async fn an_expired_session_can_be_tried_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::problem(401, "unauthenticated"));
    let (window, _) = open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(state(cx), model::Session::Expired);

    // The person signs in again with the command line tool.
    fixture.answer_me();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("try-again", cx);
    })
    .unwrap();
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
}

#[gpui_kit::test]
async fn a_list_refused_for_an_expired_session_ends_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(401, "unauthenticated"),
    );
    open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(state(cx), model::Session::Expired);
}

#[gpui_kit::test]
async fn an_unreachable_installation_loses_the_connection(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.disconnect("getMe");
    open(cx, fixture.connection()).await;
    settle(cx);
    let model::Session::ConnectionLost(wording) = state(cx) else {
        panic!("{:?}", state(cx));
    };
    assert_eq!(
        wording.what,
        "The Console could not reach the installation."
    );
}

/// A view that sends a change when it opens, like a dialog.
struct Dialog;

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui_kit::test]
async fn closing_a_view_after_sending_keeps_the_outcome(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    // The first answer is lost. The SDK tries again by itself, after the view
    // that sent the change has closed.
    fixture.api.disconnect("editMe");
    fixture.api.reply(
        "editMe",
        FakeResponse::new(200, json!({ "displayName": "Ada" })),
    );
    let call = fixture
        .api
        .client()
        .edit_me(4, json!({ "displayName": "Ada" }));
    let sent = Rc::new(Cell::new(None));
    let slot = sent.clone();
    let dialog = cx
        .update(move |cx| {
            gpui_kit::open_window(Default::default(), cx, move |_, cx| {
                cx.new(move |cx: &mut Context<Dialog>| {
                    let mutations = Mutations::global(cx);
                    slot.set(Some(mutations.update(cx, |store, cx| store.send(call, cx))));
                    Dialog
                })
            })
        })
        .await
        .unwrap()
        .0;
    cx.update_window(dialog, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.windows().contains(&dialog));

    settle(cx);
    let id = sent.get().unwrap();
    let outcome = cx.update(|cx| Mutations::global(cx).read(cx).state(id).cloned());
    assert!(
        matches!(outcome, Some(MutationState::Done(ref data)) if data["displayName"] == "Ada"),
        "{outcome:?}"
    );
    let requests = fixture.api.requests();
    let edits: Vec<_> = requests
        .iter()
        .filter(|r| r.operation == "editMe")
        .collect();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].operation_id, edits[1].operation_id);
    assert_eq!(edits[0].body, edits[1].body);
}

#[gpui_kit::test]
async fn a_change_with_an_unknown_outcome_is_sent_again_as_itself(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
    let client = fixture.api.client_with(ClientOptions {
        mutation_retries: 0,
        ..ClientOptions::new(origin, Credentials::anonymous())
    });
    fixture.api.disconnect("editMe");
    let call = client.edit_me(4, json!({ "displayName": "Ada" }));
    let mutations = cx.update(|cx| Mutations::global(cx));
    let id = mutations.update(cx, |store, cx| store.send(call, cx));
    settle(cx);
    let failed = cx.update(|cx| mutations.read(cx).state(id).cloned());
    let Some(MutationState::Failed(error @ Error::UncertainMutation(_))) = failed else {
        panic!("{failed:?}");
    };
    assert_eq!(
        errors::describe(&error).then,
        "Try again. The Console sends the same change, so it is not made twice."
    );
    assert!(cx.update(|cx| mutations.read(cx).may_have_committed(id)));

    fixture.api.reply(
        "editMe",
        FakeResponse::new(200, json!({ "displayName": "Ada" })),
    );
    mutations.update(cx, |store, cx| store.retry(id, cx));
    settle(cx);
    let done = cx.update(|cx| mutations.read(cx).state(id).cloned());
    assert!(matches!(done, Some(MutationState::Done(_))), "{done:?}");
    let requests = fixture.api.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].operation_id, requests[1].operation_id);
    assert_eq!(requests[0].body, requests[1].body);
}

#[gpui_kit::test]
async fn dropping_a_task_aborts_its_request(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    open(cx, fixture.connection()).await;
    settle(cx);
    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let guard = SetOnDrop(dropped.clone());
    let task = cx.update(|cx| {
        bridge::run(cx, async move {
            let _guard = guard;
            future::pending::<()>().await
        })
    });
    assert_eq!(cx.update(|cx| bridge::pending(cx)), 1);
    drop(task);
    // GPUI drops a cancelled task's future when its executor next runs.
    cx.run_until_parked();
    for _ in 0..2_000 {
        if dropped.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(dropped.load(Ordering::SeqCst), "the future still runs");
    assert_eq!(cx.update(|cx| bridge::pending(cx)), 0);
}
