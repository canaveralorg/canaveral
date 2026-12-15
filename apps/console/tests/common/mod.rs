//! What the tests of the window share: a fake API, a session file of their
//! own and a way to wait for the SDK's runtime. No test reaches a network or
//! the session file in the home folder.

#![allow(dead_code)]

use std::{thread, time::Duration};

mod fixture;

use canaveral_console::{
    api::Connection, bridge, init, kit::Field, screens::connection::ConnectionScreen, shell::Shell,
    window_options,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
};

pub use fixture::*;

/// Opens the window the way the application does, on this connection.
pub async fn open(
    cx: &mut TestAppContext,
    connection: Connection,
) -> (AnyWindowHandle, Entity<Shell>) {
    // The SDK's runtime has threads of its own, which wake GPUI's tasks. This
    // is how GPUI lets a test do that.
    cx.executor().allow_parking();
    cx.update(|cx| {
        init(connection, cx);
        gpui_kit::open_window(window_options(), cx, Shell::build)
    })
    .await
    .unwrap()
}

/// Waits until every request on the SDK's runtime has handed back its result
/// and the window has taken it in.
pub fn settle(cx: &mut TestAppContext) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if cx.update(|cx| bridge::pending(cx)) == 0 {
            cx.run_until_parked();
            if cx.update(|cx| bridge::pending(cx)) == 0 {
                return;
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("the SDK's runtime did not settle");
}

/// The session's state.
pub fn state(cx: &mut TestAppContext) -> canaveral_console::model::session::Session {
    cx.update(|cx| {
        canaveral_console::api::Session::global(cx)
            .read(cx)
            .state()
            .clone()
    })
}

/// The text a screen reader gets for the whole window.
pub fn spoken(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    gpui_kit::VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.debug_a11y_tree_json().unwrap()
    })
    .unwrap()
}

/// A field of the Connection screen, chosen by `pick`.
pub fn field(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    pick: impl FnOnce(&ConnectionScreen) -> Field,
) -> Field {
    cx.update(|cx| pick(shell.read(cx).connection().read(cx)))
}

/// Types `text` into a field, as a person would after clicking it.
pub fn type_into(cx: &mut TestAppContext, window: AnyWindowHandle, field: &Field, text: &str) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        field.focus(window, cx);
        window.render_frame(cx);
        window.input(text, cx);
    })
    .unwrap();
}

/// Clicks the control with this id, then waits for the SDK.
pub fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<gpui_kit::ElementId>) {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    settle(cx);
}

/// Empties a field, then types `text` into it.
pub fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, field: &Field, text: &str) {
    cx.update_window(window, |_, window, cx| field.clear(window, cx))
        .unwrap();
    type_into(cx, window, field, text);
}

/// The value of a field.
pub fn value(cx: &mut TestAppContext, field: &Field) -> String {
    cx.update(|cx| field.value(cx))
}

/// The profiles that the Connection screen lists.
pub fn profiles(cx: &mut TestAppContext) -> Vec<canaveral_console::model::session::ProfileRow> {
    cx.update(|cx| {
        canaveral_console::api::Session::global(cx)
            .read(cx)
            .profiles()
            .to_vec()
    })
}

/// The operations the fake installation was asked for, in order.
pub fn operations(fixture: &Fixture) -> Vec<String> {
    fixture
        .api
        .requests()
        .into_iter()
        .map(|request| request.operation)
        .collect()
}
