//! The sidebar's behaviour, as the C++ shell's (`app/window/sidebar.{h,cc}`,
//! `app/input/event_router.cc`'s `PressSidebar`):
//!
//! - The toggle closes and opens the rail. While the rail's closed, the
//!   toggle moves to the toolbar's start as a ghost button, and the toolbar
//!   makes room for it.
//! - The grip resizes the rail between 180 and 480px. Dragging it below 120
//!   snaps the rail closed, and 20px back the other way opens it again; let
//!   go while it's closed and it opens later at 180. A double-click resets
//!   it to 240. On the focused grip the arrow keys step 16px (48 with Shift),
//!   Home and End go to the limits, and Enter toggles. The grip and the
//!   rail's edge brighten while hovered or dragged.
//! - While the rail's closed, resting the pointer on the window's left edge
//!   for `motion.peek-dwell` (250ms) slides it in as a floating panel (6px
//!   in, 12px corners); it slides out `motion.peek-leave` (220ms) after the
//!   pointer's left it, give or take 4px across and 8px down.
//!
//! Pointer moves and releases are watched at the window (a drag goes on
//! wherever the pointer is, and takes them from what's under it); a press
//! on the grip starts one.

use std::time::Duration;

use crate::a11y::Reachable;
use gpui::{
    AnyElement, Bounds, Context, CursorStyle, DispatchPhase, FocusHandle, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Window, canvas, div, prelude::*, px,
};
use tokens::{adaptive, colors};

use crate::{Chrome, INSET, Shell, icons, yel::paint};

pub const DEFAULT_WIDTH: f32 = 240.;
pub const MIN_WIDTH: f32 = 180.;
pub const MAX_WIDTH: f32 = 480.;
const COLLAPSE_BELOW: f32 = 120.;
const REOPEN_HYSTERESIS: f32 = 20.;
const KEY_STEP: f32 = 16.;
const KEY_STEP_LARGE: f32 = 48.;
/// The strip at the window's left edge that wakes the hover reveal.
const EDGE_STRIP: f32 = 6.;
/// The toggle's inset in the floating panel's corner.
const PEEK_INSET: f32 = 8.;
const PEEK_SLOP_INLINE: f32 = 4.;
const PEEK_SLOP_BLOCK: f32 = 8.;
/// The floating panel's gutter (the content pane's).
pub const FRAME: f32 = 6.;
/// The gap between the toggle and what follows it.
const TOGGLE_GAP: f32 = 8.;

/// The hover reveal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Peek {
    Hidden,
    Shown,
    /// Sliding out, still the floating panel.
    Leaving,
}

pub struct Sidebar {
    pub open: bool,
    pub width: f32,
    /// A drag on the grip: where it started, and the width then.
    drag: Option<(f32, f32)>,
    handle_hover: bool,
    pub peek: Peek,
    /// Counts the reveal's slides (keys their animation, and lets a slide
    /// out that's been overtaken do nothing when it ends).
    pub slide: u64,
    /// The pending dwell and leave timers, by turn: one that fires after
    /// it's been cancelled or reset does nothing.
    dwell: Option<u64>,
    leave: Option<u64>,
    turn: u64,
    grip: FocusHandle,
}

impl Sidebar {
    pub fn new(width: f32, cx: &mut Context<Shell>) -> Self {
        Self {
            open: true,
            width: clamp(width),
            drag: None,
            handle_hover: false,
            peek: Peek::Hidden,
            slide: 0,
            dwell: None,
            leave: None,
            turn: 0,
            grip: cx.focus_handle().tab_index(0).tab_stop(true),
        }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The grip and the edge brighten.
    pub fn active(&self) -> bool {
        self.drag.is_some() || (self.open && self.handle_hover)
    }

    pub fn floating(&self) -> bool {
        self.peek != Peek::Hidden
    }

    fn next_turn(&mut self) -> u64 {
        self.turn += 1;
        self.turn
    }
}

fn clamp(width: f32) -> f32 {
    width.round().clamp(MIN_WIDTH, MAX_WIDTH)
}

/// The sidebar's own elements, made before the frame is laid out (they
/// listen through the shell's context, which the app's drawing holds).
pub struct SidebarParts {
    pub open: bool,
    pub width: f32,
    pub peek: Peek,
    pub slide: u64,
    pub active: bool,
    /// The divider's grip, while it shows.
    pub grip: Option<AnyElement>,
    pub toggle: AnyElement,
    /// Watches the pointer at the window.
    pub watch: AnyElement,
}

impl Shell {
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        let open = !self.sidebar.open;
        self.set_sidebar_open(open, cx);
    }

    fn set_sidebar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let s = &mut self.sidebar;
        // Opening or closing for real dismisses the floating panel.
        s.peek = Peek::Hidden;
        s.dwell = None;
        s.leave = None;
        s.open = open;
        if !open {
            self.switcher_open = false;
        }
        cx.notify();
    }

    fn set_sidebar_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.sidebar.width = clamp(width);
        cx.notify();
    }

    fn grip_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let s = &mut self.sidebar;
        if !s.open {
            return;
        }
        // The grip takes the keys from here on (arrows resize, Enter toggles).
        s.grip.focus(window, cx);
        if event.click_count == 2 {
            s.drag = None;
            return self.set_sidebar_width(DEFAULT_WIDTH, cx);
        }
        s.drag = Some((f32::from(event.position.x), s.width));
        cx.notify();
    }

    fn grip_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let step = if event.keystroke.modifiers.shift { KEY_STEP_LARGE } else { KEY_STEP };
        let width = self.sidebar.width;
        match event.keystroke.key.as_str() {
            "left" => self.set_sidebar_width(width - step, cx),
            "right" => self.set_sidebar_width(width + step, cx),
            "home" => self.set_sidebar_width(MIN_WIDTH, cx),
            "end" => self.set_sidebar_width(MAX_WIDTH, cx),
            "enter" => self.toggle_sidebar(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// A pointer move anywhere in the window; `frame` is the layout's
    /// bounds. Returns whether the sidebar took it (a drag's).
    fn sidebar_pointer_move(&mut self, at: Point<Pixels>, frame: Bounds<Pixels>, cx: &mut Context<Self>) -> bool {
        let (x, y) = (f32::from(at.x - frame.origin.x), f32::from(at.y - frame.origin.y));
        let s = &mut self.sidebar;
        if let Some((start_x, start_width)) = s.drag {
            let next = start_width + (f32::from(at.x) - start_x);
            // Closing and opening again happen at different widths, so a
            // pointer resting near the line doesn't make the rail flicker.
            if s.open && next < COLLAPSE_BELOW {
                s.open = false;
                self.switcher_open = false;
            } else if !s.open && next >= COLLAPSE_BELOW + REOPEN_HYSTERESIS {
                s.open = true;
            }
            if s.open {
                s.width = clamp(next);
            }
            cx.notify();
            return true;
        }

        // The hover reveal: resting on the edge shows the panel, and moving
        // off the panel hides it.
        if !s.open && s.peek != Peek::Shown {
            if x < EDGE_STRIP {
                if s.dwell.is_none() {
                    let turn = s.next_turn();
                    s.dwell = Some(turn);
                    let wait = adaptive::motion::PEEK_DWELL.millis(&self.traits);
                    after(wait, cx, move |shell, cx| shell.dwelt(turn, cx));
                }
            } else {
                s.dwell = None;
            }
        } else if s.peek == Peek::Shown {
            let height = f32::from(frame.size.height);
            let inside = x <= FRAME + s.width + PEEK_SLOP_INLINE
                && y >= FRAME - PEEK_SLOP_BLOCK
                && y <= height - FRAME + PEEK_SLOP_BLOCK;
            if inside {
                s.leave = None;
            } else if s.leave.is_none() {
                let turn = s.next_turn();
                s.leave = Some(turn);
                let wait = adaptive::motion::PEEK_LEAVE.millis(&self.traits);
                after(wait, cx, move |shell, cx| shell.left(turn, cx));
            }
        }
        false
    }

    fn sidebar_pointer_up(&mut self, cx: &mut Context<Self>) -> bool {
        let s = &mut self.sidebar;
        if s.drag.take().is_none() {
            return false;
        }
        // Let go closed, it opens later at the narrowest, not wherever the
        // drag clamped it.
        if !s.open {
            s.width = MIN_WIDTH;
        }
        cx.notify();
        true
    }

    fn sidebar_pointer_left(&mut self, cx: &mut Context<Self>) {
        let s = &mut self.sidebar;
        s.dwell = None;
        if s.handle_hover {
            s.handle_hover = false;
            cx.notify();
        }
    }

    /// The pointer's rested on the edge: the panel slides in (or back in,
    /// if it was leaving).
    fn dwelt(&mut self, turn: u64, cx: &mut Context<Self>) {
        let s = &mut self.sidebar;
        if s.dwell != Some(turn) {
            return;
        }
        s.dwell = None;
        if !s.open && s.peek != Peek::Shown {
            s.peek = Peek::Shown;
            s.slide += 1;
            cx.notify();
        }
    }

    /// The pointer's been off the panel long enough: it slides out, and
    /// then hides.
    fn left(&mut self, turn: u64, cx: &mut Context<Self>) {
        let s = &mut self.sidebar;
        if s.leave != Some(turn) {
            return;
        }
        s.leave = None;
        if s.peek != Peek::Shown {
            return;
        }
        s.peek = Peek::Leaving;
        s.slide += 1;
        let slide = s.slide;
        let wait = adaptive::motion::PANEL.millis(&self.traits);
        after(wait, cx, move |shell, cx| {
            let s = &mut shell.sidebar;
            if s.peek == Peek::Leaving && s.slide == slide {
                s.peek = Peek::Hidden;
                cx.notify();
            }
        });
        cx.notify();
    }

    /// The sidebar's toggle, grip and pointer watch, for `chrome`'s layout.
    pub(crate) fn sidebar_parts(&self, chrome: &Chrome, cx: &mut Context<Self>) -> SidebarParts {
        let s = &self.sidebar;
        let t = chrome.traits;
        let floating = s.floating();
        let shown = s.open || floating;
        let button = chrome.len(&adaptive::toolbar::BUTTON_SIZE, 28.);

        // The toggle: in the rail's corner, the floating panel's, or at the
        // toolbar's start (after the traffic lights, where they're over it).
        // A Mac's, with its sidebar a glass panel, is AppKit's toolbar item
        // before the sidebar's tracking separator: right after the traffic
        // lights, open or closed (`mac_toggle`).
        let paneled = paneled(&t);
        let (width, height) = if paneled { mac_toggle(s.open, button) } else { (button, button) };
        let (left, top) = if paneled && !floating {
            (mac_toggle_left(s.open, chrome.leading), 0.)
        } else if s.open {
            (s.width - INSET - button, 0.)
        } else if floating {
            (FRAME + s.width - PEEK_INSET - button, FRAME)
        } else {
            (closed_left(chrome.leading), 0.)
        };
        let bare = paneled && s.open && !floating;
        let (fill, hover) = if bare {
            (None, paint(adaptive::toolbar::ITEM_HOVER.color(t)))
        } else if shown {
            (Some(paint(adaptive::toolbar::BUTTON_FILL.color(t))), paint(adaptive::toolbar::BUTTON_HOVER.color(t)))
        } else {
            (None, paint(adaptive::toolbar::ITEM_HOVER.color(t)))
        };
        let toggle = div()
            .absolute()
            .top(px(top))
            .left(px(left))
            .h(px(chrome.bar))
            .flex()
            .items_center()
            .child(
                // On the bar's glass where the look has it (a Mac's), but
                // bare on a Mac's sidebar's own glass while it's open, as
                // AppKit's (docs/mac-toolbar.md).
                div()
                    .when(!bare, |b| chrome.on_platter(b))
                    .id("sidebar-toggle")
                    .role(gpui::Role::Button)
                    .reachable(crate::a11y::ring(t))
                    // Drawn last, over the rail, the panel or the toolbar,
                    // but reached where it's seen: after the app selector,
                    // which shares its index (gpui orders by index, then
                    // by drawing).
                    .tab_index(-1)
                    .aria_label("Toggle sidebar")
                    .aria_expanded(shown)
                    .w(px(width))
                    .h(px(height))
                    .rounded(px(if paneled { height / 2. } else { chrome.len(&adaptive::toolbar::ITEM_RADIUS, 6.) }))
                    .when_some(fill, |b, fill| b.bg(fill))
                    .hover_style(move |b| b.bg(hover))
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_click(cx.listener(|shell, _: &gpui::ClickEvent, _, cx| shell.toggle_sidebar(cx)))
                    // A Mac's is AppKit's symbol, 19.5 by 15 in the
                    // label's ink.
                    .child(if paneled {
                        icons::icon("sidebar-simple", "", 24., chrome.color(&colors::fg::DEFAULT))
                    } else {
                        icons::icon("sidebar-simple", "", 16., chrome.color(&colors::fg::BUTTON_SECONDARY))
                    }),
            )
            .into_any_element();

        // The grip: 3x28, the foreground at 22% (60% while hovered or
        // dragged), in an 8px hit area centred on the divider.
        let alpha = if s.active() {
            0.6
        } else if s.open {
            0.22
        } else {
            0.
        };
        let grip = (s.open || s.dragging()).then(|| {
            div()
                .id("sidebar-handle")
                .role(gpui::Role::Splitter)
                .aria_label("Resize sidebar")
                .aria_orientation(gpui::Orientation::Vertical)
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(-0.5))
                .w(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::ResizeColumn)
                .occlude()
                .track_focus(&s.grip)
                .on_key_down(cx.listener(|shell, event: &KeyDownEvent, _, cx| shell.grip_key(event, cx)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, event: &MouseDownEvent, window, cx| {
                        shell.grip_down(event, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_hover(cx.listener(|shell, hovered: &bool, _, cx| {
                    if shell.sidebar.handle_hover != *hovered {
                        shell.sidebar.handle_hover = *hovered;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .w(px(3.))
                        .h(px(28.))
                        .rounded_full()
                        .bg(chrome.faded(&colors::fg::DEFAULT, alpha)),
                )
                .into_any_element()
        });

        // The pointer, wherever it is in the window.
        let shell = cx.entity().downgrade();
        let dragging = s.dragging();
        let watch = canvas(
            |_, _, _| {},
            move |frame, _, window, _| {
                let moved = shell.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let took = moved
                        .update(cx, |shell, cx| shell.sidebar_pointer_move(event.position, frame, cx))
                        .unwrap_or(false);
                    if took {
                        cx.stop_propagation(); // a drag's: nothing under it hovers
                    }
                });
                let released = shell.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                        return;
                    }
                    let took = released
                        .update(cx, |shell, cx| shell.sidebar_pointer_up(cx))
                        .unwrap_or(false);
                    if took {
                        cx.stop_propagation();
                    }
                });
                let gone = shell.clone();
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = gone.update(cx, |shell, cx| shell.sidebar_pointer_left(cx));
                    }
                });
                if dragging {
                    window.set_window_cursor_style(CursorStyle::ResizeColumn);
                }
            },
        )
        .absolute()
        .size_full()
        .into_any_element();

        SidebarParts {
            open: s.open,
            width: s.width,
            peek: s.peek,
            slide: s.slide,
            active: s.active(),
            grip,
            toggle,
            watch,
        }
    }
}

/// Where the toggle sits in the toolbar while the rail's closed: after the
/// window controls floating over the bar's start (`controls_right`, macOS's
/// traffic lights; 0: none), else the toolbar's inset (`sidebar.cc`'s
/// `closed_left`).
fn closed_left(controls_right: f32) -> f32 {
    if controls_right > 0. { controls_right + TOGGLE_GAP } else { INSET }
}

/// Whether the look's sidebar is a glass panel (a Mac's).
pub fn paneled(traits: &tokens::Traits) -> bool {
    crate::look::glass(traits, 0., &adaptive::sidebar::PANEL_GLASS).is_some()
}

/// A Mac's toggle (AppKit's on macOS 26, docs/mac-sidebar.md): bare on the
/// sidebar's glass while it's open, 33.5 by 28; on a platter while it's
/// closed, 39.5 wide and the bar's buttons' height; a capsule either way.
pub fn mac_toggle(open: bool, button: f32) -> (f32, f32) {
    if open { (33.5, 28.) } else { (39.5, button) }
}

/// Where AppKit puts it: 18.5 after the traffic lights while the sidebar's
/// open, 17.5 while it's closed (the wider platter, centred 2 further on).
fn mac_toggle_left(open: bool, controls_right: f32) -> f32 {
    if controls_right > 0. { controls_right + if open { 18.5 } else { 17.5 } } else { INSET }
}

/// Room the toolbar leaves at its start for the toggle, while the rail's
/// closed.
pub fn toolbar_start(open: bool, toggle: f32, controls_right: f32, paneled: bool) -> f32 {
    if open {
        INSET
    } else if paneled {
        mac_toggle_left(false, controls_right) + toggle + TOGGLE_GAP
    } else {
        closed_left(controls_right) + toggle + TOGGLE_GAP
    }
}

/// Runs `then` on the shell after `millis`.
fn after(millis: f32, cx: &mut Context<Shell>, then: impl FnOnce(&mut Shell, &mut Context<Shell>) + 'static) {
    let wait = Duration::from_millis(millis.max(0.) as u64);
    cx.spawn(async move |shell, cx| {
        cx.background_executor().timer(wait).await;
        let _ = shell.update(cx, then);
    })
    .detach();
}
