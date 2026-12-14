//! The controls the Console uses, in its own terms. This module is the only
//! one that names GPUI Kit's component library, so the library can be changed
//! here. Everything else uses GPUI, which the Kit re-exports, and this module.

pub mod theme;

use std::rc::Rc;

use gpui_kit::{
    component::{
        button::{Button, ButtonVariants as _},
        label::Label,
        live_region::LiveRegion,
        sidebar::{Sidebar, SidebarFooter, SidebarGroup, SidebarMenu, SidebarMenuItem},
        ActiveTheme as _, Disableable as _, StyledExt as _,
    },
    div, App, ClickEvent, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};

pub use gpui_kit::component::IconName as Icon;

/// Prepares the component library and its theme.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    theme::init(cx);
}

pub type OnSelect = Rc<dyn Fn(&mut Window, &mut App)>;

/// A row of the navigation.
pub struct NavigationItem {
    pub title: &'static str,
    pub icon: Icon,
    pub current: bool,
    pub on_select: OnSelect,
}

/// The navigation beside the content: titled groups of rows and a line of
/// status below them. It is one Tab stop. The arrow keys, Home and End move
/// between its rows, and Enter or Space goes to one.
pub fn navigation(
    name: &'static str,
    groups: Vec<(&'static str, Vec<NavigationItem>)>,
    status: &'static str,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let groups = groups.into_iter().map(|(title, items)| {
        // The rows of a group sit closer together than the groups do.
        let menu = SidebarMenu::new().gap_0p5().pb_3();
        SidebarGroup::new(title).child(menu.children(items.into_iter().map(
            |NavigationItem {
                 title,
                 icon,
                 current,
                 on_select,
             }| {
                let item = SidebarMenuItem::new(title)
                    .id(title)
                    .icon(icon)
                    .active(current)
                    .on_click(move |_, window, cx| on_select(window, cx));
                if current {
                    // Tone alone is too quiet to say which row is selected.
                    item.suffix(|_, cx| {
                        div()
                            .size_1p5()
                            .rounded_full()
                            .bg(cx.theme().sidebar_accent_foreground)
                    })
                } else {
                    item
                }
            },
        )))
    });
    div()
        .id("navigation")
        .role(Role::Navigation)
        .aria_label(name)
        .flex_none()
        .h_full()
        .child(
            Sidebar::new("sidebar")
                .collapsible(false)
                .border_0()
                .children(groups)
                .footer(SidebarFooter::new().child(Label::new(status).text_sm().text_color(quiet))),
        )
}

/// A button that shows only an icon. Its name is shown on hover, and the
/// library also reads a tooltip out as the name of a button without a label.
pub fn icon_button(
    id: &'static str,
    icon: Icon,
    name: &'static str,
    enabled: bool,
    focus: &FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    Button::new(id)
        .ghost()
        .icon(icon)
        .tooltip(name)
        .disabled(!enabled)
        .track_focus(focus)
        .on_click(on_click)
}

/// The title of a screen.
pub fn title(text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id("title")
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(text.clone())
        .text_xl()
        .font_semibold()
        .child(text)
}

/// The paragraphs of a screen. The first one leads and the rest support it.
pub fn paragraphs(texts: Vec<String>, cx: &App) -> impl IntoElement {
    let texts = texts.into_iter().enumerate().map(|(index, text)| {
        // Without its own id a label is dropped from what is read out.
        let label = Label::new(text).id(index);
        if index == 0 {
            label
        } else {
            label.text_color(cx.theme().muted_foreground)
        }
    });
    div().flex().flex_col().gap_1().max_w_128().children(texts)
}

/// Text that is only read out, each time it changes.
pub fn announcement(id: &'static str, text: impl Into<SharedString>) -> impl IntoElement {
    LiveRegion::new(id, text)
        .absolute()
        .size_0()
        .overflow_hidden()
}
