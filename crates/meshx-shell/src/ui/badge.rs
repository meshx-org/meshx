//! Small marks: a Badge's pill, a Kbd's caps, a StatusBadge's verdict.

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, RenderOnce, Rgba,
    SharedString, Stateful, Window, div, prelude::*, px, rgba,
};
use tokens::Traits;

use super::{Over, put_over, takes_over_and_children};
use crate::yel::{Ink, faded};

/// Badge's soft look for a hue (`components/badge.cc`, `BadgeColors`): fill,
/// ink, edge.
pub fn badge_colors(ink: &Ink, hue: &str) -> (Rgba, Rgba, Rgba) {
    let dark = ink.0.is_dark();
    let stop = |name: &str, alpha: f32| ink.stop(name, alpha);
    let hex = |rgb: u32, alpha: f32| faded(rgba((rgb << 8) | 0xff), alpha);
    let clear = rgba(0);
    match hue {
        "black" if dark => (rgba(0x000000ff), rgba(0xffffffff), stop("zinc-600", 1.)),
        "black" => (hex(0, 0.14), rgba(0x000000ff), clear),
        "white" if dark => (hex(0xffffff, 0.26), rgba(0xffffffff), clear),
        "white" => (rgba(0xffffffff), stop("zinc-950", 1.), stop("zinc-300", 1.)),
        "coral" if dark => (hex(0xff7f50, 0.26), hex(0xffe0d5, 1.), clear),
        "coral" => (hex(0xff7f50, 0.14), hex(0x7c2d12, 1.), clear),
        "lemon" if dark => (hex(0xf5d90a, 0.26), hex(0xfdf6c2, 1.), clear),
        "lemon" => (hex(0xf5d90a, 0.14), hex(0x5c4813, 1.), clear),
        hue => {
            let family = if tokens::find_palette_stop(&format!("{hue}-500")).is_some() {
                hue
            } else {
                "zinc"
            };
            let (alpha, shade) = if dark { (0.26, 100) } else { (0.14, 900) };
            (stop(&format!("{family}-500"), alpha), stop(&format!("{family}-{shade}"), 1.), clear)
        }
    }
}

/// A pill (`components/badge.cc`): its hue's tint at 14% (26% dark), the
/// hue's 900 (100 dark) for ink; black and white with a hairline. Sizes xs,
/// sm, md, lg.
#[derive(IntoElement)]
pub struct Badge {
    base: Stateful<Div>,
    traits: Traits,
    color: SharedString,
    size: SharedString,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Badge {
    pub fn new(
        base: Stateful<Div>,
        traits: Traits,
        color: impl Into<SharedString>,
        size: impl Into<SharedString>,
    ) -> Self {
        Self { base, traits, color: color.into(), size: size.into(), children: Vec::new(), over: None }
    }
}

takes_over_and_children!(Badge);

impl RenderOnce for Badge {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let (bg, ink, line) = badge_colors(&Ink(&self.traits), &self.color);
        // xs, sm, md, lg: padding x and y, type and leading, gap.
        let (x, y, font, line_h, gap) = match self.size.as_ref() {
            "xs" => (6., 0., 10., 14., 2.),
            "sm" => (6., 2., 11., 14., 4.),
            "lg" => (10., 4., 14., 20., 4.),
            _ => (8., 2., 12., 18., 4.),
        };
        let lined = line.alpha > 0.;
        let (x, y) = if lined { (x - 1., (y - 1.0f32).max(0.)) } else { (x, y) };
        let pill = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .px(px(x))
            .py(px(y))
            .gap(px(gap))
            .rounded_full()
            .bg(bg)
            .text_color(ink)
            .text_size(px(font))
            .line_height(px(line_h))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .when(lined, |e| e.border_1().border_color(line))
            .children(self.children);
        put_over(self.base.flex().flex_row().flex_none().child(pill), self.over)
    }
}

/// A shortcut (`components/kbd.cc`): each of its keys a muted cap.
#[derive(IntoElement)]
pub struct Kbd {
    base: Stateful<Div>,
    traits: Traits,
    keys: Vec<SharedString>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Kbd {
    /// `keys`, apart by spaces.
    pub fn new(base: Stateful<Div>, traits: Traits, keys: &str) -> Self {
        let keys = keys.split_whitespace().map(|k| SharedString::from(k.to_string())).collect();
        Self { base, traits, keys, children: Vec::new(), over: None }
    }
}

takes_over_and_children!(Kbd);

impl RenderOnce for Kbd {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let caps = self.keys.into_iter().map(|key| {
            div()
                .h(px(20.))
                .min_w(px(20.))
                .px(px(4.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .bg(ink.color("bg.muted"))
                .text_color(ink.color("fg.muted"))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .line_height(px(16.2))
                .whitespace_nowrap()
                .child(key)
        });
        let el = self.base.flex().flex_row().flex_none().items_center().gap(px(4.)).children(caps);
        put_over(el, self.over)
    }
}

/// A verdict (`components/status_badge.cc`): a filled circle with the
/// variant's bold glyph (its `icon` over it, if it says one), in cloud's
/// data-table colours, then its text. sm/md/lg: a 16/20/24px mark, a
/// 10/12/14px glyph, 14/16/18px text.
#[derive(IntoElement)]
pub struct StatusBadge {
    base: Stateful<Div>,
    traits: Traits,
    variant: SharedString,
    icon: Option<SharedString>,
    size: SharedString,
    text: SharedString,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl StatusBadge {
    pub fn new(
        base: Stateful<Div>,
        traits: Traits,
        variant: impl Into<SharedString>,
        size: impl Into<SharedString>,
        text: impl Into<SharedString>,
    ) -> Self {
        Self {
            base,
            traits,
            variant: variant.into(),
            icon: None,
            size: size.into(),
            text: text.into(),
            children: Vec::new(),
            over: None,
        }
    }

    pub fn icon(mut self, icon: Option<impl Into<SharedString>>) -> Self {
        self.icon = icon.map(Into::into).filter(|i: &SharedString| !i.is_empty());
        self
    }
}

takes_over_and_children!(StatusBadge);

impl RenderOnce for StatusBadge {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let dark = self.traits.is_dark();
        let stop = |name: &str| ink.stop(name, 1.);
        let half = |name: &str| ink.stop(name, 0.5);
        let (white, black) = (rgba(0xffffffff), rgba(0x000000ff));
        let variant = self.variant.as_ref();
        let (glyph, fill, color) = match (variant, dark) {
            ("warning", false) => ("exclamation-mark", stop("amber-500"), black),
            ("warning", true) => ("exclamation-mark", half("amber-500"), stop("amber-100")),
            ("danger", false) => ("x", stop("red-500"), white),
            ("danger", true) => ("x", half("red-500"), stop("red-100")),
            ("info", false) => ("spinner", stop("blue-600"), stop("blue-100")),
            ("info", true) => ("spinner", half("blue-500"), stop("blue-100")),
            ("muted", false) => ("hourglass", stop("zinc-500"), white),
            ("muted", true) => ("hourglass", half("zinc-500"), stop("zinc-100")),
            (_, false) => ("check", stop("emerald-600"), white),
            (_, true) => ("check", half("emerald-500"), stop("emerald-100")),
        };
        let glyph = self.icon.as_deref().unwrap_or(glyph);
        let (mark, glyph_size, font, leading) = match self.size.as_ref() {
            "lg" => (24., 14., 18., 28.8),
            "md" => (20., 12., 16., 25.6),
            _ => (16., 10., 14., 21.),
        };
        let icon = crate::icons::icon(glyph, "bold", glyph_size, color);
        // `motion-safe:[&_svg]:animate-spin`: the one state that's a process
        // turns, once a second.
        let icon = if variant == "info" {
            gpui::AnimationExt::with_animation(
                icon,
                "spin",
                gpui::Animation::new(std::time::Duration::from_secs(1)).repeat(),
                |svg, delta| svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(delta))),
            )
            .into_any_element()
        } else {
            icon.into_any_element()
        };
        let el = self
            .base
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .p(px(2.))
                    .size(px(mark))
                    .rounded_full()
                    .bg(fill)
                    .child(icon),
            )
            .when(!self.text.is_empty(), |e| {
                e.child(div().text_size(px(font)).line_height(px(leading)).child(self.text))
            })
            .children(self.children);
        put_over(el, self.over)
    }
}
