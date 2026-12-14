//! Canaveral Console: the native desktop application for Canaveral.
//!
//! The Console reaches the API only through the Rust SDK. See
//! `docs/core/console.md`.

use gpui_kit::{
    div, px, size, App, AppContext as _, Context, IntoElement, Render, TitlebarOptions, Window,
    WindowOptions,
};

/// The name people see.
pub const APP_NAME: &str = "Canaveral Console";

/// The content of the application's window.
pub struct Shell;

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Opens the platform, shows the window and runs until the application quits.
pub fn run() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            init(cx);
            // The application is its one window.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let window = gpui_kit::open_window(window_options(), cx, |_, cx| cx.new(|_| Shell));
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

/// Prepares the application. Call it once, before opening a window.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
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
