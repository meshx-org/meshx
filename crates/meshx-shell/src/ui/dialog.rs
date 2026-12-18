//! What opens over the page: a dialog (`components/dialog.cc`,
//! `titled_dialog.cc`) and a sheet.

use std::rc::Rc;

use gpui::{
    AnyElement, App, IntoElement, ParentElement as _, RenderOnce, SharedString, Window, div,
    prelude::*, px, relative,
};
use tokens::Traits;

use crate::a11y::Reachable;
use crate::yel::{Ink, faded};

/// A raised dialog's shadow (`RaisedShadow`): its ring, its halo and its
/// drop, the first on top.
pub(crate) fn raised(traits: &Traits) -> Vec<gpui::BoxShadow> {
    let ink = Ink(traits);
    let ring = |width: &str, color: &str| gpui::BoxShadow {
        color: ink.tint(color).into(),
        offset: gpui::point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(ink.px(width, 0.)),
        inset: false,
    };
    // gpui draws the last on top.
    let mut shadows = ink.shadows("dialog.drop");
    shadows.push(ring("dialog.halo-width", "dialog.halo"));
    shadows.push(ring("dialog.ring-width", "dialog.ring"));
    shadows
}

/// The line inside a dialog's edge, over what's in it, as AppKit's window
/// frame is (`dialog-edge`): `dialog.edge-width` of `dialog.edge`, round as
/// the panel. Nothing where the look has none.
pub(crate) fn edge(traits: &Traits, radius: f32) -> impl IntoElement {
    let ink = Ink(traits);
    let width = ink.px("dialog.edge-width", 0.);
    div()
        .absolute()
        .inset_0()
        .rounded(px(radius))
        .when(width > 0., |e| e.border(px(width)).border_color(ink.tint("dialog.edge")))
}

/// A modal over the whole window on its scrim: a panel up to 512px wide
/// (16px from the edges), its `title` centred in a 48px header over a
/// rule, the `description` and its children in its padded body; the close
/// button at its top end. Closing it (that button, the scrim) does
/// `on_close`; its owner decides whether it stays.
#[derive(IntoElement)]
pub struct Dialog {
    id: usize,
    traits: Traits,
    title: SharedString,
    description: Option<SharedString>,
    on_close: Option<Rc<dyn Fn(&mut App)>>,
    children: Vec<AnyElement>,
}

impl Dialog {
    /// `id` tells it from other dialogs.
    pub fn new(id: usize, traits: Traits, title: impl Into<SharedString>) -> Self {
        Self { id, traits, title: title.into(), description: None, on_close: None, children: Vec::new() }
    }

    pub fn description(mut self, description: Option<impl Into<SharedString>>) -> Self {
        self.description = description.map(Into::into).filter(|d: &SharedString| !d.is_empty());
        self
    }

    pub fn on_close(mut self, on_close: impl Fn(&mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(on_close));
        self
    }
}

impl gpui::ParentElement for Dialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Dialog {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        use tokens::adaptive::{self, dialog};
        let t = &self.traits;
        let ink = Ink(t);
        let close = |on_close: Option<Rc<dyn Fn(&mut App)>>| {
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(on_close) = &on_close {
                    on_close(cx);
                }
            }
        };
        let hairline = faded(ink.color("fg.default"), 0.16);
        let radius = dialog::RADIUS.items(t).first().and_then(|v| v.px(t)).unwrap_or(16.);
        // Dialog.Header (`AddDialogHeader`): the title alone, centred clear
        // of the close button, the hairline under it; AppKit's alert's
        // title, leading and bold, over the body (`BarOver`).
        let over = adaptive::toolbar::OVER.get(t) == Some(adaptive::PositionType::Absolute);
        let [ht, hr, hb, hl] = ink.sides("dialog.header-padding");
        let rule = ink.px("dialog.header-rule-width", 1.);
        let title_size = ink.px("dialog.title-size", 16.);
        let start = dialog::TITLE_PLACE.get(t) == Some(adaptive::Justify::FlexStart);
        let left = dialog::TITLE_ALIGN.get(t) == Some(adaptive::TextAlign::Left);
        let nowrap = dialog::TITLE_WRAP.get(t) == Some(adaptive::WhiteSpace::Nowrap);
        let header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .when(start, |h| h.justify_start())
            .when(!start, |h| h.justify_center())
            .min_h(px(ink.px("dialog.header-height", 48.)))
            .pt(px(ht))
            .pr(px(hr))
            .pb(px(hb))
            .pl(px(hl))
            .when(rule > 0., |h| h.border_b(px(rule)).border_color(hairline))
            .when(over, |h| h.absolute().top_0().left_0().right_0())
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .text_size(px(title_size))
                    .font_weight(gpui::FontWeight(ink.number("dialog.title-weight", 500.)))
                    .line_height(px(title_size * ink.number("dialog.title-leading", 1.)))
                    .when(left, |e| e.text_left())
                    .when(!left, |e| e.text_center())
                    .when(nowrap, |e| e.whitespace_nowrap().overflow_hidden().text_ellipsis())
                    .child(self.title.clone()),
            );
        let muted = ink.color("fg.muted");
        let [bt, br, bb, bl] = ink.sides("dialog.body-padding");
        let body = div()
            .id("dialog-body")
            .flex()
            .flex_col()
            .flex_shrink(1.)
            .min_h_0()
            .overflow_y_scroll()
            .pt(px(bt))
            .pr(px(br))
            .pb(px(bb))
            .pl(px(bl))
            .gap(px(12.))
            .text_size(px(ink.px("type.copy-14", 14.)))
            .line_height(relative(1.42857))
            .when_some(self.description, |e, d| e.child(div().flex_none().text_color(muted).child(d)))
            .child(div().flex().flex_col().flex_none().gap(px(12.)).children(self.children));
        // CloseButton (`AddDialogClose`): secondary, a capsule; the filled
        // x-circle muted until hovered; UIKit's a plain x on its glass, at
        // its bar's start.
        let (x_ink, hover_ink) = (ink.tint("dialog.close-ink"), ink.tint("dialog.close-hover-ink"));
        let size = ink.px("dialog.close-size", 28.);
        let inset = ink.px("dialog.inset", 10.);
        let disc = dialog::CLOSE_DISC.get(t) != Some(adaptive::Display::None);
        let close_left = dialog::CLOSE_LEFT.px(t);
        let close_glass = crate::look::glass(t, 0., &dialog::CLOSE_GLASS);
        let close_button = div()
            .id("dialog-close")
            .role(gpui::Role::Button)
            .reachable(ink.color("border.focus-ring"))
            .aria_label("Close")
            .absolute()
            .top(px(inset))
            .map(|b| match close_left {
                Some(left) => b.left(px(left)),
                None => b.right(px(ink.px("dialog.close-right", inset))),
            })
            .size(px(size))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(ink.tint("dialog.close-fill"))
            .when_some(close_glass, |b, glass| b.glass(glass).shadow(ink.shadows("dialog.close-drop")))
            .cursor_pointer()
            .group("dialog-close")
            .when(disc, |b| {
                b.child(
                    crate::icons::icon("x-circle", "fill", 18., x_ink)
                        .group_hover_style("dialog-close", move |s| s.text_color(hover_ink)),
                )
            })
            .when(!disc, |b| {
                let glyph = ink.px("stack-bar.icon-size", 17.);
                b.child(
                    crate::icons::icon("x", "", glyph, x_ink)
                        .group_hover_style("dialog-close", move |s| s.text_color(hover_ink)),
                )
            })
            .active_style(|s| s.opacity(0.5))
            .on_click(close(self.on_close.clone()));
        let (above, header) = if over { (None, Some(header)) } else { (Some(header), None) };
        let panel = div()
            .id("dialog")
            .role(gpui::Role::Dialog)
            .aria_modal(true)
            .aria_label(self.title)
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(ink.px("dialog.width", 512.)))
            .flex_shrink(1.)
            .min_h_0()
            .rounded(px(radius))
            .bg(ink.tint("dialog.fill"))
            .text_color(ink.color("fg.default"))
            .shadow(raised(t))
            .overflow_hidden()
            .occlude()
            // Over its body, the title goes after it.
            .children(above)
            .child(body)
            .children(header)
            .child(close_button)
            .child(edge(t, radius));
        let [mt, mr, mb, ml] = ink.sides("dialog.margin");
        div()
            .id(("yel-dialog", self.id))
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .map(|layer| match dialog::PLACE.get(t) {
                Some(adaptive::Justify::FlexEnd) => layer.justify_end(),
                _ => layer.justify_center(),
            })
            .pt(px(mt))
            .pr(px(mr))
            .pb(px(mb))
            .pl(px(ml))
            .occlude()
            .child(
                div()
                    .id("dialog-scrim")
                    .absolute()
                    .inset_0()
                    .bg(ink.tint("dialog.dim"))
                    .on_click(close(self.on_close)),
            )
            .child(panel)
    }
}

/// A panel of glass at the window's end, `top` down (under the toolbar),
/// over a backdrop: its `title` and a close button, then its children,
/// scrolling. The button does `on_close`.
#[derive(IntoElement)]
pub struct Sheet {
    id: usize,
    traits: Traits,
    title: SharedString,
    top: f32,
    on_close: Option<Box<dyn Fn(&mut App)>>,
    children: Vec<AnyElement>,
}

impl Sheet {
    /// `id` tells it from other sheets.
    pub fn new(id: usize, traits: Traits, title: impl Into<SharedString>, top: f32) -> Self {
        Self { id, traits, title: title.into(), top, on_close: None, children: Vec::new() }
    }

    pub fn on_close(mut self, on_close: impl Fn(&mut App) + 'static) -> Self {
        self.on_close = Some(Box::new(on_close));
        self
    }
}

impl gpui::ParentElement for Sheet {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Sheet {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let hover = ink.color("bg.muted");
        let on_close = self.on_close;
        div()
            .id(("yel-sheet", self.id))
            .absolute()
            .inset_0()
            .bg(ink.color("bg.overlay-backdrop"))
            .occlude()
            .child(
                div()
                    .id(("yel", self.id))
                    .role(gpui::Role::Dialog)
                    .aria_modal(true)
                    .aria_label(self.title.clone())
                    .absolute()
                    .top(px(self.top))
                    .bottom(px(12.))
                    .right(px(12.))
                    .w(px(440.))
                    .rounded(px(20.))
                    .glass(gpui::GlassFilter::regular(self.traits.is_dark()))
                    .bg(ink.color("bg.sheet"))
                    .border_1()
                    .border_color(ink.color("border.default"))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(24.))
                            .pt(px(24.))
                            .pb(px(12.))
                            .child(div().text_size(px(18.)).font_weight(gpui::FontWeight::SEMIBOLD).child(self.title))
                            .child(
                                div()
                                    .id("close")
                                    .role(gpui::Role::Button)
                                    .reachable(ink.color("border.focus-ring"))
                                    .aria_label("Close")
                                    .size(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .hover_style(move |s| s.bg(hover))
                                    .child("✕")
                                    .on_click(move |_, _, cx| {
                                        if let Some(on_close) = &on_close {
                                            on_close(cx);
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("sheet-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(px(24.))
                            .pb(px(24.))
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .text_size(px(14.))
                            .children(self.children),
                    ),
            )
    }
}
