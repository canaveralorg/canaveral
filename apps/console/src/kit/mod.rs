//! The controls the Console uses, in its own terms. This module is the only
//! one that names GPUI Kit's component library, so the library can be changed
//! here. Everything else uses GPUI, which the Kit re-exports, and this module.

pub mod theme;

use std::rc::Rc;

use gpui_kit::{
    component::{
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        label::Label,
        live_region::LiveRegion,
        radio::{Radio, RadioGroup},
        sidebar::{Sidebar, SidebarFooter, SidebarGroup, SidebarMenu, SidebarMenuItem},
        ActiveTheme as _, Disableable as _, StyledExt as _, WindowExt as _,
    },
    div,
    prelude::FluentBuilder as _,
    App, AppContext as _, ClickEvent, Context, ElementId, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
};

use crate::model::{live::LiveState, text::TRY_AGAIN};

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

    /// Replaces what the field holds, such as a name to edit.
    pub fn set(&self, text: &str, window: &mut Window, cx: &mut App) {
        let text = text.to_owned();
        self.state
            .update(cx, |state, cx| state.set_value(text, window, cx));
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

/// One of a few choices, such as a role, with a visible name that is also
/// its name for a screen reader. Each option is an id and its words. The
/// choices are one Tab stop: the arrow keys move between them and choose,
/// and Space chooses the one with the focus.
pub fn choice(
    id: impl Into<ElementId>,
    name: &'static str,
    options: Vec<(String, String)>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let group = RadioGroup::vertical("options")
        .selected_index(selected)
        .on_click(move |index, window, cx| on_change(*index, window, cx))
        .children(
            options
                .into_iter()
                .map(|(id, label)| Radio::new(SharedString::from(id)).label(label)),
        );
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap_1()
        .max_w_96()
        .child(
            Label::new(name)
                .id("label")
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        )
        .child(group)
}

/// A box to tick, with its words as its name.
pub fn check(
    id: impl Into<ElementId>,
    label: &'static str,
    checked: bool,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        Checkbox::new(id)
            .label(label)
            .checked(checked)
            .on_click(move |checked, window, cx| on_change(*checked, window, cx)),
    )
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

/// What a screen shows for data it reads, in every state but
/// [`LiveState::Loaded`], which `loaded` draws. A screen shows its own
/// signed-out form, with [`signed_out`], before it gets here.
pub struct LiveText {
    /// Said while the read is on its way, such as "Loading organisations…".
    pub loading: &'static str,
    /// Said when the API answered with nothing to show.
    pub empty: Vec<String>,
}

/// The states of data that a screen reads. `id` names this part of the
/// screen, so two of them can sit on one screen. A failed read offers Try
/// again, which calls `reload`.
pub fn live<T>(
    id: &'static str,
    state: &LiveState<T>,
    text: LiveText,
    reload: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    loaded: impl FnOnce(&T) -> gpui_kit::AnyElement,
    cx: &App,
) -> impl IntoElement {
    let content = match state {
        // Signed out only until the read starts: the screen says the rest.
        LiveState::SignedOut | LiveState::Loading => {
            paragraphs("loading", vec![text.loading.into()], cx).into_any_element()
        }
        LiveState::Empty => paragraphs("empty", text.empty, cx).into_any_element(),
        LiveState::Failed(wording) => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(paragraphs(
                "failed",
                vec![wording.what.to_string(), wording.then.to_string()],
                cx,
            ))
            .child(button("reload", TRY_AGAIN, reload))
            .into_any_element(),
        LiveState::Loaded(value) => loaded(value),
    };
    div().id(id).test_support().child(content)
}

/// What a screen that reads from the API shows while nobody is signed in:
/// why, and Try again when connecting again could help.
pub fn signed_out(
    texts: Vec<String>,
    can_retry: bool,
    retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(paragraphs("unavailable", texts, cx))
        .when(can_retry, move |this| {
            this.child(button("try-again", TRY_AGAIN, retry))
        })
}

/// Opens a dialog over the window, named by `title`, with `content` inside.
/// Focus stays inside it, and returns to where it was when the dialog closes.
/// A `dismissable` dialog also closes with Escape, its close button or a
/// click beside it; otherwise only `content` can close it, with
/// [`close_dialog`].
pub fn open_dialog(
    title: &'static str,
    content: gpui_kit::AnyView,
    dismissable: bool,
    window: &mut Window,
    cx: &mut App,
) {
    open_dialog_while(title, content, move |_| dismissable, window, cx);
}

/// Opens a dialog as [`open_dialog`] does, which is dismissable only while
/// `dismissable` says so, such as not while a change that it shows the
/// outcome of is on its way. It is asked each time the dialog is drawn.
pub fn open_dialog_while(
    title: &'static str,
    content: gpui_kit::AnyView,
    dismissable: impl Fn(&App) -> bool + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let dismissable = dismissable(cx);
        dialog
            .title(title)
            .close_button(dismissable)
            .keyboard(dismissable)
            .overlay_closable(dismissable)
            .child(content.clone())
    });
}

/// Closes the dialog on top, and gives the focus back.
pub fn close_dialog(window: &mut Window, cx: &mut App) {
    window.close_dialog(cx);
}

/// Whether a dialog is open.
pub fn has_dialog(window: &mut Window, cx: &mut App) -> bool {
    window.has_active_dialog(cx)
}

/// Puts text on the system clipboard.
pub fn copy(text: &str, cx: &mut App) {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_owned()));
}

/// Paragraphs of text set apart, such as a warning in a dialog.
pub fn note(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .p_3()
        .rounded_md()
        .bg(cx.theme().muted)
        .child(paragraphs("text", texts, cx))
}

/// Controls that belong together, such as boxes to tick, under a visible
/// name that is also their name for a screen reader.
pub fn group(
    id: &'static str,
    name: &'static str,
    children: Vec<gpui_kit::AnyElement>,
    cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap_2()
        .child(
            Label::new(name)
                .id("label")
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        )
        .children(children)
}
