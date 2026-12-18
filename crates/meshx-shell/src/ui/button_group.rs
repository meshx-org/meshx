//! Buttons in a row (or down), joined (`components/button_group.cc`).

use gpui::{AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, Stateful, Window, prelude::*, px};

use super::{Over, put_over, takes_over_and_children};

/// Its buttons in a row (or down, `vertical`), joined: one seam between
/// two, square corners there (each [`super::Button`] is told its
/// [`super::Square`]). `flex w-fit items-stretch`; groups of groups
/// (`nested`) sit 8px apart.
#[derive(IntoElement)]
pub struct ButtonGroup {
    base: Stateful<Div>,
    vertical: bool,
    nested: bool,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl ButtonGroup {
    pub fn new(base: Stateful<Div>, vertical: bool) -> Self {
        Self { base, vertical, nested: false, children: Vec::new(), over: None }
    }

    /// Whether it holds groups (`has-[>[data-slot=button-group]]:gap-2`).
    pub fn nested(mut self, nested: bool) -> Self {
        self.nested = nested;
        self
    }
}

takes_over_and_children!(ButtonGroup);

impl RenderOnce for ButtonGroup {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let el = self.base.role(gpui::Role::Group).flex().items_stretch().flex_none();
        let el = if self.vertical { el.flex_col() } else { el.flex_row() };
        let el = if self.nested { el.gap(px(8.)) } else { el };
        put_over(el, self.over).children(self.children)
    }
}
