//! Draws the application's real shell into an image, without a display. The
//! session comes from a fake API, so nothing reaches a network.

use std::{cell::RefCell, rc::Rc, sync::Arc, thread, time::Duration};

#[path = "../../tests/common/fixture.rs"]
#[allow(dead_code)]
mod fixture;

use canaveral_console::{
    bridge, init, kit,
    model::{palette::Appearance, route::Route},
    shell::Shell,
    window_options,
};
use canaveral_sdk::testing::FakeResponse;
use fixture::Fixture;
use gpui_kit::{
    platform, px, size, test::TestWindowExt as _, Bounds, HeadlessAppContext, Result, WindowBounds,
};
use image::RgbaImage;

/// The session to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FakeSession {
    /// Nobody has signed in to the profile in use. Two profiles are saved.
    SignedOut,
    /// Ada Example, a member of two organisations.
    SignedIn,
    /// The API is still answering.
    Connecting,
    /// The API no longer accepts the saved session.
    Expired,
    /// The API cannot be reached.
    Unreachable,
}

/// What to draw.
pub struct Snapshot {
    pub route: Route,
    pub appearance: Appearance,
    pub session: FakeSession,
    /// Width and height of the window's content, in points.
    pub size: (u16, u16),
    /// Pixels for each point. A Retina display has 2.
    pub scale: f32,
    /// Keys to press on the screen first, to show the focus for example.
    pub keys: Vec<String>,
}

/// Call this on the main thread, where GPUI expects the code for macOS to run.
/// A screen of one thing of the fake API, by name: `organisation` is Example
/// Lab, `project` is Example Website, `vm` its builder, `request` its waiting
/// ephemeral request and `route` its HTTPS route.
pub fn detail(name: &str) -> Option<Route> {
    let lab = fixture::LAB.parse().ok()?;
    let project = fixture::PROJECT.parse().ok()?;
    match name {
        "organisation" => Some(Route::Organisation(lab)),
        "project" => Some(Route::Project(lab, project)),
        "vm" => Some(Route::Vm(lab, project, fixture::BUILDER.parse().ok()?)),
        "request" => Some(Route::Ephemeral(
            lab,
            project,
            fixture::WAITING.parse().ok()?,
        )),
        "route" => Some(Route::RouteDetail(lab, project, fixture::WEB.parse().ok()?)),
        _ => None,
    }
}

pub fn render(snapshot: &Snapshot) -> Result<RgbaImage> {
    let fixture = match snapshot.session {
        FakeSession::SignedOut => Fixture::signed_out(),
        _ => Fixture::signed_in(),
    };
    match snapshot.session {
        // Two made-up profiles, one of them signed in.
        FakeSession::SignedOut => {
            fixture.save_profile("default", "http://localhost");
            let lab = fixture.save_profile("lab", "http://127.0.0.1:9");
            fixture.sign_in_profile("lab", &lab);
        }
        // An operator, so the Installation and Nodes screens have data too,
        // who owns Example Lab, so its screen and its projects have data as
        // well.
        FakeSession::SignedIn => {
            fixture.answer_operator();
            fixture.answer_nodes();
            fixture.api.reply(
                "getOrganisation",
                FakeResponse::new(200, fixture::organisation()),
            );
            fixture.answer_owner_reads();
            fixture.answer_projects();
            fixture.answer_project();
            // The workloads of Example Website, for whichever screen is drawn.
            fixture.answer_vms();
            fixture.answer_queue(true);
            fixture.answer_routes();
            fixture.answer_databases();
            fixture
                .api
                .reply("getVm", FakeResponse::new(200, fixture::builder()));
            fixture
                .api
                .reply("getRoute", FakeResponse::new(200, fixture::web()));
            fixture
                .api
                .reply("getHostname", FakeResponse::new(200, fixture::hostname()));
            fixture.api.reply(
                "getEphemeral",
                FakeResponse::new(200, fixture::waiting_request()),
            );
            fixture.api.reply(
                "explainEphemeral",
                FakeResponse::new(
                    200,
                    serde_json::json!({ "fits": false, "reason": "ephemeral_quota" }),
                ),
            );
        }
        FakeSession::Connecting => fixture.api.hang("getMe"),
        FakeSession::Expired => fixture
            .api
            .reply("getMe", FakeResponse::problem(401, "unauthenticated")),
        FakeSession::Unreachable => fixture.api.disconnect("getMe"),
    }

    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(gpui_kit::assets::Assets),
        platform::current_headless_renderer,
    );
    // The SDK's runtime has threads of its own.
    cx.allow_parking();
    let opened = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        init(fixture.connection(), cx);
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
    settle(&mut cx);

    cx.simulate_window_scale_factor_change(window, snapshot.scale);
    cx.update(|cx| kit::theme::apply(snapshot.appearance, cx));
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(snapshot.route, window, cx));
        window.render_frame(cx);
        for key in &snapshot.keys {
            window.press(key, cx);
        }
    })?;
    settle(&mut cx);
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    cx.capture_screenshot(window)
}

/// Waits for the SDK's answers, or a second for one that never comes.
fn settle(cx: &mut HeadlessAppContext) {
    for _ in 0..1_000 {
        cx.run_until_parked();
        if cx.update(|cx| bridge::pending(cx)) == 0 {
            cx.run_until_parked();
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
}
