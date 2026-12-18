//! Drawing only what's near the window (nsh's content culling, in gpui's
//! terms). A container's rows far from the window are drawn as empty boxes
//! the size they last were, so they aren't built, shaped or laid out. A row
//! is drawn again once it comes within a window's height of the window.
//!
//! - Only a container with at least [`FEWEST`] rows culls: the rows of a
//!   `for` loop, as its fragment is flattened into the container.
//! - Rows are known by node. A row never drawn is drawn if it's among the
//!   container's first [`FIRST`] new rows, or else stands in at the height its
//!   drawn siblings average.
//! - Where each row is comes from the frame before. A stand-in that lands
//!   near the window asks for another frame, which draws it.
//! - Nothing is culled while assistive technology is reading the window
//!   (it reads what's off screen too), nor in a drag's picture.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, Size, Window, div, point, prelude::*, px,
};

/// The fewest rows a container culls.
pub const FEWEST: usize = 8;

/// How many new rows a container draws before standing the rest in.
pub const FIRST: usize = 6;

/// A stand-in's height when no sibling has been drawn.
const GUESS: f32 = 120.;

/// Where a row was last frame, and whether it was drawn or stood in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    pub bounds: Bounds<Pixels>,
    pub drawn: bool,
}

/// Every row's place, by node: kept from frame to frame.
pub type Rows = Rc<RefCell<HashMap<u32, Row>>>;

/// What to do with one row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Plan {
    Draw,
    /// An empty box: as wide (at most the container) and tall as this.
    StandIn(Size<Pixels>),
}

/// The window, and as far again around it: what's drawn.
pub fn near(window: Size<Pixels>) -> Bounds<Pixels> {
    Bounds::new(point(-window.width, -window.height), Size::new(window.width * 3., window.height * 3.))
}

/// What to do with each of a container's rows (`ids`), from where they were.
pub fn plan(ids: &[u32], rows: &HashMap<u32, Row>, near: Bounds<Pixels>) -> Vec<Plan> {
    if ids.len() < FEWEST {
        return vec![Plan::Draw; ids.len()];
    }
    let drawn: Vec<f32> = ids
        .iter()
        .filter_map(|id| rows.get(id).filter(|row| row.drawn).map(|row| f32::from(row.bounds.size.height)))
        .collect();
    let guess = if drawn.is_empty() { GUESS } else { drawn.iter().sum::<f32>() / drawn.len() as f32 };
    let mut new = 0;
    ids.iter()
        .map(|id| match rows.get(id) {
            Some(row) if row.bounds.intersects(&near) => Plan::Draw,
            Some(row) => Plan::StandIn(row.bounds.size),
            None if new < FIRST => {
                new += 1;
                Plan::Draw
            }
            None => Plan::StandIn(Size::new(px(0.), px(guess))),
        })
        .collect()
}

/// A stand-in for a row: nothing to see, the row's size.
pub fn stand_in(size: Size<Pixels>) -> AnyElement {
    let el = div().flex_none().max_w_full().h(size.height);
    let el = if size.width > px(0.) { el.w(size.width) } else { el };
    el.into_any_element()
}

/// A row, drawn or stood in, noting where it lands. It adds no box of its
/// own: its layout is the row's.
pub struct Placed {
    id: u32,
    drawn: bool,
    row: AnyElement,
    rows: Rows,
    near: Bounds<Pixels>,
}

impl Placed {
    pub fn new(id: u32, drawn: bool, row: AnyElement, rows: Rows, near: Bounds<Pixels>) -> Self {
        Self { id, drawn, row, rows, near }
    }
}

impl IntoElement for Placed {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Placed {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.row.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.rows.borrow_mut().insert(self.id, Row { bounds, drawn: self.drawn });
        if !self.drawn && bounds.intersects(&self.near) {
            window.request_animation_frame();
        }
        self.row.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.row.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: f32, h: f32, drawn: bool) -> Row {
        Row { bounds: Bounds::new(point(px(0.), px(y)), Size::new(px(300.), px(h))), drawn }
    }

    #[test]
    fn a_short_container_draws_every_row() {
        let ids: Vec<u32> = (1..FEWEST as u32).collect();
        let near = near(Size::new(px(800.), px(600.)));
        assert!(plan(&ids, &HashMap::new(), near).iter().all(|p| *p == Plan::Draw));
    }

    #[test]
    fn new_rows_draw_the_first_few_and_guess_the_rest() {
        let ids: Vec<u32> = (1..=20).collect();
        let plans = plan(&ids, &HashMap::new(), near(Size::new(px(800.), px(600.))));
        assert!(plans[..FIRST].iter().all(|p| *p == Plan::Draw));
        assert!(plans[FIRST..].iter().all(|p| *p == Plan::StandIn(Size::new(px(0.), px(GUESS)))));
    }

    #[test]
    fn rows_far_from_the_window_stand_in_at_their_size() {
        let ids: Vec<u32> = (1..=10).collect();
        // 500 tall each, from the top: the window is 600 tall, so rows
        // reaching 1200 down are near (it, and a window's height around it).
        let rows: HashMap<u32, Row> = ids.iter().map(|&id| (id, at((id - 1) as f32 * 500., 500., true))).collect();
        let plans = plan(&ids, &rows, near(Size::new(px(800.), px(600.))));
        assert_eq!(plans[..3], [Plan::Draw; 3]);
        assert!(plans[3..].iter().all(|p| *p == Plan::StandIn(Size::new(px(300.), px(500.)))));
    }

    #[test]
    fn a_new_row_among_drawn_ones_guesses_their_average() {
        let ids: Vec<u32> = (1..=10).collect();
        let mut rows: HashMap<u32, Row> = HashMap::new();
        rows.insert(1, at(-5000., 100., true));
        rows.insert(2, at(-4900., 300., true));
        // Eight new rows: six drawn, then two at the average of 100 and 300.
        let plans = plan(&ids, &rows, near(Size::new(px(800.), px(600.))));
        assert_eq!(plans[0], Plan::StandIn(Size::new(px(300.), px(100.))));
        assert_eq!(plans[2..2 + FIRST], [Plan::Draw; FIRST]);
        assert_eq!(plans[9], Plan::StandIn(Size::new(px(0.), px(200.))));
    }
}
