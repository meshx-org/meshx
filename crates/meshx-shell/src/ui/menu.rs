//! Menus (`components/menu.cc`, `menu_button.cc`, `action_menu.cc`).

use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, ElementId, IntoElement, ParentElement as _, RenderOnce, Rgba,
    SharedString, Stateful, Window, div, prelude::*, px, relative,
};
use tokens::Traits;

use super::popover::OpenWindow;
use super::{Button, Dismiss, OnClick, Over, Popover, Square, put_over, takes_over_and_children, variant_ink};
use crate::a11y::Reachable;
use crate::yel::{Ink, faded};

/// One of a menu's items.
#[derive(serde::Deserialize, Default, Clone)]
#[serde(default)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub shortcut: String,
    pub to: String,
    pub variant: String,
    pub disabled: bool,
    pub separator: bool,
    /// The shell's own, not a yel node's: checked (a Mac menu's state
    /// column), an image in the icon's place, and a quiet note at its end.
    #[serde(skip)]
    pub checked: bool,
    #[serde(skip)]
    pub image: Option<gpui::ImageSource>,
    #[serde(skip)]
    pub note: String,
}

/// What choosing a row does: told the row.
pub type OnChoose = Rc<dyn Fn(&MenuItem, &mut App)>;

/// A menu button: `trigger` (a Button) in `root`; pressed, a menu under it
/// at its start edge (or its end, `align_end`): the `heading` and a rule,
/// then `items`. Choosing a row closes it and does `on_choose`.
#[derive(IntoElement)]
pub struct Menu {
    key: ElementId,
    root: Stateful<Div>,
    traits: Traits,
    trigger: Button,
    items: Vec<MenuItem>,
    heading: Option<String>,
    align_end: bool,
    on_choose: Option<OnChoose>,
}

impl Menu {
    pub fn new(
        key: impl Into<ElementId>,
        root: Stateful<Div>,
        traits: Traits,
        trigger: Button,
        items: Vec<MenuItem>,
    ) -> Self {
        Self {
            key: key.into(),
            root,
            traits,
            trigger,
            items,
            heading: None,
            align_end: false,
            on_choose: None,
        }
    }

    pub fn heading(mut self, heading: Option<impl Into<String>>) -> Self {
        self.heading = heading.map(Into::into).filter(|h: &String| !h.is_empty());
        self
    }

    pub fn align_end(mut self, align_end: bool) -> Self {
        self.align_end = align_end;
        self
    }

    pub fn on_choose(mut self, on_choose: impl Fn(&MenuItem, &mut App) + 'static) -> Self {
        self.on_choose = Some(Rc::new(on_choose));
        self
    }
}

impl RenderOnce for Menu {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let live = self.trigger.enabled();
        let (traits, items, heading, align_end, on_choose) =
            (self.traits, self.items, self.heading, self.align_end, self.on_choose);
        let root = self.root.relative().flex().flex_none();
        let in_window = in_window(&traits, &items, heading.as_deref(), align_end, on_choose.clone());
        Popover::new(self.key, root, self.trigger, live, move |dismiss| {
            menu_list(&Ink(&traits), &items, heading.as_deref(), align_end, on_choose, dismiss)
        })
        .in_window(in_window)
    }
}

/// On a Mac, a menu in a window of its own, past its owner's edges and drawn
/// as AppKit's are (`mac_menu`).
fn in_window(
    traits: &Traits,
    items: &[MenuItem],
    heading: Option<&str>,
    align_end: bool,
    on_choose: Option<OnChoose>,
) -> Option<OpenWindow> {
    if !cfg!(target_os = "macos") || !traits.has(tokens::LookLayer::Macos) {
        return None;
    }
    let (dark, items, heading) = (traits.is_dark(), items.to_vec(), heading.map(str::to_string));
    Some(std::rc::Rc::new(move |at, dismiss, window: &mut Window, cx: &mut App| {
        let place = super::mac_menu::Place::Below { align_end };
        super::mac_menu::open(at, place, dark, items.clone(), heading.clone(), on_choose.clone(), dismiss, window, cx)
    }))
}

/// An app's actions on a wide window, as the web shell draws them
/// (`widgets/action-menu.svelte`): a button group across its room, the main
/// action (its children its face, `on_click` its press), a rule, and a
/// caret that opens the rest, `items`, in a menu at its end. Each half is a
/// Button, square where they meet. (A phone's FAB menu isn't here.)
#[derive(IntoElement)]
pub struct ActionMenu {
    key: ElementId,
    base: Stateful<Div>,
    traits: Traits,
    items: Vec<MenuItem>,
    variant: SharedString,
    size: SharedString,
    disabled: bool,
    ink: Option<Rgba>,
    in_bar: bool,
    label: SharedString,
    on_click: Option<OnClick>,
    on_choose: Option<OnChoose>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl ActionMenu {
    pub fn new(key: impl Into<ElementId>, base: Stateful<Div>, traits: Traits, items: Vec<MenuItem>) -> Self {
        Self {
            key: key.into(),
            base,
            traits,
            items,
            variant: "accent".into(),
            size: "sm".into(),
            disabled: false,
            ink: None,
            in_bar: false,
            label: "More actions".into(),
            on_click: None,
            on_choose: None,
            children: Vec::new(),
            over: None,
        }
    }

    pub fn variant(mut self, variant: impl Into<SharedString>) -> Self {
        self.variant = variant.into();
        self
    }

    pub fn size(mut self, size: impl Into<SharedString>) -> Self {
        self.size = size.into();
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// The main action's ink, when not its variant's.
    pub fn ink(mut self, ink: Rgba) -> Self {
        self.ink = Some(ink);
        self
    }

    pub fn in_bar(mut self, in_bar: bool) -> Self {
        self.in_bar = in_bar;
        self
    }

    /// The caret's name, said to a screen reader.
    pub fn label(mut self, label: Option<impl Into<SharedString>>) -> Self {
        if let Some(label) = label.map(Into::into).filter(|l: &SharedString| !l.is_empty()) {
            self.label = label;
        }
        self
    }

    pub fn on_click(mut self, on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(on_click));
        self
    }

    pub fn on_choose(mut self, on_choose: impl Fn(&MenuItem, &mut App) + 'static) -> Self {
        self.on_choose = Some(Rc::new(on_choose));
        self
    }
}

takes_over_and_children!(ActionMenu);

impl RenderOnce for ActionMenu {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let more = !self.items.is_empty();
        let face = Button::new(div().id("action-main"), self.traits)
            .variant(self.variant.clone())
            .size(self.size)
            .disabled(self.disabled)
            .in_bar(self.in_bar)
            .square(Square { start: false, end: more, vertical: false })
            .children(self.children)
            .over(|e| e.role(gpui::Role::Button).flex_grow(1.).flex_shrink(1.).min_w_0());
        let face = match self.ink {
            Some(color) => face.ink(color),
            None => face,
        };
        let face = match self.on_click {
            Some(handler) if face.enabled() => face.on_click(handler),
            _ => face,
        };
        // ButtonGroup.Root `w-full`, its buttons stretched to one height.
        let el = self.base.relative().role(gpui::Role::Group).w_full().flex().flex_row().items_stretch();
        let el = put_over(el, self.over).child(face);
        if !more {
            return el.into_any_element();
        }
        let caret_ink = variant_ink(&ink, &self.variant, false);
        let (ring, label) = (ink.color("border.focus-ring"), self.label);
        let caret = Button::new(div().id("action-caret"), self.traits)
            .variant(self.variant)
            .size("icon-sm")
            .ink(caret_ink)
            .in_bar(self.in_bar)
            .square(Square { start: true, end: false, vertical: false })
            .child(crate::icons::icon("caret-down", "", 16., caret_ink))
            .over(move |e| e.role(gpui::Role::Button).reachable(ring).aria_label(label));
        // ButtonGroup.Separator: `w-px self-stretch bg-border
        // dark:bg-(--input-border)`.
        let rule = div()
            .w(px(1.))
            .flex_none()
            .bg(ink.color(if self.traits.is_dark() { "border.input" } else { "border.default" }));
        let (traits, items, on_choose) = (self.traits, self.items, self.on_choose);
        let in_window = in_window(&traits, &items, None, true, on_choose.clone());
        Popover::new(self.key, el.child(rule), caret, true, move |dismiss| {
            menu_list(&Ink(&traits), &items, None, true, on_choose, dismiss)
        })
        .in_window(in_window)
        .into_any_element()
    }
}

/// An open menu's list (`menu.cc`), under its owner: at least 176px or the
/// owner's width, at its end edge when `align_end`; the `heading` and a
/// rule, then `items`. Choosing a row closes it and does `on_choose`, as a
/// press outside closes it.
fn menu_list(
    ink: &Ink,
    items: &[MenuItem],
    heading: Option<&str>,
    align_end: bool,
    on_choose: Option<OnChoose>,
    dismiss: Dismiss,
) -> AnyElement {
    let rule = || {
        // DropdownMenu.Separator: `bg-border -mx-1 my-1 h-px`.
        let margin = tokens::find_adaptive("menu.separator-margin")
            .map(|t| t.resolve(ink.0).items(ink.0))
            .unwrap_or_default();
        let at = |i: usize, d: f32| margin.get(i).and_then(|v| v.px(ink.0)).unwrap_or(d);
        div()
            .flex_none()
            .h(px(1.))
            .my(px(at(0, 4.)))
            .mx(px(at(1, -4.)))
            .bg(ink.tint("menu.separator"))
            .into_any_element()
    };
    let mut rows: Vec<AnyElement> = Vec::new();
    if let Some(heading) = heading.filter(|h| !h.is_empty()) {
        // DropdownMenu.Label: `text-heading-14 px-2 py-1.5`.
        rows.push(
            ink.type_role(div().id("heading"), "heading-14")
                .flex_none()
                .px(px(8.))
                .py(px(6.))
                .child(SharedString::from(heading.to_string()))
                .into_any_element(),
        );
        rows.push(rule());
    }
    // DropdownMenu.Item `h-8 px-2 gap-2 rounded-button text-copy-14`.
    let pad = tokens::find_adaptive("menu.row-padding")
        .map(|t| t.resolve(ink.0).items(ink.0))
        .unwrap_or_default();
    let pad_at = |i: usize, d: f32| pad.get(i).and_then(|v| v.px(ink.0)).unwrap_or(d);
    let (pad_y, pad_x) = (pad_at(0, 0.), pad_at(1, 8.));
    let text = ink.px("menu.text-size", 14.);
    let leading = ink.number("type.copy-14-leading", 1.5);
    let danger = ink.color("color.danger");
    let muted = ink.color("fg.muted");
    let dark = ink.0.is_dark();
    for (i, item) in items.iter().enumerate() {
        if item.separator {
            rows.push(rule());
            continue;
        }
        let destructive = item.variant == "destructive";
        let color = if item.disabled {
            faded(ink.color("fg.default"), 0.55)
        } else if destructive {
            danger
        } else {
            ink.color("fg.default")
        };
        let lit = if destructive {
            faded(danger, if dark { 0.2 } else { 0.1 })
        } else {
            ink.tint("menu.row-hover")
        };
        let label = if item.label.is_empty() { &item.id } else { &item.label };
        let row = div()
            .id(("item", i))
            .role(gpui::Role::MenuItem)
            .when(!item.disabled, |row| row.reachable(ink.color("border.focus-ring")))
            .aria_label(label.to_string())
            .when(item.disabled, |row| row.aria_disabled(true))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .h(px(ink.px("menu.row-height", 32.)))
            .px(px(pad_x))
            .py(px(pad_y))
            .rounded(px(ink.px("menu.row-radius", 6.)))
            .text_size(px(text))
            .line_height(px(text * leading))
            .text_color(color)
            .when(!item.icon.is_empty(), |e| {
                e.child(crate::icons::icon(&item.icon, "", 18., if destructive { danger } else { muted }))
            })
            .child(
                div()
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .child(SharedString::from(label.clone())),
            )
            .when(!item.shortcut.is_empty(), |e| {
                // DropdownMenu.Shortcut: `text-muted text-copy-12 ms-auto
                // tracking-widest`.
                let size = ink.px("type.copy-12", 12.);
                e.child(
                    div()
                        .ml(px(16.))
                        .text_size(px(size))
                        .line_height(px(size * ink.number("type.copy-12-leading", 1.5)))
                        .letter_spacing(px(1.2))
                        .text_color(muted)
                        .child(SharedString::from(item.shortcut.clone())),
                )
            });
        if item.disabled {
            rows.push(row.into_any_element());
            continue;
        }
        let (dismiss, on_choose, item) = (dismiss.clone(), on_choose.clone(), item.clone());
        rows.push(
            row.hover_style(move |s| s.bg(lit))
                .on_click(move |_, _, cx| {
                    dismiss.dismiss(cx);
                    if let Some(on_choose) = &on_choose {
                        on_choose(&item, cx);
                    }
                })
                .into_any_element(),
        );
    }
    let anchor = div().absolute().top(relative(1.)).pt(px(4.)).min_w_full().flex().flex_col();
    let anchor = if align_end { anchor.right_0().items_end() } else { anchor.left_0() };
    gpui::deferred(
        anchor.child(
            ink.popup_surface()
                .id("menu")
                .role(gpui::Role::Menu)
                .min_w(px(176.))
                .occlude()
                .on_mouse_down_out(move |_, _, cx| dismiss.dismiss(cx))
                .children(rows),
        ),
    )
    .priority(1)
    .into_any_element()
}
