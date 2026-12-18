//! Labelled values (`components/description_list.cc`).

use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    Window, div, prelude::*, px, relative,
};
use tokens::Traits;

use super::{Over, StatusBadge, put_over, takes_over};
use crate::yel::Ink;

/// One label and its value: the value as it reads, in a monospace face
/// (`mono`), as a status (`status`, the value its text), or a link (`to`).
#[derive(Default)]
pub struct Description {
    pub label: SharedString,
    pub value: SharedString,
    pub status: Option<SharedString>,
    pub to: Option<SharedString>,
    pub mono: bool,
}

/// Its descriptions, each label over its value, as many to a row as fit
/// (`columns`, no narrower than reads well); or each label at the side
/// (`side`), every label as wide as the widest. A link's press does
/// `on_navigate` with its `to`.
#[derive(IntoElement)]
pub struct DescriptionList {
    base: Stateful<Div>,
    traits: Traits,
    items: Vec<Description>,
    side: bool,
    columns: usize,
    on_navigate: Option<Rc<dyn Fn(&str, &mut App)>>,
    over: Option<Over>,
}

impl DescriptionList {
    pub fn new(base: Stateful<Div>, traits: Traits, items: Vec<Description>) -> Self {
        Self { base, traits, items, side: false, columns: 2, on_navigate: None, over: None }
    }

    pub fn side(mut self, side: bool) -> Self {
        self.side = side;
        self
    }

    /// How many to a row, 1 to 4.
    pub fn columns(mut self, columns: usize) -> Self {
        self.columns = columns.clamp(1, 4);
        self
    }

    pub fn on_navigate(mut self, on_navigate: impl Fn(&str, &mut App) + 'static) -> Self {
        self.on_navigate = Some(Rc::new(on_navigate));
        self
    }
}

takes_over!(DescriptionList);

impl RenderOnce for DescriptionList {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (muted, fg, link) = (ink.color("fg.muted"), ink.color("fg.default"), ink.color("fg.link"));
        let (side, columns, traits) = (self.side, self.columns, self.traits);
        let labels: Vec<SharedString> = self.items.iter().map(|d| d.label.clone()).collect();
        let label = |text: &SharedString| div().text_color(muted).child(text.clone());
        let pairs: Vec<AnyElement> = self
            .items
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                let value: AnyElement = match item.status {
                    Some(status) => StatusBadge::new(div().id(("dl-status", i)), traits, status, "sm", item.value)
                        .into_any_element(),
                    None => {
                        let to = item.to.filter(|t| !t.is_empty());
                        div()
                            .id(("dl-value", i))
                            .min_w_0()
                            .flex_shrink(1.)
                            .text_color(if to.is_none() { fg } else { link })
                            .when(item.mono, |v| v.font_family(crate::yel::MONO))
                            .when(item.mono || to.is_some(), |v| v.whitespace_nowrap().overflow_hidden().text_ellipsis())
                            .when_some(to, |v, to| {
                                let on_navigate = self.on_navigate.clone();
                                v.role(gpui::Role::Link).cursor_pointer().on_click(move |_, _, cx| {
                                    if let Some(on_navigate) = &on_navigate {
                                        on_navigate(&to, cx);
                                    }
                                })
                            })
                            .child(item.value)
                            .into_any_element()
                    }
                };
                if side {
                    // Every label as wide as the widest: each has the others
                    // under it, of no height.
                    let others = labels.iter().enumerate().filter(|&(j, _)| j != i).map(|(_, other)| {
                        label(other).h(px(0.)).overflow_hidden().opacity(0.).whitespace_nowrap()
                    });
                    div()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .gap(px(24.))
                        .child(div().flex_none().flex().flex_col().child(label(&labels[i]).whitespace_nowrap()).children(others))
                        .child(value)
                        .into_any_element()
                } else {
                    div()
                        .min_w(px(200.))
                        .w(relative(1. / columns as f32))
                        .flex_grow(0.)
                        .flex_shrink(1.)
                        .when(columns > 1, |d| d.mr(px(-16.)).pr(px(24.)))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(label(&labels[i]))
                        .child(value)
                        .into_any_element()
                }
            })
            .collect();
        let el = self
            .base
            .min_w_0()
            .text_size(px(14.))
            .line_height(relative(1.375))
            .flex()
            .when(side, |d| d.flex_col().gap(px(12.)))
            .when(!side, |d| d.flex_row().flex_wrap().gap(px(16.)))
            .children(pairs);
        put_over(el, self.over)
    }
}
