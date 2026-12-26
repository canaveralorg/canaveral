//! The expanded sample canvas in the offscreen snapshot tool.

use std::{collections::BTreeMap, sync::Arc};

use canaveral_console::{
    canvas::*,
    model::palette::{Appearance, Palette},
};
use gpui_kit::{
    canvas, div, platform, point, px, rgb, size, test::TestWindowExt as _, AppContext as _,
    Context, HeadlessAppContext, IntoElement, ParentElement as _, PathBuilder, Render, Result,
    Styled as _, Window,
};
use image::RgbaImage;

#[allow(dead_code)]
mod providers;

pub(crate) use providers::sample;

const CARD_WIDTH: f32 = 144.;
const CARD_HEIGHT: f32 = 64.;

struct CanvasFixture {
    graph: Canvas,
    appearance: Appearance,
}

impl Render for CanvasFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(self.appearance);
        let blocks: BTreeMap<_, _> = self
            .graph
            .display_nodes(Zoom::Normal)
            .filter_map(|node| match node {
                DisplayNode::Block { id, view, .. } => {
                    Some((id, (self.graph.block_position(id)?, view)))
                }
                DisplayNode::Group { .. } => None,
            })
            .collect();
        let lines: Vec<_> = self
            .graph
            .visible_connections()
            .filter_map(|(_, line)| {
                let start = blocks.get(&line.start.block)?.0;
                let end = blocks.get(&line.end.block)?.0;
                Some((start, end))
            })
            .collect();

        div()
            .relative()
            .size_full()
            .bg(rgb(palette.canvas.0))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        for (start, end) in lines {
                            let center = |p: BlockPosition| {
                                bounds.origin
                                    + point(px(p.x + CARD_WIDTH / 2.), px(p.y + CARD_HEIGHT / 2.))
                            };
                            let mut path = PathBuilder::stroke(px(4.));
                            path.move_to(center(start));
                            path.line_to(center(end));
                            if let Ok(path) = path.build() {
                                window.paint_path(path, rgb(palette.accent.0));
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(blocks.into_values().map(|(position, view)| {
                let (label, detail) = match view {
                    BlockView::Known(visual) => (visual.label, visual.detail),
                    BlockView::Unknown { kind } => (kind, None),
                    BlockView::Failed { kind, refusal } => (kind, Some(refusal.reason)),
                };
                div()
                    .absolute()
                    .left(px(position.x))
                    .top(px(position.y))
                    .w(px(CARD_WIDTH))
                    .h(px(CARD_HEIGHT))
                    .p_2()
                    .bg(rgb(palette.grouped.0))
                    .text_color(rgb(palette.ink.0))
                    .child(div().child(label))
                    .children(detail.map(|text| div().text_sm().child(text)))
            }))
    }
}

pub fn render(
    appearance: Appearance,
    (width, height): (u16, u16),
    scale: f32,
    connected: bool,
) -> Result<RgbaImage> {
    let graph = sample(connected);
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(gpui_kit::assets::Assets),
        platform::current_headless_renderer,
    );
    let window = cx.open_window(size(px(width.into()), px(height.into())), |_, cx| {
        cx.new(|_| CanvasFixture { graph, appearance })
    })?;
    let window = window.into();
    cx.simulate_window_scale_factor_change(window, scale);
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    cx.capture_screenshot(window)
}
