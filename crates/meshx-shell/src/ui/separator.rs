//! A 1px rule (`components/separator.cc`).

use gpui::{App, Div, IntoElement, RenderOnce, Stateful, Window, prelude::*, px};
use tokens::Traits;

use super::{Over, put_over, takes_over};
use crate::yel::Ink;

/// Across, the width; upright, the 20px divider between a toolbar's
/// groups, 4px clear each side.
#[derive(IntoElement)]
pub struct Separator {
    base: Stateful<Div>,
    traits: Traits,
    vertical: bool,
    over: Option<Over>,
}

impl Separator {
    pub fn new(base: Stateful<Div>, traits: Traits, vertical: bool) -> Self {
        Self { base, traits, vertical, over: None }
    }
}

takes_over!(Separator);

impl RenderOnce for Separator {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let el = self
            .base
            .role(gpui::Role::Splitter)
            .flex_none()
            .bg(Ink(&self.traits).color("border.default"));
        let el = if self.vertical {
            el.w(px(1.)).h(px(20.)).mx(px(4.))
        } else {
            el.h(px(1.)).w_full()
        };
        put_over(el, self.over)
    }
}

/// A label's hue as a 10px dot (`components/swatch.cc`), gray where it
/// isn't one.
#[derive(IntoElement)]
pub struct Swatch {
    base: Stateful<Div>,
    traits: Traits,
    hue: gpui::SharedString,
    over: Option<Over>,
}

impl Swatch {
    pub fn new(base: Stateful<Div>, traits: Traits, hue: impl Into<gpui::SharedString>) -> Self {
        Self { base, traits, hue: hue.into(), over: None }
    }
}

takes_over!(Swatch);

impl RenderOnce for Swatch {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let dot = tokens::find_color(&format!("label.{}.dot", self.hue))
            .or_else(|| tokens::find_color("label.gray.dot"))
            .map(|t| crate::yel::paint(t.resolve(&self.traits)));
        put_over(self.base.size(px(10.)).flex_none().rounded_full(), self.over)
            .when_some(dot, |e, dot| e.bg(dot))
    }
}
