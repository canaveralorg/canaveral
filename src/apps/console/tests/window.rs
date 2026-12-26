//! The application's window and its shell, on GPUI's headless test platform.
//! Nobody is signed in here: `tests/session.rs` covers the session.

mod common;

#[allow(dead_code)]
#[path = "../examples/snapshot/canvas_fixture/mod.rs"]
mod canvas_fixture;

use canaveral_console::{
    api::Session,
    kit,
    model::{palette::Appearance, route::Route, text},
    shell::Shell,
    window_options,
};
use common::{settle, Fixture};
use gpui_kit::{
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
    AnyWindowHandle, App, AppContext as _, Entity, Modifiers, Role, TestAppContext,
    VisualTestContext, Window,
};

#[test]
fn canvas_snapshot_fixture_projects_two_providers_and_an_applied_line() {
    use canaveral_console::canvas::{BlockView, ConnectionState, DisplayNode, Zoom};

    let graph = canvas_fixture::sample(true);
    let labels: Vec<_> = graph
        .display_nodes(Zoom::Normal)
        .map(|node| match node {
            DisplayNode::Block {
                view: BlockView::Known(visual),
                ..
            } => visual.label,
            _ => panic!("expected a sample block"),
        })
        .collect();
    assert_eq!(labels, ["Counter 1", "Readout"]);
    let lines: Vec<_> = graph.visible_connections().collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].1.state, ConnectionState::Real);
    assert_eq!(
        canvas_fixture::sample(false).visible_connections().count(),
        0
    );
}

/// Opens the window, signed out, once the session has been read.
async fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_out();
    let opened = common::open(cx, fixture.connection()).await;
    settle(cx);
    opened
}

/// Opens the window and runs a test against its shell.
async fn in_shell(
    cx: &mut TestAppContext,
    test: impl FnOnce(&Entity<Shell>, &mut Window, &mut App),
) {
    let (window, shell) = open(cx).await;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        test(&shell, window, cx);
    })
    .unwrap();
}

fn row(window: &Window, route: Route) -> ElementSnapshot {
    window
        .find_all_by_role(Role::TreeItem)
        .into_iter()
        .find(|row| row.label() == Some(route.title()))
        .unwrap()
}

/// What has the focus: the name of a button, or a region.
fn focus(window: &Window) -> String {
    // A region also reports the focus of what is inside it.
    let element = window
        .elements()
        .into_iter()
        .filter(|element| element.focused() == Some(true))
        .max_by_key(|element| element.path().len())
        .expect("something always has the focus");
    match element.role().unwrap() {
        Role::Tree => "navigation".into(),
        Role::Main => "content".into(),
        _ => element.label().unwrap().to_string(),
    }
}

fn press(window: &mut Window, cx: &mut App, keys: &[&str]) {
    for key in keys {
        window.press(key, cx);
    }
}

#[gpui_kit::test]
async fn opens_one_named_window(cx: &mut TestAppContext) {
    let (window, _) = open(cx).await;
    assert_eq!(cx.windows(), [window]);
    let title = window_options()
        .titlebar
        .and_then(|titlebar| titlebar.title);
    assert_eq!(title.as_deref(), Some(text::APP_NAME));
}

#[gpui_kit::test]
async fn opens_signed_out(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        assert_eq!(shell.read(cx).route(), Route::Connection);
        assert_eq!(row(window, Route::Connection).selected(), Some(true));
        for button in [text::BACK, text::FORWARD] {
            assert_eq!(window.find_by_label(button).disabled(), Some(true));
        }
    })
    .await;
}

#[gpui_kit::test]
async fn a_click_goes_to_a_screen(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    let mut cx = VisualTestContext::from_window(window, cx);
    for route in Route::all() {
        let centre = cx.update(|window, cx| {
            window.render_frame(cx);
            row(window, route).bounds().center()
        });
        cx.simulate_click(centre, Modifiers::none());
        cx.update(|window, cx| {
            window.render_frame(cx);
            assert_eq!(shell.read(cx).route(), route);
            for other in Route::all() {
                assert_eq!(row(window, other).selected(), Some(other == route));
            }
        });
    }
}

#[gpui_kit::test]
async fn the_navigation_works_from_the_keyboard(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        // Back and Forward are disabled, so the navigation is right before.
        press(window, cx, &["shift-tab", "down", "down"]);
        assert_eq!(
            shell.read(cx).route(),
            Route::Connection,
            "the arrow keys only move"
        );
        // From the first group into the second.
        press(window, cx, &["enter"]);
        assert_eq!(shell.read(cx).route(), Route::Installation);
        press(window, cx, &["end", "space"]);
        assert_eq!(shell.read(cx).route(), Route::Databases);
        press(window, cx, &["home", "enter"]);
        assert_eq!(shell.read(cx).route(), Route::Connection);
        assert_eq!(focus(window), "navigation", "the focus stays in place");
    })
    .await;
}

#[gpui_kit::test]
async fn back_and_forward_retrace_the_screens(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["secondary-5", "secondary-7"]);
        assert_eq!(shell.read(cx).route(), Route::VirtualMachines);

        window.click("back", cx);
        assert_eq!(shell.read(cx).route(), Route::Nodes);
        press(window, cx, &["secondary-["]);
        assert_eq!(shell.read(cx).route(), Route::Connection);
        press(window, cx, &["secondary-["]);
        assert_eq!(
            shell.read(cx).route(),
            Route::Connection,
            "nothing is behind"
        );

        window.click("forward", cx);
        press(window, cx, &["secondary-]"]);
        assert_eq!(shell.read(cx).route(), Route::VirtualMachines);
        assert_eq!(window.find("forward").disabled(), Some(true));
    })
    .await;
}

#[gpui_kit::test]
async fn tab_follows_the_reading_order(cx: &mut TestAppContext) {
    in_shell(cx, |_, window, cx| {
        assert_eq!(focus(window), "content", "keys work as the window opens");
        // The next stop after the screen is on it, and Back and Forward are
        // disabled. The form comes first, in reading order.
        let screen = [
            text::ACCOUNT_ID,
            text::PASSWORD,
            text::SIGN_IN,
            text::TRY_AGAIN,
            text::ADD_PROFILE,
            text::SETUP_SECTION,
        ];
        for expected in screen.iter().chain(&["navigation", text::ACCOUNT_ID]) {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), *expected);
        }
        press(window, cx, &["shift-tab"]);
        assert_eq!(focus(window), "navigation");

        // Something behind and something ahead enables both.
        press(window, cx, &["secondary-2", "secondary-3", "secondary-["]);
        for expected in [text::BACK, text::FORWARD, text::TRY_AGAIN, "navigation"] {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), expected);
        }
        for expected in [text::TRY_AGAIN, text::FORWARD, text::BACK, "navigation"] {
            press(window, cx, &["shift-tab"]);
            assert_eq!(focus(window), expected);
        }
    })
    .await;
}

#[gpui_kit::test]
async fn the_focus_survives_the_ends_of_the_history(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["secondary-2", "tab"]);
        assert_eq!(focus(window), text::BACK);
        press(window, cx, &["enter"]);
        assert_eq!(shell.read(cx).route(), Route::Connection);
        assert_eq!(focus(window), text::FORWARD);
        press(window, cx, &["enter"]);
        assert_eq!(shell.read(cx).route(), Route::Account);
        assert_eq!(focus(window), text::BACK);
    })
    .await;
}

#[gpui_kit::test]
async fn changing_the_appearance_keeps_the_place(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["shift-tab", "down", "enter"]);
        for appearance in [Appearance::Dark, Appearance::Light] {
            kit::theme::apply(appearance, cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).route(), Route::Account);
            assert_eq!(focus(window), "navigation");
        }
    })
    .await;
}

/// The tree a screen reader gets. A debug build panics on a duplicate id,
/// which would silently drop an element from it.
#[gpui_kit::test]
async fn a_screen_reader_gets_every_screen(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    let mut cx = VisualTestContext::from_window(window, cx);
    cx.simulate_accessibility_activation();
    for route in Route::all() {
        cx.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
            window.render_frame(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let session = Session::global(cx);
            let session = session.read(cx);
            let state = session.state();
            let mut expected = match route {
                Route::Connection => text::connection(state, session.address(), session.profile()),
                Route::Account => text::account_unavailable(state),
                // Every other screen reads from the API, so it says how to
                // sign in.
                _ => text::unavailable(state),
            };
            expected.extend([
                r#""role": "Navigation""#.into(),
                r#""role": "Main""#.into(),
                r#""role": "Heading""#.into(),
                r#""role": "Status""#.into(),
                text::session_status(state, session.profile()),
            ]);
            for text in expected {
                assert!(tree.contains(&text), "{route:?} lacks {text}: {tree}");
            }
            // The row, the content, the heading and the announcement.
            let name = format!(r#""label": "{}""#, route.title());
            assert_eq!(tree.matches(&name).count(), 4, "{route:?}: {tree}");
        });
    }
}

#[gpui_kit::test]
async fn the_profile_and_setup_forms_work_from_the_keyboard(cx: &mut TestAppContext) {
    in_shell(cx, |_, window, cx| {
        // Opening a form puts the focus in its first field; Tab follows the
        // reading order through it.
        window.click("add-profile", cx);
        window.render_frame(cx);
        assert_eq!(focus(window), text::PROFILE_NAME);
        for expected in [
            text::ADDRESS,
            text::CA_CERTIFICATE_FILE,
            text::SAVE_PROFILE,
            text::CANCEL,
            text::SETUP_SECTION,
        ] {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), expected);
        }
        press(window, cx, &["enter"]);
        window.render_frame(cx);
        assert_eq!(focus(window), text::SETUP_CREDENTIAL);
        for expected in [
            text::DISPLAY_NAME,
            text::NEW_PASSWORD,
            text::REPEAT_PASSWORD,
            text::SET_UP,
            text::CANCEL,
            "navigation",
        ] {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), expected);
        }
    })
    .await;
}

#[gpui_kit::test]
async fn a_screen_reader_gets_every_control_of_the_connection_screen(cx: &mut TestAppContext) {
    let (window, _) = open(cx).await;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("add-profile", cx);
        window.click("open-setup", cx);
    })
    .unwrap();
    let tree = common::spoken(cx, window);
    for name in [
        text::ACCOUNT_ID,
        text::PASSWORD,
        text::SIGN_IN,
        text::PROFILE_NAME,
        text::ADDRESS,
        text::CA_CERTIFICATE_FILE,
        text::SAVE_PROFILE,
        text::SETUP_CREDENTIAL,
        text::DISPLAY_NAME,
        text::NEW_PASSWORD,
        text::REPEAT_PASSWORD,
        text::SET_UP,
        text::PROFILES_SECTION,
    ] {
        assert!(
            tree.contains(&format!(r#""label": "{name}""#)),
            "lacks {name}: {tree}"
        );
    }
    // The secrets are password fields, whose value is not read out.
    assert_eq!(
        tree.matches(r#""role": "PasswordInput""#).count(),
        4,
        "{tree}"
    );
}
