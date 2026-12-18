//! The sidebar's pieces (`components/nav_section.cc`, `nav_link.cc`,
//! `nav_tree.cc`), on the `list.*` tokens.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Window, div, prelude::*, px,
};
use tokens::{Color, Traits};

use super::OnClick;
use crate::a11y::Reachable;
use crate::yel::{Ink, faded, paint};

/// A labelled group of nav rows: a rule when `separated` (where the look
/// has one), the heading, the rows (its children).
#[derive(IntoElement)]
pub struct NavSection {
    base: Stateful<Div>,
    traits: Traits,
    label: Option<SharedString>,
    separated: bool,
    children: Vec<AnyElement>,
}

impl NavSection {
    pub fn new(base: Stateful<Div>, traits: Traits) -> Self {
        Self { base, traits, label: None, separated: false, children: Vec::new() }
    }

    pub fn label(mut self, label: Option<impl Into<SharedString>>) -> Self {
        self.label = label.map(Into::into).filter(|l: &SharedString| !l.is_empty());
        self
    }

    pub fn separated(mut self, separated: bool) -> Self {
        self.separated = separated;
        self
    }
}

impl gpui::ParentElement for NavSection {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for NavSection {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        use tokens::adaptive::{Display, TextTransform, list};
        let ink = Ink(&self.traits);
        let labelled = self.label.is_some();
        let ruled = self.separated && list::RULE_DISPLAY.get(&self.traits) != Some(Display::None);
        let upper = list::HEADER_TRANSFORM.get(&self.traits) != Some(TextTransform::None);
        let [head_top, head_right, head_bottom, head_left] = ink.sides("list.header-padding");
        let [_, rows_right, rows_bottom, rows_left] = ink.sides("list.rows-padding");
        self.base
            .flex()
            .flex_col()
            .flex_none()
            .when(ruled, |e| e.child(div().h(px(1.)).flex_none().bg(ink.color("border.default"))))
            .when_some(self.label, |e, label| {
                e.child(
                    div()
                        .pt(px(head_top))
                        .pr(px(head_right))
                        .pb(px(head_bottom))
                        .pl(px(head_left))
                        .mb(px(ink.px("list.header-margin-bottom", -4.)))
                        .text_size(px(ink.px("list.header-size", 12.)))
                        .line_height(px(ink.px("list.header-line-height", 16.2)))
                        .font_weight(FontWeight(ink.number("list.header-weight", 400.)))
                        .text_color(ink.tint("list.header-ink"))
                        .child(if upper { SharedString::from(label.to_uppercase()) } else { label }),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .pl(px(rows_left))
                    .pr(px(rows_right))
                    .pb(px(rows_bottom))
                    .pt(px(if labelled { 0. } else { ink.px("list.rows-unlabelled-top", 8.) }))
                    .children(self.children),
            )
    }
}

/// One sidebar row: a 28px row 8px in, the `icon` (a cube if it names
/// none) in a 20px well, the 14px/500 `label` muted until hovered or
/// `current`, the `badge` count at its end in the faint ink. `disabled`
/// dims it to 55% and takes no presses.
#[derive(IntoElement)]
pub struct NavLink {
    base: Stateful<Div>,
    traits: Traits,
    label: SharedString,
    icon: SharedString,
    badge: Option<SharedString>,
    current: bool,
    disabled: bool,
    on_click: Option<OnClick>,
}

impl NavLink {
    pub fn new(base: Stateful<Div>, traits: Traits, label: impl Into<SharedString>) -> Self {
        Self {
            base,
            traits,
            label: label.into(),
            icon: "cube".into(),
            badge: None,
            current: false,
            disabled: false,
            on_click: None,
        }
    }

    pub fn icon(mut self, icon: &str) -> Self {
        if !icon.is_empty() {
            self.icon = icon.to_string().into();
        }
        self
    }

    /// A count; none when it's empty or 0.
    pub fn badge(mut self, badge: &str) -> Self {
        self.badge = (!badge.is_empty() && badge != "0").then(|| badge.to_string().into());
        self
    }

    pub fn current(mut self, current: bool) -> Self {
        self.current = current;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(on_click));
        self
    }
}

impl RenderOnce for NavLink {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (current, disabled) = (self.current, self.disabled);
        let fg = if disabled {
            faded(ink.color("fg.default"), 0.55)
        } else if current {
            ink.tint("list.row-current-ink")
        } else {
            ink.tint("list.row-ink")
        };
        // `list.icon-ink` is the row's own ink at the base (currentcolor).
        let glyph = |path: &str| {
            tokens::find_adaptive(path)
                .and_then(|t| t.resolve(ink.0).color(ink.0, Color::rgba(0, 0, 0, 0)))
                .filter(|c| *c != Color::rgba(0, 0, 0, 0))
                .map(paint)
        };
        let glyph_ink = if current { glyph("list.current-icon-ink") } else { glyph("list.icon-ink") };
        let [top, right, bottom, left] = ink.sides("list.row-padding");
        let size = RowSize::of(&self.traits);
        let surface = if current { ink.tint("list.row-current-background") } else { ink.tint("list.row-background") };
        let hover_bg = if disabled { surface } else { ink.tint("list.row-hover-background") };
        let hover_ink = if disabled { fg } else { ink.color("fg.default") };
        let row = self
            .base
            .group("nav-link")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .h(px(size.height))
            .gap(px(size.gap))
            .pt(px(top))
            .pr(px(right))
            .pb(px(bottom))
            .pl(px(left))
            .rounded(px(ink.px("list.row-radius", 6.)))
            .text_size(px(size.text))
            .line_height(px(size.line))
            .font_weight(FontWeight(if current {
                ink.number("list.row-current-weight", 500.)
            } else {
                ink.number("list.row-weight", 500.)
            }))
            .text_color(fg)
            .bg(surface)
            .hover_style(move |s| s.bg(hover_bg).text_color(hover_ink))
            .child(
                div()
                    .size(px(size.well))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(crate::icons::icon(&self.icon, "", size.icon, glyph_ink.unwrap_or(fg))),
            )
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(self.label))
            .when_some(self.badge, |row, badge| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(ink.tint("list.badge-ink"))
                        .font_weight(FontWeight(ink.number("list.badge-weight", 400.)))
                        .child(badge),
                )
            });
        match self.on_click.filter(|_| !disabled) {
            Some(on_click) => row.cursor_pointer().on_click(on_click),
            None => row,
        }
    }
}

/// A row's metrics, the `list.*` tokens'.
pub(crate) struct RowSize {
    pub height: f32,
    pub text: f32,
    pub line: f32,
    pub well: f32,
    pub icon: f32,
    pub gap: f32,
}

impl RowSize {
    pub(crate) fn of(traits: &Traits) -> Self {
        let ink = Ink(traits);
        Self {
            height: ink.px("list.row-height", 28.),
            text: ink.px("list.row-size", 14.),
            line: ink.px("list.row-line-height", 14.),
            well: ink.px("list.icon-width", 20.),
            icon: ink.px("list.icon-size", 18.),
            gap: ink.px("list.row-gap", 8.),
        }
    }
}

/// The application chooser's trigger; its menu doesn't open yet.
#[derive(IntoElement)]
pub struct NavSwitcher {
    base: Stateful<Div>,
    traits: Traits,
    label: SharedString,
}

impl NavSwitcher {
    pub fn new(base: Stateful<Div>, traits: Traits, label: impl Into<SharedString>) -> Self {
        Self { base, traits, label: label.into() }
    }
}

impl RenderOnce for NavSwitcher {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        self.base
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(34.))
            .px(px(10.))
            .mb(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(ink.color("border.default"))
            .bg(ink.color("bg.input"))
            .text_size(px(13.))
            .child(self.label)
            .child(div().text_color(ink.color("fg.muted")).child("⌄"))
    }
}

/// A NavTree's item.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct NavItem {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub to: String,
    pub badge: i64,
    /// Whether it starts open.
    pub open: bool,
    pub children: Vec<NavItem>,
}

impl NavItem {
    /// What it's known by: its id, else where it goes, else its label.
    pub fn key(&self) -> String {
        [&self.id, &self.to, &self.label].into_iter().find(|k| !k.is_empty()).cloned().unwrap_or_default()
    }
}

/// The sidebar's tree: its `items` as 28px rows, each level 20 further in.
/// A row goes to its `to` (`on_go`); a parent's icon well (a caret on
/// hover) opens or closes it, as does a parent with nowhere to go
/// (`on_toggle`, told its key). Which are open is its owner's: an item
/// starts as it says, and those in `flipped` the other way. `dots` draws
/// each row's `icon` as a label hue's dot.
#[derive(IntoElement)]
pub struct NavTree {
    base: Stateful<Div>,
    traits: Traits,
    items: Vec<NavItem>,
    flipped: HashSet<String>,
    location: SharedString,
    dots: bool,
    on_go: Option<Rc<dyn Fn(&str, &mut App)>>,
    on_toggle: Option<Rc<dyn Fn(&str, &mut App)>>,
}

impl NavTree {
    pub fn new(base: Stateful<Div>, traits: Traits, items: Vec<NavItem>) -> Self {
        Self {
            base,
            traits,
            items,
            flipped: HashSet::new(),
            location: SharedString::default(),
            dots: false,
            on_go: None,
            on_toggle: None,
        }
    }

    /// The keys of the items not as they start.
    pub fn flipped(mut self, flipped: HashSet<String>) -> Self {
        self.flipped = flipped;
        self
    }

    /// Where the app is: the row that goes there is current.
    pub fn location(mut self, location: impl Into<SharedString>) -> Self {
        self.location = location.into();
        self
    }

    pub fn dots(mut self, dots: bool) -> Self {
        self.dots = dots;
        self
    }

    pub fn on_go(mut self, on_go: impl Fn(&str, &mut App) + 'static) -> Self {
        self.on_go = Some(Rc::new(on_go));
        self
    }

    pub fn on_toggle(mut self, on_toggle: impl Fn(&str, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(on_toggle));
        self
    }

    fn rows(&self, items: &[NavItem], depth: usize, out: &mut Vec<AnyElement>) {
        for item in items {
            let key = item.key();
            let open = item.open != self.flipped.contains(&key);
            out.push(self.row(item, key, depth, open, out.len()));
            if open {
                self.rows(&item.children, depth + 1, out);
            }
        }
    }

    fn row(&self, item: &NavItem, key: String, depth: usize, open: bool, index: usize) -> AnyElement {
        let ink = Ink(&self.traits);
        let current = !item.to.is_empty() && self.location == item.to;
        let parent = !item.children.is_empty();
        let fg = if current { ink.tint("list.row-current-ink") } else { ink.tint("list.row-ink") };
        let glyph_ink = if current { fg } else { ink.tint("list.tree-icon-ink") };
        let icon = if item.icon.is_empty() { "cube" } else { &item.icon };
        let size = RowSize::of(&self.traits);
        let glyph_size = size.icon;
        let toggle = |key: String| {
            let on_toggle = self.on_toggle.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                if let Some(on_toggle) = &on_toggle {
                    on_toggle(&key, cx);
                }
            }
        };
        let mut well = div()
            .id("well")
            .relative()
            .size(px(size.well))
            .ml(px(depth as f32 * 20.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .child(div().group_hover_style("nav-row", |s| if parent { s.opacity(0.) } else { s }).map(|mark| {
                if self.dots {
                    mark.size(px(10.)).rounded_full().bg(ink.label_dot(&item.icon))
                } else {
                    mark.child(crate::icons::icon(icon, "", glyph_size, glyph_ink))
                }
            }));
        if parent {
            let caret = if open { "caret-down" } else { "caret-right" };
            well = well
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(4.))
                        .bg(ink.color("bg.secondary"))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.)
                        .group_hover_style("nav-row", |s| s.opacity(1.))
                        .child(crate::icons::icon(caret, "", 14., ink.color("fg.default"))),
                )
                .on_click(toggle(key.clone()));
        }
        let to = item.to.clone();
        let press = (to.is_empty() && parent).then(|| toggle(key));
        let on_go = self.on_go.clone();
        let hover_bg = ink.tint("list.row-hover-background");
        let hover_ink = ink.color("fg.default");
        div()
            .id(("nav-row", index))
            .role(gpui::Role::TreeItem)
            .reachable(ink.color("border.focus-ring"))
            .aria_label(item.label.clone())
            .aria_level(depth + 1)
            .aria_selected(current)
            .when(parent, |row| row.aria_expanded(open))
            .when(item.badge > 0, |row| row.aria_description(item.badge.to_string()))
            .group("nav-row")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .h(px(size.height))
            .gap(px(size.gap))
            .pl(px(8.))
            .rounded(px(ink.px("list.row-radius", 6.)))
            .text_size(px(size.text))
            .line_height(px(ink.px("list.tree-row-line-height", 21.)))
            .font_weight(FontWeight(if current {
                ink.number("list.row-current-weight", 500.)
            } else {
                ink.number("list.row-weight", 500.)
            }))
            .text_color(fg)
            .bg(if current { ink.tint("list.row-current-background") } else { ink.tint("list.row-background") })
            .hover_style(move |s| s.bg(hover_bg).text_color(hover_ink))
            .cursor_pointer()
            .child(well)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(SharedString::from(item.label.clone())),
            )
            .when(item.badge > 0, |e| {
                e.child(
                    div()
                        .h(px(16.))
                        .min_w(px(16.))
                        .px(px(4.))
                        .mr(px(4.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .group_hover_style("nav-row", |s| s.rounded(px(2.)))
                        .bg(ink.color("bg.secondary"))
                        .text_color(ink.color("fg.muted"))
                        .text_size(px(9.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(13.5))
                        .child(SharedString::from(item.badge.to_string())),
                )
            })
            .on_click(move |event, window, cx| match &press {
                Some(press) => press(event, window, cx),
                None if !to.is_empty() => {
                    if let Some(on_go) = &on_go {
                        on_go(&to, cx);
                    }
                }
                None => {}
            })
            .into_any_element()
    }
}

impl RenderOnce for NavTree {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let mut rows = Vec::new();
        self.rows(&self.items, 0, &mut rows);
        self.base.flex().flex_col().flex_none().children(rows)
    }
}
