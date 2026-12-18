//! A Switch or a Checkbox (`components/toggle.cc`).

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    Window, div, prelude::*, px, rgba,
};
use tokens::Traits;

use super::{Over, put_over, takes_over_and_children};
use crate::yel::{Ink, faded};

/// The control, then its label 8px after. A press does `on_toggle` with the
/// new state, unless it's disabled.
#[derive(IntoElement)]
pub struct Toggle {
    base: Stateful<Div>,
    traits: Traits,
    switch: bool,
    form: bool,
    checked: bool,
    disabled: bool,
    label: Option<SharedString>,
    on_toggle: Option<Box<dyn Fn(bool, &mut App)>>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Toggle {
    /// A Switch when `switch`, else a Checkbox.
    pub fn new(base: Stateful<Div>, traits: Traits, switch: bool, checked: bool) -> Self {
        Self {
            base,
            traits,
            switch,
            form: false,
            checked,
            disabled: false,
            label: None,
            on_toggle: None,
            children: Vec::new(),
            over: None,
        }
    }

    /// In a settings row (a form's): on a Mac, the switch a SwiftUI form
    /// gives it, AppKit's mini one.
    pub fn form(mut self, form: bool) -> Self {
        self.form = form;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn label(mut self, label: Option<impl Into<SharedString>>) -> Self {
        self.label = label.map(Into::into).filter(|l: &SharedString| !l.is_empty());
        self
    }

    pub fn on_toggle(mut self, on_toggle: impl Fn(bool, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Box::new(on_toggle));
        self
    }
}

takes_over_and_children!(Toggle);

impl RenderOnce for Toggle {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (checked, disabled, switch) = (self.checked, self.disabled, self.switch);
        let dark = ink.0.is_dark();
        let control = if switch {
            // A form's on a Mac is AppKit's mini switch (System Settings'):
            // a 36 by 16 track, a 21 by 13 thumb 1.5 in
            // (tools/mac_reference/FormControlsReference.swift). Alone, the
            // tokens' (the regular one, 54 by 24).
            let mini = self.form && super::select::mac_pop_ups(ink.0);
            let (w, h) = if mini {
                (36., 16.)
            } else {
                (ink.px("switch.width", 32.), ink.px("switch.height", 18.))
            };
            let (tw, th) = if mini {
                (21., 13.)
            } else {
                (ink.px("switch.thumb-width", 12.), ink.px("switch.thumb-height", 12.))
            };
            let inset = if mini { 1.5 } else { ink.px("switch.inset", 3.) };
            let edge = ink.px("switch.edge", 1.);
            let at = |on: &str, off: &str| ink.tint(if checked { on } else { off });
            div()
                .relative()
                .flex_none()
                .w(px(w))
                .h(px(h))
                .rounded_full()
                .bg(at("switch.track-on", "switch.track-off"))
                .when(edge > 0., |e| {
                    e.border(px(edge))
                        .border_color(at("switch.edge-on", "switch.edge-off"))
                })
                .child(
                    div()
                        .absolute()
                        .top(px((h - th) / 2. - edge))
                        .left(px(if checked {
                            w - tw - inset - edge
                        } else {
                            inset - edge
                        }))
                        .w(px(tw))
                        .h(px(th))
                        .rounded_full()
                        .bg(at("switch.thumb-on", "switch.thumb-off")),
                )
                .when(disabled, |e| {
                    e.opacity(ink.number("switch.disabled-opacity", 1.))
                })
        } else {
            let accent = ink.color("color.accent");
            let fill = if dark { faded(accent, 0.5) } else { accent };
            let white = rgba(0xffffffff);
            let (bg, border, mark) = if disabled {
                let fg = ink.color("fg.default");
                (
                    faded(fg, 0.1),
                    rgba(0),
                    if checked { faded(fg, 0.4) } else { rgba(0) },
                )
            } else if checked {
                (
                    fill,
                    faded(if dark { white } else { rgba(0x000000ff) }, 0.15),
                    white,
                )
            } else {
                (
                    if dark { faded(white, 0.05) } else { rgba(0) },
                    ink.color("border.input"),
                    rgba(0),
                )
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(16.))
                .rounded(px(4.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .child(crate::icons::icon("check", "bold", 12., mark))
        };
        let label = self.label.map(|l| div().text_color(ink.color("fg.default")).child(l));
        let el = ink
            .type_role(self.base, "label-14")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child(control)
            .when_some(label, |e, l| e.child(l))
            .children(self.children);
        let el = put_over(el, self.over);
        match (disabled, self.on_toggle) {
            (false, Some(on_toggle)) => {
                el.cursor_pointer().on_click(move |_, _, cx| on_toggle(!checked, cx))
            }
            _ => el,
        }
    }
}
