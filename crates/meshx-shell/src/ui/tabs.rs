//! A segmented control (`components/tabs.cc`).

use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Window, div, prelude::*, px, rgba,
};
use tokens::Traits;

use super::{Over, put_over, takes_over_and_children};
use crate::a11y::Reachable;
use crate::yel::{Ink, faded};

/// One of a segmented control's tabs: its value, what's said of it, what it
/// shows.
pub struct Tab {
    pub value: SharedString,
    pub label: SharedString,
    pub children: Vec<AnyElement>,
}

/// Its tabs share out an outlined track, the chosen one on the secondary
/// surface; in the toolbar (`bar`), the toolbar's choice. `ghost` tabs are
/// loose, `card` ones lifted. A press does `on_change` with the tab's value.
#[derive(IntoElement)]
pub struct Tabs {
    base: Stateful<Div>,
    traits: Traits,
    variant: SharedString,
    size: SharedString,
    capsule: bool,
    bar: bool,
    chosen: Option<SharedString>,
    tabs: Vec<Tab>,
    on_change: Option<Rc<dyn Fn(&str, &mut App)>>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Tabs {
    /// `chosen`, else the first tab.
    pub fn new(base: Stateful<Div>, traits: Traits, tabs: Vec<Tab>, chosen: Option<SharedString>) -> Self {
        let chosen = chosen.filter(|c| !c.is_empty()).or_else(|| tabs.first().map(|t| t.value.clone()));
        Self {
            base,
            traits,
            variant: "secondary".into(),
            size: "md".into(),
            capsule: false,
            bar: false,
            chosen,
            tabs,
            on_change: None,
            children: Vec::new(),
            over: None,
        }
    }

    /// secondary, ghost, card.
    pub fn variant(mut self, variant: impl Into<SharedString>) -> Self {
        self.variant = variant.into();
        self
    }

    /// xs, sm, md, lg.
    pub fn size(mut self, size: impl Into<SharedString>) -> Self {
        self.size = size.into();
        self
    }

    pub fn capsule(mut self, capsule: bool) -> Self {
        self.capsule = capsule;
        self
    }

    /// In the toolbar: the toolbar's choice (secondary only).
    pub fn in_bar(mut self, in_bar: bool) -> Self {
        self.bar = in_bar;
        self
    }

    pub fn on_change(mut self, on_change: impl Fn(&str, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(on_change));
        self
    }
}

takes_over_and_children!(Tabs);

impl RenderOnce for Tabs {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let tk = Ink(&self.traits);
        let variant = self.variant.as_ref();
        let size = match self.size.as_ref() {
            s @ ("xs" | "sm" | "lg") => s,
            _ => "md",
        };
        let (ghost, card) = (variant == "ghost", variant == "card");
        let capsule = self.capsule;
        let bar = variant == "secondary" && self.bar;
        let chosen = self.chosen;
        let on_change = self.on_change;
        let muted = tk.color("fg.muted");
        let hover_ink = tk.color("fg.default");
        let row = |index: usize, tab: Tab| {
            let value = tab.value;
            let active = chosen.as_deref() == Some(value.as_ref());
            let (bg, ink) = if active && card {
                (
                    Some(faded(tk.color("bg.card"), 0.5)),
                    tk.color("fg.default"),
                )
            } else if active {
                (
                    Some(if bar {
                        tk.tint("toolbar.choice-fill")
                    } else {
                        tk.color("button.secondary-bg")
                    }),
                    tk.color("fg.button-secondary"),
                )
            } else if bar {
                (None, tk.tint("toolbar.choice-ink"))
            } else {
                (None, muted)
            };
            let radius = if capsule {
                999.
            } else if bar {
                tk.px("toolbar.choice-item-radius", 5.)
            } else if ghost {
                tk.px(&format!("button.radius-{size}"), 6.)
            } else if card {
                tk.px("tabs.card-pill-radius", 4.)
            } else {
                tk.px(&format!("tabs.pill-radius-{size}"), 5.)
            };
            let pad = if !ghost {
                8.
            } else if size == "xs" {
                7.
            } else {
                9.
            };
            let item_hover = tk.tint("toolbar.item-hover");
            let border = tk.color("border.default");
            let mut el = div()
                .id(("tab", index))
                .role(gpui::Role::Tab)
                .reachable(tk.color("border.focus-ring"))
                .aria_label(tab.label)
                .aria_selected(active)
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .px(px(pad))
                .rounded(px(radius))
                .text_color(ink)
                .text_size(px(if bar {
                    tk.px("tabs.text-size-sm", 12.)
                } else {
                    tk.px(&format!("tabs.text-size-{size}"), 12.)
                }))
                .font_weight(FontWeight::MEDIUM)
                .line_height(px(12.))
                .whitespace_nowrap()
                .cursor_pointer()
                .hover_style(move |s| {
                    let s = if active { s } else { s.text_color(hover_ink) };
                    if bar && !active {
                        s.bg(item_hover)
                    } else if ghost && !active {
                        s.border_color(border)
                    } else {
                        s
                    }
                })
                .children(tab.children);
            if ghost {
                el = el.flex_none().border_1().border_color(rgba(0));
            } else {
                let mut e = el;
                e.style().flex_grow = Some(1.);
                el = e;
            }
            if let Some(bg) = bg {
                el = el.bg(bg);
            }
            if active && card {
                el = el.border_1().border_color(tk.color("border.default"));
            }
            el.when_some(on_change.clone(), move |e, on_change| {
                e.on_click(move |_, _, cx| on_change(&value, cx))
            })
        };
        let rows: Vec<_> = self.tabs.into_iter().enumerate().map(|(i, t)| row(i, t)).collect();
        let mut list = div()
            .flex()
            .flex_row()
            .flex_none()
            .self_start()
            .items_stretch()
            .justify_center()
            .text_color(muted)
            .children(rows);
        list = if bar {
            list.h(px(tk.px("toolbar.choice-height", 28.)))
                .gap(px(tk.px("toolbar.choice-gap", 2.)))
                .p(px(tk.px("toolbar.choice-padding", 2.)))
                .border(px(tk.px("toolbar.choice-edge", 1.)))
                .border_color(tk.color("border.input"))
                .rounded(px(tk.px("toolbar.choice-radius", 8.)))
                .bg(tk.tint("toolbar.choice-track"))
        } else {
            let track = if tk.0.is_dark() {
                faded(tk.color("bg.input"), 0.3)
            } else {
                tk.color("bg.layer")
            };
            list.h(px(tk.px(&format!("tabs.height-{size}"), 32.)))
                .gap(px(if ghost { 4. } else { 2. }))
                .p(px(if ghost {
                    0.
                } else if card {
                    3.
                } else {
                    tk.px("tabs.padding", 2.)
                }))
                .rounded(px(if capsule {
                    999.
                } else if ghost {
                    0.
                } else {
                    tk.px(&format!("tabs.radius-{size}"), 8.)
                }))
                .when(!ghost, |e| {
                    e.border_1()
                        .border_color(tk.color("border.input"))
                        .bg(track)
                })
        };
        put_over(self.base.flex().flex_col().flex_none().child(list).children(self.children), self.over)
    }
}
