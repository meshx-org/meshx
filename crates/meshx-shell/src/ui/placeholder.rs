//! What the shell doesn't draw yet.

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use tokens::Traits;

use crate::yel::Ink;

/// As the C++ shell shows it: an outlined box with its `tag` in small muted
/// type, the app's children inside, so a gap shows.
#[derive(IntoElement)]
pub struct Placeholder {
    base: Stateful<Div>,
    traits: Traits,
    tag: SharedString,
    children: Vec<AnyElement>,
}

impl Placeholder {
    pub fn new(base: Stateful<Div>, traits: Traits, tag: impl Into<SharedString>) -> Self {
        Self { base, traits, tag: tag.into(), children: Vec::new() }
    }
}

impl gpui::ParentElement for Placeholder {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Placeholder {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        self.base
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(4.))
            .min_h(px(28.))
            .py(px(4.))
            .px(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(ink.color("border.default"))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .whitespace_nowrap()
                    .text_color(ink.color("fg.muted"))
                    .child(self.tag),
            )
            .children(self.children)
    }
}
