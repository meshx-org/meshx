//! A token naming one thing that's set or chosen: a filter's condition, a
//! label, a recipient (the web shell's `widgets/chip.svelte`).

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, Stateful, Window, div,
    prelude::*, px,
};
use tokens::Traits;

use super::{OnClick, Over, put_over, takes_over_and_children};
use crate::a11y::Reachable;
use crate::yel::{Ink, faded};

/// A rounded pill: a hue's `dot` or an `icon`, then its text (its
/// children). Pressable with `on_click`, the pill itself a button; with
/// `on_remove`, a remove mark at its end, a button of its own named for
/// `label`. `selected` draws it chosen (the accent's tint and ring).
#[derive(IntoElement)]
pub struct Chip {
    base: Stateful<Div>,
    traits: Traits,
    small: bool,
    dot: Option<String>,
    icon: Option<String>,
    selected: bool,
    disabled: bool,
    label: String,
    on_click: Option<OnClick>,
    on_remove: Option<OnClick>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Chip {
    pub fn new(base: Stateful<Div>, traits: Traits) -> Self {
        Self {
            base,
            traits,
            small: false,
            dot: None,
            icon: None,
            selected: false,
            disabled: false,
            label: String::new(),
            on_click: None,
            on_remove: None,
            children: Vec::new(),
            over: None,
        }
    }

    /// `sm` (24 high, label-12) or `md` (28, label-14).
    pub fn size(mut self, size: &str) -> Self {
        self.small = size == "sm";
        self
    }

    pub fn dot(mut self, hue: Option<String>) -> Self {
        self.dot = hue.filter(|h| !h.is_empty());
        self
    }

    pub fn icon(mut self, icon: Option<String>) -> Self {
        self.icon = icon.filter(|i| !i.is_empty());
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// What it names, for the remove mark's name ("Remove Todo").
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn on_click(mut self, on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(on_click));
        self
    }

    /// A remove mark at its end, doing this.
    pub fn on_remove(mut self, on_remove: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_remove = Some(Box::new(on_remove));
        self
    }
}

takes_over_and_children!(Chip);

impl RenderOnce for Chip {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let ring = ink.color("border.focus-ring");
        let (fg, muted) = (ink.color("fg.default"), ink.color("fg.muted"));
        let lit = ink.color("bg.muted-on-layer");
        // `h-6 text-label-12` or `h-7 text-label-14`; chosen, the accent at
        // 15% under it and 50% round it.
        let (height, role) = if self.small { (24., "label-12") } else { (28., "label-14") };
        let accent = ink.color("color.accent");
        let (fill, edge) = if self.selected {
            (faded(accent, 0.15), faded(accent, 0.5))
        } else {
            (ink.color("bg.layer"), ink.color("border.default"))
        };
        // On Apple's looks a chip is glass, as their bars' buttons are
        // (`glass.material`: UIKit's on iOS, AppKit's on a Mac). Chosen, the
        // glass is tinted, not filled: the accent at a fifth over it, the
        // label in the accent's ink. The glass is its own rim: no border, no
        // fill.
        const TINT: f32 = 0.22;
        let glass = self
            .traits
            .has(tokens::LookLayer::Apple)
            .then(|| crate::look::glass(&self.traits, 0., &tokens::adaptive::glass::MATERIAL))
            .flatten()
            .map(|plain| {
                if self.selected {
                    let tint = gpui::rgb_to_hsla(faded(accent, TINT));
                    gpui::GlassFilter::tinted(tint, self.traits.is_dark()).tone(plain.tone)
                } else {
                    plain
                }
            });
        let (fg, muted) = match glass {
            Some(_) if self.selected => (accent, faded(accent, 0.8)),
            _ => (fg, muted),
        };
        let removable = self.on_remove.is_some();
        let live = !self.disabled;
        // `ps-2.5 pe-1` with a remove mark, else `px-2.5`; `gap-1.5`.
        let inside = |el: Stateful<Div>| {
            el.h_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .pl(px(10.))
                .pr(px(if removable { 4. } else { 10. }))
                .rounded_full()
                .when_some(self.dot.as_deref(), |el, hue| {
                    el.child(div().flex_none().size(px(8.)).rounded_full().bg(ink.label_dot(hue)))
                })
                .when(self.dot.is_none(), |el| {
                    el.when_some(self.icon.as_deref(), |el, icon| el.child(crate::icons::icon(icon, "", crate::icons::size(Some("inline")), muted)))
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .children(self.children),
                )
        };
        let face = inside(div().id("chip-face"));
        let face = match self.on_click {
            Some(press) if live => face
                .role(gpui::Role::Button)
                .reachable(ring)
                .cursor_pointer()
                .hover_style(move |s| s.bg(lit))
                .on_click(press),
            _ => face,
        };
        let remove = self.on_remove.map(|remove| {
            let name = if self.label.is_empty() { "Remove".to_string() } else { format!("Remove {}", self.label) };
            // `me-0.5 size-5 rounded-full`, an `x` at 12.
            let mark = div()
                .id("chip-remove")
                .role(gpui::Role::Button)
                .aria_label(name)
                .flex_none()
                .mr(px(2.))
                .size(px(20.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .child(crate::icons::icon("x", "", 12., muted));
            if live {
                mark.reachable(ring).cursor_pointer().hover_style(move |s| s.bg(lit)).on_click(remove)
            } else {
                mark
            }
        });
        let el = ink
            .type_role(self.base, role)
            .flex_none()
            .max_w_full()
            .min_w_0()
            .h(px(height))
            .flex()
            .flex_row()
            .items_center()
            .rounded_full()
            .map(|el| match glass {
                Some(glass) => el.glass(glass),
                None => el.border_1().border_color(edge).bg(fill),
            })
            .text_color(fg)
            .when(!live, |el| el.opacity(0.5))
            .when(!live, |el| el.aria_disabled(true))
            .child(face)
            .children(remove);
        put_over(el, self.over)
    }
}
