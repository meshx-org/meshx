//! A list of rows (`components/list_view.cc`, `list_row.cc`).

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use tokens::Traits;

use super::{OnClick, Over, put_over, takes_over_and_children};
use crate::yel::Ink;

/// Its rows (its children), or its `empty` label when it has none.
#[derive(IntoElement)]
pub struct List {
    base: Stateful<Div>,
    traits: Traits,
    empty: SharedString,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl List {
    pub fn new(base: Stateful<Div>, traits: Traits) -> Self {
        Self { base, traits, empty: "Nothing here".into(), children: Vec::new(), over: None }
    }

    /// What it says when it has no rows.
    pub fn empty(mut self, empty: Option<impl Into<SharedString>>) -> Self {
        if let Some(empty) = empty {
            self.empty = empty.into();
        }
        self
    }
}

takes_over_and_children!(List);

impl RenderOnce for List {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let el = self.base.flex().flex_col().flex_none().p(px(ink.px("list-view.padding", 6.)));
        let el = if self.children.is_empty() {
            el.child(div().py(px(10.)).px(px(16.)).text_color(ink.color("fg.muted")).child(self.empty))
        } else {
            el.children(self.children)
        };
        put_over(el, self.over)
    }
}

/// A List's row: its content in a row, the hover band, a hairline above it
/// after the first (none touching the current row), and `current` on the
/// band.
#[derive(IntoElement)]
pub struct ListRow {
    base: Stateful<Div>,
    traits: Traits,
    first: bool,
    current: bool,
    above_current: bool,
    on_click: Option<OnClick>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl ListRow {
    pub fn new(base: Stateful<Div>, traits: Traits) -> Self {
        Self {
            base,
            traits,
            first: true,
            current: false,
            above_current: false,
            on_click: None,
            children: Vec::new(),
            over: None,
        }
    }

    /// Where it is among its list's rows: first or not, and whether the
    /// one above it is current.
    pub fn place(mut self, first: bool, above_current: bool) -> Self {
        self.first = first;
        self.above_current = above_current;
        self
    }

    pub fn current(mut self, current: bool) -> Self {
        self.current = current;
        self
    }

    pub fn on_click(mut self, on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(on_click));
        self
    }
}

takes_over_and_children!(ListRow);

impl RenderOnce for ListRow {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let pad = tokens::find_adaptive("list-view.row-padding")
            .map(|t| t.resolve(ink.0).items(ink.0))
            .unwrap_or_default();
        let pad_y = pad.first().and_then(|v| v.px(ink.0)).unwrap_or(10.);
        let pad_x = pad.get(1).and_then(|v| v.px(ink.0)).unwrap_or(16.);
        let inset = ink.px("list-view.divider-inset", 16.);
        let band = ink.color("bg.secondary");
        let divided = !self.first && !self.current && !self.above_current;
        let el = self
            .base
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .py(px(pad_y))
            .px(px(pad_x))
            .rounded(px(ink.px("list-view.row-radius", 6.)))
            .text_color(ink.color("fg.default"))
            .when(self.current, |e| e.bg(band))
            .hover_style(move |s| s.bg(band))
            .when(divided, |e| {
                e.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(inset))
                        .right(px(inset))
                        .h(px(1.))
                        .bg(ink.color("border.default")),
                )
            })
            .children(self.children);
        let el = put_over(el, self.over);
        match self.on_click {
            Some(on_click) => el.cursor_pointer().on_click(on_click),
            None => el,
        }
    }
}
