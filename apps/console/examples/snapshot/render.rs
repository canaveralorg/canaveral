//! Draws the application's real shell into an image, without a display.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use canaveral_console::{
    init, kit,
    model::{palette::Appearance, route::Route},
    shell::Shell,
    window_options,
};
use gpui_kit::{
    platform, px, size, test::TestWindowExt as _, Bounds, HeadlessAppContext, Result, WindowBounds,
};
use image::RgbaImage;

/// What to draw.
pub struct Snapshot {
    pub route: Route,
    pub appearance: Appearance,
    /// Width and height of the window's content, in points.
    pub size: (u16, u16),
    /// Pixels for each point. A Retina display has 2.
    pub scale: f32,
    /// Keys to press on the screen first, to show the focus for example.
    pub keys: Vec<String>,
}

/// Call this on the main thread, where GPUI expects the code for macOS to run.
pub fn render(snapshot: &Snapshot) -> Result<RgbaImage> {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(gpui_kit::assets::Assets),
        platform::current_headless_renderer,
    );
    let opened = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        init(cx);
        let (width, height) = snapshot.size;
        let mut options = window_options();
        options.window_bounds = Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(width.into()), px(height.into())),
        }));
        let window = gpui_kit::open_window(options, cx, Shell::build);
        let opened = opened.clone();
        cx.spawn(async move |_| *opened.borrow_mut() = Some(window.await))
            .detach();
    });
    cx.run_until_parked();
    let (window, shell) = opened.take().expect("the window has opened")?;

    cx.simulate_window_scale_factor_change(window, snapshot.scale);
    cx.update(|cx| kit::theme::apply(snapshot.appearance, cx));
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(snapshot.route, window, cx));
        window.render_frame(cx);
        for key in &snapshot.keys {
            window.press(key, cx);
        }
    })?;
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    cx.capture_screenshot(window)
}
