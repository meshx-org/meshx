//! A labelled field (`components/form_field.cc`).

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use tokens::Traits;

use crate::yel::Ink;

/// Its `label` (` *` after it when `required`), its children (the
/// control), then its `description` small and muted.
#[derive(IntoElement)]
pub struct FormField {
    base: Stateful<Div>,
    traits: Traits,
    label: SharedString,
    required: bool,
    description: Option<SharedString>,
    children: Vec<AnyElement>,
}

impl FormField {
    pub fn new(base: Stateful<Div>, traits: Traits, label: impl Into<SharedString>) -> Self {
        Self { base, traits, label: label.into(), required: false, description: None, children: Vec::new() }
    }

    pub fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    pub fn description(mut self, description: Option<impl Into<SharedString>>) -> Self {
        self.description = description.map(Into::into);
        self
    }
}

impl gpui::ParentElement for FormField {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for FormField {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let muted = Ink(&self.traits).color("fg.muted");
        let label = if self.required { format!("{} *", self.label) } else { self.label.to_string() };
        self.base
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_size(px(14.)).font_weight(gpui::FontWeight::MEDIUM).child(SharedString::from(label)))
            .children(self.children)
            .when_some(self.description, |e, d| e.child(div().text_size(px(12.)).text_color(muted).child(d)))
    }
}
