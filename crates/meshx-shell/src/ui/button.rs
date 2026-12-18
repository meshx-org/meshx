//! A button (`components/button.cc`'s `StyleButton`, and `StyleBarItem` in
//! a toolbar): its variant's surface, hover, ink and edge, its size's box and
//! type, round ends when a capsule, square ends where it's joined to another
//! in a group.

use gpui::{
    AnyElement, App, ClickEvent, Div, FontWeight, IntoElement, ParentElement, RenderOnce, Rgba,
    SharedString, Stateful, Styled, Window, div, prelude::*, px,
};
use tokens::Traits;

use super::{Over, Trigger};
use crate::yel::{Ink, faded};

/// Which ends of a button are square, where it's joined to another in a
/// button group (`JoinButtonGroup`): its start after one, its end before
/// one; across, or down when `vertical`.
#[derive(Clone, Copy, Default)]
pub struct Square {
    pub start: bool,
    pub end: bool,
    pub vertical: bool,
}

impl Square {
    pub const NONE: Self = Self { start: false, end: false, vertical: false };

    /// `el`'s corners: `radius`, but none at a square end.
    pub fn corners<E: Styled>(self, el: E, radius: f32) -> E {
        let (start, end) = (
            px(if self.start { 0. } else { radius }),
            px(if self.end { 0. } else { radius }),
        );
        if self.vertical {
            el.rounded_tl(start).rounded_tr(start).rounded_bl(end).rounded_br(end)
        } else {
            el.rounded_tl(start).rounded_bl(start).rounded_tr(end).rounded_br(end)
        }
    }

    /// Joined after another, that one's edge (or the rule between them) is
    /// the seam: no leading edge of its own (`border-s-0`, `border-t-0`).
    pub fn seam<E: Styled>(self, el: E) -> E {
        match (self.start, self.vertical) {
            (true, false) => el.border_l_0(),
            (true, true) => el.border_t_0(),
            _ => el,
        }
    }
}

/// A button variant's ink (`components/button.cc`'s `ColorsOf`): its filled
/// or secondary variant's, else the foreground; disabled, the foreground at
/// 55%.
pub fn variant_ink(ink: &Ink, variant: &str, disabled: bool) -> Rgba {
    if disabled {
        return faded(ink.color("fg.default"), 0.55);
    }
    match variant {
        "default" => ink.color("fg.button-default"),
        "destructive" => ink.color("fg.button-danger"),
        "blue" => ink.color("fg.button-blue"),
        "accent" => ink.color("fg.button-accent"),
        "secondary" => ink.color("fg.button-secondary"),
        _ => ink.color("fg.default"),
    }
}

/// A button. What it holds goes over its own shine and under its hover; what
/// [`Button::over`] says goes over its look (a yel node's own style); a press
/// does what [`Button::on_click`] says, unless it's disabled.
#[derive(IntoElement)]
pub struct Button {
    base: Stateful<Div>,
    traits: Traits,
    variant: SharedString,
    size: SharedString,
    disabled: bool,
    capsule: bool,
    ink: Option<Rgba>,
    in_bar: bool,
    square: Square,
    children: Vec<AnyElement>,
    over: Option<Over>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
    expanded: Option<bool>,
}

impl Button {
    /// A default button on `base` (its id, its role), in `traits`' tokens.
    pub fn new(base: Stateful<Div>, traits: Traits) -> Self {
        Self {
            base,
            traits,
            variant: "default".into(),
            size: "default".into(),
            disabled: false,
            capsule: false,
            ink: None,
            in_bar: false,
            square: Square::NONE,
            children: Vec::new(),
            over: None,
            on_click: None,
            expanded: None,
        }
    }

    pub fn variant(mut self, variant: impl Into<SharedString>) -> Self {
        self.variant = variant.into();
        self
    }

    /// `xs`, `sm`, `default`, `lg`, or `icon` and one of those.
    pub fn size(mut self, size: impl Into<SharedString>) -> Self {
        self.size = size.into();
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Round ends.
    pub fn capsule(mut self, capsule: bool) -> Self {
        self.capsule = capsule;
        self
    }

    /// Its text and icons' colour, if not its variant's.
    pub fn ink(mut self, ink: Rgba) -> Self {
        self.ink = Some(ink);
        self
    }

    /// In the toolbar: the bar's corners and hovers.
    pub fn in_bar(mut self, in_bar: bool) -> Self {
        self.in_bar = in_bar;
        self
    }

    pub fn square(mut self, square: Square) -> Self {
        self.square = square;
        self
    }

    /// What goes over its look, last.
    pub fn over(mut self, over: impl FnOnce(Stateful<Div>) -> Stateful<Div> + 'static) -> Self {
        self.over = Some(Box::new(over));
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// Whether it takes presses.
    pub fn enabled(&self) -> bool {
        !self.disabled
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Trigger for Button {
    fn toggles(mut self, expanded: bool, toggle: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.expanded = Some(expanded);
        self.on_click(move |_, window, cx| toggle(window, cx))
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (variant, size) = (self.variant.as_ref(), self.size.as_ref());
        let (disabled, capsule, in_bar) = (self.disabled, self.capsule, self.in_bar);
        let color = self.ink.unwrap_or_else(|| variant_ink(&ink, variant, disabled));
        let el = self.base;
        let icon_only = size.starts_with("icon");
        let metric = match size.trim_start_matches("icon").trim_start_matches('-') {
            "xs" => "xs",
            "sm" => "sm",
            "lg" => "lg",
            _ => "md",
        };

        let height = ink.px(&format!("button.height-{metric}"), 32.);
        let radius = if capsule {
            height / 2.
        } else {
            ink.px(&format!("button.radius-{metric}"), 6.)
        };

        // In the toolbar (`StyleBarItem`), the bar's corners.
        let radius = if in_bar && !capsule {
            ink.px("toolbar.item-radius", radius)
        } else {
            radius
        };

        let pad_x = tokens::find_adaptive(&format!("button.padding-{metric}"))
            .map(|t| t.resolve(ink.0).items(ink.0))
            .and_then(|items| {
                items
                    .get(1)
                    .or(items.first())
                    .and_then(|v| v.px(ink.0))
            })
            .unwrap_or(10.);

        let filled = matches!(variant, "default" | "destructive" | "blue" | "accent");
        let (mut bg, mut hover) = (None, Some(ink.color("bg.muted-on-layer")));
        let mut border = filled.then(|| ink.tint("button.filled-edge"));

        match variant {
            "default" => {
                bg = Some(ink.tint("button.default-face"));
                hover = Some(ink.tint("button.default-hover"));
            }
            "destructive" => {
                bg = Some(ink.tint("button.danger-face"));
                hover = Some(ink.tint("button.danger-hover"));
            }
            "blue" | "accent" => {
                bg = Some(ink.tint(&format!("button.{variant}-face")));
                hover = bg;
            }
            "secondary" => {
                bg = Some(ink.color("button.secondary-bg"));
                hover = bg;
            }
            "outline" => {
                bg = Some(ink.color("button.outline-bg"));
                border = Some(ink.color("border.button-outline"));
            }
            "link" => hover = None,
            _ => {}
        }

        if disabled {
            let bare = matches!(variant, "ghost" | "link");
            let fg = ink.color("fg.default");
            let face = (!bare).then(|| faded(fg, 0.1));
            bg = face;
            hover = face;
            border = border.and(face);
        }

        let mut el = el
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .h(px(height))
            .text_size(px(ink.px(&format!("button.size-{metric}"), 14.)))
            .line_height(px(14.))
            .font_weight(FontWeight(ink.number("button.weight", 500.)))
            .text_color(color)
            .whitespace_nowrap();

        el = if icon_only {
            el.w(px(ink.px(&format!("button.icon-width-{metric}"), height)))
        } else {
            el.px(px(pad_x))
        };

        if let Some(bg) = bg {
            el = el.bg(bg);
        }

        el = self.square.corners(el, radius);

        if let Some(border) = border {
            el = el.border_1().border_color(border);
        }

        el = self.square.seam(el);

        // The colored buttons' top shine (button.svelte's `::before`): a
        // hairline of `button.filled-shine` along the top, following the
        // corners; over the edge in the dark (`inset: -1px`), inside it in
        // the light. Under the label, as the label is `relative` there.
        let shine = (filled && !disabled)
            .then(|| ink.tint("button.filled-shine"))
            .filter(|shine| shine.alpha > 0.);

        let el = match shine {
            Some(shine) => {
                let out = if ink.0.is_dark() && border.is_some() { -1. } else { 0. };
                el.relative().child(
                    self.square
                        .corners(div(), radius)
                        .absolute()
                        .top(px(out))
                        .left(px(out))
                        .right(px(out))
                        .bottom(px(out))
                        .border_t_1()
                        .border_color(shine),
                )
            }
            None => el,
        };

        let el = el.children(self.children);
        let el = match self.over {
            Some(over) => over(el),
            None => el,
        };
        let el = match self.expanded {
            Some(expanded) => el.aria_expanded(expanded),
            None => el,
        };
        if disabled {
            return el;
        }

        // Pressed, at half (`data-[state=pressed]:opacity-50`).
        let el = el.active_style(|s| s.opacity(0.5));

        // In the toolbar (`StyleBarItem`): the bar's hovers.
        let (el, hover) = if in_bar {
            match variant {
                "secondary" => (
                    el.bg(ink.tint("toolbar.button-fill")),
                    Some(ink.tint("toolbar.button-hover")),
                ),
                "ghost" => (el, Some(ink.tint("toolbar.item-hover"))),
                _ => (el, hover),
            }
        } else {
            (el, hover)
        };

        let el = match hover {
            Some(hover) => el.hover_style(move |s| s.bg(hover)),
            None => el,
        };

        let el = el.cursor_pointer();
        match self.on_click {
            Some(handler) => el.on_click(handler),
            None => el,
        }
    }
}
