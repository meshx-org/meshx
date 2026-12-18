//! Content dragged between an app's elements (`yel:ui/content`), as the
//! C++ shell drags it in a window (`YelRenderer`'s `ui::DragClient`, and
//! `ui/drag_controller.cc`): an element that `offers` lifts what it gives
//! once the pointer has moved with the button down; the innermost element
//! under the pointer that `accepts` some of it, and isn't it or inside it,
//! shows that it would take it (a tint and a ring in the accent); letting go
//! there tells that element `receive`, with only what it takes and where
//! among its children it was let go; the element dragged from hears
//! `offered`, with how it was taken or that nothing took it. Escape puts it
//! back. The app hears nothing of the moves, unless an element `follow`s
//! and hears it come over and leave.
//!
//! The web shell's reorderable lists are here too, on the same gesture: a
//! `SortableItem` is dragged (by its `Sortable`'s `handle`, if it names one)
//! within its `Sortable`'s `group`; over another item of that group a line
//! shows which side it would go (the closest edge), and over a `DropZone` of
//! it the zone is tinted. Let go next to an item, its `Sortable` hears
//! `reorder` (`{id, targetId, edge}`); in a zone and next to none, the zone
//! hears `accept` (`{id, zone}`), as JSON, as the web's do. What moves is the
//! app's to say.
//!
//! gpui carries the gesture (`on_drag`, `on_drag_move`, `on_drop_alt`); which
//! element takes it is decided here, from the bounds each element that
//! takes, and each child of one, had as the pointer last moved.
//!
//! A drag goes out of the window, and comes in, as `DeviceContent` has it in
//! the C++ shell. Out: what it gives that may go everywhere, text as text, a
//! handle that names a file as the file, a URL as a link; the element dragged
//! from hears how the other application took it. In, from another
//! application: text stays text, and each file, and any other bytes, becomes
//! a handle granted to the app (`runtime::grants`, read by the app through
//! `meshx:data/handles`); it's taken as a copy first.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, Div, DragFormat, DragItem, DragItems, DragOperation,
    DragOperations, DropListener, ExternalDragPayload, ExternalPaths, FileDropEvent, MouseUpEvent, Pixels, Point,
    Render, Rgba, SharedString, Size, Stateful, WeakEntity, Window, canvas, deferred, div, prelude::*, px,
};
use runtime::content::{
    Access, Accepts, ContentValue, Door, FOLDER_TYPE, Item, Offer, Operation, Operations, Phase, Receive,
    Representation, Visibility, chosen_operation, visible_types,
};
use runtime::grants::{self, Source};
use runtime::dom::{Kind, Node, Tree, Value};
use runtime::Event;

use super::{AppView, Draw, faded};
use tokens::Traits;

/// What's dragged: the element it's from, and what it gives.
pub(super) struct ContentDrag {
    source: u32,
    offer: Offer,
}

/// A drag of this app's, while it lasts.
#[derive(Default)]
pub(super) struct Drags {
    /// The element dragged from, and what it gives.
    from: Option<(u32, Offer)>,
    /// Where the pointer is.
    at: Point<Pixels>,
    /// Each element that takes, and each child of one, as last drawn.
    bounds: HashMap<u32, Bounds<Pixels>>,
    /// The element that would take it, and how.
    over: Option<(u32, Operation)>,
    /// A retarget is due once the move's listeners have all run.
    due: bool,
    /// The SortableItem dragged, when it's one.
    item: Option<u32>,
    /// The item it would go beside, and on which side.
    beside: Option<(u32, Edge)>,
    /// The DropZone it's over.
    zone: Option<u32>,
    /// What another application drags over the window, when that's what it is.
    foreign: Option<DragItems>,
}

/// Where each element that can be dragged was last laid out: what its
/// picture under the pointer is as big as.
pub(super) type Laid = Rc<RefCell<HashMap<u32, Bounds<Pixels>>>>;

/// A SortableItem dragged.
pub(super) struct ItemDrag {
    item: u32,
}

/// Which side of an item a dragged one would go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    fn name(self) -> &'static str {
        match self {
            Edge::Top => "top",
            Edge::Bottom => "bottom",
            Edge::Left => "left",
            Edge::Right => "right",
        }
    }

    /// The side of `bounds` `at` is nearer, across a list that runs
    /// `across` (left to right) or down.
    fn closest(bounds: Bounds<Pixels>, at: Point<Pixels>, across: bool) -> Self {
        match (across, at.x < bounds.center().x, at.y < bounds.center().y) {
            (true, true, _) => Edge::Left,
            (true, false, _) => Edge::Right,
            (false, _, true) => Edge::Top,
            (false, _, false) => Edge::Bottom,
        }
    }
}

impl Drags {
    pub(super) fn active(&self) -> bool {
        self.from.is_some() || self.item.is_some()
    }

    /// Whether what's dragged is the app's own.
    fn same(&self) -> bool {
        self.foreign.is_none()
    }

    fn over(&self) -> Option<u32> {
        self.over.map(|(id, _)| id)
    }
}

/// An element's `offers`, when it gives anything.
fn offer(node: &Node) -> Option<&Offer> {
    match node.attribute("offers") {
        Some(Value::Offer(offer)) if offer.offers() => Some(offer),
        _ => None,
    }
}

/// An element's `accepts`, when it takes anything.
fn accepts(node: &Node) -> Option<&Accepts> {
    match node.attribute("accepts") {
        Some(Value::Accepts(accepts)) if accepts.takes_anything() => Some(accepts),
        _ => None,
    }
}

fn text<'a>(node: &'a Node, name: &str) -> &'a str {
    node.attribute(name).and_then(Value::as_str).unwrap_or_default()
}

/// The Sortable a SortableItem is in: the nearest above it.
fn sortable_of(tree: &Tree, item: u32) -> Option<u32> {
    let mut at = tree.get(item)?.parent;
    while at != runtime::dom::ROOT {
        let node = tree.get(at)?;
        if node.tag() == Some("Sortable") {
            return Some(at);
        }
        at = node.parent;
    }
    None
}

/// A Sortable's or DropZone's group (`items` where it names none).
fn group(node: &Node) -> &str {
    Some(text(node, "group")).filter(|g| !g.is_empty()).unwrap_or("items")
}

/// The group a SortableItem is dragged in.
fn item_group(tree: &Tree, item: u32) -> Option<&str> {
    Some(group(tree.get(sortable_of(tree, item)?)?))
}

/// Whether `node` is what a `handle` names: `#id`, or `[name]`,
/// `[name=v]`, `[name^=v]`, `[name$=v]`, `[name*=v]`, or a list of them.
fn matches(node: &Node, selector: &str) -> bool {
    selector.split(',').map(str::trim).any(|one| {
        if let Some(id) = one.strip_prefix('#') {
            return !id.is_empty() && text(node, "id") == id;
        }
        let Some(inner) = one.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            return false;
        };
        let Some(eq) = inner.find('=') else {
            return node.attribute(inner.trim()).is_some();
        };
        let (name, op) = match inner[..eq].trim_end().char_indices().last() {
            Some((i, c @ ('^' | '$' | '*'))) => (&inner[..i], Some(c)),
            _ => (&inner[..eq], None),
        };
        let want = inner[eq + 1..].trim().trim_matches(|c| c == '"' || c == '\'');
        let have = match node.attribute(name.trim()) {
            Some(Value::Str(s)) => s.as_str(),
            _ => return false,
        };
        match op {
            Some('^') => have.starts_with(want),
            Some('$') => have.ends_with(want),
            Some('*') => have.contains(want),
            _ => have == want,
        }
    })
}

/// A length a Sortable's `gap` gives, in px (`6px`, `6`).
fn gap_px(gap: &str) -> f32 {
    gap.trim().trim_end_matches("px").trim().parse().unwrap_or(0.)
}

/// What's under the pointer as it's dragged (`ShellDrag::TakePreview`'s
/// label pill): the offer's label, else what the first thing is called.
/// (The C++ shell draws the element itself when there's no label; gpui has
/// no picture of an element to draw.)
fn caption(offer: &Offer) -> String {
    if let Some(label) = offer.label.as_ref().filter(|l| !l.is_empty()) {
        return label.clone();
    }
    let first = offer.items.first();
    let named = first.and_then(|i| i.name.clone()).or_else(|| {
        first.and_then(|i| {
            i.representations.iter().find_map(|r| match &r.value {
                ContentValue::Text(t) if r.media_type.starts_with("text/plain") => Some(t.clone()),
                _ => None,
            })
        })
    });
    match (named, offer.items.len()) {
        (Some(name), 1) => name,
        (Some(name), n) => format!("{name} and {} more", n - 1),
        (None, 1) => "1 item".into(),
        (None, n) => format!("{n} items"),
    }
}

fn base_type(mime: &str) -> String {
    mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}

/// What a drag gives other applications (`DeviceContent::Outgoing`): of each
/// item, what may go everywhere; text as text, a handle that names a file as
/// the file, a URL as a link (and as text, where there's none). None when
/// nothing may leave: the drag stays in the window.
fn payload_of(offer: &Offer) -> Option<ExternalDragPayload> {
    let mut items = Vec::new();
    for item in &offer.items {
        let mut out = DragItem::default();
        let (mut url, mut plain) = (None, false);
        for r in item.representations.iter().filter(|r| r.visible_to == Visibility::Everywhere) {
            match &r.value {
                ContentValue::Text(text) => {
                    let is_plain = base_type(&r.media_type) == "text/plain";
                    let mime = if is_plain { "text/plain;charset=utf-8".to_string() } else { r.media_type.clone() };
                    if out.format(&mime).is_none() {
                        out.formats.push(DragFormat::text(mime, text));
                    }
                    plain |= is_plain;
                }
                ContentValue::Handle(token) => {
                    if out.file.is_none() {
                        out.file = grants::shared().file_of(token);
                    }
                }
                ContentValue::Url(link) => {
                    url.get_or_insert_with(|| link.clone());
                }
                ContentValue::Uri(_) => {}
            }
        }
        if let Some(link) = url.filter(|_| out.format("text/uri-list").is_none()) {
            out.formats.push(DragFormat::text("text/uri-list", &format!("{link}\r\n")));
        }
        // A link is also plain text, for what takes only that.
        let first_link = out.format("text/uri-list").and_then(|list| {
            let list = list.as_text()?;
            list.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string)
        });
        if let Some(link) = first_link.filter(|_| !plain) {
            out.formats.push(DragFormat::text("text/plain;charset=utf-8", &link));
        }
        if out.file.is_some() || !out.formats.is_empty() {
            items.push(out);
        }
    }
    if items.is_empty() {
        return None;
    }
    let ops = offer.operations;
    let operations = DragOperations { copy: ops.copy, move_: ops.move_, link: ops.link };
    Some(ExternalDragPayload::Items(DragItems { items, operations }))
}

/// Files dropped from another application, as a drag's items.
fn items_of_paths(paths: &ExternalPaths) -> DragItems {
    DragItems {
        items: paths
            .paths()
            .iter()
            .map(|path| DragItem { file: Some((path.clone(), path.is_dir())), formats: Vec::new() })
            .collect(),
        operations: DragOperations::COPY,
    }
}

/// What another application's item is to an app (`DeviceContent`'s
/// incoming): its file, and any other bytes, a handle `grant` gives a token
/// for; text stays text.
fn foreign_item(item: &DragItem, mut grant: impl FnMut(Source) -> String) -> Item {
    let mut out = Item::default();
    let everywhere = |media_type: String, value: ContentValue| Representation {
        media_type,
        value,
        visible_to: Visibility::Everywhere,
    };
    if let Some((path, folder)) = &item.file {
        out.name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        out.size = (!folder).then(|| std::fs::metadata(path).ok().map(|m| m.len())).flatten();
        let media_type = if *folder { FOLDER_TYPE.to_string() } else { grants::media_type_of(path) };
        let token = grant(Source::File { path: path.clone(), folder: *folder });
        out.representations.push(everywhere(media_type, ContentValue::Handle(token)));
    }
    for format in &item.formats {
        let base = base_type(&format.mime_type);
        if base.starts_with("text/") {
            if let Some(text) = format.as_text() {
                out.representations.push(everywhere(base, ContentValue::Text(text.to_string())));
            }
            continue;
        }
        let name = grants::name_for(&base);
        out.name.get_or_insert_with(|| name.clone());
        let token = grant(Source::Bytes {
            name,
            media_type: base.clone(),
            bytes: format.bytes.clone(),
            modified: std::time::SystemTime::now(),
        });
        out.representations.push(everywhere(base, ContentValue::Handle(token)));
    }
    out
}

/// What another application drags, as an offer: what it would be taken as,
/// its handles not yet granted.
fn foreign_offer(items: &DragItems) -> Offer {
    let ops = items.operations;
    Offer {
        items: items.items.iter().map(|item| foreign_item(item, |_| String::new())).collect(),
        operations: Operations { copy: ops.copy || ops.is_empty(), move_: ops.move_, link: ops.link },
        access: Access::Read,
        label: None,
    }
}

fn operation_of(taken: DragOperation) -> Operation {
    match taken {
        DragOperation::Copy => Operation::Copy,
        DragOperation::Move => Operation::Move,
        DragOperation::Link => Operation::Link,
    }
}

/// What's under the pointer as it's dragged: a label in a pill
/// (`LabelPicture`), or an element drawn again.
pub(super) enum DragPreview {
    Label { text: SharedString, fill: Rgba, edge: Rgba, ink: Rgba },
    Element(Ghost),
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (text, fill, edge, ink) = match self {
            DragPreview::Element(ghost) => return ghost.draw(cx),
            DragPreview::Label { text, fill, edge, ink } => (text.clone(), *fill, *edge, *ink),
        };
        // `LabelPicture`: 13px medium on 18, 10 by 5 clear, 8px corners, at
        // most 280 wide.
        div()
            .px(px(10.))
            .py(px(5.))
            .max_w(px(300.))
            .rounded(px(8.))
            .bg(fill)
            .border_1()
            .border_color(edge)
            .text_color(ink)
            .text_size(px(13.))
            .line_height(px(18.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .child(text)
            .into_any_element()
    }
}

/// An element drawn again under the pointer, as big as it was laid out: a
/// SortableItem (the web's clone, at 90%), or what offers content and names
/// no label (`ShellDrag`'s picture of it).
pub(super) struct Ghost {
    app: WeakEntity<AppView>,
    traits: Traits,
    node: u32,
    size: Size<Pixels>,
    item: bool,
}

impl Ghost {
    fn draw(&self, cx: &App) -> AnyElement {
        let Some(app) = self.app.upgrade() else {
            return div().into_any_element();
        };
        let draw = Draw::new(&app, &self.traits, cx).ghostly();
        let Some(node) = draw.view.tree.get(self.node) else {
            return div().into_any_element();
        };
        let (w, h) = (self.size.width, self.size.height);
        if self.item {
            // Its own look, at the size it had (`w: 1/4` of nothing is
            // nothing), and what's in it.
            let el = draw.style(div().id(("yel-ghost", self.node as usize)), node);
            el.w(w).h(h).flex_none().opacity(0.9).rounded(px(8.)).children(draw.children(node)).into_any_element()
        } else {
            div().w(w).h(h).flex().children(draw.node(self.node)).into_any_element()
        }
    }
}

impl Draw<'_> {
    /// Keeps where `id` is laid out each frame, for its picture when it's
    /// dragged.
    fn laid(&self, el: Stateful<Div>, id: u32) -> Stateful<Div> {
        let laid = self.view.laid.clone();
        el.relative().child(
            canvas(move |bounds, _, _| { laid.borrow_mut().insert(id, bounds); }, |_, _, _, _| {})
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
        )
    }

    /// The picture of `id` under the pointer, once it's been laid out:
    /// `item` a SortableItem.
    fn ghost(&self, id: u32, item: bool) -> impl Fn() -> Option<Ghost> + 'static {
        let (app, traits, laid) = (self.entity.clone(), *self.traits, self.view.laid.clone());
        move || {
            let size = laid.borrow().get(&id)?.size;
            Some(Ghost { app: app.clone(), traits, node: id, size, item })
        }
    }

    /// `el` as what it gives when it's dragged, and what it takes when
    /// something's dropped on it, as `node` says.
    pub(super) fn content(&self, el: Stateful<Div>, id: u32, node: &Node) -> Stateful<Div> {
        if self.ghost {
            return el;
        }
        let drags = &self.view.drags;
        let mut el = self.sorting(el, id, node);
        if let Some(offer) = offer(node) {
            let labelled = offer.label.as_ref().is_some_and(|l| !l.is_empty());
            if !labelled {
                el = self.laid(el, id);
            }
            let picture = self.ghost(id, false);
            let entity = self.entity.clone();
            let (text, fill, edge, ink) = (
                SharedString::from(caption(offer)),
                self.color("bg.default"),
                self.color("border.default"),
                self.color("fg.default"),
            );
            let drag = ContentDrag { source: id, offer: offer.clone() };
            el = el
                .on_drag(drag, move |drag: &ContentDrag, _, _, cx: &mut App| {
                    let _ = entity.update(cx, |view, cx| view.lifted(drag.source, drag.offer.clone(), cx));
                    // Its label, else the element itself, as `ShellDrag` shows it.
                    let preview = match (!labelled).then(&picture).flatten() {
                        Some(ghost) => DragPreview::Element(ghost),
                        None => DragPreview::Label { text: text.clone(), fill, edge, ink },
                    };
                    cx.new(|_| preview)
                })
                // Out of the window: what may go everywhere.
                .external_drag_payload(|drag: &ContentDrag, _, _| payload_of(&drag.offer));
        }
        let takes = accepts(node).is_some();
        // While something's dragged, each element that takes, and each child
        // of one, keeps its bounds as the pointer moves.
        if drags.active() && (takes || self.target_above(node).is_some()) {
            let entity = self.entity.clone();
            el = el.on_drag_move::<ContentDrag>(move |event, _, cx| {
                let (bounds, at) = (event.bounds, event.event.position);
                let _ = entity.update(cx, |view, cx| view.drag_moved(id, bounds, at, cx));
            });
        }
        // Another application's drag: the first move over an element that
        // takes makes it this app's drag, from nowhere.
        if takes || (drags.foreign.is_some() && self.target_above(node).is_some()) {
            let entity = self.entity.clone();
            el = el.on_drag_move::<DragItems>(move |event, _, cx| {
                let fresh = entity.upgrade().is_some_and(|e| !e.read(cx).drags.active());
                let items = fresh.then(|| event.drag(cx).clone());
                let (bounds, at) = (event.bounds, event.event.position);
                let _ = entity.update(cx, |view, cx| view.foreign_moved(id, bounds, at, items, cx));
            });
            let entity = self.entity.clone();
            el = el.on_drag_move::<ExternalPaths>(move |event, _, cx| {
                let fresh = entity.upgrade().is_some_and(|e| !e.read(cx).drags.active());
                let items = fresh.then(|| items_of_paths(event.drag(cx)));
                let (bounds, at) = (event.bounds, event.event.position);
                let _ = entity.update(cx, |view, cx| view.foreign_moved(id, bounds, at, items, cx));
            });
        }
        if takes {
            let (entity, dropped) = (self.entity.clone(), self.entity.clone());
            el = el.on_drop_alt(
                DropListener::<ContentDrag>::default()
                    .can_drop_anywhere(move |_, _, _, cx| {
                        entity.upgrade().is_some_and(|e| e.read(cx).drags.over() == Some(id))
                    })
                    .on_drop(move |_, _: &MouseUpEvent, _, cx| {
                        let _ = dropped.update(cx, |view, cx| view.dropped(id, cx));
                    }),
            );
            let (entity, dropped) = (self.entity.clone(), self.entity.clone());
            el = el.on_drop_alt(
                DropListener::<DragItems>::default()
                    .can_drop_anywhere(move |_, _, _, cx| {
                        entity.upgrade().is_some_and(|e| e.read(cx).drags.over() == Some(id))
                    })
                    .on_drop(move |items: &DragItems, _: &MouseUpEvent, _, cx| {
                        let items = items.clone();
                        let _ = dropped.update(cx, |view, cx| view.dropped_foreign(id, items, cx));
                    }),
            );
            let (entity, dropped) = (self.entity.clone(), self.entity.clone());
            el = el.on_drop_alt(
                DropListener::<ExternalPaths>::default()
                    .can_drop_anywhere(move |_, _, _, cx| {
                        entity.upgrade().is_some_and(|e| e.read(cx).drags.over() == Some(id))
                    })
                    .on_drop(move |paths: &ExternalPaths, _: &MouseUpEvent, _, cx| {
                        let items = items_of_paths(paths);
                        let _ = dropped.update(cx, |view, cx| view.dropped_foreign(id, items, cx));
                    }),
            );
            if drags.over() == Some(id) {
                // `PaintDropRing`: the accent at 10% over it, and a 2px ring.
                let accent = self.color("color.accent");
                el = el.relative().child(deferred(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .rounded(px(node.attribute("radius").and_then(super::radius).unwrap_or(0.)))
                        .bg(faded(accent, 0.1))
                        .border_2()
                        .border_color(accent),
                ));
            }
        }
        el
    }

    /// `el` as a SortableItem, or its handle, that's dragged within its
    /// Sortable's group; and, while one is, as a place it could go.
    fn sorting(&self, el: Stateful<Div>, id: u32, node: &Node) -> Stateful<Div> {
        let (tree, drags) = (&self.view.tree, &self.view.drags);
        let is_item = node.tag() == Some("SortableItem");
        let mut el = if is_item { self.laid(el, id) } else { el };
        // What a drag starts from: the item, or the handle its Sortable names.
        let lifts = if is_item {
            sortable_of(tree, id)
                .and_then(|s| tree.get(s))
                .is_some_and(|s| text(s, "handle").is_empty())
                .then_some(id)
        } else {
            self.handle_for(node)
        };
        if let Some(item) = lifts {
            let (picture, entity) = (self.ghost(item, true), self.entity.clone());
            let label = SharedString::from(tree.get(item).map(|n| text(n, "id")).unwrap_or_default().to_string());
            let (fill, edge, ink) = (self.color("bg.default"), self.color("border.default"), self.color("fg.default"));
            el = el.on_drag(ItemDrag { item }, move |drag: &ItemDrag, _, _, cx: &mut App| {
                let _ = entity.update(cx, |view, cx| view.item_lifted(drag.item, cx));
                let preview = match picture() {
                    Some(ghost) => DragPreview::Element(ghost),
                    None => DragPreview::Label { text: label.clone(), fill, edge, ink },
                };
                cx.new(|_| preview)
            });
        }
        let Some(dragged) = drags.item else {
            return el;
        };
        if is_item || node.tag() == Some("DropZone") {
            let entity = self.entity.clone();
            el = el.on_drag_move::<ItemDrag>(move |event, _, cx| {
                let (bounds, at) = (event.bounds, event.event.position);
                let _ = entity.update(cx, |view, cx| view.drag_moved(id, bounds, at, cx));
            });
        }
        let accent = self.color("color.accent");
        if dragged == id {
            // The web's `draggingOpacity`.
            el = el.opacity(0.4);
        }
        if drags.zone == Some(id) {
            // `bg-accent/10` while it's over the zone: its background, under
            // what's in it (its children come after this).
            el = el.relative().child(div().absolute().top_0().left_0().size_full().bg(faded(accent, 0.1)));
        }
        if let Some((_, edge)) = drags.beside.filter(|(at, _)| *at == id) {
            let gap = sortable_of(tree, id).and_then(|s| tree.get(s)).map(|s| gap_px(text(s, "gap"))).unwrap_or(0.);
            el = el.relative().child(deferred(line(edge, gap, accent)));
        }
        el
    }

    /// The SortableItem `node` is the handle of, when its Sortable names one
    /// and `node` is it.
    fn handle_for(&self, node: &Node) -> Option<u32> {
        let tree = &self.view.tree;
        let mut at = node.parent;
        while at != runtime::dom::ROOT {
            let above = tree.get(at)?;
            if above.tag() == Some("SortableItem") {
                let handle = text(tree.get(sortable_of(tree, at)?)?, "handle");
                return (!handle.is_empty() && matches(node, handle)).then_some(at);
            }
            at = above.parent;
        }
        None
    }

    /// The element that takes, that `node` is a child of: past fragments.
    fn target_above(&self, node: &Node) -> Option<u32> {
        let mut at = node.parent;
        loop {
            let parent = self.view.tree.get(at)?;
            match parent.kind {
                Kind::Fragment => at = parent.parent,
                Kind::Element(_) => return accepts(parent).map(|_| at),
                _ => return None,
            }
        }
    }

    /// Hears a drag end that no element took: the pointer let go where
    /// nothing takes it, or outside the window; and, of a drag that went out,
    /// how the other application took it, and of one that came in, that it
    /// left.
    pub(super) fn drag_watch(&self) -> Option<AnyElement> {
        if !self.view.drags.active() {
            return None;
        }
        let entity = self.entity.clone();
        Some(
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let platform = entity.clone();
                    window.on_mouse_event(move |event: &FileDropEvent, phase, _, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let _ = platform.update(cx, |view, cx| match event {
                            FileDropEvent::Finished { operation } if view.drags.same() => {
                                view.settle(operation.map(operation_of), cx)
                            }
                            FileDropEvent::Exited if !view.drags.same() => view.settle(None, cx),
                            _ => {}
                        });
                    });
                    window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                        let entity = entity.clone();
                        // After the drop's listeners: a drop has settled it.
                        cx.defer(move |cx| {
                            let _ = entity.update(cx, |view, cx| {
                                if view.drags.active() && !cx.has_active_drag() {
                                    view.ended(cx);
                                }
                            });
                        });
                    });
                },
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }
}

impl AppView {
    /// A drag from `source` began.
    fn lifted(&mut self, source: u32, offer: Offer, cx: &mut Context<Self>) {
        self.drags = Drags { from: Some((source, offer)), ..Default::default() };
        self.layer_drag(cx);
        cx.notify();
    }

    fn drag_moved(&mut self, id: u32, bounds: Bounds<Pixels>, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.drags.bounds.insert(id, bounds);
        self.drags.at = at;
        if !self.drags.due {
            self.drags.due = true;
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = this.update(cx, |view, cx| view.retarget(cx));
            });
        }
    }

    /// Another application's drag moved over `id`: it's this app's drag now,
    /// if it wasn't.
    fn foreign_moved(
        &mut self,
        id: u32,
        bounds: Bounds<Pixels>,
        at: Point<Pixels>,
        items: Option<DragItems>,
        cx: &mut Context<Self>,
    ) {
        if let Some(items) = items.filter(|_| !self.drags.active()) {
            let offer = foreign_offer(&items);
            self.drags = Drags { from: Some((runtime::dom::ROOT, offer)), foreign: Some(items), ..Default::default() };
            self.layer_drag(cx);
            cx.notify();
        }
        if self.drags.foreign.is_some() {
            self.drag_moved(id, bounds, at, cx);
        }
    }

    /// Another application's drag let go over `target`: its files and bytes
    /// granted to the app, as much as `target` takes (at most to read).
    fn dropped_foreign(&mut self, target: u32, items: DragItems, cx: &mut Context<Self>) {
        if self.drags.foreign.is_none() {
            return;
        }
        let access = self.tree.get(target).and_then(accepts).map_or(Access::Read, |a| a.access.min(Access::Read));
        let handle = self.handle.clone();
        let granted: Vec<Item> =
            items.items.iter().map(|item| foreign_item(item, |source| handle.grant(source, access))).collect();
        if let Some((_, offer)) = self.drags.from.as_mut() {
            offer.items = granted;
        }
        self.dropped(target, cx);
    }

    /// How `target` would take what's dragged, if it would: not on itself
    /// or inside it, some of it of the types it takes, in a way both allow.
    fn takes(&self, target: u32) -> Option<Operation> {
        let (source, offer) = self.drags.from.as_ref()?;
        let accepts = accepts(self.tree.get(target)?)?;
        let same = self.drags.same();
        if same && self.within(target, *source) {
            return None;
        }
        if accepts.taken(&offer.items, same).is_empty() {
            return None;
        }
        chosen_operation(offer.operations, accepts.operations, same, false)
    }

    /// Whether `id` is `above`, or inside it.
    fn within(&self, mut id: u32, above: u32) -> bool {
        while id != runtime::dom::ROOT {
            if id == above {
                return true;
            }
            let Some(node) = self.tree.get(id) else {
                return false;
            };
            id = node.parent;
        }
        false
    }

    /// A SortableItem's drag began.
    fn item_lifted(&mut self, item: u32, cx: &mut Context<Self>) {
        self.drags = Drags { item: Some(item), ..Default::default() };
        self.layer_drag(cx);
        cx.notify();
    }

    /// A drag is a layer while it lasts: Escape puts it back
    /// (`DragController`).
    fn layer_drag(&self, cx: &mut Context<Self>) {
        let (still, shut) = (cx.weak_entity(), cx.weak_entity());
        crate::layers::opened(
            cx,
            ("drag", 0),
            crate::layers::Tier::Page,
            move |cx| still.upgrade().is_some_and(|view| view.read(cx).drags.active()),
            move |window, cx| {
                let _ = shut.update(cx, |view, cx| view.cancel_drag(window, cx));
            },
        );
    }

    /// The item of the dragged one's group under the pointer, the innermost,
    /// and which side of it; the zone of that group it's over.
    fn retarget_item(&mut self, dragged: u32, cx: &mut Context<Self>) {
        let this: &Self = self;
        let tree = &this.tree;
        let Some(group) = item_group(tree, dragged) else {
            return;
        };
        let at = this.drags.at;
        let under = |tag: &'static str| {
            this.drags
                .bounds
                .iter()
                .filter(move |(_, b)| b.contains(&at))
                .filter(move |&(&id, _)| !this.within(id, dragged))
                .filter_map(move |(&id, b)| Some((id, *b, tree.get(id).filter(|n| n.tag() == Some(tag))?)))
        };
        let beside = under("SortableItem")
            .filter(|&(id, _, _)| item_group(tree, id) == Some(group))
            .max_by_key(|&(id, _, _)| this.depth(id))
            .map(|(id, bounds, _)| {
                let across = sortable_of(tree, id)
                    .and_then(|s| tree.get(s))
                    .is_some_and(|s| text(s, "orientation") == "horizontal");
                (id, Edge::closest(bounds, at, across))
            });
        let zone = under("DropZone")
            .filter(|(_, _, node)| self::group(node) == group)
            .max_by_key(|&(id, _, _)| this.depth(id))
            .map(|(id, _, _)| id);
        if (beside, zone) != (self.drags.beside, self.drags.zone) {
            self.drags.beside = beside;
            self.drags.zone = zone;
            cx.notify();
        }
    }

    /// Let go while dragging an item: beside another, its Sortable's
    /// `reorder`; else in a zone, the zone's `accept`.
    fn dropped_item(&mut self, dragged: u32, cx: &mut Context<Self>) {
        let tree = &self.tree;
        let id = tree.get(dragged).map(|n| text(n, "id")).unwrap_or_default();
        let told = if let Some((target, edge)) = self.drags.beside {
            let target_id = tree.get(target).map(|n| text(n, "id")).unwrap_or_default();
            let list = sortable_of(tree, target).and_then(|s| tree.get(s));
            list.and_then(|l| l.listener("reorder")).filter(|_| target_id != id).map(|handler| {
                (handler, serde_json::json!({ "id": id, "targetId": target_id, "edge": edge.name() }))
            })
        } else if let Some(zone) = self.drags.zone.and_then(|z| tree.get(z)) {
            zone.listener("accept").map(|handler| (handler, serde_json::json!({ "id": id, "zone": text(zone, "id") })))
        } else {
            None
        };
        if let Some((handler, move_)) = told {
            self.handle.dispatch(handler, Event::Value(move_.to_string()));
        }
        self.drags = Drags::default();
        cx.notify();
    }

    /// The pointer was let go with nothing of gpui's taking the drag.
    fn ended(&mut self, cx: &mut Context<Self>) {
        match self.drags.item {
            Some(item) => self.dropped_item(item, cx),
            None => self.settle(None, cx),
        }
    }

    fn depth(&self, mut id: u32) -> usize {
        let mut depth = 0;
        while let Some(node) = self.tree.get(id).filter(|_| id != runtime::dom::ROOT) {
            depth += 1;
            id = node.parent;
        }
        depth
    }

    /// The innermost element under the pointer that would take it.
    fn retarget(&mut self, cx: &mut Context<Self>) {
        self.drags.due = false;
        if let Some(item) = self.drags.item {
            return self.retarget_item(item, cx);
        }
        if !self.drags.active() {
            return;
        }
        let at = self.drags.at;
        let over = self
            .drags
            .bounds
            .iter()
            .filter(|(_, b)| b.contains(&at))
            .filter_map(|(&id, _)| self.takes(id).map(|op| (id, op)))
            .max_by_key(|&(id, _)| self.depth(id));
        if over.map(|o| o.0) != self.drags.over() {
            if let Some(left) = self.drags.over {
                self.follow(left, Phase::Leave);
            }
            self.drags.over = over;
            if let Some(entered) = over {
                self.follow(entered, Phase::Enter);
            }
            cx.notify();
        } else {
            self.drags.over = over;
        }
    }

    /// Tells an element that follows that it came over, or left.
    fn follow(&self, (id, operation): (u32, Operation), phase: Phase) {
        let Some(node) = self.tree.get(id) else {
            return;
        };
        let (Some(accepts), Some(handler)) = (accepts(node), node.listener("receive")) else {
            return;
        };
        if !accepts.follow {
            return;
        }
        let types = match (&self.drags.from, phase) {
            (Some((_, offer)), Phase::Enter) => visible_types(&offer.items, self.drags.same()),
            _ => Vec::new(),
        };
        let receive = Receive { phase, door: Door::Drop, types, items: Vec::new(), operation, index: None };
        self.handle.dispatch(handler, Event::Receive(receive));
    }

    /// Let go over `target`: its `receive`, then the source's `offered`.
    fn dropped(&mut self, target: u32, cx: &mut Context<Self>) {
        let Some((over, operation)) = self.drags.over.filter(|(id, _)| *id == target) else {
            return self.settle(None, cx);
        };
        let Some((_, offer)) = self.drags.from.clone() else {
            return;
        };
        let node = self.tree.get(over);
        if let (Some(node), Some(accepts)) = (node, node.and_then(accepts)) {
            // What reaches it is text and handles (another application's
            // files and bytes were granted as handles when it was let go); a
            // URL or `content://` of the app's own stays in the app.
            let items: Vec<Item> = accepts
                .taken(&offer.items, self.drags.same())
                .into_iter()
                .map(|mut item| {
                    item.representations
                        .retain(|r| matches!(r.value, ContentValue::Text(_) | ContentValue::Handle(_)));
                    item
                })
                .filter(|item| !item.representations.is_empty())
                .collect();
            if let Some(handler) = node.listener("receive").filter(|_| !items.is_empty()) {
                let mut types: Vec<String> = Vec::new();
                for r in items.iter().flat_map(|i| &i.representations) {
                    if !types.contains(&r.media_type) {
                        types.push(r.media_type.clone());
                    }
                }
                let receive = Receive {
                    phase: Phase::Receive,
                    door: Door::Drop,
                    types,
                    items,
                    operation,
                    index: Some(self.index_at(over)),
                };
                self.handle.dispatch(handler, Event::Receive(receive));
            }
        }
        self.drags.over = None;
        self.settle(Some(operation), cx);
    }

    /// Where among `target`'s children the pointer is (`IndexAt`): how many
    /// of them are before it, down a column or along a row, past fragments.
    fn index_at(&self, target: u32) -> u32 {
        let mut boxes = Vec::new();
        let mut stack: Vec<u32> = self.tree.get(target).map(|n| n.children.iter().rev().copied().collect()).unwrap_or_default();
        while let Some(id) = stack.pop() {
            let Some(node) = self.tree.get(id) else { continue };
            match node.kind {
                Kind::Fragment => stack.extend(node.children.iter().rev().copied()),
                Kind::Element(_) => {
                    if let Some(b) = self.drags.bounds.get(&id) {
                        boxes.push(*b);
                    }
                }
                _ => {}
            }
        }
        index_among(&boxes, self.drags.at)
    }

    /// The drag ended: how it was taken, or not at all. The element it's
    /// from hears `offered`; one it was over and that follows, that it left.
    pub(super) fn settle(&mut self, taken: Option<Operation>, cx: &mut Context<Self>) {
        let Some((source, _)) = self.drags.from else {
            return;
        };
        if let Some(over) = self.drags.over {
            self.follow(over, Phase::Leave);
        }
        if let Some(handler) =
            self.tree.get(source).filter(|_| self.drags.same()).and_then(|n| n.listener("offered"))
        {
            self.handle.dispatch(handler, Event::Offered(taken));
        }
        self.drags = Drags::default();
        cx.notify();
    }

    /// Escape while dragging: put it back.
    fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.drags.active() {
            return false;
        }
        cx.stop_active_drag(window);
        // A drag that's gone out of the window is the platform's to cancel.
        window.cancel_platform_drag();
        if self.drags.item.is_some() {
            // Put back: no list hears of it.
            self.drags = Drags::default();
            cx.notify();
        } else {
            self.settle(None, cx);
        }
        true
    }
}

/// Where a dragged item would go, on `edge` of the one it's over (the
/// web's tree-view `Line`): a 2px line in the accent, halfway across the
/// `gap` between them, from an 8px ring at its start.
fn line(edge: Edge, gap: f32, accent: Rgba) -> Div {
    const STROKE: f32 = 2.;
    const TERMINAL: f32 = STROKE * 4.;
    let out = -(gap + STROKE) / 2. - (TERMINAL - STROKE) / 2.;
    let ring = div()
        .absolute()
        .top_0()
        .left_0()
        .size(px(TERMINAL))
        .rounded_full()
        .border_2()
        .border_color(accent);
    let along = div().absolute().bg(accent);
    match edge {
        Edge::Top | Edge::Bottom => {
            let band = div().absolute().left(px(-TERMINAL / 2.)).right_0().h(px(TERMINAL));
            let band = if edge == Edge::Top { band.top(px(out)) } else { band.bottom(px(out)) };
            band.child(ring).child(along.left(px(TERMINAL)).right_0().top(px((TERMINAL - STROKE) / 2.)).h(px(STROKE)))
        }
        Edge::Left | Edge::Right => {
            let band = div().absolute().top(px(-TERMINAL / 2.)).bottom_0().w(px(TERMINAL));
            let band = if edge == Edge::Left { band.left(px(out)) } else { band.right(px(out)) };
            band.child(ring).child(along.top(px(TERMINAL)).bottom_0().left(px((TERMINAL - STROKE) / 2.)).w(px(STROKE)))
        }
    }
}

/// How many of `boxes` are before `at` (`IndexAt`): down a column, those
/// whose middle is above it; along a row, a line at a time, those on a line
/// above it or whose middle is left of it on its line. A row is one whose
/// second starts past its first's end (`childIndex`).
fn index_among(boxes: &[Bounds<Pixels>], at: Point<Pixels>) -> u32 {
    let row = matches!(boxes, [first, second, ..] if second.left() >= first.right());
    boxes
        .iter()
        .filter(|r| {
            if row {
                r.bottom() < at.y || (r.top() <= at.y && r.center().x < at.x)
            } else {
                r.center().y < at.y
            }
        })
        .count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn rep(media_type: &str, value: ContentValue, visible_to: Visibility) -> Representation {
        Representation { media_type: media_type.into(), value, visible_to }
    }

    #[test]
    fn only_what_may_go_everywhere_leaves_the_window() {
        let offer = Offer {
            items: vec![Item {
                representations: vec![
                    rep("application/x-parcel", ContentValue::Text("p".into()), Visibility::App),
                    rep("text/plain", ContentValue::Text("Alpha".into()), Visibility::Shell),
                    rep("text/uri-list", ContentValue::Url("meshx://a/1".into()), Visibility::Everywhere),
                ],
                ..Default::default()
            }],
            operations: Operations { copy: true, move_: true, link: false },
            ..Default::default()
        };
        let Some(ExternalDragPayload::Items(items)) = payload_of(&offer) else {
            panic!("a link leaves the window");
        };
        let formats = &items.items[0].formats;
        let types: Vec<&str> = formats.iter().map(|f| f.mime_type.as_ref()).collect();
        // The link, and the link as plain text (the shell's own text stays in).
        assert_eq!(types, ["text/uri-list", "text/plain;charset=utf-8"]);
        assert_eq!(formats[1].as_text(), Some("meshx://a/1"));
        assert!(items.operations.copy && items.operations.move_ && !items.operations.link);

        let inside = Offer { items: vec![Item { representations: offer.items[0].representations[..2].to_vec(), ..Default::default() }], ..offer };
        assert!(payload_of(&inside).is_none());
    }

    #[test]
    fn what_comes_in_is_text_and_handles() {
        let item = DragItem {
            file: Some(("/tmp/notes.md".into(), false)),
            formats: vec![
                DragFormat::text("text/plain;charset=utf-8", "hello"),
                DragFormat::new("image/png", vec![1, 2, 3]),
            ],
        };
        let mut granted = Vec::new();
        let got = foreign_item(&item, |source| {
            granted.push(source);
            format!("h{}", granted.len())
        });
        assert_eq!(got.name.as_deref(), Some("notes.md"));
        let reps: Vec<(&str, &ContentValue)> =
            got.representations.iter().map(|r| (r.media_type.as_str(), &r.value)).collect();
        assert_eq!(
            reps,
            [
                ("text/markdown", &ContentValue::Handle("h1".into())),
                ("text/plain", &ContentValue::Text("hello".into())),
                ("image/png", &ContentValue::Handle("h2".into())),
            ]
        );
        assert!(matches!(&granted[1], Source::Bytes { name, .. } if name == "image.png"));
    }

    #[test]
    fn the_index_is_where_among_the_children() {
        let column = [b(0., 0., 100., 20.), b(0., 20., 100., 20.), b(0., 40., 100., 20.)];
        assert_eq!(index_among(&column, point(px(5.), px(5.))), 0);
        assert_eq!(index_among(&column, point(px(5.), px(15.))), 1);
        assert_eq!(index_among(&column, point(px(5.), px(45.))), 2);
        assert_eq!(index_among(&column, point(px(5.), px(55.))), 3);
        let row = [b(0., 0., 50., 20.), b(50., 0., 50., 20.)];
        assert_eq!(index_among(&row, point(px(30.), px(5.))), 1);
        assert_eq!(index_among(&row, point(px(80.), px(5.))), 2);
        assert_eq!(index_among(&[], point(px(0.), px(0.))), 0);
        // A row that wraps: the second line's first is after all the first's.
        let wrapped = [b(0., 0., 50., 20.), b(50., 0., 50., 20.), b(0., 20., 50., 20.)];
        assert_eq!(index_among(&wrapped, point(px(10.), px(30.))), 2);
        assert_eq!(index_among(&wrapped, point(px(40.), px(30.))), 3);
    }

    #[test]
    fn the_pill_says_what_is_dragged() {
        let item = |name: Option<&str>| Item { name: name.map(str::to_string), ..Default::default() };
        let offer = |items: Vec<Item>, label: Option<&str>| Offer {
            items,
            label: label.map(str::to_string),
            ..Default::default()
        };
        assert_eq!(caption(&offer(vec![item(Some("Alpha"))], None)), "Alpha");
        assert_eq!(caption(&offer(vec![item(Some("A")), item(None)], None)), "A and 1 more");
        assert_eq!(caption(&offer(vec![item(None)], Some("Moving"))), "Moving");
        assert_eq!(caption(&offer(vec![item(None), item(None)], None)), "2 items");
    }
}
