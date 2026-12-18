//! A tree of rows (`components/tree_view.cc`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use tokens::Traits;

use super::{OnClick, Over, put_over, takes_over};
use crate::a11y::Reachable;
use crate::yel::Ink;

const INDENT: f32 = 20.;
const LAYER_INSET: f32 = 4.;
const MAX_DEPTH: usize = 64;

/// An item, as its tree places it: what it's known by, the key of the one
/// it's under, and whether it's selected (the app is where it goes).
pub struct TreeEntry {
    pub key: String,
    pub parent: String,
    pub selected: bool,
}

/// A row's own parts, as its owner builds them: its element (`base`, with
/// the id `id`), its name, its content, what a press on it does, and its
/// own style.
pub struct TreeRow {
    pub id: usize,
    pub base: Stateful<Div>,
    pub label: SharedString,
    pub children: Vec<AnyElement>,
    pub on_click: Option<OnClick>,
    pub over: Option<Over>,
}

/// A visible row and where it sits.
struct Placed {
    row: TreeRow,
    key: String,
    level: usize,
    selected: bool,
    parent: bool,
    open: bool,
    /// Whether the visible row above is selected; none above, none.
    above_selected: Option<bool>,
    /// Each open parent's sheet it has a slice of, the outermost first:
    /// the parent's level, and whether the slice starts or ends a run.
    slices: Vec<(usize, bool, bool)>,
}

/// Its items nested by `parent`, in the order they come: 28px rows, 14px
/// muted text that lifts on hover, 20px a level, a 16px caret before a
/// parent's content that opens or closes it (`on_toggle`, told its key).
/// Parents start open, or closed when `collapsed`; those in `flipped` the
/// other way: which are open is its owner's. `layers` draws a translucent
/// sheet per open parent under its rows; `dividers` a hairline over each
/// row after the first, none touching the selected row; `emphasized` the
/// selected row in the accent.
#[derive(IntoElement)]
pub struct Tree {
    base: Stateful<Div>,
    traits: Traits,
    collapsed: bool,
    flipped: HashSet<String>,
    layers: bool,
    dividers: bool,
    emphasized: bool,
    rows: Vec<Placed>,
    on_toggle: Option<Rc<dyn Fn(&str, &mut App)>>,
    over: Option<Over>,
}

impl Tree {
    pub fn new(base: Stateful<Div>, traits: Traits) -> Self {
        Self {
            base,
            traits,
            collapsed: false,
            flipped: HashSet::new(),
            layers: false,
            dividers: false,
            emphasized: false,
            rows: Vec::new(),
            on_toggle: None,
            over: None,
        }
    }

    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    /// The keys of the parents not as they start.
    pub fn flipped(mut self, flipped: HashSet<String>) -> Self {
        self.flipped = flipped;
        self
    }

    pub fn layers(mut self, layers: bool) -> Self {
        self.layers = layers;
        self
    }

    pub fn dividers(mut self, dividers: bool) -> Self {
        self.dividers = dividers;
        self
    }

    pub fn emphasized(mut self, emphasized: bool) -> Self {
        self.emphasized = emphasized;
        self
    }

    pub fn on_toggle(mut self, on_toggle: impl Fn(&str, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(on_toggle));
        self
    }

    /// Its items. An item under itself, or under one below it, stays a
    /// root. `row` builds each visible one's parts, now; a hidden one's
    /// aren't built. Set `collapsed` and `flipped` first.
    pub fn rows(mut self, entries: &[TreeEntry], mut row: impl FnMut(usize) -> TreeRow) -> Self {
        let mut by_key: HashMap<&str, usize> = HashMap::new();
        for (i, entry) in entries.iter().enumerate() {
            if !entry.key.is_empty() {
                by_key.entry(entry.key.as_str()).or_insert(i);
            }
        }
        let mut parent: Vec<Option<usize>> =
            entries.iter().map(|e| by_key.get(e.parent.as_str()).copied()).collect();
        for i in 0..entries.len() {
            let mut up = parent[i];
            let mut steps = 0;
            while let Some(p) = up {
                steps += 1;
                if p == i || steps > MAX_DEPTH {
                    parent[i] = None;
                    break;
                }
                up = parent[p];
            }
        }
        let ancestors = |i: usize| {
            let mut out = Vec::new();
            let mut up = parent[i];
            while let Some(p) = up {
                out.push(p);
                up = parent[p];
            }
            out
        };
        let mut children = vec![0usize; entries.len()];
        for p in parent.iter().flatten() {
            children[*p] += 1;
        }
        let open: Vec<bool> =
            entries.iter().map(|e| self.collapsed == self.flipped.contains(&e.key)).collect();
        let visible: Vec<bool> =
            (0..entries.len()).map(|i| ancestors(i).iter().all(|&a| open[a])).collect();
        for i in (0..entries.len()).filter(|&i| visible[i]) {
            let above = (0..i).rev().find(|&j| visible[j]);
            let next = (i + 1..entries.len()).find(|&j| visible[j]);
            let under = next.map(ancestors).unwrap_or_default();
            let mut over = ancestors(i);
            over.reverse();
            let slices = over
                .into_iter()
                .map(|a| (ancestors(a).len(), i == a + 1, !under.contains(&a)))
                .collect();
            self.rows.push(Placed {
                row: row(i),
                key: entries[i].key.clone(),
                level: ancestors(i).len(),
                selected: entries[i].selected,
                parent: children[i] > 0,
                open: open[i],
                above_selected: above.map(|j| entries[j].selected),
                slices,
            });
        }
        self
    }
}

takes_over!(Tree);

impl RenderOnce for Tree {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (muted, fg, band) = (ink.color("fg.muted"), ink.color("fg.default"), ink.color("bg.secondary"));
        let (selected_band, selected_ink) = if self.emphasized {
            (ink.color("button.accent"), ink.color("fg.button-accent"))
        } else {
            (band, fg)
        };
        let sheet = ink.color("bg.sheet");
        let divider = ink.color("border.default");
        let ring = ink.color("border.focus-ring");
        let (layers, dividers) = (self.layers, self.dividers);
        let rows: Vec<_> = self
            .rows
            .into_iter()
            .map(|placed| {
                let Placed { row, key, level, selected, parent, open, above_selected, slices } = placed;
                let divided = dividers && above_selected.is_some_and(|above| !selected && !above);
                let slices = slices.into_iter().filter(|_| layers).map(|(at, first, last)| {
                    let (top, bottom) = (if first { 6. } else { 0. }, if last { 6. } else { 0. });
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .left(px(at as f32 * INDENT + LAYER_INSET))
                        .bg(sheet)
                        .rounded_tl(px(top))
                        .rounded_tr(px(top))
                        .rounded_bl(px(bottom))
                        .rounded_br(px(bottom))
                });
                // The disclosure (`list_item.cc`): a 16px well 4px back, its
                // caret a filled 10px triangle.
                let on_toggle = self.on_toggle.clone();
                let caret = div()
                    .id(("tree-caret", row.id))
                    .relative()
                    .size(px(16.))
                    .ml(px(-4.))
                    .rounded(px(2.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(parent, |c| {
                        c.cursor_pointer()
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                if let Some(on_toggle) = &on_toggle {
                                    on_toggle(&key, cx);
                                }
                            })
                            .child(crate::icons::icon(
                                if open { "caret-down" } else { "caret-right" },
                                "fill",
                                10.,
                                if selected { selected_ink } else { muted },
                            ))
                    });
                let el = row
                    .base
                    .role(gpui::Role::TreeItem)
                    .reachable(ring)
                    .aria_label(row.label)
                    .aria_level(level + 1)
                    .aria_selected(selected)
                    .when(parent, |r| r.aria_expanded(open))
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .min_h(px(ink.px("tree.row-height", 28.)))
                    .pl(px(8. + level as f32 * INDENT))
                    .rounded(px(ink.px("tree.row-radius", 6.)))
                    .text_size(px(ink.px("tree.text-size", 14.)))
                    .line_height(px(ink.px("tree.line-height", 20.)))
                    .text_color(if selected { selected_ink } else { muted })
                    .when(selected, |r| r.bg(selected_band))
                    .when(!selected, |r| r.hover_style(move |s| s.bg(band).text_color(fg)))
                    .children(slices)
                    .when(divided, |r| {
                        r.child(div().absolute().top_0().h(px(1.)).left(px(8.)).right(px(8.)).bg(divider))
                    })
                    .child(caret)
                    // The content fills the row, so what's in it can be cut
                    // short at its end.
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .children(row.children),
                    );
                let el = put_over(el, row.over);
                match row.on_click {
                    Some(on_click) => el.cursor_pointer().on_click(on_click),
                    None => el,
                }
            })
            .collect();
        let el = self.base.flex().flex_col().flex_none().p(px(ink.px("tree.padding", 6.))).children(rows);
        put_over(el, self.over)
    }
}
