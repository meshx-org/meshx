//! Columns' labels over rows of cells (`components/table.cc`).

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use tokens::Traits;

use super::OnClick;
use crate::yel::Ink;

/// A column: its label, and its width when it says one (the last column
/// takes what's left).
pub struct Column {
    pub label: SharedString,
    pub width: Option<f32>,
}

/// A row: its own element (`base`), its cells (none where a cell isn't
/// drawn here; the columns still count it), and what a press does.
pub struct TableRow {
    pub base: Stateful<Div>,
    pub cells: Vec<Option<AnyElement>>,
    pub on_click: Option<OnClick>,
}

/// Its `columns`' labels in a 36px header, then its rows, 44px each, or
/// its `empty` label when it has none; each column as wide as it says.
#[derive(IntoElement)]
pub struct Table {
    base: Stateful<Div>,
    traits: Traits,
    columns: Vec<Column>,
    rows: Vec<TableRow>,
    empty: SharedString,
}

impl Table {
    pub fn new(base: Stateful<Div>, traits: Traits, columns: Vec<Column>, rows: Vec<TableRow>) -> Self {
        Self { base, traits, columns, rows, empty: "No results.".into() }
    }

    /// What it says when it has no rows.
    pub fn empty(mut self, empty: Option<impl Into<SharedString>>) -> Self {
        if let Some(empty) = empty {
            self.empty = empty.into();
        }
        self
    }
}

impl RenderOnce for Table {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let cell = |width: Option<f32>, last: bool| {
            let d = div().px(px(12.)).min_w_0().overflow_hidden();
            match width {
                Some(w) if !last => d.w(px(w)).flex_none(),
                _ => d.flex_1(),
            }
        };
        let n = self.columns.len();
        let header = div()
            .flex()
            .flex_row()
            .h(px(36.))
            .items_center()
            .border_b_1()
            .border_color(ink.color("border.default"))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(ink.color("fg.muted"))
            .children(
                self.columns.iter().enumerate().map(|(i, c)| cell(c.width, i + 1 == n).child(c.label.clone())),
            );
        let empty = self.rows.is_empty().then(|| {
            div()
                .h(px(64.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(ink.color("fg.muted"))
                .child(self.empty)
        });
        let (rule, hover) = (ink.color("border.subtle"), ink.color("bg.muted"));
        let columns = &self.columns;
        let rows: Vec<_> = self
            .rows
            .into_iter()
            .map(|row| {
                let n = row.cells.len();
                let line = row
                    .base
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(44.))
                    .border_b_1()
                    .border_color(rule)
                    .hover_style(move |s| s.bg(hover))
                    .children(row.cells.into_iter().enumerate().filter_map(|(i, c)| {
                        let width = columns.get(i).and_then(|c| c.width);
                        Some(cell(width, i + 1 == n).child(c?))
                    }));
                match row.on_click {
                    Some(on_click) => line.cursor_pointer().on_click(on_click),
                    None => line,
                }
            })
            .collect();
        self.base
            .flex()
            .flex_col()
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(ink.color("border.default"))
            .overflow_hidden()
            .text_size(px(14.))
            .child(header)
            .children(empty)
            .children(rows)
    }
}
