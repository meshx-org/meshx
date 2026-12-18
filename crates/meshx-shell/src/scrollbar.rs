//! Scrollbars over the shell's scroll panes, in the manner of Zed's: no
//! track, a thin rounded thumb that shows while the pane scrolls or the
//! pointer is on it, and fades a moment after. The thumb drags, and a press
//! beside it brings it there.
//!
//! gpui draws no scrollbar. A pane tracks its scroll with a [`ScrollHandle`]
//! kept from frame to frame ([`Scroll`]), and [`Scrollbar`] is its last child:
//! absolute and of no size, so its layout doesn't move anything, it draws over
//! the pane's content where the pane is, whatever the content's scroll.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, Axis, Bounds, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Position, Rgba, ScrollHandle, Size, Style, Window, PaintQuad, point, px,
};

/// How long the thumb stays after the pane last scrolled.
const SHOWN: Duration = Duration::from_millis(1000);
/// How long it takes to fade out after that.
const FADE: Duration = Duration::from_millis(300);
/// The strip along the edge where the pointer finds the bar.
const STRIP: f32 = 10.;
/// The thumb's thickness, at rest and under the pointer (or dragged).
const THIN: f32 = 6.;
const THICK: f32 = 8.;
/// Clear of the pane's edge and of its ends.
const INSET: f32 = 2.;
/// The shortest a thumb gets, however long the content.
const SHORTEST: f32 = 20.;
/// The thumb's ink, as a share of the text's.
const AT_REST: f32 = 0.28;
const UNDER_POINTER: f32 = 0.42;
const DRAGGED: f32 = 0.55;

/// A pane's scroll and its bar's state, kept from frame to frame.
#[derive(Default)]
pub struct Scroll {
    pub handle: ScrollHandle,
    bar: RefCell<Bar>,
}

#[derive(Default)]
struct Bar {
    /// The offset at the last paint: a change is the pane scrolling.
    seen: Point<Pixels>,
    /// When it last scrolled (or was let go).
    active_at: Option<Instant>,
    hovered: bool,
    /// While dragged: where along the thumb it was taken.
    grab: Option<Pixels>,
    /// A redraw asked for at this time, so one is asked for once.
    wake_at: Option<Instant>,
}

/// The bar of one axis of a pane.
pub struct Scrollbar {
    scroll: Rc<Scroll>,
    axis: Axis,
    ink: Rgba,
    /// How far in from the pane's start the bar starts: past a bar over it.
    start: f32,
}

impl Scrollbar {
    /// `ink` is the text's colour: the thumb is a share of it.
    pub fn new(scroll: Rc<Scroll>, axis: Axis, ink: Rgba) -> Self {
        Self {
            scroll,
            axis,
            ink,
            start: 0.,
        }
    }

    /// Starts the bar `start` in from the pane's start: past a toolbar the
    /// pane scrolls under, as AppKit's content insets do.
    pub fn start_at(mut self, start: f32) -> Self {
        self.start = start.max(0.);
        self
    }
}

impl IntoElement for Scrollbar {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

/// Where a bar is this frame, along its axis.
#[derive(Clone, Copy)]
pub struct Geometry {
    /// The strip the pointer finds it in.
    strip: Bounds<Pixels>,
    /// Where the thumb runs: its start and length along the axis.
    track_start: Pixels,
    track_length: Pixels,
    thumb_start: Pixels,
    thumb_length: Pixels,
    /// How far the content scrolls along the axis.
    max: Pixels,
}

impl Geometry {
    /// The bar of `axis` for a pane at `pane` that scrolls `max` (gpui's
    /// positive maximum) and is at `offset` (gpui's, negative): none where
    /// the content fits.
    fn of(axis: Axis, pane: Bounds<Pixels>, max: Point<Pixels>, offset: Point<Pixels>) -> Option<Self> {
        let (max, offset, length) = match axis {
            Axis::Vertical => (max.y, offset.y, pane.size.height),
            Axis::Horizontal => (max.x, offset.x, pane.size.width),
        };
        if max <= px(0.5) || length <= px(INSET * 2. + SHORTEST) {
            return None;
        }
        let track_length = length - px(INSET * 2.);
        let thumb_length = (track_length * (length / (length + max))).max(px(SHORTEST)).min(track_length);
        let along = (-offset / max).clamp(0., 1.);
        let strip = match axis {
            Axis::Vertical => Bounds::new(
                point(pane.right() - px(STRIP), pane.top()),
                Size::new(px(STRIP), pane.size.height),
            ),
            Axis::Horizontal => Bounds::new(
                point(pane.left(), pane.bottom() - px(STRIP)),
                Size::new(pane.size.width, px(STRIP)),
            ),
        };
        let track_start = match axis {
            Axis::Vertical => pane.top(),
            Axis::Horizontal => pane.left(),
        } + px(INSET);
        Some(Self {
            strip,
            track_start,
            track_length,
            thumb_start: track_start + (track_length - thumb_length) * along,
            thumb_length,
            max,
        })
    }

    /// The thumb, `thickness` across, against the pane's far edge.
    fn thumb(&self, axis: Axis, thickness: f32) -> Bounds<Pixels> {
        let across = px(thickness);
        match axis {
            Axis::Vertical => Bounds::new(
                point(self.strip.right() - px(INSET) - across, self.thumb_start),
                Size::new(across, self.thumb_length),
            ),
            Axis::Horizontal => Bounds::new(
                point(self.thumb_start, self.strip.bottom() - px(INSET) - across),
                Size::new(self.thumb_length, across),
            ),
        }
    }

    /// The scroll (gpui's, negative) that puts the thumb's start at `start`.
    fn offset_for(&self, start: Pixels) -> Pixels {
        let room = self.track_length - self.thumb_length;
        if room <= px(0.) {
            return px(0.);
        }
        -self.max * ((start - self.track_start) / room).clamp(0., 1.)
    }
}

fn along(axis: Axis, at: Point<Pixels>) -> Pixels {
    match axis {
        Axis::Vertical => at.y,
        Axis::Horizontal => at.x,
    }
}

/// How much of the thumb shows: 1 while it's wanted, then fading to nothing.
/// And when to look again, if it will change.
fn shown(active_at: Option<Instant>, held: bool, now: Instant) -> (f32, Option<Instant>) {
    if held {
        return (1., None);
    }
    let Some(at) = active_at else {
        return (0., None);
    };
    let since = now.saturating_duration_since(at);
    if since < SHOWN {
        (1., Some(at + SHOWN))
    } else if since < SHOWN + FADE {
        let left = 1. - (since - SHOWN).as_secs_f32() / FADE.as_secs_f32();
        (left, Some(now))
    } else {
        (0., None)
    }
}

impl Element for Scrollbar {
    type RequestLayoutState = ();
    type PrepaintState = Option<(Geometry, Hitbox)>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        // Out of the pane's flow and of no size: it draws where the pane is.
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        // The pane recorded its bounds and reach before its children.
        let handle = &self.scroll.handle;
        let offset = handle.offset();
        let mut pane = handle.bounds();
        let start = px(self.start);
        match self.axis {
            Axis::Vertical => {
                pane.origin.y += start;
                pane.size.height = (pane.size.height - start).max(px(0.));
            }
            Axis::Horizontal => {
                pane.origin.x += start;
                pane.size.width = (pane.size.width - start).max(px(0.));
            }
        }
        let geometry = Geometry::of(self.axis, pane, handle.max_offset(), offset)?;
        let mut bar = self.scroll.bar.borrow_mut();
        if along(self.axis, offset) != along(self.axis, bar.seen) {
            bar.active_at = Some(Instant::now());
        }
        bar.seen = offset;
        Some((geometry, window.insert_hitbox(geometry.strip, HitboxBehavior::Normal)))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        prepainted: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((geometry, hitbox)) = prepainted.take() else {
            return;
        };
        let axis = self.axis;
        let now = Instant::now();
        let (hovered, dragged, active_at) = {
            let mut bar = self.scroll.bar.borrow_mut();
            bar.hovered = hitbox.is_hovered(window);
            (bar.hovered, bar.grab.is_some(), bar.active_at)
        };
        let (shown, look_again) = shown(active_at, hovered || dragged, now);
        if shown > 0. {
            let (thickness, share) = if dragged {
                (THICK, DRAGGED)
            } else if hovered {
                (THICK, UNDER_POINTER)
            } else {
                (THIN, AT_REST)
            };
            let mut ink = self.ink;
            ink.alpha *= share * shown;
            let thumb = geometry.thumb(axis, thickness);
            window.paint_quad(PaintQuad::new(thumb).background(ink).corner_radii(px(thickness / 2.)));
        }
        self.wake(look_again, now, window, cx);

        // Coming onto the strip or leaving it shows or settles the thumb.
        let scroll = self.scroll.clone();
        let strip = hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _cx| {
            if !phase.bubble() {
                return;
            }
            let bar = scroll.bar.borrow();
            if let Some(grab) = bar.grab {
                let offset = geometry.offset_for(along(axis, event.position) - grab);
                let mut now_at = scroll.handle.offset();
                match axis {
                    Axis::Vertical => now_at.y = offset,
                    Axis::Horizontal => now_at.x = offset,
                }
                scroll.handle.set_offset(now_at);
                window.refresh();
            } else if strip.is_hovered(window) != bar.hovered {
                window.refresh();
            }
        });

        // A press on the thumb takes it; beside it, brings it there.
        let scroll = self.scroll.clone();
        let strip = hitbox;
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if !phase.bubble() || event.button != MouseButton::Left || !strip.is_hovered(window) {
                return;
            }
            let at = along(axis, event.position);
            let on_thumb = at >= geometry.thumb_start && at <= geometry.thumb_start + geometry.thumb_length;
            let grab = if on_thumb {
                at - geometry.thumb_start
            } else {
                let grab = geometry.thumb_length / 2.;
                let mut now_at = scroll.handle.offset();
                match axis {
                    Axis::Vertical => now_at.y = geometry.offset_for(at - grab),
                    Axis::Horizontal => now_at.x = geometry.offset_for(at - grab),
                }
                scroll.handle.set_offset(now_at);
                grab
            };
            scroll.bar.borrow_mut().grab = Some(grab);
            // Not a press on what's under it.
            cx.stop_propagation();
            window.prevent_default();
            window.refresh();
        });

        let scroll = self.scroll.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _cx| {
            if !phase.bubble() || event.button != MouseButton::Left {
                return;
            }
            let mut bar = scroll.bar.borrow_mut();
            if bar.grab.take().is_some() {
                bar.active_at = Some(Instant::now());
                window.refresh();
            }
        });
    }
}

impl Scrollbar {
    /// Asks for a redraw at `at` (now: the next frame), once.
    fn wake(&self, at: Option<Instant>, now: Instant, window: &mut Window, cx: &mut App) {
        let Some(at) = at else {
            return;
        };
        if at <= now {
            window.request_animation_frame();
            return;
        }
        let mut bar = self.scroll.bar.borrow_mut();
        if bar.wake_at.is_some_and(|wake| wake <= at && wake > now) {
            return;
        }
        bar.wake_at = Some(at);
        let wait = at - now;
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(wait).await;
                cx.update(|window, _| window.refresh()).ok();
            })
            .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn pane() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), size(px(200.), px(100.)))
    }

    #[test]
    fn content_that_fits_has_no_bar() {
        assert!(Geometry::of(Axis::Vertical, pane(), point(px(0.), px(0.)), Point::default()).is_none());
    }

    #[test]
    fn the_thumb_is_as_long_as_the_share_shown_and_runs_the_track() {
        // 100 tall showing 100 of 400: a quarter of the 96px track.
        let max = point(px(0.), px(300.));
        let top = Geometry::of(Axis::Vertical, pane(), max, Point::default()).unwrap();
        assert_eq!(top.thumb_length, px(24.));
        assert_eq!(top.thumb_start, px(2.));
        let bottom = Geometry::of(Axis::Vertical, pane(), max, point(px(0.), px(-300.))).unwrap();
        assert_eq!(bottom.thumb_start + bottom.thumb_length, px(98.));
        // Dragging the thumb to the track's end scrolls to the end.
        assert_eq!(top.offset_for(px(98.) - top.thumb_length), px(-300.));
        assert_eq!(top.offset_for(px(-50.)), px(0.));
        assert_eq!(top.thumb(Axis::Vertical, THIN).origin.x, px(192.));
    }

    #[test]
    fn a_long_content_keeps_a_thumb_to_take() {
        let far = Geometry::of(Axis::Vertical, pane(), point(px(0.), px(100_000.)), Point::default()).unwrap();
        assert_eq!(far.thumb_length, px(SHORTEST));
    }

    #[test]
    fn it_shows_a_while_after_scrolling_then_fades() {
        let at = Instant::now();
        assert_eq!(shown(None, false, at), (0., None));
        assert_eq!(shown(Some(at), false, at), (1., Some(at + SHOWN)));
        let fading = shown(Some(at), false, at + SHOWN + FADE / 2);
        assert!((fading.0 - 0.5).abs() < 0.01);
        assert_eq!(shown(Some(at), false, at + SHOWN + FADE), (0., None));
        assert_eq!(shown(None, true, at), (1., None));
    }
}
