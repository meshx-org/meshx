//! A choice of one (`components/select.cc`). On a Mac it's AppKit's pop-up
//! button (NSPopUpButton, macOS 26; docs/mac-select.md): a plain fill, no
//! edge, the up-down chevrons at its end; pressed, a Mac menu over it, the
//! chosen row on it, checked.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, ElementId, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Window, div, prelude::*, px, rgba,
};
use tokens::Traits;

use super::{Dismiss, MenuItem, Over, Popover, PopupAt, put_over, takes_over};
use crate::a11y::Reachable;
use crate::yel::{Ink, faded};

/// One of a Select's items.
#[derive(serde::Deserialize, Default, Clone)]
#[serde(default)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub icon: String,
    pub disabled: bool,
}

impl Choice {
    /// Its label, else its value.
    pub fn label(&self) -> String {
        if self.label.is_empty() { self.value.clone() } else { self.label.clone() }
    }
}

/// What choosing does: told the chosen value.
pub type OnChange = Rc<dyn Fn(&str, &mut App)>;

/// A field showing the chosen item's icon and label (else the placeholder)
/// and an up-down caret; a press opens its items as a listbox under it
/// (`components/menu.cc`), the chosen one checked. Choosing one closes it
/// and does `on_change`. Its open state is its own.
#[derive(IntoElement)]
pub struct Select {
    key: ElementId,
    base: Stateful<Div>,
    traits: Traits,
    choices: Vec<Choice>,
    value: String,
    size: SharedString,
    secondary: bool,
    form: bool,
    disabled: bool,
    placeholder: SharedString,
    on_change: Option<OnChange>,
    over: Option<Over>,
}

impl Select {
    /// `key` tells it from its siblings; `value` is the chosen one's.
    pub fn new(
        key: impl Into<ElementId>,
        base: Stateful<Div>,
        traits: Traits,
        choices: Vec<Choice>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            base,
            traits,
            choices,
            value: value.into(),
            size: "default".into(),
            secondary: false,
            form: false,
            disabled: false,
            placeholder: SharedString::default(),
            on_change: None,
            over: None,
        }
    }

    /// `sm`, `default` or `lg`.
    pub fn size(mut self, size: impl Into<SharedString>) -> Self {
        self.size = size.into();
        self
    }

    /// The secondary button's fill, no edge.
    pub fn secondary(mut self, secondary: bool) -> Self {
        self.secondary = secondary;
        self
    }

    /// In a settings row (a form's): on a Mac, SwiftUI's form picker, its
    /// value as text with the chevrons in a circle at its end, no bezel.
    pub fn form(mut self, form: bool) -> Self {
        self.form = form;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// What it shows while nothing's chosen.
    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn on_change(mut self, on_change: impl Fn(&str, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(on_change));
        self
    }
}

takes_over!(Select);

impl RenderOnce for Select {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (disabled, secondary) = (self.disabled, self.secondary);
        let (height, radius, text) = match self.size.as_ref() {
            "sm" => ("button.height-xs", "select.radius-xs", "select.text-size-xs"),
            "lg" => ("button.height-lg", "select.radius-lg", "select.text-size-lg"),
            _ => ("button.height-sm", "select.radius-sm", "select.text-size-sm"),
        };
        let height = ink.px(height, 28.);
        let current = self.choices.iter().find(|c| c.value == self.value);
        let dim = faded(ink.color("fg.default"), 0.55);
        let muted = ink.color("fg.muted");
        let fg = if disabled {
            dim
        } else if current.is_none() {
            muted
        } else if secondary {
            ink.color("fg.button-secondary")
        } else {
            ink.color("fg.default")
        };
        let pad_x = tokens::find_adaptive("select.padding")
            .map(|t| t.resolve(ink.0).items(ink.0))
            .and_then(|i| i.get(1).and_then(|v| v.px(ink.0)))
            .unwrap_or(8.);
        let trigger = div()
            .id("trigger")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .h(px(height))
            .px(px(pad_x))
            .rounded(px(ink.px(radius, 8.)))
            .text_size(px(ink.px(text, 14.)))
            .line_height(px(ink.px("select.line-height", 21.)))
            .border_1()
            .when(disabled, |e| e.cursor_not_allowed());
        let trigger = if disabled {
            trigger.bg(faded(ink.color("fg.default"), 0.1)).border_color(rgba(0))
        } else if secondary {
            trigger.bg(ink.color("button.secondary-bg")).border_color(rgba(0))
        } else {
            trigger
                .bg(ink.color("bg.layer"))
                .border_color(ink.color("border.input"))
                .shadow(vec![gpui::BoxShadow {
                    color: gpui::hsla(0., 0., 0., 0.05).into(),
                    offset: gpui::point(px(0.), px(1.)),
                    // Tailwind's shadow-xs: CSS's blur 2, a deviation of 1.
                    blur_radius: px(1.),
                    spread_radius: px(0.),
                    inset: false,
                }])
        };
        let mut shown = div().flex().flex_row().flex_1().min_w_0().items_center().gap(px(8.));
        if let Some(icon) = current.map(|c| c.icon.as_str()).filter(|i| !i.is_empty()) {
            shown = shown.child(crate::icons::icon(icon, "", 16., if disabled { dim } else { muted }));
        }
        let label = current.map(Choice::label).unwrap_or_else(|| self.placeholder.to_string());
        let trigger = trigger
            .child(
                shown.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(fg)
                        .child(SharedString::from(label)),
                ),
            )
            .child(crate::icons::icon("caret-up-down", "bold", 14., muted));
        let mut el = self.base.relative().flex().flex_col();
        el.style().flex_grow = Some(1.);
        el.style().flex_shrink = Some(1.);
        let el = put_over(el, self.over);
        let (traits, choices, value, on_change) = (self.traits, self.choices, self.value, self.on_change);
        if mac_pop_ups(&traits) {
            let current = choices.iter().find(|c| c.value == value);
            let ink = Ink(&traits);
            let pop_up = MacPopUp::of(height);
            let label_ink = if disabled {
                dim
            } else if current.is_none() {
                muted
            } else {
                ink.color("fg.default")
            };
            let mut shown = div().flex().flex_row().flex_1().min_w_0().items_center().gap(px(2.));
            if let Some(icon) = current.map(|c| c.icon.as_str()).filter(|i| !i.is_empty()) {
                shown = shown.child(crate::icons::icon(icon, "", 16., label_ink));
            }
            let label = current.map(Choice::label).unwrap_or_else(|| self.placeholder.to_string());
            // As wide as its widest item, as AppKit sizes one to fit.
            let text_size = ink.px(text, 13.);
            let widest = {
                let system = window.text_system().clone();
                choices
                    .iter()
                    .map(|c| c.label())
                    .chain(std::iter::once(self.placeholder.to_string()))
                    .map(|text| {
                        let run = gpui::TextRun { len: text.len(), font: gpui::font(".SystemUIFont"), ..Default::default() };
                        f32::from(system.shape_line(SharedString::from(text), px(text_size), &[run]).width)
                    })
                    .fold(0., f32::max)
            };
            let icons = choices.iter().any(|c| !c.icon.is_empty());
            let min_width = pop_up.min_width(widest.ceil() + if icons { 18. } else { 0. });
            let trigger = if self.form {
                mac_form_picker("trigger", &traits, label_ink)
            } else {
                mac_pop_up_button("trigger", &traits, height, ink.px(radius, 8.)).min_w(px(min_width))
            };
            let chevrons = if self.form {
                None
            } else {
                Some(pop_up.chevrons(label_ink))
            };
            let trigger = trigger
                .text_size(px(text_size))
                .when(disabled, |e| e.cursor_not_allowed())
                .child(
                    shown.child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(label_ink)
                            .child(SharedString::from(label)),
                    ),
                )
                .children(chevrons)
                .when(self.form, |e| e.child(form_chevrons(&traits, label_ink)));
            let chosen = choices.iter().position(|c| c.value == value).unwrap_or(0);
            let items: Vec<MenuItem> = choices
                .iter()
                .map(|choice| MenuItem {
                    id: choice.value.clone(),
                    label: choice.label(),
                    icon: choice.icon.clone(),
                    disabled: choice.disabled,
                    checked: choice.value == value,
                    ..Default::default()
                })
                .collect();
            let dark = traits.is_dark();
            let open: Rc<dyn Fn(PopupAt, Dismiss, &mut Window, &mut App) -> bool> = Rc::new(move |at, dismiss, window, cx| {
                let on_change = on_change.clone();
                let on_choose: Rc<dyn Fn(&MenuItem, &mut App)> = Rc::new(move |item, cx| {
                    if let Some(on_change) = &on_change {
                        on_change(&item.id, cx);
                    }
                });
                let place = super::mac_menu::Place::Over { chosen };
                super::mac_menu::open(at, place, dark, items.clone(), None, Some(on_choose), dismiss, window, cx)
            });
            return Popover::new(self.key, el, trigger, !disabled, |_| div().into_any_element())
                .in_window(Some(open))
                .into_any_element();
        }
        Popover::new(self.key, el, trigger, !disabled, move |dismiss| {
            select_list(&Ink(&traits), &choices, &value, height, on_change, dismiss)
        })
        .into_any_element()
    }
}

/// Whether a look's pop-ups are a Mac's (AppKit's, drawn in a window of
/// their own).
pub(crate) fn mac_pop_ups(traits: &Traits) -> bool {
    cfg!(target_os = "macos") && traits.has(tokens::LookLayer::Macos) && !traits.compact
}

/// AppKit's pop-up button at a height (docs/mac-select.md): its content's
/// inset (an image, else the title, starts there; a title after an image 18
/// further), and its chevrons' size and room from the end.
#[derive(Clone, Copy)]
pub(crate) struct MacPopUp {
    pub inset: f32,
    chevron: (f32, f32),
    chevron_end: f32,
}

impl MacPopUp {
    /// Mini 16, small 20, regular 24, large 28, extra large 36.
    pub fn of(height: f32) -> Self {
        let (inset, chevron, chevron_end) = match height {
            h if h <= 16. => (8., (6.5, 9.), 6.),
            h if h <= 20. => (10., (6.5, 9.), 8.),
            h if h <= 24. => (12., (7.5, 10.5), 10.),
            h if h <= 28. => (14., (9.5, 13.5), 10.5),
            _ => (18., (9.5, 13.5), 13.5),
        };
        Self { inset, chevron, chevron_end }
    }

    /// Its width around `content` (an image and title): the inset, a gap,
    /// the chevrons and their room.
    pub fn min_width(self, content: f32) -> f32 {
        self.inset + content + 4. + self.chevron.0 + self.chevron_end
    }

    /// The chevrons alone, with no room around them.
    pub fn centred_chevrons(self, ink: gpui::Rgba) -> impl IntoElement {
        // In a box of its own size, the auto margin that ends them in a
        // pop-up has no room to take.
        div().flex_none().flex().child(Self { chevron_end: self.inset, ..self }.chevrons(ink))
    }

    /// The up and down chevrons (the symbol AppKit draws,
    /// `chevron.up.chevron.down`, as its layer is), in `ink`: at the large
    /// size 9.5 by 13.5, strokes 1.5 with round ends; smaller, scaled.
    pub fn chevrons(self, ink: gpui::Rgba) -> impl IntoElement {
        let (w, h) = self.chevron;
        let (sx, sy) = (w / 9.5, h / 13.5);
        let stroke = (1.5 * sy).max(1.1);
        gpui::canvas(
            |_, _, _| {},
            move |bounds: gpui::Bounds<gpui::Pixels>, _, window, _| {
                let origin = bounds.origin;
                let at = |x: f32, y: f32| gpui::point(origin.x + px(x * sx), origin.y + px(y * sy));
                let round = gpui::StrokeOptions::default()
                    .with_line_width(stroke)
                    .with_line_cap(gpui::LineCap::Round)
                    .with_line_join(gpui::LineJoin::Round);
                let mut path = gpui::PathBuilder::stroke(px(stroke)).with_style(gpui::PathStyle::Stroke(round));
                path.move_to(at(0.75, 5.5));
                path.line_to(at(4.75, 1.5));
                path.line_to(at(8.75, 5.5));
                path.move_to(at(0.75, 9.4));
                path.line_to(at(4.75, 13.4));
                path.line_to(at(8.75, 9.4));
                if let Ok(path) = path.build() {
                    window.paint_path(path, ink);
                }
            },
        )
        .flex_none()
        .w(px(w))
        .h(px(h))
        .ml_auto()
        .mr(px(self.chevron_end - self.inset))
    }
}

/// A Mac pop-up button's body, `height` tall and `radius` round: the
/// label's colour at 7.5% (AppKit's two fills, 4.7% and 3%), no edge, its
/// content `MacPopUp::inset` in, 13pt on a 16pt line.
pub(crate) fn mac_pop_up_button(id: impl Into<ElementId>, traits: &Traits, height: f32, radius: f32) -> Stateful<Div> {
    let tone = if traits.is_dark() { 1. } else { 0. };
    let inset = MacPopUp::of(height).inset;
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .h(px(height))
        .px(px(inset))
        .rounded(px(radius.min(height / 2.)))
        .bg(gpui::Rgba::new(tone, tone, tone, 0.075))
        .text_size(px(13.))
        .line_height(px(16.))
}

/// SwiftUI's picker in a grouped form, as System Settings' rows have it
/// (tools/mac_reference/FormControlsReference.swift, macOS 26.6): 24 tall,
/// no bezel, its value 12 in on a 16pt line, then 12 on the chevrons'
/// circle, 3.5 from its end.
pub(crate) fn mac_form_picker(id: impl Into<ElementId>, _traits: &Traits, _ink: gpui::Rgba) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .h(px(24.))
        .pl(px(12.))
        .pr(px(3.5))
        .text_size(px(13.))
        .line_height(px(16.))
}

/// The form picker's end: a 20pt circle in the pop-up's fill (the label's
/// colour at 7.5%) holding the regular pop-up's chevrons.
fn form_chevrons(traits: &Traits, ink: gpui::Rgba) -> impl IntoElement {
    let tone = if traits.is_dark() { 1. } else { 0. };
    div()
        .flex_none()
        .size(px(20.))
        .rounded_full()
        .bg(gpui::Rgba::new(tone, tone, tone, 0.075))
        .flex()
        .items_center()
        .justify_center()
        .child(MacPopUp::of(24.).centred_chevrons(ink))
}

/// An open Select's listbox (`components/menu.cc`), under its field
/// (`height` tall): its `choices`, the one that's `value` checked. Choosing
/// one closes it and does `on_change`; a press outside closes it.
fn select_list(
    ink: &Ink,
    choices: &[Choice],
    value: &str,
    height: f32,
    on_change: Option<OnChange>,
    dismiss: Dismiss,
) -> AnyElement {
    let dim = faded(ink.color("fg.default"), 0.55);
    let muted = ink.color("fg.muted");
    let pad = tokens::find_adaptive("menu.option-padding")
        .map(|t| t.resolve(ink.0).items(ink.0))
        .unwrap_or_default();
    let side = |i: usize, d: f32| pad.get(i).and_then(|v| v.px(ink.0)).unwrap_or(d);
    let (top, end, bottom, start) = (side(0, 4.), side(1, 32.), side(2, 4.), side(3, 8.));
    let hover = ink.tint("menu.row-hover");
    // Select.Item: `text-copy-14` at its leading, the option height
    // (auto here) from its padding.
    let row_size = ink.px("menu.text-size", 14.);
    let row_leading = ink.number("type.copy-14-leading", 1.5);
    let rows: Vec<_> = choices
        .iter()
        .enumerate()
        .map(|(i, choice)| {
            let chosen = choice.value == value;
            let row = div()
                .id(("option", i))
                .role(gpui::Role::ListBoxOption)
                .when(!choice.disabled, |row| row.reachable(ink.color("border.focus-ring")))
                .aria_label(choice.label())
                .aria_selected(chosen)
                .when(choice.disabled, |row| row.aria_disabled(true))
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .pt(px(top))
                .pb(px(bottom))
                .pl(px(start))
                .pr(px(end))
                .rounded(px(ink.px("menu.row-radius", 6.)))
                .text_size(px(row_size))
                .line_height(px(row_size * row_leading))
                .text_color(if choice.disabled { dim } else { ink.color("fg.default") })
                .whitespace_nowrap()
                .when(!choice.icon.is_empty(), |e| {
                    e.child(crate::icons::icon(&choice.icon, "", 16., muted))
                })
                .child(div().flex_grow(1.).flex_shrink_0().child(SharedString::from(choice.label())))
                .when(chosen, |e| {
                    e.child(
                        div()
                            .absolute()
                            .right(px(8.))
                            .top_0()
                            .bottom_0()
                            .w(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(crate::icons::icon("check-circle", "fill", 18., muted)),
                    )
                });
            if choice.disabled {
                return row;
            }
            let (on_change, dismiss, value) = (on_change.clone(), dismiss.clone(), choice.value.clone());
            row.hover_style(move |s| s.bg(hover)).on_click(move |_, _, cx| {
                dismiss.dismiss(cx);
                if let Some(on_change) = &on_change {
                    on_change(&value, cx);
                }
            })
        })
        .collect();
    gpui::deferred(
        div()
            .absolute()
            .top(px(height + 4.))
            .left_0()
            .min_w_full()
            .flex()
            .flex_col()
            .child(
                ink.popup_surface()
                    .id("listbox")
                    .role(gpui::Role::ListBox)
                    .min_w(px(128.))
                    .occlude()
                    .on_mouse_down_out(move |_, _, cx| dismiss.dismiss(cx))
                    .children(rows),
            ),
    )
    .priority(1)
    .into_any_element()
}
