//! Nothing to show yet (`components/empty_state.cc`).

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Window, div, prelude::*, px,
};
use tokens::Traits;

use super::{Over, put_over, takes_over_and_children};
use crate::yel::Ink;

/// An icon, a title, a description, and an action button; small, medium or
/// large; framed when `border`.
#[derive(IntoElement)]
pub struct EmptyState {
    base: Stateful<Div>,
    traits: Traits,
    size: SharedString,
    icon: Option<SharedString>,
    title: SharedString,
    description: Option<SharedString>,
    action: Option<(SharedString, Option<SharedString>)>,
    on_action: Option<Box<dyn Fn(&mut App)>>,
    border: bool,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl EmptyState {
    pub fn new(base: Stateful<Div>, traits: Traits, title: impl Into<SharedString>) -> Self {
        Self {
            base,
            traits,
            size: "medium".into(),
            icon: None,
            title: title.into(),
            description: None,
            action: None,
            on_action: None,
            border: false,
            children: Vec::new(),
            over: None,
        }
    }

    pub fn size(mut self, size: impl Into<SharedString>) -> Self {
        self.size = size.into();
        self
    }

    pub fn icon(mut self, icon: Option<impl Into<SharedString>>) -> Self {
        self.icon = icon.map(Into::into);
        self
    }

    pub fn description(mut self, description: Option<impl Into<SharedString>>) -> Self {
        self.description = description.map(Into::into);
        self
    }

    /// An action button: its `label` and `icon`, doing `on_action`.
    pub fn action(
        mut self,
        label: Option<impl Into<SharedString>>,
        icon: Option<impl Into<SharedString>>,
        on_action: Option<impl Fn(&mut App) + 'static>,
    ) -> Self {
        self.action = label.map(|label| (label.into(), icon.map(Into::into)));
        self.on_action = on_action.map(|f| Box::new(f) as Box<dyn Fn(&mut App)>);
        self
    }

    pub fn border(mut self, border: bool) -> Self {
        self.border = border;
        self
    }
}

takes_over_and_children!(EmptyState);

impl RenderOnce for EmptyState {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (glyph, heading) = match self.size.as_ref() {
            "small" => (24., "heading-16"),
            "large" => (40., "heading-24"),
            _ => (32., "heading-20"),
        };
        let muted = ink.color("fg.muted");
        let copy = div()
            .flex()
            .flex_col()
            .items_center()
            .max_w(px(448.))
            .gap(px(4.))
            .child(
                ink.type_role(div().id("title"), heading)
                    .text_color(ink.color("fg.default"))
                    .child(self.title),
            )
            .when_some(self.description, |copy, description| {
                copy.child(ink.type_role(div().id("description"), "copy-14").text_color(muted).child(description))
            });
        let on_action = self.on_action;
        let action = self.action.map(|(label, icon)| {
            let color = ink.color("fg.button-blue");
            let button = div()
                .id("action")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .h(px(ink.px("button.height-md", 32.)))
                .px(px(10.))
                .rounded(px(ink.px("button.radius-md", 6.)))
                .bg(ink.tint("button.blue-face"))
                .border_1()
                .border_color(ink.tint("button.filled-edge"))
                .text_color(color)
                .text_size(px(ink.px("button.size-md", 14.)))
                .font_weight(FontWeight(ink.number("button.weight", 500.)))
                .cursor_pointer()
                .when_some(icon, |b, icon| b.child(crate::icons::icon(&icon, "", 16., color)))
                .child(label);
            match on_action {
                Some(on_action) => button.on_click(move |_, _, cx| on_action(cx)),
                None => button,
            }
        });
        let border = ink.color("border.default");
        let el = self
            .base
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .text_center()
            .gap(px(16.))
            .p(px(32.))
            .when(self.border, |e| e.rounded(px(10.)).border_1().border_color(border))
            .when_some(self.icon, |e, icon| e.child(crate::icons::icon(&icon, "", glyph, muted)))
            .child(copy)
            .when_some(action, |e, action| e.child(div().mt(px(4.)).child(action)))
            .children(self.children);
        put_over(el, self.over)
    }
}
