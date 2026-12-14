//! The application's window, opened on GPUI's headless test platform.

use canaveral_console::{init, window_options, Shell, APP_NAME};
use gpui_kit::{AppContext as _, TestAppContext};

#[gpui_kit::test]
fn opens_one_named_window(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init(cx);
        gpui_kit::open_window(window_options(), cx, |_, cx| cx.new(|_| Shell)).detach();
    });
    cx.run_until_parked();

    let windows = cx.windows();
    assert_eq!(windows.len(), 1);
    let title = window_options()
        .titlebar
        .and_then(|titlebar| titlebar.title);
    assert_eq!(title.as_deref(), Some(APP_NAME));
    cx.update_window(windows[0], |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
}
