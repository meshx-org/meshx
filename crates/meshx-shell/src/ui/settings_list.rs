//! Settings rows under a heading (`ListGroup`, `ListRow`: the web shell's
//! `widgets/list-group.svelte` and `list-row.svelte`, as a wide screen has
//! them): a panel of options, each row a label and its control.

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful, Window, div,
    prelude::*, px,
};
use tokens::Traits;

use super::{OnClick, Over, put_over, takes_over_and_children};
use crate::a11y::Reachable;
use crate::yel::Ink;

/// Rows under a `label`, with a `description` under them (`flex-col
/// gap-0.5 py-1.5`).
#[derive(IntoElement)]
pub struct SettingsGroup {
    base: Stateful<Div>,
    traits: Traits,
    label: Option<String>,
    description: Option<String>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl SettingsGroup {
    pub fn new(base: Stateful<Div>, traits: Traits) -> Self {
        Self { base, traits, label: None, description: None, children: Vec::new(), over: None }
    }

    pub fn label(mut self, label: Option<String>) -> Self {
        self.label = label.filter(|l| !l.is_empty());
        self
    }

    pub fn description(mut self, description: Option<String>) -> Self {
        self.description = description.filter(|d| !d.is_empty());
        self
    }
}

takes_over_and_children!(SettingsGroup);

impl RenderOnce for SettingsGroup {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let muted = ink.color("fg.muted");
        let label = self.label.map(|label| {
            // `text-label-12 text-muted pb-1 font-medium`
            ink.type_role(div().id("group-label"), "label-12")
                .role(gpui::Role::Heading)
                .aria_level(3)
                .pb(px(4.))
                // In line with the rows' labels (their `px-1`).
                .px(px(4.))
                .text_color(muted)
                .child(SharedString::from(label))
        });
        let description = self.description.map(|text| {
            ink.type_role(div(), "copy-13").pt(px(4.)).px(px(4.)).text_color(muted).child(SharedString::from(text))
        });
        let el = self
            .base
            .role(gpui::Role::Group)
            .flex()
            .flex_col()
            .gap(px(2.))
            .py(px(6.))
            .children(label)
            .children(self.children)
            .children(description);
        put_over(el, self.over)
    }
}

/// One row: a hue's `dot` or an `icon`, the `label` (a `description` under
/// it), the `value`, then its control (its children). With no control and
/// an `on_click`, the whole row is a button with a chevron.
#[derive(IntoElement)]
pub struct SettingsRow {
    base: Stateful<Div>,
    traits: Traits,
    label: String,
    description: Option<String>,
    icon: Option<String>,
    dot: Option<String>,
    value: Option<String>,
    disabled: bool,
    on_click: Option<OnClick>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl SettingsRow {
    pub fn new(base: Stateful<Div>, traits: Traits, label: impl Into<String>) -> Self {
        Self {
            base,
            traits,
            label: label.into(),
            description: None,
            icon: None,
            dot: None,
            value: None,
            disabled: false,
            on_click: None,
            children: Vec::new(),
            over: None,
        }
    }

    pub fn description(mut self, description: Option<String>) -> Self {
        self.description = description.filter(|d| !d.is_empty());
        self
    }

    pub fn icon(mut self, icon: Option<String>) -> Self {
        self.icon = icon.filter(|i| !i.is_empty());
        self
    }

    pub fn dot(mut self, hue: Option<String>) -> Self {
        self.dot = hue.filter(|h| !h.is_empty());
        self
    }

    pub fn value(mut self, value: Option<String>) -> Self {
        self.value = value.filter(|v| !v.is_empty());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// What a press on a row with no control does (a row with a control
    /// isn't pressed itself: a press on the control is the control's).
    pub fn on_click(mut self, on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(on_click));
        self
    }
}

takes_over_and_children!(SettingsRow);

impl RenderOnce for SettingsRow {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let muted = ink.color("fg.muted");
        let pressable = self.on_click.is_some() && self.children.is_empty();
        let has_control = !self.children.is_empty();
        let label = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(muted)
                    .child(SharedString::from(self.label.clone())),
            )
            .when_some(self.description, |el, text| {
                el.child(ink.type_role(div(), "copy-13").text_color(muted).child(SharedString::from(text)))
            });
        // `min-h-8 gap-3 rounded-button px-1 py-1 text-copy-14`
        let el = ink
            .type_role(self.base, "copy-14")
            .w_full()
            .min_h(px(32.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .px(px(4.))
            .py(px(4.))
            .rounded(px(ink.px("button.radius", 6.)))
            .when_some(self.dot.as_deref(), |el, hue| {
                el.child(div().flex_none().size(px(10.)).rounded_full().bg(ink.label_dot(hue)))
            })
            .when(self.dot.is_none(), |el| {
                el.when_some(self.icon.as_deref(), |el, icon| el.child(crate::icons::icon(icon, "", 18., muted)))
            })
            .child(label)
            .when_some(self.value, |el, value| {
                el.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(muted)
                        .child(SharedString::from(value)),
                )
            })
            .when(has_control, |el| {
                el.child(div().flex_none().flex().flex_row().items_center().children(self.children))
            })
            .when(self.disabled, |el| el.opacity(0.5).aria_disabled(true));
        let el = match self.on_click {
            Some(press) if pressable => {
                let lit = ink.color("bg.muted-on-layer");
                let el = el
                    .role(gpui::Role::Button)
                    .aria_label(self.label)
                    .child(crate::icons::icon("caret-right", "", crate::icons::size(Some("chrome")), muted));
                if self.disabled {
                    el
                } else {
                    el.reachable(ink.color("border.focus-ring"))
                        .cursor_pointer()
                        .hover_style(move |s| s.bg(lit))
                        .on_click(press)
                }
            }
            _ => el,
        };
        put_over(el, self.over)
    }
}
