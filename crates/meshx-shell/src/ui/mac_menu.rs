//! A Mac's menu, in a window of its own (gpui's anchored popup) and drawn as
//! AppKit draws its own on macOS 26, as `tools/mac_reference/MenuReference.m`
//! dumps one: the system's glass under it (`NSGlassEffectView`, corners 12pt
//! round), 5pt above and below the rows; a row 24pt, its title 13pt on a 16pt
//! line 4pt down, 14pt in (35pt with an icon column, its icon at 16pt); a rule
//! 11pt, 1pt drawn 5pt down, 16pt in from each side; the lit row the system's
//! selected content colour, 5pt in, 7pt round; a shortcut's modifiers ending
//! 27pt from the end and its key 22.5pt from it, white or black at 30%. As
//! wide as its widest title, rounded up, and 32pt, 21pt more with icons and
//! 46pt with shortcuts. Its titles and shortcuts' places were matched to
//! AppKit's, side by side at 2x. Its window becomes key, as AppKit's does
//! (its owner stays main, and looks active): the keyboard is its own, arrows
//! light a row, Return chooses it, Escape closes it.
//!
//! A pop-up button's menu (a Select's, `Place::Over`) is AppKit's too
//! (docs/mac-select.md): it opens over its button, 12 to its left, the
//! chosen row on the button; the chosen row's checked, in a state column
//! that moves the rest in: the check 10 in, an image 24 in, a title 24 in
//! (46 after an image).

use gpui::{
    App, Bounds, Context, FocusHandle, FontWeight, KeyDownEvent, IntoElement, MouseButton, ParentElement as _, Render, Rgba,
    SharedString, TextRun, Window, WindowBounds, WindowKind, WindowOptions, div, point, prelude::*,
    px, size,
};
use gpui::popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions};

use super::menu::OnChoose;
use super::{Dismiss, MenuItem, PopupAt};

const EDGE: f32 = 5.;
const ROW: f32 = 24.;
const RULE: f32 = 11.;
const TEXT: f32 = 13.;
const LINE: f32 = 16.;
const INSET: f32 = 14.;
const WITH_ICON: f32 = 35.;
/// Where a title's text starts in its field, as AppKit's sits.
const TEXT_PAD: f32 = 2.;
const ICON_AT: f32 = 16.;
const ICON_WIDTH: f32 = 15.;
const TRAILING: f32 = 18.;
const SHORTCUT_ROOM: f32 = 46.;
const RADIUS: f32 = 12.;
const LIT_INSET: f32 = 5.;
const LIT_RADIUS: f32 = 7.;
const HEADING: f32 = 11.;
/// A pull-down's menu, this far under its button.
const GAP: f32 = 4.;
/// With a state column: its check, an image and a title, this far in.
const CHECK_AT: f32 = 10.;
const CHECKED_IMAGE_AT: f32 = 24.;
const CHECKED_TEXT_AT: f32 = 22.;
const CHECKED_IMAGE_TEXT_AT: f32 = 44.;
const IMAGE: f32 = 16.;
/// A pop-up's menu, this far left of its button.
const OVER_LEFT: f32 = 12.;

/// Where a menu opens on its button.
#[derive(Clone, Copy)]
pub enum Place {
    /// Under it, at its start edge, or at its end (`align_end`): a pull-down's.
    Below { align_end: bool },
    /// Over it, the `chosen` row on it: a pop-up button's (a Select's).
    Over { chosen: usize },
}

/// The characters a shortcut's modifiers are drawn with.
const MODIFIERS: &str = "⌃⌥⇧⌘";

/// Opens `items` as a Mac menu on `at`'s root, `place`d, closed when
/// `dismiss` says so; choosing a row closes it and does `on_choose`.
/// Whether it opened.
pub fn open(
    at: PopupAt,
    place: Place,
    dark: bool,
    items: Vec<MenuItem>,
    heading: Option<String>,
    on_choose: Option<OnChoose>,
    dismiss: Dismiss,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let icons = items.iter().any(|item| !item.separator && (!item.icon.is_empty() || item.image.is_some()));
    let shortcuts = items.iter().any(|item| !item.separator && !item.shortcut.is_empty());
    let checks = items.iter().any(|item| item.checked);
    let text_at = text_at(checks, icons);
    let text_width = {
        // Shaped as it's drawn (a sum of advances comes out short).
        let system = window.text_system().clone();
        let width = |text: &str| -> f32 {
            let run = TextRun { len: text.len(), font: gpui::font(".SystemUIFont"), ..Default::default() };
            f32::from(system.shape_line(SharedString::from(text.to_string()), px(TEXT), &[run]).width)
        };
        items
            .iter()
            .filter(|item| !item.separator)
            .map(|item| {
                let extra: f32 =
                    item.shortcut.chars().filter(|c| MODIFIERS.contains(*c)).skip(1).map(|c| width(&c.to_string())).sum();
                width(title(item)) + extra
            })
            .fold(0., f32::max)
    };
    let note_width = {
        let system = window.text_system().clone();
        items
            .iter()
            .filter(|item| !item.note.is_empty())
            .map(|item| {
                let run = TextRun { len: item.note.len(), font: gpui::font(".SystemUIFont"), ..Default::default() };
                f32::from(system.shape_line(SharedString::from(item.note.clone()), px(TEXT), &[run]).width) + NOTE_GAP
            })
            .fold(0., f32::max)
    };
    let width = (text_width.ceil()
        + text_at
        - TEXT_PAD
        + TRAILING
        + note_width.ceil()
        + if shortcuts { SHORTCUT_ROOM } else { 0. })
    .max(f32::from(at.anchor.size.width));
    let height = EDGE * 2.
        + heading.iter().map(|_| ROW).sum::<f32>()
        + items.iter().map(|item| if item.separator { RULE } else { ROW }).sum::<f32>();

    let (anchor, gravity, offset) = match place {
        Place::Below { align_end: true } => (PopupAnchor::BottomRight, PopupGravity::BottomLeft, point(px(0.), px(GAP))),
        Place::Below { align_end: false } => (PopupAnchor::BottomLeft, PopupGravity::BottomRight, point(px(0.), px(GAP))),
        Place::Over { chosen } => {
            let above: f32 = EDGE
                + heading.iter().map(|_| ROW).sum::<f32>()
                + items.iter().take(chosen).map(|item| if item.separator { RULE } else { ROW }).sum::<f32>();
            (PopupAnchor::TopLeft, PopupGravity::BottomRight, point(px(-OVER_LEFT), px(-above)))
        }
    };
    let placement = PopupOptions::new(at.parent, at.anchor)
        .anchor(anchor)
        .gravity(gravity)
        .offset(offset)
        .constraint_adjustment(
            PopupConstraintAdjustment::FLIP_Y | PopupConstraintAdjustment::SLIDE_X | PopupConstraintAdjustment::SLIDE_Y,
        )
        .glass_radius(Some(px(RADIUS)))
        .dark(Some(dark));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(width), px(height))))),
        titlebar: None,
        focus: true,
        show: true,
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
            // Closed as its popover closes, by whatever closes it.
            cx.observe_in(dismiss.state(), window, |_, open, window, cx| {
                if !*open.read(cx) {
                    window.remove_window();
                }
            })
            .detach();
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let lit = match place {
                Place::Over { chosen } => Some(chosen),
                Place::Below { .. } => None,
            };
            MacMenu { items, heading, on_choose, dismiss, lit, dark, checks, text_at, width, accent: lit_color(dark), focus }
        })
    });
    match opened {
        Ok(_) => true,
        Err(error) => {
            log::warn!("menu: no window of its own ({error}); drawn in its owner's");
            false
        }
    }
}

/// Where a row's title starts: after the state column, and an icon's.
fn text_at(checks: bool, icons: bool) -> f32 {
    TEXT_PAD
        + match (checks, icons) {
            (false, false) => INSET,
            (false, true) => WITH_ICON,
            (true, false) => CHECKED_TEXT_AT,
            (true, true) => CHECKED_IMAGE_TEXT_AT,
        }
}

/// A note before a row's end, this far after its title.
const NOTE_GAP: f32 = 24.;

fn title(item: &MenuItem) -> &str {
    if item.label.is_empty() { &item.id } else { &item.label }
}

struct MacMenu {
    items: Vec<MenuItem>,
    heading: Option<String>,
    on_choose: Option<OnChoose>,
    dismiss: Dismiss,
    lit: Option<usize>,
    dark: bool,
    checks: bool,
    text_at: f32,
    width: f32,
    accent: Rgba,
    focus: FocusHandle,
}

impl MacMenu {
    /// Closes the menu and does `on_choose` with `item`. (Its popover
    /// closing removes its window.)
    fn choose(&mut self, item: MenuItem, _: &mut Window, cx: &mut Context<Self>) {
        self.dismiss.dismiss(cx);
        if let Some(on_choose) = &self.on_choose {
            on_choose(&item, cx);
        }
    }

    /// The next row to light going `down` (or up) from the lit one, past
    /// rules and disabled rows; from none, the first (or last).
    fn step(&self, down: bool) -> Option<usize> {
        let usable = |i: &usize| !self.items[*i].separator && !self.items[*i].disabled;
        let count = self.items.len();
        match (self.lit, down) {
            (None, true) => (0..count).find(usable),
            (None, false) => (0..count).rev().find(usable),
            (Some(lit), true) => (lit + 1..count).find(usable).or(Some(lit)),
            (Some(lit), false) => (0..lit).rev().find(usable).or(Some(lit)),
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss.dismiss(cx),
            "down" | "up" => {
                let lit = self.step(event.keystroke.key == "down");
                if lit != self.lit {
                    self.lit = lit;
                    cx.notify();
                }
            }
            "enter" | "space" => {
                if let Some(item) = self.lit.map(|lit| self.items[lit].clone()) {
                    self.choose(item, window, cx);
                }
            }
            _ => {}
        }
    }
}

/// White or black at `alpha`, as the dark or light appearance's label colours.
fn label(dark: bool, alpha: f32) -> Rgba {
    let v = if dark { 1. } else { 0. };
    Rgba::new(v, v, v, alpha)
}

impl Render for MacMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = self.dark;
        // NSColor's labelColor, secondaryLabelColor, tertiaryLabelColor and
        // separatorColor.
        let (primary, secondary, tertiary, rule) = if dark {
            (label(true, 0.85), label(true, 0.55), label(true, 0.25), label(true, 0.1))
        } else {
            (label(false, 0.85), label(false, 0.5), label(false, 0.26), label(false, 0.1))
        };
        let shortcut = label(dark, 0.3);
        let white = label(true, 1.);
        let width = self.width;
        let (text_at, checks) = (self.text_at, self.checks);
        let mut rows = Vec::new();
        if let Some(heading) = &self.heading {
            rows.push(
                div()
                    .flex_none()
                    .h(px(ROW))
                    .pl(px(INSET))
                    .pt(px(7.))
                    .text_size(px(HEADING))
                    .line_height(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(secondary)
                    .child(SharedString::from(heading.clone()))
                    .into_any_element(),
            );
        }
        for (i, item) in self.items.iter().enumerate() {
            if item.separator {
                rows.push(
                    div()
                        .flex_none()
                        .h(px(RULE))
                        .pt(px(5.))
                        .px(px(16.))
                        .child(div().h(px(1.)).bg(rule))
                        .into_any_element(),
                );
                continue;
            }
            let lit = self.lit == Some(i) && !item.disabled;
            let ink = if item.disabled {
                tertiary
            } else if lit {
                white
            } else {
                primary
            };
            let destructive = item.variant == "destructive" && !lit && !item.disabled;
            let ink = if destructive { Rgba::new(1., 0.271, 0.227, 1.) } else { ink };
            let quiet = if lit { white } else { shortcut };
            let (mods, key): (String, String) = item.shortcut.chars().partition(|c| MODIFIERS.contains(*c));
            let row = div()
                .id(("menu-row", i))
                .role(gpui::Role::MenuItem)
                .aria_label(title(item).to_string())
                .when(item.disabled, |row| row.aria_disabled(true))
                .relative()
                .flex_none()
                .h(px(ROW))
                .text_size(px(TEXT))
                .line_height(px(LINE))
                .when(lit, |row| {
                    row.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(LIT_INSET))
                            .right(px(LIT_INSET))
                            .rounded(px(LIT_RADIUS))
                            .bg(self.accent),
                    )
                })
                .when(item.checked, |row| {
                    row.child(
                        div()
                            .absolute()
                            .top(px((ROW - LINE) / 2.))
                            .left(px(CHECK_AT))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child("✓"),
                    )
                })
                .when_some(item.image.clone(), |row, image| {
                    row.child(
                        gpui::img(image)
                            .absolute()
                            .top(px((ROW - IMAGE) / 2.))
                            .left(px(if checks { CHECKED_IMAGE_AT } else { ICON_AT }))
                            .size(px(IMAGE))
                            .rounded(px(IMAGE * 0.22)),
                    )
                })
                .when(item.image.is_none() && !item.icon.is_empty(), |row| {
                    row.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(if checks { CHECKED_IMAGE_AT } else { ICON_AT }))
                            .w(px(if checks { IMAGE } else { ICON_WIDTH }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(crate::icons::icon(&item.icon, "", 15., ink)),
                    )
                })
                .when(!item.note.is_empty(), |row| {
                    row.child(
                        div()
                            .absolute()
                            .top(px((ROW - LINE) / 2.))
                            .right(px(TRAILING))
                            .whitespace_nowrap()
                            .text_color(quiet)
                            .child(SharedString::from(item.note.clone())),
                    )
                })
                .child(
                    div()
                        .absolute()
                        .top(px((ROW - LINE) / 2.))
                        .left(px(text_at))
                        .whitespace_nowrap()
                        .text_color(ink)
                        .child(SharedString::from(title(item).to_string())),
                )
                .when(!key.is_empty(), |row| {
                    row.child(
                        div()
                            .absolute()
                            .top(px((ROW - LINE) / 2.))
                            .right(px(26.))
                            .whitespace_nowrap()
                            .text_color(quiet)
                            .child(SharedString::from(mods)),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px((ROW - LINE) / 2.))
                            .left(px(width - 23.))
                            .whitespace_nowrap()
                            .text_color(quiet)
                            .child(SharedString::from(key)),
                    )
                });
            let row = if item.disabled {
                row
            } else {
                let chosen = item.clone();
                row.on_hover(cx.listener(move |menu, hovered: &bool, _, cx| {
                    let lit = if *hovered { Some(i) } else { menu.lit.filter(|lit| *lit != i) };
                    if lit != menu.lit {
                        menu.lit = lit;
                        cx.notify();
                    }
                }))
                // Chosen as the button comes up, as AppKit chooses.
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |menu, _, window, cx| menu.choose(chosen.clone(), window, cx)),
                )
            };
            rows.push(row.into_any_element());
        }
        div()
            .id("menu")
            .role(gpui::Role::Menu)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .py(px(EDGE))
            .font_family(".SystemUIFont")
            .children(rows)
    }
}

/// What lights a row: the system's selected content colour
/// (`NSColor.selectedContentBackgroundColor`, the accent made for a
/// selection), in the menu's appearance, as AppKit's menus light one.
#[cfg(target_os = "macos")]
fn lit_color(dark: bool) -> Rgba {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    let fallback = Rgba::new(0., 0.345, 0.816, 1.);
    // SAFETY: AppKit's class methods and NSColor's component getters, on a
    // colour converted to sRGB (nil checked); the current appearance is put
    // back as it was.
    unsafe {
        let name = if dark { c"NSAppearanceNameDarkAqua" } else { c"NSAppearanceNameAqua" };
        let name: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: name.as_ptr()];
        let appearance: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: name];
        let was: *mut AnyObject = msg_send![class!(NSAppearance), currentAppearance];
        let _: () = msg_send![class!(NSAppearance), setCurrentAppearance: appearance];
        let color: *mut AnyObject = msg_send![class!(NSColor), selectedContentBackgroundColor];
        let space: *mut AnyObject = msg_send![class!(NSColorSpace), sRGBColorSpace];
        let srgb: *mut AnyObject = msg_send![color, colorUsingColorSpace: space];
        let lit = if srgb.is_null() {
            fallback
        } else {
            let r: f64 = msg_send![srgb, redComponent];
            let g: f64 = msg_send![srgb, greenComponent];
            let b: f64 = msg_send![srgb, blueComponent];
            Rgba::new(r as f32, g as f32, b as f32, 1.)
        };
        let _: () = msg_send![class!(NSAppearance), setCurrentAppearance: was];
        lit
    }
}

#[cfg(not(target_os = "macos"))]
fn lit_color(_: bool) -> Rgba {
    Rgba::new(0., 0.345, 0.816, 1.)
}
