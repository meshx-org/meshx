//! Where the page is (`components/breadcrumb.cc`).

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Window, div, prelude::*, px,
};
use tokens::Traits;

use super::{Over, put_over, takes_over_and_children};
use crate::yel::Ink;

/// Its crumbs apart by slashes, the last (the page) in semibold, the rest
/// muted.
#[derive(IntoElement)]
pub struct Breadcrumb {
    base: Stateful<Div>,
    traits: Traits,
    crumbs: Vec<SharedString>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Breadcrumb {
    pub fn new(base: Stateful<Div>, traits: Traits, crumbs: Vec<SharedString>) -> Self {
        Self { base, traits, crumbs, children: Vec::new(), over: None }
    }
}

takes_over_and_children!(Breadcrumb);

impl RenderOnce for Breadcrumb {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (muted, faint) = (ink.color("fg.muted"), ink.color("fg.faint"));
        let count = self.crumbs.len();
        let crumbs = self.crumbs.into_iter().enumerate().flat_map(move |(i, label)| {
            let last = i + 1 == count;
            let crumb = div()
                .when(last, |e| e.font_weight(FontWeight::SEMIBOLD))
                .when(!last, |e| e.text_color(muted))
                .child(label)
                .into_any_element();
            let slash = (!last).then(|| div().text_color(faint).child("/").into_any_element());
            std::iter::once(crumb).chain(slash)
        });
        let el = self.base.flex().flex_row().items_center().gap(px(6.)).text_size(px(15.)).children(crumbs);
        put_over(el.children(self.children), self.over)
    }
}
