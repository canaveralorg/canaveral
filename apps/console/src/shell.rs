//! The window's content: the navigation, the current screen and the way back.

use std::rc::Rc;

use gpui_kit::{
    div, prelude::FluentBuilder as _, Action as _, AnyElement, App, AppContext as _, Context,
    Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding,
    KeyBindingContextPredicate, Menu, MenuItem, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
};

use crate::{
    api::Session,
    kit::{self, Icon, NavigationItem},
    model::{
        history::History,
        route::{Route, SECTIONS},
        text,
    },
    screens::account::AccountScreen,
};

gpui_kit::actions!(console, [GoBack, GoForward, Quit]);

/// Goes to a screen.
#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(namespace = console, no_json)]
pub struct GoTo(pub Route);

const CONTEXT: &str = "Shell";

/// Binds the keys and sets the application menu. The menu shows each key.
/// `secondary` is Command on macOS and Control elsewhere.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    let mut keys = vec![
        ("secondary-q".into(), Quit.boxed_clone(), None),
        ("secondary-[".into(), GoBack.boxed_clone(), Some(CONTEXT)),
        ("secondary-]".into(), GoForward.boxed_clone(), Some(CONTEXT)),
    ];
    if !cfg!(target_os = "macos") {
        keys.push(("alt-left".into(), GoBack.boxed_clone(), Some(CONTEXT)));
        keys.push(("alt-right".into(), GoForward.boxed_clone(), Some(CONTEXT)));
    }
    for (digit, route) in (1..=9).zip(Route::all()) {
        let key = format!("secondary-{digit}");
        keys.push((key, GoTo(route).boxed_clone(), Some(CONTEXT)));
    }
    let bindings: Vec<_> = keys
        .into_iter()
        .map(|(key, action, context)| {
            let context =
                context.map(|context| KeyBindingContextPredicate::parse(context).unwrap().into());
            KeyBinding::load(&key, action, context, true, None, cx).unwrap()
        })
        .collect();
    cx.bind_keys(bindings);
    cx.set_menus([
        Menu::new(text::APP_NAME).items([MenuItem::action(text::QUIT, Quit)]),
        Menu::new(text::GO_MENU).items(
            [
                MenuItem::action(text::BACK, GoBack),
                MenuItem::action(text::FORWARD, GoForward),
                MenuItem::separator(),
            ]
            .into_iter()
            .chain(Route::all().map(|route| MenuItem::action(route.title(), GoTo(route)))),
        ),
    ]);
}

pub struct Shell {
    session: Entity<Session>,
    account: Entity<AccountScreen>,
    history: History,
    back: FocusHandle,
    forward: FocusHandle,
    content: FocusHandle,
    _appearance: Subscription,
    _session: Subscription,
}

impl Shell {
    pub fn build(window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self::new(window, cx))
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |_, _, cx| cx.notify());
        let content = cx.focus_handle();
        // Keys reach the window's actions only while something has focus.
        window.focus(&content, cx);
        Self {
            session,
            account: cx.new(AccountScreen::new),
            history: History::new(Route::Connection),
            back: cx.focus_handle(),
            forward: cx.focus_handle(),
            content,
            _appearance: kit::theme::follow_system(window, cx),
            _session: observing,
        }
    }

    /// The current screen.
    pub fn route(&self) -> Route {
        self.history.current()
    }

    pub fn account(&self) -> &Entity<AccountScreen> {
        &self.account
    }

    pub fn go_to(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.history.visit(route);
        self.moved(moved, window, cx);
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.history.back();
        self.moved(moved, window, cx);
    }

    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.history.forward();
        self.moved(moved, window, cx);
    }

    fn moved(&mut self, moved: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !moved {
            return;
        }
        // A button at the end of the history is disabled and cannot keep the
        // focus. The other one leads back, so it takes over.
        if self.back.is_focused(window) && !self.history.can_go_back() {
            window.focus(&self.forward, cx);
        } else if self.forward.is_focused(window) && !self.history.can_go_forward() {
            window.focus(&self.back, cx);
        }
        cx.notify();
    }

    fn navigation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = cx.entity();
        let groups = SECTIONS.iter().map(|section| {
            let items = section.routes.iter().map(|&route| {
                let shell = shell.clone();
                NavigationItem {
                    title: route.title(),
                    icon: icon(route),
                    current: route == self.route(),
                    on_select: Rc::new(move |window, cx| {
                        shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
                    }),
                }
            });
            (section.title, items.collect())
        });
        kit::navigation(
            text::NAVIGATION,
            groups.collect(),
            {
                let session = self.session.read(cx);
                text::session_status(session.state(), session.profile())
            },
            cx,
        )
    }

    fn screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let route = self.route();
        div()
            .id("main")
            .test_support()
            .role(Role::Main)
            .aria_label(route.title())
            .track_focus(&self.content)
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .px_6()
                    .pt_5()
                    .child(kit::icon_button(
                        "back",
                        Icon::ChevronLeft,
                        text::BACK,
                        self.history.can_go_back(),
                        &self.back,
                        cx.listener(|shell, _, window, cx| shell.go_back(window, cx)),
                    ))
                    .child(kit::icon_button(
                        "forward",
                        Icon::ChevronRight,
                        text::FORWARD,
                        self.history.can_go_forward(),
                        &self.forward,
                        cx.listener(|shell, _, window, cx| shell.go_forward(window, cx)),
                    ))
                    .child(div().pl_2().child(kit::title(route.title()))),
            )
            .child(
                div()
                    .id("content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_6()
                    .pt_6()
                    .pb_6()
                    .child(self.content(route, cx)),
            )
            .child(kit::announcement("screen", route.title()))
    }
}

impl Shell {
    /// What the current screen shows below its title.
    fn content(&self, route: Route, cx: &mut Context<Self>) -> AnyElement {
        match route {
            Route::Account => self.account.clone().into_any_element(),
            Route::Connection => {
                let session = self.session.read(cx);
                let state = session.state();
                let retry = state.can_retry();
                let paragraphs = text::connection(state, session.address(), session.profile());
                let session = self.session.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(kit::paragraphs("connection", paragraphs, cx))
                    .when(retry, |this| {
                        this.child(kit::button(
                            "try-again",
                            text::TRY_AGAIN,
                            move |_, _, cx| {
                                session.update(cx, |session, cx| session.connect(cx));
                            },
                        ))
                    })
                    .into_any_element()
            }
            _ => kit::paragraphs("not-built", text::not_built(route), cx).into_any_element(),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .key_context(CONTEXT)
            .on_action(cx.listener(|shell, GoTo(route), window, cx| {
                shell.go_to(*route, window, cx);
            }))
            // An action without a handler is also disabled in the menu.
            .when(self.history.can_go_back(), |this| {
                this.on_action(cx.listener(|shell, _: &GoBack, window, cx| {
                    shell.go_back(window, cx);
                }))
            })
            .when(self.history.can_go_forward(), |this| {
                this.on_action(cx.listener(|shell, _: &GoForward, window, cx| {
                    shell.go_forward(window, cx);
                }))
            })
            .child(self.navigation(cx))
            .child(self.screen(cx))
    }
}

fn icon(route: Route) -> Icon {
    match route {
        Route::Connection => Icon::Globe,
        Route::Account => Icon::CircleUser,
        Route::Installation => Icon::Settings,
        Route::Organisations => Icon::Building2,
        Route::Nodes => Icon::HardDrive,
        Route::Projects => Icon::Folder,
        Route::VirtualMachines => Icon::Cpu,
        Route::Queue => Icon::Inbox,
        Route::Routes => Icon::Network,
    }
}
