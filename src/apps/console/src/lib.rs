//! Canaveral Console: the native desktop application for Canaveral.
//!
//! The Console reaches the API only through the Rust SDK. See
//! `src/apps/console/guide.md`.

pub mod api;
pub mod bridge;
pub mod kit;
pub mod model;
pub mod screens;
pub mod shell;

use gpui_kit::{px, size, App, TitlebarOptions, WindowOptions};

use model::text::APP_NAME;
use shell::Shell;

/// Opens the platform, shows the window and runs until the application quits.
pub fn run() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            init(api::Connection::from_environment(), cx);
            // The application is its one window.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let window = gpui_kit::open_window(window_options(), cx, Shell::build);
            cx.spawn(async move |cx| {
                // Without its window the application has nothing to show and no
                // way to be closed.
                if let Err(error) = window.await {
                    eprintln!("{APP_NAME} could not open its window: {error:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
}

/// Prepares the application and starts its session. Call it once, before
/// opening a window.
pub fn init(connection: api::Connection, cx: &mut App) {
    kit::init(cx);
    api::init(connection, cx);
    shell::init(cx);
}

/// How the application's window opens.
pub fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(APP_NAME.into()),
            ..Default::default()
        }),
        window_min_size: Some(size(px(720.), px(480.))),
        ..Default::default()
    }
}
