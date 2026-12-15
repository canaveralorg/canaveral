//! What the tests of the window share: a fake API, a session file of their
//! own and a way to wait for the SDK's runtime. No test reaches a network or
//! the session file in the home folder.

#![allow(dead_code)]

use std::{thread, time::Duration};

mod fixture;

use canaveral_console::{api::Connection, bridge, init, shell::Shell, window_options};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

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
