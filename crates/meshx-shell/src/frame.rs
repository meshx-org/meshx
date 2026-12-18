//! The frame a Linux window draws itself, once the toolbar takes the
//! titlebar's place: as MeshX's C++ shell has it (`platform/linux/
//! client_frame.h`, `gfx/window_frame_painter.cc`,
//! `gfx/window_controls_painter.cc`), which matches GNOME's (libadwaita's
//! windows). Zed's `client_side_decorations` does the same on gpui.
//!
//! Where the window's alpha reaches the compositor it's framed: rounded,
//! with a shadow in a margin around it that it resizes from. Where it
//! doesn't (NVIDIA's Vulkan on X11) it's opaque, its corners cut by SHAPE,
//! and it resizes from a band just inside its edges. Maximized or tiled
//! it's square and has neither.
//!
//! On macOS the content fills the window too, and the system's traffic
//! lights float over the bars' start (`place_traffic_lights`), as the C++
//! shell has it (`platform/mac/mac_window.mm`'s `LayoutWindowControls`):
//! the bars are the titlebar (`Caption`), the frame and the controls the
//! system's. Windows keeps the system's titlebar for now.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use crate::a11y::Reachable;
use gpui::{
    AnyElement, Bounds, BoxShadow, ColorExt, Decorations, HitboxBehavior, HitboxId, Hsla, MouseButton, Point, PathBuilder, Pixels,
    ResizeEdge, Rgba, Tiling, Window, canvas, div, hsla, point, prelude::*, px,
};

/// The margin round a framed window: its shadow's room, where it resizes
/// from. Logical pixels, as the rest.
pub const MARGIN: f32 = 12.;
/// Its corners'.
pub const CORNER_RADIUS: f32 = 12.;
/// An unframed window's resize band, inside its edges.
const EDGE_BAND: f32 = 6.;
/// How far from a corner a resize takes both edges.
const CORNER_REACH: f32 = 16.;

/// How far in from the window's left the traffic lights start: 19, as
/// AppKit has them in a toolbar window on macOS 26, the close button's
/// centre at 26, the centre of the sidebar panel's corner (8 in, 18 round)
/// (docs/mac-sidebar.md). The C++ shell's `WindowOptions::controls_inset`
/// is still 16.
pub const CONTROLS_INSET: f32 = 19.;

/// The traffic lights' top that centres buttons `height` tall in a bar `bar`
/// tall.
pub fn traffic_lights_top(bar: f32, height: f32) -> f32 {
    ((bar - height) / 2.).round()
}

/// Puts the traffic lights `CONTROLS_INSET` in and centred in the bar, by
/// their real height, read from AppKit (the window's titlebar container is
/// grown to the bar, as Electron's `trafficLightPosition` does). Nothing
/// where they don't float over the content, nor once they're there.
#[cfg(target_os = "macos")]
pub fn place_traffic_lights(window: &Window, bar: f32) {
    let Some(at) = window.window_controls_bounds() else {
        return;
    };
    let top = traffic_lights_top(bar, f32::from(at.size.height));
    if (f32::from(at.origin.x) - CONTROLS_INSET).abs() > 0.5 || (f32::from(at.origin.y) - top).abs() > 0.5 {
        window.set_traffic_light_position(point(px(CONTROLS_INSET), px(top)));
    }
}

#[cfg(not(target_os = "macos"))]
pub fn place_traffic_lights(_window: &Window, _bar: f32) {}

/// A caption button's width, and the room after the last.
const BUTTON_WIDTH: f32 = 30.;
const TRAILING_PADDING: f32 = 7.;
/// libadwaita's: a circle under each 16px symbolic icon, in the ink at 10%,
/// 15% under the pointer and 30% pressed; the icon at half strength in an
/// inactive window.
const CIRCLE_SIZE: f32 = 24.;
const ICON_SIZE: f32 = 16.;
const ICON_STROKE: f32 = 1.5;
const REST_ALPHA: f32 = 0.10;
const HOVER_ALPHA: f32 = 0.15;
const PRESSED_ALPHA: f32 = 0.30;
const INACTIVE_ICON_ALPHA: f32 = 0.5;

/// How the window is framed now.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    /// The window draws its own titlebar (client-side decorations).
    pub client: bool,
    /// Rounded, with a shadow in a margin around it.
    pub framed: bool,
    /// Its corners are round (framed, or cut by SHAPE).
    pub rounded: bool,
    pub tiling: Tiling,
    pub maximized: bool,
    pub resizable: bool,
    /// Where the system's window controls end, floating over the bars'
    /// start (macOS's traffic lights); 0: none float over the content.
    pub controls_right: f32,
}

impl Frame {
    /// The window's frame, as its state has it now. Tells the window system
    /// where the window really ends and what its shape is.
    pub fn update(window: &mut Window) -> Self {
        let (client, tiling) = match window.window_decorations() {
            Decorations::Client { tiling } => (true, tiling),
            Decorations::Server => (false, Tiling::default()),
        };
        let maximized = window.is_maximized();
        let square = maximized || tiling.is_tiled();
        let keeps_alpha = window.keeps_alpha();
        let framed = client && !square && keeps_alpha;
        let shaped = client && !square && !keeps_alpha;
        window.set_client_inset(px(if framed { MARGIN } else { 0. }));
        window.set_rounded_shape(shaped.then_some(px(CORNER_RADIUS)));
        Self {
            client,
            framed,
            rounded: framed || shaped,
            tiling,
            maximized,
            resizable: window.is_resizable(),
            controls_right: window.window_controls_bounds().map_or(0., |at| f32::from(at.right())),
        }
    }

    /// The bars are the window's titlebar: it draws its own (Linux), or the
    /// system's controls float over its content (macOS).
    pub fn caption(&self) -> bool {
        self.client || self.controls_right > 0.
    }

    fn margin(&self) -> f32 {
        if self.framed { MARGIN } else { 0. }
    }
}

/// Black at `alpha`.
fn black(alpha: f32) -> Hsla {
    hsla(0., 0., 0., alpha)
}

/// `content`, the window's, in its frame. `background` fills the window;
/// `dark` is the theme's.
pub fn framed(
    frame: Frame,
    window: &Window,
    background: Rgba,
    dark: bool,
    content: impl IntoElement,
) -> AnyElement {
    if !frame.client {
        return div()
            .size_full()
            .bg(background)
            .child(content)
            .into_any_element();
    }
    let active = window.is_window_active();
    let radius = px(if frame.rounded { CORNER_RADIUS } else { 0. });
    let margin = px(frame.margin());

    let mut body = div()
        .id("window")
        .relative()
        .size_full()
        .bg(background)
        .child(content);
    if frame.framed {
        // Adwaita's shadow: 2 down, blurred by 8 (σ 4), black at 45%, or
        // 25% inactive; and a thin dark outline just outside, which keeps
        // the window apart from a light one behind.
        body = body.rounded(radius).shadow(vec![
            BoxShadow {
                color: black(if active { 0.45 } else { 0.25 }).into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(4.),
                spread_radius: px(0.),
                inset: false,
            },
            BoxShadow {
                color: black(0.23).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(1.),
                inset: false,
            },
        ]);
    }
    if frame.rounded {
        // A faint hairline just inside, over the content: light in a dark
        // theme, dark in a light one.
        let edge = if dark {
            hsla(0., 0., 1., 0.10)
        } else {
            black(0.06)
        };
        body = body.child(
            div()
                .absolute()
                .inset_0()
                .rounded(radius)
                .border_1()
                .border_color(edge),
        );
    }

    div()
        .id("window-frame")
        .size_full()
        .p(margin)
        .child(body)
        .children(resize_handles(frame, window))
        .into_any_element()
}

/// Where the window resizes from: framed, its shadow's margin, outside it;
/// else a band just inside its edges. A corner takes both edges near it.
fn resize_handles(frame: Frame, window: &Window) -> Vec<AnyElement> {
    if !frame.resizable || frame.maximized {
        return Vec::new();
    }
    let size = window.viewport_size();
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    let band = if frame.framed { MARGIN } else { EDGE_BAND };
    let reach = frame.margin() + CORNER_REACH;
    let tiling = frame.tiling;
    let regions: [(ResizeEdge, bool, [f32; 4]); 12] = [
        (
            ResizeEdge::Top,
            !tiling.top,
            [reach, 0., w - 2. * reach, band],
        ),
        (
            ResizeEdge::Bottom,
            !tiling.bottom,
            [reach, h - band, w - 2. * reach, band],
        ),
        (
            ResizeEdge::Left,
            !tiling.left,
            [0., reach, band, h - 2. * reach],
        ),
        (
            ResizeEdge::Right,
            !tiling.right,
            [w - band, reach, band, h - 2. * reach],
        ),
        (
            ResizeEdge::TopLeft,
            !(tiling.top || tiling.left),
            [0., 0., reach, band],
        ),
        (
            ResizeEdge::TopLeft,
            !(tiling.top || tiling.left),
            [0., 0., band, reach],
        ),
        (
            ResizeEdge::TopRight,
            !(tiling.top || tiling.right),
            [w - reach, 0., reach, band],
        ),
        (
            ResizeEdge::TopRight,
            !(tiling.top || tiling.right),
            [w - band, 0., band, reach],
        ),
        (
            ResizeEdge::BottomLeft,
            !(tiling.bottom || tiling.left),
            [0., h - band, reach, band],
        ),
        (
            ResizeEdge::BottomLeft,
            !(tiling.bottom || tiling.left),
            [0., h - reach, band, reach],
        ),
        (
            ResizeEdge::BottomRight,
            !(tiling.bottom || tiling.right),
            [w - reach, h - band, reach, band],
        ),
        (
            ResizeEdge::BottomRight,
            !(tiling.bottom || tiling.right),
            [w - band, h - reach, band, reach],
        ),
    ];
    regions
        .into_iter()
        .enumerate()
        .filter(|(_, (_, enabled, _))| *enabled)
        .map(|(i, (edge, _, [x, y, width, height]))| {
            div()
                .id(("resize", i))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(width.max(0.)))
                .h(px(height.max(0.)))
                .occlude()
                .cursor(edge.into())
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    window.start_window_resize(edge);
                })
                .into_any_element()
        })
        .collect()
}

/// What makes the toolbar a titlebar: a press that travels moves the
/// window, a double click maximizes it (on macOS, what the system's
/// "double-click a window's title bar" setting says), a right click opens
/// the window manager's menu (Linux). Only on the bar itself: a press on what's in it (a
/// button, a field, a menu) is that control's, however quick.
#[derive(Clone, Default)]
pub struct Caption {
    /// Whether a press may still become a move.
    pressed: Rc<Cell<bool>>,
    /// The bar's own surface, under everything in it, as last drawn.
    surface: Rc<Cell<Option<HitboxId>>>,
    /// Where and when the bar itself was last pressed: a double click's
    /// first press must be the bar's too, not a control's that then moved
    /// out from under the pointer (the sidebar toggle does).
    last: Rc<Cell<Option<(Point<Pixels>, Instant)>>>,
}

/// How far apart, and how long apart, two presses may be to be one double click.
const DOUBLE_SLOP: f32 = 6.;
const DOUBLE_TIME: Duration = Duration::from_millis(600);

impl Caption {
    /// `element` as a titlebar, for a window whose bars are its titlebar
    /// (`Frame::caption`). Call it before `element` has children: the bar's
    /// surface goes under them.
    pub fn apply<E: InteractiveElement + ParentElement + 'static>(&self, frame: Frame, element: E) -> E {
        if !frame.caption() {
            return element;
        }
        let surface = self.surface.clone();
        let under = canvas(
            move |bounds, window, _| surface.set(Some(window.insert_hitbox(bounds, HitboxBehavior::Normal).id)),
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        // What's topmost under the pointer is the bar's surface: nothing in it is.
        let bare = {
            let surface = self.surface.clone();
            move |window: &Window| surface.get().is_some_and(|s| window.mouse_hit_test().iter_hovered().next() == Some(&s))
        };
        let (down, moved, up) = (self.pressed.clone(), self.pressed.clone(), self.pressed.clone());
        let (bare_down, bare_menu) = (bare.clone(), bare);
        let last = self.last.clone();
        element
            .child(under)
            .on_mouse_down(MouseButton::Left, move |event, window, _| {
                let now = Instant::now();
                let previous = last.replace(None);
                if !bare_down(window) {
                    down.set(false);
                    return;
                }
                let second = event.click_count >= 2
                    && previous.is_some_and(|(at, when)| {
                        now.duration_since(when) <= DOUBLE_TIME
                            && (at - event.position).magnitude() <= f64::from(DOUBLE_SLOP)
                    });
                if second {
                    down.set(false);
                    #[cfg(target_os = "macos")]
                    window.titlebar_double_click();
                    #[cfg(not(target_os = "macos"))]
                    window.zoom_window();
                } else {
                    down.set(true);
                    last.set(Some((event.position, now)));
                }
            })
            .on_mouse_move(move |event, window, _| {
                if moved.get() && event.pressed_button == Some(MouseButton::Left) {
                    moved.set(false);
                    window.start_window_move();
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, _| up.set(false))
            .on_mouse_down(MouseButton::Right, move |event, window, _| {
                if bare_menu(window) {
                    window.show_window_menu(event.position);
                }
            })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// The caption buttons, GNOME's: round, at the toolbar's end, in Ubuntu's
/// order (minimize, maximize, close), `height` tall. Nothing without
/// client-side decorations.
pub fn window_controls(frame: Frame, window: &Window, dark: bool, height: f32, ring: gpui::Rgba) -> AnyElement {
    if !frame.client {
        return div().into_any_element();
    }
    let abilities = window.window_controls();
    let mut controls = Vec::new();
    if abilities.minimize {
        controls.push(Control::Minimize);
    }
    if abilities.maximize && frame.resizable {
        controls.push(if frame.maximized {
            Control::Restore
        } else {
            Control::Maximize
        });
    }
    controls.push(Control::Close);

    // Adwaita's foreground: white in dark, near-black in light.
    let ink = if dark {
        hsla(0., 0., 1., 1.)
    } else {
        hsla(0., 0., 30. / 255., 1.)
    };
    let icon_ink = ink.opacity(if window.is_window_active() {
        1.
    } else {
        INACTIVE_ICON_ALPHA
    });
    div()
        .flex()
        .flex_row()
        .pr(px(TRAILING_PADDING))
        .children(controls.into_iter().map(|control| {
            let group = match control {
                Control::Minimize => "minimize",
                Control::Maximize | Control::Restore => "maximize",
                Control::Close => "close",
            };
            let label = match control {
                Control::Minimize => "Minimize",
                Control::Maximize => "Maximize",
                Control::Restore => "Restore",
                Control::Close => "Close",
            };
            div()
                .id(group)
                .role(gpui::Role::Button)
                .reachable(ring)
                .aria_label(label)
                .group(group)
                .w(px(BUTTON_WIDTH))
                .h(px(height))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    match control {
                        Control::Minimize => window.minimize_window(),
                        Control::Maximize | Control::Restore => window.zoom_window(),
                        Control::Close => window.remove_window(),
                    }
                })
                .child(
                    div()
                        .size(px(CIRCLE_SIZE))
                        .rounded_full()
                        .bg(ink.opacity(REST_ALPHA))
                        .id((group, 0usize))
                        .group_hover_style(group, |style| style.bg(ink.opacity(HOVER_ALPHA)))
                        .group_active_style(group, |style| style.bg(ink.opacity(PRESSED_ALPHA)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(control, icon_ink)),
                )
                .into_any_element()
        }))
        .into_any_element()
}

/// The symbolic icon for `control` (Adwaita's window-*-symbolic, on a
/// 16-unit grid), as strokes.
fn icon(control: Control, ink: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            let origin = bounds.origin;
            let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
            let mut path = PathBuilder::stroke(px(ICON_STROKE));
            match control {
                Control::Minimize => {
                    path.move_to(at(4.5, 11.25));
                    path.line_to(at(11.5, 11.25));
                }
                Control::Maximize => rounded_square(&mut path, at, 4.25, 4.25, 11.75, 11.75, 1.5),
                Control::Restore => {
                    // The window in front, and the corner of the one behind.
                    rounded_square(&mut path, at, 4.25, 6.75, 9.25, 11.75, 1.25);
                    path.move_to(at(6.75, 4.25));
                    path.line_to(at(10.5, 4.25));
                    path.curve_to(at(11.75, 5.5), at(11.75, 4.25));
                    path.line_to(at(11.75, 9.25));
                }
                Control::Close => {
                    path.move_to(at(5., 5.));
                    path.line_to(at(11., 11.));
                    path.move_to(at(11., 5.));
                    path.line_to(at(5., 11.));
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, ink);
            }
        },
    )
    .size(px(ICON_SIZE))
}

fn rounded_square(
    path: &mut PathBuilder,
    at: impl Fn(f32, f32) -> gpui::Point<Pixels>,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) {
    path.move_to(at(left + radius, top));
    path.line_to(at(right - radius, top));
    path.curve_to(at(right, top + radius), at(right, top));
    path.line_to(at(right, bottom - radius));
    path.curve_to(at(right - radius, bottom), at(right, bottom));
    path.line_to(at(left + radius, bottom));
    path.curve_to(at(left, bottom - radius), at(left, bottom));
    path.line_to(at(left, top + radius));
    path.curve_to(at(left + radius, top), at(left, top));
    path.close();
}

/// The room the caption buttons take at the toolbar's end.
pub fn controls_width(frame: Frame, window: &Window) -> f32 {
    if !frame.client {
        return 0.;
    }
    let abilities = window.window_controls();
    let count =
        1 + usize::from(abilities.minimize) + usize::from(abilities.maximize && frame.resizable);
    count as f32 * BUTTON_WIDTH + TRAILING_PADDING
}
