//! A lane that scrolls along one axis (`components/scroll_lane.cc`).

use std::rc::Rc;

use gpui::{
    AlignSelf, AnyElement, App, Div, EdgeFilter, EdgeKind, Hsla, IntoElement, ParentElement as _, RenderOnce,
    Stateful, Window, div, prelude::*, px, transparent_black,
};

use super::{Over, put_over, takes_over_and_children};
use crate::scrollbar::Scroll;

/// It fills its parent, its content a row (or a column, `reversed` or not)
/// as long as what's in it. Across, the content is as tall as the lane
/// (the web's `h-full w-max min-w-full`): a board's columns are. Its
/// viewport scrolls over all of it, its `scroll` kept for its `bars`, and
/// where its content runs past an end, that end fades or blurs (`edge`).
#[derive(IntoElement)]
pub struct ScrollLane {
    base: Stateful<Div>,
    horizontal: bool,
    reversed: bool,
    edge: EdgeKind,
    reach: f32,
    tint: Hsla,
    scroll: Option<Rc<Scroll>>,
    bars: Vec<AnyElement>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl ScrollLane {
    pub fn new(base: Stateful<Div>, horizontal: bool) -> Self {
        Self {
            base,
            horizontal,
            reversed: false,
            edge: EdgeKind::Fade,
            reach: REACH,
            tint: transparent_black(),
            scroll: None,
            bars: Vec::new(),
            children: Vec::new(),
            over: None,
        }
    }

    /// Down, from the end up (a chat's lane).
    pub fn reversed(mut self, reversed: bool) -> Self {
        self.reversed = reversed;
        self
    }

    /// Its ends faded, or blurred and washed with `tint` (the page's
    /// colour), or AppKit's soft edge, over `reach` (48 if 0).
    pub fn edge(mut self, edge: EdgeKind, reach: f32, tint: impl Into<Hsla>) -> Self {
        self.edge = edge;
        self.reach = if reach > 0. { reach } else { REACH };
        self.tint = tint.into();
        self
    }

    /// Its scroll and the bars that read it.
    pub fn scroll(mut self, scroll: Rc<Scroll>, bars: Vec<AnyElement>) -> Self {
        self.scroll = Some(scroll);
        self.bars = bars;
        self
    }
}

/// How far in its ends reach unless told (`ScrollLaneProps::fade`).
const REACH: f32 = 48.;

takes_over_and_children!(ScrollLane);

impl RenderOnce for ScrollLane {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let content = div().flex().flex_none().children(self.children);
        let content = if self.horizontal {
            content.flex_row().min_w_full().h_full()
        } else if self.reversed {
            content.flex_col_reverse().min_h_full()
        } else {
            content.flex_col().min_h_full()
        };
        // The viewport scrolls; its ends are the painter's (`-mx-edge`),
        // cut where the content runs past them.
        let edge = match self.edge {
            EdgeKind::Fade => EdgeFilter::fade(self.horizontal, px(self.reach)),
            EdgeKind::Blur => EdgeFilter::blur(self.horizontal, px(self.reach), self.tint),
            EdgeKind::Soft => EdgeFilter::soft(self.horizontal, px(self.reach), self.tint),
        };
        let mut viewport = div().id("viewport").flex().min_w_0().min_h_0().edge(edge).child(content);
        viewport.style().flex_grow = Some(1.);
        viewport.style().flex_shrink = Some(1.);
        viewport.style().align_self = Some(AlignSelf::Stretch);
        let viewport = if self.horizontal { viewport.overflow_x_scroll() } else { viewport.overflow_y_scroll() };
        let viewport = match &self.scroll {
            Some(scroll) => viewport.track_scroll(&scroll.handle),
            None => viewport,
        };
        // As tall as its content where nothing above gives it a height.
        let mut el = self.base.relative().flex().min_w_0().child(viewport);
        el.style().flex_grow = Some(1.);
        el.style().flex_shrink = Some(1.);
        put_over(el, self.over).children(self.bars)
    }
}
