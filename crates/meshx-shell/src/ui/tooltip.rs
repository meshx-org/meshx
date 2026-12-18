//! A hint over what it wraps, after a delay.

use std::time::Duration;

use gpui::{
    AnyElement, App, Div, ElementId, FontWeight, IntoElement, ParentElement as _, RenderOnce,
    SharedString, Stateful, Task, Window, div, prelude::*, px,
};

use crate::yel::Ink;

/// Whether a hint shows, and the wait before it does.
struct Hint {
    shown: bool,
    wait: Option<Task<()>>,
}

/// A hint over what `root` holds: shown once the pointer has stayed on it
/// `delay`, gone when it leaves. `bubble` builds it, placed in `root`.
#[derive(IntoElement)]
pub struct Tooltip {
    key: ElementId,
    root: Stateful<Div>,
    delay: Duration,
    bubble: Box<dyn FnOnce() -> AnyElement>,
}

impl Tooltip {
    pub fn new(
        key: impl Into<ElementId>,
        root: Stateful<Div>,
        delay: Duration,
        bubble: impl FnOnce() -> AnyElement + 'static,
    ) -> Self {
        Self { key: key.into(), root, delay, bubble: Box::new(bubble) }
    }
}

impl RenderOnce for Tooltip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let hint = window.use_keyed_state(self.key, cx, |_, _| Hint { shown: false, wait: None });
        let shown = hint.read(cx).shown;
        let delay = self.delay;
        let root = self.root.on_hover(move |hovered, _, cx| {
            let hovered = *hovered;
            hint.update(cx, |hint, cx| {
                if hovered {
                    hint.wait = Some(cx.spawn(async move |hint, cx| {
                        cx.background_executor().timer(delay).await;
                        let _ = hint.update(cx, |hint, cx| {
                            hint.wait = None;
                            hint.shown = true;
                            cx.notify();
                            // A layer, over everything: Escape hides it.
                            let (open, shut) = (cx.weak_entity(), cx.weak_entity());
                            let key = ("tooltip", cx.entity_id().as_u64());
                            crate::layers::opened(
                                cx,
                                key,
                                crate::layers::Tier::Hint,
                                move |cx| open.upgrade().is_some_and(|hint| hint.read(cx).shown),
                                move |_, cx| {
                                    let _ = shut.update(cx, |hint: &mut Hint, cx| {
                                        hint.shown = false;
                                        cx.notify();
                                    });
                                },
                            );
                        });
                    }));
                } else {
                    hint.wait = None;
                    if hint.shown {
                        hint.shown = false;
                        cx.notify();
                    }
                }
            });
        });
        if shown { root.child((self.bubble)()) } else { root }
    }
}

/// A Tooltip's bubble (`components/tooltip.cc`), 6px off its owner's `side`.
pub fn tooltip_bubble(ink: &Ink, text: &str, heading: bool, side: &str) -> AnyElement {
    let lines = text
        .split('\n')
        .enumerate()
        .map(|(i, line)| match line.split_once('\t') {
            Some((label, detail)) => div()
                .flex()
                .flex_row()
                .gap(px(8.))
                .child(SharedString::from(label.to_string()))
                .child(
                    div()
                        .ml_auto()
                        .opacity(0.8)
                        .child(SharedString::from(detail.to_string())),
                ),
            None => div()
                .when(i == 0 && heading, |e| e.font_weight(FontWeight::MEDIUM))
                .child(SharedString::from(line.to_string())),
        });
    let bubble = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(2.))
        .px(px(6.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(ink.color("button.default-bg"))
        .text_color(ink.color("fg.button-default"))
        .text_size(px(12.))
        .font_weight(FontWeight::NORMAL)
        .line_height(px(16.2))
        .whitespace_nowrap()
        .children(lines);
    // The bubble centred along its side, `kOffset` (6px) off it.
    const OFFSET: f32 = 6.;
    let full = gpui::relative(1.);
    let anchor = div().absolute().flex();
    let anchor = match side {
        "bottom" => anchor
            .top(full)
            .left_0()
            .right_0()
            .justify_center()
            .pt(px(OFFSET)),
        "left" => anchor
            .right(full)
            .top_0()
            .bottom_0()
            .items_center()
            .pr(px(OFFSET)),
        "right" => anchor
            .left(full)
            .top_0()
            .bottom_0()
            .items_center()
            .pl(px(OFFSET)),
        _ => anchor
            .bottom(full)
            .left_0()
            .right_0()
            .justify_center()
            .pb(px(OFFSET)),
    };
    gpui::deferred(anchor.child(bubble)).priority(2).into_any_element()
}
