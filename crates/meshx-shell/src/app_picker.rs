//! The app selector in the sidebar's bar (the C++ shell's `AppPicker`,
//! `app/window/app_picker.cc`, on `components/select.cc`): a secondary
//! Select, app-sized, showing the open app's mark and name; pressed, its
//! listbox (`components/menu.cc`'s LISTBOX look) of the workspace's apps,
//! the open one checked. Choosing one opens it in the open one's place
//! (`WorkspaceController::SwitchApp`).
//!
//! On a Mac it's AppKit's pop-up button instead (NSPopUpButton, large;
//! docs/mac-select.md): a capsule of the label's colour at 7.5%, the app's
//! image 16 at 14 in, its name 13pt after it, the up-down chevron 10.5 from
//! the end; pressed, a Mac menu over it, the open app's row on it, checked.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use crate::a11y::Reachable;
use gpui::{
    AnyElement, App, Context, FocusHandle, ImageSource, RenderImage, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, img, prelude::FluentBuilder, px,
};
use tokens::{adaptive, colors};

use crate::apps::ShellApp;
use crate::ui::{Dismiss, MenuItem, Popover, PopupAt, mac_menu};
use crate::icons;
use crate::yel::Ink;
use crate::{Chrome, Shell};

/// The selector's state.
pub struct Picker {
    open: bool,
    /// The row the keys are on.
    lit: usize,
    focus: FocusHandle,
}

impl Picker {
    pub fn new(cx: &mut Context<Shell>) -> Self {
        Self { open: false, lit: 0, focus: cx.focus_handle() }
    }
}

impl Shell {
    /// Opens or closes the listbox; it opens on the open app (bits-ui's
    /// Select), focused, so the keys move through it.
    pub(crate) fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.open {
            return self.close_picker(cx);
        }
        self.picker.open = true;
        self.picker.lit = self.current_index().unwrap_or(0);
        self.switcher_open = false;
        window.focus(&self.picker.focus, cx);
        // A layer while it's open: Escape closes it.
        let (still, shut) = (cx.weak_entity(), cx.weak_entity());
        crate::layers::opened(
            cx,
            ("app-picker", 0),
            crate::layers::Tier::Page,
            move |cx| still.upgrade().is_some_and(|shell| shell.read(cx).picker.open),
            move |_, cx| {
                let _ = shut.update(cx, |shell, cx| shell.close_picker(cx));
            },
        );
        cx.notify();
    }

    fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.picker_closed();
        cx.notify();
    }

    pub(crate) fn picker_closed(&mut self) {
        self.picker.open = false;
    }

    fn current_index(&self) -> Option<usize> {
        let current = self.current.as_deref()?;
        self.apps.iter().position(|a| a.id == current)
    }

    fn picker_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let count = self.apps.len();
        if count == 0 {
            return;
        }
        match event.keystroke.key.as_str() {
            "down" => self.picker.lit = (self.picker.lit + 1).min(count - 1),
            "up" => self.picker.lit = self.picker.lit.saturating_sub(1),
            "home" | "pageup" => self.picker.lit = 0,
            "end" | "pagedown" => self.picker.lit = count - 1,
            // Escape is the layer stack's (`layers.rs`).
            "tab" => self.picker.open = false,
            "enter" | "space" => {
                let id = self.apps[self.picker.lit.min(count - 1)].id.clone();
                return self.choose_app(&id, cx);
            }
            // Typeahead: the next app whose name starts with the letter.
            key if key.chars().count() == 1 => {
                let letter = key.to_lowercase();
                let next = (1..=count)
                    .map(|step| (self.picker.lit + step) % count)
                    .find(|&i| self.apps[i].name.to_lowercase().starts_with(&letter));
                match next {
                    Some(i) => self.picker.lit = i,
                    None => return,
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The selector, and its listbox while it's open.
    pub(crate) fn app_selector(&self, chrome: &Chrome, cx: &mut Context<Self>) -> AnyElement {
        if crate::ui::select::mac_pop_ups(chrome.traits) {
            return self.mac_app_selector(chrome, cx);
        }
        let current = self.current_index().map(|i| &self.apps[i]);
        let [_, pad_x, ..] = chrome.sides(&adaptive::app_select::PADDING);
        let height = chrome.len(&adaptive::app_select::HEIGHT, 28.);
        let muted = chrome.color(&colors::fg::MUTED);
        let label = match current {
            Some(app) => div()
                .text_color(chrome.color(&colors::fg::BUTTON_SECONDARY))
                .child(SharedString::from(app.name.clone())),
            None => div().text_color(muted).child("Select app"),
        };
        let trigger = div()
            .id("app-select")
            .role(gpui::Role::ComboBox)
            .reachable(crate::a11y::ring(chrome.traits))
            // The bar's first, with the toggle (sidebar.rs).
            .tab_index(-1)
            .aria_label("App")
            .aria_value(current.map_or_else(|| "Select app".to_string(), |app| app.name.clone()))
            .aria_expanded(self.picker.open)
            .w_full()
            .h(px(height))
            .px(px(pad_x))
            .rounded(px(chrome.len(&adaptive::app_select::RADIUS, 8.)))
            .bg(chrome.color(&colors::button::SECONDARY_BG))
            .text_size(px(chrome.len(&adaptive::app_select::TEXT_SIZE, 12.)))
            .font_weight(gpui::FontWeight::MEDIUM)
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .children(current.map(|app| leading(app, MARK, chrome, cx)))
                    .child(label.min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()),
            )
            .child(icons::icon("caret-up-down", "bold", 14., muted))
            .on_click(cx.listener(|shell, _, window, cx| shell.toggle_picker(window, cx)));
        let selector = div().relative().flex_1().min_w_0().flex().child(trigger);
        if !self.picker.open {
            return selector.into_any_element();
        }
        selector.child(gpui::deferred(self.listbox(chrome, height, cx)).priority(1)).into_any_element()
    }

    /// A Mac's: AppKit's pop-up button and its menu, in a window of its own.
    fn mac_app_selector(&self, chrome: &Chrome, cx: &mut Context<Self>) -> AnyElement {
        let current = self.current_index();
        let app = current.map(|i| &self.apps[i]);
        let height = chrome.len(&adaptive::app_select::HEIGHT, 28.);
        let dark = chrome.traits.is_dark();
        let ink = chrome.color(&colors::fg::DEFAULT);
        let pop_up = crate::ui::select::MacPopUp::of(height);
        let label = match app {
            Some(app) => div().text_color(ink).child(SharedString::from(app.name.clone())),
            None => div().text_color(chrome.color(&colors::fg::MUTED)).child("Select app"),
        };
        let radius = chrome.len(&adaptive::app_select::RADIUS, 8.);
        let trigger = crate::ui::select::mac_pop_up_button("app-select", chrome.traits, height, radius)
            .role(gpui::Role::ComboBox)
            .reachable(crate::a11y::ring(chrome.traits))
            .tab_index(-1)
            .aria_label("App")
            .aria_value(app.map_or_else(|| "Select app".to_string(), |app| app.name.clone()))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(2.))
                    .children(app.map(|app| leading(app, MAC_IMAGE, chrome, cx)))
                    .child(label.min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()),
            )
            .child(pop_up.chevrons(ink));
        let scale = chrome.scale;
        let items: Vec<MenuItem> = self
            .apps
            .iter()
            .map(|each| MenuItem {
                id: each.id.clone(),
                label: each.name.clone(),
                icon: if each.logo.is_some() { String::new() } else { each.icon.clone() },
                image: each.logo.as_deref().map(|logo| image_of(logo, MAC_IMAGE, scale, cx)),
                checked: app.is_some_and(|app| app.id == each.id),
                // The registry has only the web shell's build of it.
                note: if each.runs_here { String::new() } else { "Web only".into() },
                ..Default::default()
            })
            .collect();
        let shell = cx.weak_entity();
        let chosen = current.unwrap_or(0);
        let open: Rc<dyn Fn(PopupAt, Dismiss, &mut Window, &mut App) -> bool> = Rc::new(move |at, dismiss, window, cx| {
            let shell = shell.clone();
            let on_choose: Rc<dyn Fn(&MenuItem, &mut App)> = Rc::new(move |item, cx| {
                let id = item.id.clone();
                let _ = shell.update(cx, |shell, cx| shell.choose_app(&id, cx));
            });
            let place = mac_menu::Place::Over { chosen };
            mac_menu::open(at, place, dark, items.clone(), None, Some(on_choose), dismiss, window, cx)
        });
        let root = div().id("app-picker").relative().flex_1().min_w_0().flex();
        Popover::new("app-picker", root, trigger, true, |_| div().into_any_element()).in_window(Some(open)).into_any_element()
    }

    fn listbox(&self, chrome: &Chrome, height: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let ink = Ink(chrome.traits);
        let [top, end, bottom, start] = chrome.sides(&adaptive::menu::OPTION_PADDING);
        let row_height = adaptive::menu::OPTION_HEIGHT.px(chrome.traits);
        let text = chrome.len(&adaptive::menu::TEXT_SIZE, 14.);
        let line = ink.number("type.copy-14-leading", 1.5);
        let lit = ink.tint("menu.row-hover");
        let muted = chrome.color(&colors::fg::MUTED);
        let rows = self.apps.iter().enumerate().map(|(i, app)| {
            let chosen = self.current.as_deref() == Some(app.id.as_str());
            let id = app.id.clone();
            div()
                .id(SharedString::from(format!("app-{}", app.id)))
                .role(gpui::Role::ListBoxOption)
                .aria_label(app.name.clone())
                .aria_selected(chosen)
                .relative()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(8.))
                .pt(px(top))
                .pb(px(bottom))
                .pl(px(start))
                .pr(px(end))
                .when_some(row_height, |row, h| row.h(px(h)))
                .rounded(px(chrome.len(&adaptive::menu::ROW_RADIUS, 6.)))
                .text_size(px(text))
                .line_height(px(text * line))
                .text_color(chrome.color(&colors::fg::DEFAULT))
                .whitespace_nowrap()
                .when(i == self.picker.lit, |row| row.bg(lit))
                // The registry's apps with no build that runs here (the web
                // shell's own pages): listed, faded, and said so.
                .when(!app.runs_here, |row| row.opacity(0.6))
                .on_mouse_move(cx.listener(move |shell, _, _, cx| {
                    if shell.picker.lit != i {
                        shell.picker.lit = i;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |shell, _, _, cx| shell.choose_app(&id, cx)))
                .child(leading(app, MARK, chrome, cx))
                .child(div().flex_grow(1.).child(SharedString::from(app.name.clone())))
                // Why it's faded: the registry has only the web shell's build
                // of it (its built-in pages, or a browser bundle).
                .when(!app.runs_here, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .pl(px(12.))
                            .text_size(px(text * 0.85))
                            .text_color(muted)
                            .child("Web only"),
                    )
                })
                .when(chosen, |row| {
                    // Select.Item's indicator: the filled check at its end.
                    row.child(
                        div()
                            .absolute()
                            .right(px(8.))
                            .top_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .child(icons::icon("check-circle", "fill", 18., muted)),
                    )
                })
        });
        div()
            .absolute()
            .top(px(height + 4.))
            .left_0()
            .min_w_full()
            .flex()
            .flex_col()
            .child(
                ink.popup_surface()
                    .id("app-listbox")
                    .role(gpui::Role::ListBox)
                    .aria_label("Apps")
                    .min_w(px(128.))
                    .occlude()
                    .track_focus(&self.picker.focus)
                    .on_key_down(cx.listener(|shell, event, _, cx| shell.picker_key(event, cx)))
                    .on_mouse_down_out(cx.listener(|shell, _, _, cx| shell.close_picker(cx)))
                    .children(rows),
            )
    }
}

/// A Mac pop-up's image: AppKit's 16.
const MAC_IMAGE: f32 = 16.;
/// The web shell's mark.
const MARK: f32 = 20.;

/// An app's mark, `size` square, in the trigger and in its row: its logo,
/// else its icon.
fn leading(app: &ShellApp, size: f32, chrome: &Chrome, cx: &App) -> AnyElement {
    match &app.logo {
        Some(logo) => mark(logo, size, chrome, cx),
        None => icons::icon(&app.icon, "", 16., chrome.color(&colors::fg::MUTED)).flex_shrink_0().into_any_element(),
    }
}

/// A logo, drawn `size` square at `scale`.
fn image_of(logo: &Path, size: f32, scale: f32, cx: &App) -> ImageSource {
    match drawn_to_size(logo, (size * scale).round() as i32, cx) {
        Some(image) => image.into(),
        None => logo.to_path_buf().into(),
    }
}

/// The mark of an app (`select.cc`'s `AddMark`, Avatar variant="square"):
/// `size` square, corners at 22%; the web shell's has a hairline of the
/// foreground's 30%, a Mac's image none.
fn mark(logo: &Path, size: f32, chrome: &Chrome, cx: &App) -> AnyElement {
    let hairline = size >= MARK;
    div()
        .relative()
        .flex_shrink_0()
        .size(px(size))
        .child(img(image_of(logo, size, chrome.scale, cx)).size(px(size)).rounded(px(size * 0.22)))
        .when(hairline, |mark| {
            mark.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(size * 0.22))
                    .border_1()
                    .border_color(chrome.faded(&colors::fg::DEFAULT, 0.3)),
            )
        })
        .into_any_element()
}

/// A logo drawn `width` device pixels wide, as the C++ shell draws one: from
/// its vectors at the size it's shown. (gpui's `img` draws an SVG at its own
/// size, 196 for Mail's, and the GPU shrinking that tenfold with no mipmaps
/// leaves its edges jagged.) Each is drawn once a size; `None` when it
/// isn't an SVG that reads.
fn drawn_to_size(logo: &Path, width: i32, cx: &App) -> Option<Arc<RenderImage>> {
    thread_local! {
        static DRAWN: RefCell<HashMap<(PathBuf, i32), Option<Arc<RenderImage>>>> = RefCell::default();
    }
    if logo.extension().is_none_or(|e| !e.eq_ignore_ascii_case("svg")) || width <= 0 {
        return None;
    }
    DRAWN.with_borrow_mut(|drawn| {
        drawn
            .entry((logo.to_path_buf(), width))
            .or_insert_with(|| {
                let renderer = cx.svg_renderer();
                let bytes = std::fs::read(logo).ok()?;
                let svg = renderer.parse_svg(&bytes).ok()?;
                let size = gpui::size(gpui::DevicePixels(width), gpui::DevicePixels(width));
                renderer
                    .render_parsed(&svg, gpui::SvgSize::Size(size))
                    .inspect_err(|e| log::warn!("apps: {}: {e}", logo.display()))
                    .ok()
            })
            .clone()
    })
}
