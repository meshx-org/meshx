//! A trigger that opens a popup: a Select's listbox, a menu.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, Div, ElementId, Entity, IntoElement, ParentElement as _,
    Pixels, RenderOnce, Stateful, Window, canvas, prelude::*,
};

use crate::layers::{self, Tier};

/// What opens a popover: told whether it's open, and what to do when
/// pressed.
pub trait Trigger: IntoElement + 'static {
    fn toggles(self, expanded: bool, toggle: impl Fn(&mut Window, &mut App) + 'static) -> Self;
}

impl Trigger for Stateful<Div> {
    fn toggles(self, expanded: bool, toggle: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.aria_expanded(expanded).on_click(move |_, window, cx| toggle(window, cx))
    }
}

/// Closes the popover it came from: what its rows, and a press outside it,
/// call.
#[derive(Clone)]
pub struct Dismiss(Entity<bool>);

impl Dismiss {
    /// Whether it's open, as a popup in a window of its own watches.
    pub fn state(&self) -> &Entity<bool> {
        &self.0
    }

    pub fn dismiss(&self, cx: &mut App) {
        self.0.update(cx, |open, cx| {
            if *open {
                *open = false;
                cx.notify();
            }
        });
    }
}

/// Where a popup in a window of its own goes: its owner's window, and the
/// popover's root in it (the window's coordinates).
#[derive(Clone, Copy, Debug)]
pub struct PopupAt {
    pub parent: AnyWindowHandle,
    pub anchor: Bounds<Pixels>,
}

/// Opens a popover's popup in a window of its own (gpui's anchored popup),
/// closed when `Dismiss` says so; whether it did.
pub type OpenWindow = Rc<dyn Fn(PopupAt, Dismiss, &mut Window, &mut App) -> bool>;

/// A trigger that opens a popup (a Select's listbox, a menu): pressed, it
/// opens or closes it. The popup is drawn after the trigger, in the root,
/// or, `in_window`, in a window of its own, past the owner's edges (a Mac's
/// menus).
#[derive(IntoElement)]
pub struct Popover<T: Trigger> {
    key: ElementId,
    root: Stateful<Div>,
    trigger: T,
    enabled: bool,
    popup: Box<dyn FnOnce(Dismiss) -> AnyElement>,
    window: Option<OpenWindow>,
}

impl<T: Trigger> Popover<T> {
    /// `key` tells it from its siblings (the yel node's id does); `root`
    /// holds the trigger and, while open, the popup `popup` builds. A
    /// popover that isn't `enabled` doesn't open.
    pub fn new(
        key: impl Into<ElementId>,
        root: Stateful<Div>,
        trigger: T,
        enabled: bool,
        popup: impl FnOnce(Dismiss) -> AnyElement + 'static,
    ) -> Self {
        Self { key: key.into(), root, trigger, enabled, popup: Box::new(popup), window: None }
    }

    /// Opens the popup with `open` instead, in a window of its own.
    pub fn in_window(mut self, open: Option<OpenWindow>) -> Self {
        self.window = open;
        self
    }
}

impl<T: Trigger> RenderOnce for Popover<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let seen = ElementId::NamedChild(std::sync::Arc::new(self.key.clone()), "active".into());
        let open = window.use_keyed_state(self.key, cx, |_, _| false);
        let shown = self.enabled && *open.read(cx);
        // The root's bounds, as last laid out: where a popup in a window of
        // its own is placed.
        let at = Rc::new(Cell::new(Bounds::default()));
        let parent = window.window_handle();
        let in_window = self.window.clone();
        let trigger = if self.enabled {
            let toggle = open.clone();
            let at = at.clone();
            self.trigger.toggles(shown, move |window, cx| {
                let opened = toggle.update(cx, |open, cx| {
                    *open = !*open;
                    cx.notify();
                    *open
                });
                if opened && let Some(open_window) = &in_window {
                    let place = PopupAt { parent, anchor: at.get() };
                    if !open_window(place, Dismiss(toggle.clone()), window, cx) {
                        Dismiss(toggle.clone()).dismiss(cx);
                        return;
                    }
                }
                // A layer, for Escape. One no longer drawn has had its state
                // dropped, and is closed.
                if opened {
                    let (open, shut) = (toggle.downgrade(), Dismiss(toggle.clone()));
                    let key = ("popover", toggle.entity_id().as_u64());
                    layers::opened(
                        cx,
                        key,
                        Tier::Page,
                        move |cx| open.upgrade().is_some_and(|open| *open.read(cx)),
                        move |_, cx| shut.dismiss(cx),
                    );
                }
            })
        } else {
            self.trigger
        };
        let root = self.root.child(trigger);
        let Some(_) = self.window else {
            return if shown { root.child((self.popup)(Dismiss(open))) } else { root };
        };
        let root = root.child(
            canvas(move |bounds, _, _| at.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full(),
        );
        if !shown {
            return root;
        }
        // Open in its own window: a press anywhere else in this one, or this
        // window going to the back, closes it, as AppKit's menus close.
        let dismiss = Dismiss(open);
        let active = window.is_window_active();
        let was_active = window.use_keyed_state(seen, cx, |_, _| active);
        if *was_active.read(cx) != active {
            let dismiss = dismiss.clone();
            cx.defer(move |cx| {
                was_active.update(cx, |was, _| *was = active);
                if !active {
                    dismiss.dismiss(cx);
                }
            });
        }
        root.on_mouse_down_out(move |_, _, cx| dismiss.dismiss(cx))
    }
}


/// Where a panel hangs from its trigger: its start edge, its middle, its
/// end edge.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

impl Align {
    pub fn named(name: Option<&str>) -> Self {
        match name {
            Some("center") => Self::Center,
            Some("end") => Self::End,
            _ => Self::Start,
        }
    }
}

/// An open popover's panel (the web shell's `widgets/popover.svelte`, the
/// library's floating surface as a menu's: overlay fill, a ring, a lifted
/// shadow, 4 under its trigger), holding `content` as it is, its controls
/// keeping their own roles and keys. A press outside it closes it, as
/// Escape does (its layer). Unless it `keep`s, a press inside does too, after
/// what was pressed has had it: a panel of settings changed one after
/// another keeps.
pub fn panel(
    ink: &crate::yel::Ink,
    align: Align,
    keep: bool,
    title: Option<String>,
    content: Vec<AnyElement>,
    dismiss: Dismiss,
) -> AnyElement {
    use gpui::{div, px, relative};
    let anchor = div().absolute().top(relative(1.)).pt(px(4.)).flex().flex_row();
    let anchor = match align {
        Align::Start => anchor.left_0(),
        Align::End => anchor.right_0(),
        Align::Center => anchor.left_0().right_0().justify_center(),
    };
    let (outside, inside) = (dismiss.clone(), dismiss);
    // On a Mac, glass where the look's menus have it (`menu.glass`), toned
    // as NSPopover's: what's behind it shows through, its colour kept.
    let glass = crate::look::glass(ink.0, 0., &tokens::adaptive::menu::GLASS)
        .map(|glass| glass.tone(gpui::GlassTone::MacPopover));
    // As wide as what it holds, up to Linear's display panel's 340: a row
    // that wraps (a panel's chips) wraps there.
    let surface = ink
        .popup_surface()
        .id("popover")
        .role(gpui::Role::Dialog)
        .when_some(title, |el, title| el.aria_label(title))
        .when_some(glass, |el, glass| el.glass(glass))
        .min_w(px(240.))
        .max_w(px(340.))
        // A panel of settings is set in further than a menu's rows: its
        // labels 12 from its edge, as AppKit's popovers keep theirs.
        .p(px(8.))
        .occlude()
        .on_mouse_down_out(move |_, _, cx| outside.dismiss(cx))
        .when(!keep, |el| el.on_click(move |_, _, cx| inside.dismiss(cx)))
        .children(content);
    gpui::deferred(anchor.child(surface)).priority(1).into_any_element()
}

/// What a panel in a window of its own holds, drawn afresh each frame.
pub type PanelContent = Rc<dyn Fn(&mut Window, &mut App) -> Vec<AnyElement>>;

/// The panel's corners in a window of its own: AppKit's menus' glass's.
const PANEL_RADIUS: f32 = 12.;
/// Under its trigger, as in its owner's window.
const PANEL_GAP: f32 = 4.;
/// Its widest (Linear's display panel's) and its narrowest.
const PANEL_MAX: f32 = 340.;
const PANEL_MIN: f32 = 240.;

/// Opens a panel (`panel`, as a Mac has it) in a window of its own, as
/// AppKit's popovers are: past its owner's edges, on the system's glass
/// (gpui's anchored popup, `NSGlassEffectView` under it), hung from `at`'s
/// `align` edge 4 under it. It opens at its widest, lays out what
/// `content` draws, then takes that size, still on its trigger. Escape
/// closes it, and so does a press inside unless it `keep`s; whether it
/// opened.
#[allow(clippy::too_many_arguments)]
pub fn open_panel(
    at: PopupAt,
    align: Align,
    dark: bool,
    keep: bool,
    title: Option<String>,
    fg: gpui::Rgba,
    content: PanelContent,
    dismiss: Dismiss,
    cx: &mut App,
) -> bool {
    use gpui::popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions};
    use gpui::{WindowBounds, WindowKind, WindowOptions, point, px, size};
    let (anchor, gravity) = match align {
        Align::Start => (PopupAnchor::BottomLeft, PopupGravity::BottomRight),
        Align::End => (PopupAnchor::BottomRight, PopupGravity::BottomLeft),
        Align::Center => (PopupAnchor::Bottom, PopupGravity::Bottom),
    };
    let placement = PopupOptions::new(at.parent, at.anchor)
        .anchor(anchor)
        .gravity(gravity)
        .offset(point(px(0.), px(PANEL_GAP)))
        .constraint_adjustment(
            PopupConstraintAdjustment::FLIP_Y | PopupConstraintAdjustment::SLIDE_X | PopupConstraintAdjustment::SLIDE_Y,
        )
        .glass_radius(Some(px(PANEL_RADIUS)))
        .dark(Some(dark));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(PANEL_MAX), px(320.))))),
        titlebar: None,
        focus: true,
        // Shown once it has its own size (`PanelWindow`), so it doesn't
        // jump from its guess.
        show: false,
        kind: WindowKind::AnchoredPopup(placement),
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        #[cfg(target_os = "macos")]
        macos_window_background: gpui::MacosWindowBackground::Transparent,
        ..Default::default()
    };
    let opened = cx.open_window(options, move |window, cx| {
        cx.new(|cx| {
            cx.observe_in(dismiss.state(), window, |_, open, window, cx| {
                if !*open.read(cx) {
                    window.remove_window();
                }
            })
            .detach();
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            PanelWindow { content, dismiss, keep, title, fg, focus, shown: Rc::new(Cell::new(false)) }
        })
    });
    match opened {
        Ok(_) => true,
        Err(error) => {
            log::warn!("popover: no window of its own ({error})");
            false
        }
    }
}

/// A panel's own window: what it holds, laid out at its own size, which
/// the window then takes.
struct PanelWindow {
    content: PanelContent,
    dismiss: Dismiss,
    keep: bool,
    title: Option<String>,
    fg: gpui::Rgba,
    focus: gpui::FocusHandle,
    /// Whether it's been shown, at its own size.
    shown: Rc<Cell<bool>>,
}

impl gpui::Render for PanelWindow {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        use gpui::{div, px};
        let content = (self.content)(window, cx);
        let (escape, inside) = (self.dismiss.clone(), self.dismiss.clone());
        let shown = self.shown.clone();
        // Free of the window's size (absolute, from its corner), so it lays
        // out at its own; then the window takes that.
        let body = div()
            .id("popover")
            .role(gpui::Role::Dialog)
            .when_some(self.title.clone(), |el, title| el.aria_label(title))
            .absolute()
            .top_0()
            .left_0()
            .flex()
            .flex_col()
            .min_w(px(PANEL_MIN))
            .max_w(px(PANEL_MAX))
            // Set in as in its owner's window: its rows' labels 12 from
            // the edge, as AppKit's popovers keep theirs.
            .p(px(8.))
            .when(!self.keep, |el| el.on_click(move |_, _, cx| inside.dismiss(cx)))
            .children(content)
            .child(
                canvas(
                    move |bounds, window, _| {
                        let want = bounds.size.map(|v| v.ceil());
                        let has = window.viewport_size();
                        if (want.width - has.width).abs() > gpui::px(0.5) || (want.height - has.height).abs() > gpui::px(0.5) {
                            window.resize(want);
                        }
                        // Shown after it's taken that size (in turn).
                        if !shown.replace(true) {
                            window.activate();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        div()
            .id("panel-window")
            .track_focus(&self.focus)
            .size_full()
            .text_color(self.fg)
            .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    escape.dismiss(cx);
                }
            })
            .child(body)
    }
}
