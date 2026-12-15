//! The controls the Console uses, in its own terms. This module is the only
//! one that names GPUI Kit's component library, so the library can be changed
//! here. Everything else uses GPUI, which the Kit re-exports, and this module.

pub mod theme;

use std::rc::Rc;

use gpui_kit::{
    component::{
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        label::Label,
        live_region::LiveRegion,
        sidebar::{Sidebar, SidebarFooter, SidebarGroup, SidebarMenu, SidebarMenuItem},
        ActiveTheme as _, Disableable as _, StyledExt as _,
    },
    div,
    prelude::FluentBuilder as _,
    App, AppContext as _, ClickEvent, Context, ElementId, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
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
    status: impl Into<SharedString>,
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

/// Paragraphs of text. The first one leads and the rest support it.
pub fn paragraphs(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    let texts = texts.into_iter().enumerate().map(|(index, text)| {
        // Without its own id a label is dropped from what is read out.
        let label = Label::new(text).id(index);
        if index == 0 {
            label
        } else {
            label.text_color(cx.theme().muted_foreground)
        }
    });
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_1()
        .max_w_128()
        .children(texts)
}

/// A button with words on it.
pub fn button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    // As wide as its words, not as the column it is in.
    div()
        .flex()
        .child(Button::new(id).outline().label(label).on_click(on_click))
}

/// A button with words on it, and a name of its own for a screen reader when
/// the words alone are not enough, such as "Remove" in a list. A disabled
/// button cannot be chosen and is not a Tab stop.
pub fn action(
    id: impl Into<ElementId>,
    label: &'static str,
    name: Option<String>,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        Button::new(id)
            .outline()
            .label(label)
            .when_some(name, |button, name| button.accessibility_label(name))
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// A one-line text field with a visible label, which is also its name for a
/// screen reader. A secret field hides what is typed and does not expose it.
/// A clone is the same field.
#[derive(Clone)]
pub struct Field {
    id: &'static str,
    label: &'static str,
    state: Entity<InputState>,
}

impl Field {
    pub fn new(
        id: &'static str,
        label: &'static str,
        secret: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let state = cx.new(|cx| InputState::new(window, cx).masked(secret));
        Self { id, label, state }
    }

    pub fn value(&self, cx: &App) -> String {
        self.state.read(cx).value().to_string()
    }

    /// Empties the field, with its undo history.
    pub fn clear(&self, window: &mut Window, cx: &mut App) {
        self.state
            .update(cx, |state, cx| state.set_value("", window, cx));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Calls `submit` when Enter is pressed in the field.
    pub fn on_submit<V: 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<V>,
        submit: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Subscription {
        cx.subscribe_in(&self.state, window, move |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                submit(view, window, cx);
            }
        })
    }

    pub fn render(&self, cx: &App) -> impl IntoElement {
        div()
            .id(self.id)
            .flex()
            .flex_col()
            .gap_1()
            .max_w_96()
            .child(
                Label::new(self.label)
                    .id("label")
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(Input::new(&self.state).id("input").aria_label(self.label))
    }
}

/// Controls side by side, such as the buttons of a form.
pub fn row(id: impl Into<ElementId>, children: Vec<gpui_kit::AnyElement>) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(children)
}

/// A titled part of a screen.
pub fn section(
    id: &'static str,
    title: &'static str,
    content: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(title)
        .flex()
        .flex_col()
        .gap_3()
        .max_w_128()
        .child(
            Label::new(title)
                .id("title")
                .text_sm()
                .font_semibold()
                .text_color(cx.theme().muted_foreground),
        )
        .child(content)
}

/// Names and their values, one pair to a row.
pub fn fields(id: &'static str, pairs: Vec<(&'static str, String)>, cx: &App) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let rows = pairs
        .into_iter()
        .enumerate()
        .map(move |(index, (name, value))| {
            div()
                .id(index)
                .flex()
                .gap_4()
                .child(
                    Label::new(name)
                        .id("name")
                        .w_32()
                        .flex_none()
                        .text_color(quiet),
                )
                .child(Label::new(value).id("value").min_w_0())
        });
    div().id(id).flex().flex_col().gap_2().children(rows)
}

/// A list of rows, each with a main text and a quieter one beside it.
pub fn list(
    id: &'static str,
    name: &'static str,
    rows: Vec<(String, &'static str)>,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let rows = rows
        .into_iter()
        .enumerate()
        .map(move |(index, (main, beside))| {
            div()
                .id(index)
                .role(Role::ListItem)
                .aria_label(SharedString::from(format!("{main}, {beside}")))
                .flex()
                .justify_between()
                .gap_4()
                .py_2()
                .child(Label::new(main).id("main").min_w_0())
                .child(
                    Label::new(beside)
                        .id("beside")
                        .flex_none()
                        .text_color(quiet),
                )
        });
    div()
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .children(rows)
}

/// A row of [`rows`].
pub struct ListRow {
    pub main: String,
    pub beside: String,
    /// What a screen reader reads for the row.
    pub name: String,
    /// The row in use has a tone and a dot, as in the navigation.
    pub current: bool,
    /// Buttons at the end of the row.
    pub actions: Vec<gpui_kit::AnyElement>,
}

/// A list of rows, each with a main text, a quieter one below it and buttons.
pub fn rows(
    id: &'static str,
    name: &'static str,
    rows: Vec<ListRow>,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let tone = cx.theme().sidebar_accent;
    let dot = cx.theme().sidebar_accent_foreground;
    let rows = rows.into_iter().enumerate().map(move |(index, row)| {
        div()
            .id(index)
            .role(Role::ListItem)
            .aria_label(SharedString::from(row.name))
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_2()
            .py_2()
            .rounded_md()
            .when(row.current, |this| this.bg(tone))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .when(row.current, |this| {
                        this.child(div().flex_none().size_1p5().rounded_full().bg(dot))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(Label::new(row.main).id("main"))
                            .child(
                                Label::new(row.beside)
                                    .id("beside")
                                    .text_sm()
                                    .text_color(quiet),
                            ),
                    ),
            )
            .child(div().flex().flex_none().gap_2().children(row.actions))
    });
    div()
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap_1()
        .children(rows)
}

/// Text that is only read out, each time it changes.
pub fn announcement(id: &'static str, text: impl Into<SharedString>) -> impl IntoElement {
    LiveRegion::new(id, text)
        .absolute()
        .size_0()
        .overflow_hidden()
}
