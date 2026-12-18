//! A choice of one, each option a card (`components/radio_group.cc`).

use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Window, div, prelude::*, px,
};
use tokens::Traits;

use super::{Over, put_over, takes_over_and_children};
use crate::a11y::Reachable;
use crate::yel::Ink;

/// One of a RadioGroup's options.
pub struct Radio {
    pub value: SharedString,
    pub label: SharedString,
    pub description: Option<SharedString>,
}

/// Its options down a column, the chosen one's edge and dot in the accent.
/// A press does `on_change` with the option's value.
#[derive(IntoElement)]
pub struct RadioGroup {
    base: Stateful<Div>,
    traits: Traits,
    /// Tells its options' ids from another group's.
    key: usize,
    options: Vec<Radio>,
    selected: SharedString,
    on_change: Option<Rc<dyn Fn(&str, &mut App)>>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl RadioGroup {
    pub fn new(
        base: Stateful<Div>,
        traits: Traits,
        key: usize,
        options: Vec<Radio>,
        selected: impl Into<SharedString>,
    ) -> Self {
        Self {
            base,
            traits,
            key,
            options,
            selected: selected.into(),
            on_change: None,
            children: Vec::new(),
            over: None,
        }
    }

    pub fn on_change(mut self, on_change: impl Fn(&str, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(on_change));
        self
    }
}

takes_over_and_children!(RadioGroup);

impl RenderOnce for RadioGroup {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (accent, input, edge, muted) = (
            ink.color("color.accent"),
            ink.color("border.input"),
            ink.color("border.default"),
            ink.color("fg.muted"),
        );
        let ring = ink.color("border.focus-ring");
        let (key, selected, on_change) = (self.key, self.selected, self.on_change);
        let options = self.options.into_iter().enumerate().map(|(i, option)| {
            let on = option.value == selected;
            let value = option.value;
            let on_change = on_change.clone();
            div()
                .id(("yel-radio", key << 8 | i))
                .role(gpui::Role::RadioButton)
                .reachable(ring)
                .aria_label(option.label.clone())
                .aria_toggled(if on { gpui::Toggled::True } else { gpui::Toggled::False })
                .flex()
                .flex_row()
                .gap(px(10.))
                .p(px(12.))
                .rounded(px(10.))
                .border_1()
                .border_color(if on { accent } else { edge })
                .cursor_pointer()
                .child(
                    div()
                        .mt(px(2.))
                        .size(px(16.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(input)
                        .when(on, |e| e.border(px(5.)).border_color(accent)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(option.label))
                        .when_some(option.description, |e, d| {
                            e.child(div().text_size(px(12.)).text_color(muted).child(d))
                        }),
                )
                .on_click(move |_, _, cx| {
                    if let Some(on_change) = on_change.as_ref() {
                        on_change(&value, cx);
                    }
                })
        });
        put_over(self.base.flex().flex_col().gap(px(8.)).children(options).children(self.children), self.over)
    }
}
