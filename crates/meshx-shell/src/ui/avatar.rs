//! A person (`components/avatar.cc`).

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, Rgba, SharedString, Stateful,
    Window, div, prelude::*, px, rgba,
};
use tokens::Traits;

use super::{Over, put_over, takes_over_and_children};
use crate::yel::{Ink, faded, oklch_at};

/// Initials on the disabled fill, round or squarish, xs/sm/md/lg
/// 18/24/32/40px; a `ring` (a hex colour) round it; a status or presence dot
/// at its corner.
#[derive(IntoElement)]
pub struct Avatar {
    base: Stateful<Div>,
    traits: Traits,
    label: SharedString,
    size: SharedString,
    square: bool,
    status: Option<SharedString>,
    presence: Option<SharedString>,
    ring: Option<SharedString>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Avatar {
    pub fn new(base: Stateful<Div>, traits: Traits, label: impl Into<SharedString>) -> Self {
        Self {
            base,
            traits,
            label: label.into(),
            size: "md".into(),
            square: false,
            status: None,
            presence: None,
            ring: None,
            children: Vec::new(),
            over: None,
        }
    }

    pub fn size(mut self, size: impl Into<SharedString>) -> Self {
        self.size = size.into();
        self
    }

    pub fn square(mut self, square: bool) -> Self {
        self.square = square;
        self
    }

    /// approved, declined, tentative, warning: a dot at its top.
    pub fn status(mut self, status: Option<impl Into<SharedString>>) -> Self {
        self.status = status.map(Into::into);
        self
    }

    /// online, busy, away, focus: a dot at its bottom.
    pub fn presence(mut self, presence: Option<impl Into<SharedString>>) -> Self {
        self.presence = presence.map(Into::into);
        self
    }

    /// `#rrggbb`.
    pub fn ring(mut self, ring: Option<impl Into<SharedString>>) -> Self {
        self.ring = ring.map(Into::into);
        self
    }
}

takes_over_and_children!(Avatar);

impl RenderOnce for Avatar {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let width: f32 = match self.size.as_ref() {
            "xs" => 18.,
            "sm" => 24.,
            "lg" => 40.,
            _ => 32.,
        };
        let square = self.square;
        let corners = if square { width * 0.22 } else { width / 2. };
        let fg = ink.color("fg.default");
        let initials = {
            let mut out = String::new();
            for word in self.label.split_whitespace().take(2) {
                out.extend(word.chars().next());
            }
            let mut out: String = out.chars().take(2).collect();
            if let Some(first) = out.chars().next() {
                out.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
            }
            if out.is_empty() { "-".to_string() } else { out }
        };
        let status = self.status.as_deref().filter(|s| !s.is_empty() && *s != "none");
        let presence = self.presence.as_deref().filter(|s| !s.is_empty() && *s != "none");
        // avatar.svelte's colours: the theme's danger red, or a hue at its
        // lightness (`css::Oklch(kDanger, chroma, hue)`).
        let danger = ink.color("color.danger");
        let hue = |chroma: f32, hue: f32| oklch_at(danger, chroma, hue);
        let dot = match (status, presence) {
            (Some("approved"), _) | (None, Some("online")) => Some(hue(0.17, 150.)),
            (Some("declined"), _) | (None, Some("busy")) => Some(danger),
            (Some("tentative"), _) | (None, Some("away")) => Some(hue(0.15, 75.)),
            (None, Some("focus")) => Some(hue(0.2, 300.)),
            (Some("warning"), _) => Some(hue(0.18, 45.)),
            (Some(_), _) | (None, Some(_)) => Some(ink.color("color.fill-muted")),
            (None, None) => None,
        };
        let mark_name = status
            .map(|s| format!("status-{s}"))
            .or_else(|| presence.map(|p| format!("presence-{p}")));
        let ring = self.ring.as_deref().and_then(|hex| {
            let hex = hex.strip_prefix('#')?;
            let n = u32::from_str_radix(hex, 16).ok()?;
            Some(rgba((n << 8) | 0xff))
        });
        let dot_size = (8. + 0.17 * width).clamp(12., 18.);
        let at = if square {
            -4.
        } else {
            ((0.14645 * width - dot_size / 2.) * 100.).round() / 100.
        };
        let page = ink.color("bg.default");
        // The initials: `bg-disabled text-disabled-foreground text-copy-12`,
        // filling the root.
        let mut el = self.base
            .relative()
            .flex_none()
            .size(px(width))
            .rounded(px(corners))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(corners))
                    .bg(faded(fg, 0.1))
                    .text_color(faded(fg, 0.55))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .child(SharedString::from(initials)),
            );
        if let Some(ring) = ring {
            // `0 0 0 2px ring, 0 0 0 4px bg-default`. gpui paints a shadow
            // under the whole box (CSS clips it to outside), and the face
            // is translucent: so two bands outside it instead, the page's
            // 4px, the ring's 2px over it.
            let dark = ink.0.is_dark();
            let ring = if dark { faded(ring, 0.5) } else { ring };
            let band = |out: f32, color: Rgba| {
                div()
                    .absolute()
                    .top(px(-out))
                    .left(px(-out))
                    .size(px(width + 2. * out))
                    .rounded(px(if square { corners + out } else { width }))
                    .border(px(out))
                    .border_color(color)
            };
            el = el.child(band(4., page)).child(band(2., ring));
        }
        if let (Some(dot), Some(name), true) = (dot, mark_name, width >= 20.) {
            // On a disc of the page, its 2px band round the mark.
            let mark = div()
                .absolute()
                .right(px(at))
                .size(px(dot_size))
                .rounded_full()
                .border_2()
                .border_color(page)
                .bg(page)
                .child(crate::icons::icon(&name, "mx", dot_size - 4., dot));
            let mark = if status.is_some() {
                mark.top(px(at))
            } else {
                mark.bottom(px(at))
            };
            el = el.child(mark);
        }
        put_over(el.children(self.children), self.over)
    }
}
