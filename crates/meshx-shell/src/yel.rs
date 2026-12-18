//! A yel app in the shell: its tree, as `runtime` builds it from the app's
//! batches, drawn with gpui (the C++ shell's `app/yel_renderer.cc`, as far
//! as the first app goes).
//!
//! - Regions: the app's root draws in `main`; a `<Portal to="app-nav">` draws
//!   its children in the shell's sidebar, `app-action` (the app's main
//!   button) over it, `app-title` and `app-actions` in its toolbar. An open `Sheet` goes over the window.
//! - Base tags: VStack and HStack (flex, 8px apart), Box, Text. Styles are
//!   yel's vocabulary (`app/yel_style.generated.h`), never CSS, in MeshX's
//!   tokens.
//! - Widgets are drawn as the shell's; one it doesn't draw yet is a hatched
//!   placeholder with its tag, the app's children inside, so a gap shows.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::a11y::Reachable;
use gpui::{
    AnyElement, App, ClickEvent, Context, DefiniteLength, Div, Entity, FontWeight, Length, Rgba,
    SharedString, Stateful, WeakEntity, div, prelude::*, px, relative, rgba,
};
use gpui_elements::editable_text::{EditableTextState, StringStorage, TextChanged};
use runtime::dom::{Kind, Node, Tree, Value};
use runtime::{AppHandle, Event, Intent, Update};
use tokens::{Color, Traits};

#[path = "yel_drag.rs"]
mod drag;

/// A running app, as the shell holds it.
pub struct AppView {
    pub tree: Tree,
    pub title: String,
    /// Where the app is: what nav rows mark as current.
    pub location: String,
    /// Why it stopped, when it has.
    pub stopped: Option<String>,
    /// What it's waiting for before it shows anything.
    pub waiting: Option<String>,
    /// NavTree rows the user opened or closed, against what their item says.
    flipped: HashSet<String>,
    /// Html bodies, parsed once: by node.
    html: std::cell::RefCell<HashMap<u32, Rc<std::cell::RefCell<crate::html::HtmlContent>>>>,
    /// Each scrolling node's scroll and bar, kept from frame to frame.
    scrolls: std::cell::RefCell<HashMap<u32, Rc<crate::scrollbar::Scroll>>>,
    /// Where each row of a long container was last frame (`cull.rs`).
    rows: crate::cull::Rows,
    /// The text of each Input and Textarea, by node: the user's to edit.
    fields: HashMap<u32, Field>,
    /// The open dialogs and sheets the layer stack has been told of
    /// (`layers.rs`).
    modals: Vec<u32>,
    /// Content being dragged between the app's elements, while it is.
    drags: drag::Drags,
    /// Where what can be dragged was laid out, for its picture.
    laid: drag::Laid,
    handle: AppHandle,
}

/// An Input's or Textarea's text, and what the app has said and been told of it.
struct Field {
    state: Entity<EditableTextState>,
    /// The `value` the app said last.
    said: String,
    /// What the app was told the user typed, oldest first, until it says it
    /// back: a `value` it says that's one of these is the app catching up
    /// (`yel_renderer.cc` holds such a value back the same way), not a change.
    told: Vec<String>,
    /// The text the shell put in (the app's), whose change the app isn't told of.
    put: Option<String>,
    _edits: gpui::Subscription,
    /// Any change to it (its text, caret, selection) is the app view's, so
    /// the regions that draw it, which observe the app, draw it again.
    _changes: gpui::Subscription,
}

/// How much of a field's text crosses to the app (the web's clamp, and `FieldText`'s).
const FIELD_MOST: usize = 64 * 1024;

/// How many unanswered edits a field remembers: an app that never says its
/// value back would otherwise have them pile up.
const TOLD_MOST: usize = 64;

gpui::actions!(yel, [Commit]);

/// Enter in an app's one-line field is its `change` (`TextInputController`'s
/// submit). Bound after the fields' own keys, as deep, so it's this.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([gpui::KeyBinding::new("enter", Commit, Some("YelField > EditableText"))]);
}

/// An app read and an engine to run it on, before it starts.
pub struct Prepared {
    pub name: String,
    bytes: Vec<u8>,
    engine: runtime::wash_runtime::engine::Engine,
}

impl Prepared {
    /// `path`'s build, called `name` (the app's short id, `axiom-next`),
    /// else after its file.
    pub fn load(path: &str, name: Option<String>) -> anyhow::Result<Self> {
        Ok(Self {
            name: name.unwrap_or_else(|| {
                std::path::Path::new(path)
                    .file_stem()
                    .map_or("app".into(), |s| s.to_string_lossy().into_owned())
            }),
            bytes: std::fs::read(path)?,
            engine: runtime::engine()?,
        })
    }
}

impl AppView {
    /// Starts the app, mounted for `intent`.
    /// `network`: what it may reach, and as whom (`network.rs`). `store`:
    /// the open workspace's fiber-server, where its `meshx:query` goes
    /// (`workspace.rs`). `MESHX_STORE=direct` gives it the store in this
    /// process instead, with no server between, to compare.
    pub fn start(
        app: Prepared,
        intent: Intent,
        network: runtime::egress::Policy,
        store: Option<runtime::StoreLink>,
        cx: &mut Context<Self>,
    ) -> Self {
        let location = intent.uri.clone().unwrap_or_default();
        let link = match std::env::var("MESHX_STORE").as_deref() {
            Ok("direct") => Some(Box::new(|| services::spawn(services::Config::default())) as runtime::StoreLink),
            _ => store,
        };
        // The shell's handles shared with this app, to draw (`handles.rs`).
        let mut tree = Tree::default();
        for (name, rows) in crate::handles::granted_to(&app.name) {
            tree.grant(name, rows);
        }
        let (handle, updates) = runtime::start(app.engine, app.name, app.bytes, intent, link, network);
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Ok(update) = updates.recv().await {
                let alive = this.update(cx, |view, cx| {
                    match update {
                        Update::Waiting(what) => view.waiting = Some(what),
                        Update::Turn { ops, title } => {
                            view.waiting = None;
                            let refused = view.tree.apply(ops);
                            if refused > 0 {
                                log::warn!("yel: {refused} ops refused");
                            }
                            view.sync_fields(cx);
                            view.layer_modals(cx);
                            let tree = &view.tree;
                            view.scrolls.borrow_mut().retain(|id, _| tree.get(*id).is_some());
                            view.rows.borrow_mut().retain(|id, _| tree.get(*id).is_some());
                            view.title = title;
                        }
                        Update::Stopped(why) => view.stopped = Some(why),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            tree,
            title: String::new(),
            location,
            stopped: None,
            waiting: None,
            flipped: HashSet::new(),
            html: Default::default(),
            scrolls: Default::default(),
            rows: Default::default(),
            fields: HashMap::new(),
            modals: Vec::new(),
            drags: Default::default(),
            laid: Default::default(),
            handle,
        }
    }

    /// Keeps a text state for each Input and Textarea in the tree, with what
    /// the app says its `value` is, unless that's it catching up with the user.
    fn sync_fields(&mut self, cx: &mut Context<Self>) {
        let mut live = Vec::new();
        let mut stack = vec![runtime::dom::ROOT];
        while let Some(id) = stack.pop() {
            let Some(node) = self.tree.get(id) else {
                continue;
            };
            if matches!(node.tag(), Some("Input") | Some("Textarea")) {
                let said = node.attribute("value").and_then(Value::as_str).unwrap_or_default();
                live.push((id, said.to_string()));
            }
            stack.extend(node.children.iter().copied());
        }
        self.fields.retain(|id, _| live.iter().any(|(at, _)| at == id));
        for (id, said) in live {
            let Some(field) = self.fields.get_mut(&id) else {
                let state = cx.new(|cx| EditableTextState::new(StringStorage::from(said.as_str()), cx));
                let edits = cx.subscribe(&state, move |view, _, _: &TextChanged, cx| view.edited(id, cx));
                let changes = cx.observe(&state, |_, _, cx| cx.notify());
                self.fields.insert(id, Field { state, said, told: Vec::new(), put: None, _edits: edits, _changes: changes });
                continue;
            };
            if said == field.said {
                continue;
            }
            field.said = said.clone();
            if let Some(at) = field.told.iter().position(|t| *t == said) {
                field.told.drain(..=at);
                continue;
            }
            field.told.clear();
            if field.state.read(cx).as_str() != said {
                field.put = Some(said.clone());
                field.state.update(cx, |state, cx| state.emplace(&said, cx));
            }
        }
    }

    /// The user changed field `id`'s text: its `input`, and its ancestors'.
    fn edited(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get_mut(&id) else {
            return;
        };
        let text = field.state.read(cx).as_str();
        let text = clamp(text, FIELD_MOST).to_string();
        if field.put.take().is_some_and(|put| put == text) {
            return;
        }
        field.told.push(text.clone());
        if field.told.len() > TOLD_MOST {
            field.told.remove(0);
        }
        self.bubble(id, "input", Event::Input(text));
    }

    /// A key down in the field that has focus, if one does: its `keydown`.
    /// The shell tells it, before bindings: a field's own keys (Enter,
    /// Backspace, the arrows) are its actions, which listeners on it never
    /// hear.
    pub(crate) fn key_down(&mut self, keystroke: &gpui::Keystroke, window: &gpui::Window, cx: &mut Context<Self>) {
        let focused = self.fields.iter().find_map(|(&id, field)| {
            gpui::Focusable::focus_handle(field.state.read(cx), cx)
                .is_focused(window)
                .then_some(id)
        });
        if let Some(id) = focused {
            self.bubble(id, "keydown", key_event(keystroke, false));
        }
    }

    /// Tells the layer stack of each dialog and sheet the app has opened
    /// since it last looked, in the order they're drawn. Escape tells the
    /// top one (`close`), and the app decides whether it closes
    /// (`ModalStack::DismissTop`, `Sheet::Dismiss`).
    fn layer_modals(&mut self, cx: &mut Context<Self>) {
        // The overlay holds portals sent to it too.
        let open: Vec<u32> = self
            .portals()
            .remove(OVERLAY)
            .unwrap_or_default()
            .into_iter()
            .filter(|&id| self.modal_open(id))
            .collect();
        let view = cx.weak_entity();
        for &id in open.iter().filter(|id| !self.modals.contains(id)) {
            let (still, shut) = (view.clone(), view.clone());
            crate::layers::opened(
                cx,
                ("yel-modal", id as u64),
                crate::layers::Tier::Page,
                move |cx| still.upgrade().is_some_and(|view| view.read(cx).modal_open(id)),
                move |_, cx| {
                    let Some(view) = shut.upgrade() else { return };
                    let view = view.read(cx);
                    if let Some(handler) = view.tree.get(id).and_then(|node| node.listener("close")) {
                        view.handle.dispatch(handler, Event::None);
                    }
                },
            );
        }
        self.modals = open;
    }

    /// Whether `id` is a dialog or sheet that's open.
    fn modal_open(&self, id: u32) -> bool {
        self.tree.get(id).is_some_and(|node| {
            matches!(node.tag(), Some("Sheet") | Some("Dialog"))
                && node.attribute("open").is_some_and(Value::truthy)
        })
    }

    /// Enter in field `id`: its `change`, and its ancestors'.
    fn committed(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get(&id) else {
            return;
        };
        let text = clamp(field.state.read(cx).as_str(), FIELD_MOST).to_string();
        self.bubble(id, "change", Event::Input(text));
    }

    /// Tells `event` to `id`'s `name` listener and each above it with one,
    /// up to its portal or the root (`YelRenderer::Bubble`).
    fn bubble(&self, id: u32, name: &str, event: Event) {
        let mut handlers = Vec::new();
        let mut at = id;
        while at != runtime::dom::ROOT {
            let Some(node) = self.tree.get(at) else {
                break;
            };
            if node.tag() == Some("Portal") {
                break;
            }
            handlers.extend(node.listener(name));
            at = node.parent;
        }
        for handler in handlers {
            self.handle.dispatch(handler, event.clone());
        }
    }

    /// The portals in the rendered tree, by region, in order.
    fn portals(&self) -> HashMap<String, Vec<u32>> {
        let mut out: HashMap<String, Vec<u32>> = HashMap::new();
        let mut stack = vec![runtime::dom::ROOT];
        while let Some(id) = stack.pop() {
            let Some(node) = self.tree.get(id) else {
                continue;
            };
            let open_sheet = matches!(node.tag(), Some("Sheet") | Some("Dialog"))
                && node.attribute("open").is_some_and(Value::truthy);
            if node.tag() == Some("Portal") {
                if let Some(to) = node.attribute("to").and_then(Value::as_str) {
                    out.entry(to.to_string()).or_default().push(id);
                }
            } else if open_sheet {
                out.entry(OVERLAY.into()).or_default().push(id);
            }
            stack.extend(node.children.iter().rev());
        }
        out
    }
}

/// Where an open sheet goes.
const OVERLAY: &str = "overlay";

/// What `mono` is (`gfx/text.cc`'s `monospace` on Linux, as fontconfig
/// resolves it).
pub(crate) const MONO: &str = "DejaVu Sans Mono";

/// A prop as text: a Plot's `x`, `y0` and `y1`, names or numbers.
fn value_text(value: &Value) -> String {
    match value {
        Value::Str(s) => s.clone(),
        Value::Int(n) => n.to_string(),
        Value::Float(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Char(c) => c.to_string(),
        _ => String::new(),
    }
}

/// What drawing needs: the app, its handle, the look.
pub struct Draw<'a> {
    view: &'a AppView,
    entity: WeakEntity<AppView>,
    traits: &'a Traits,
    portals: HashMap<String, Vec<u32>>,
    /// How far down the window a sheet starts: below the toolbar.
    overlay_top: f32,
    /// A picture of what's dragged: drawn, but not to be dragged or dropped on.
    ghost: bool,
    /// What's near the window, when long containers draw only that (`cull.rs`).
    near: Option<gpui::Bounds<gpui::Pixels>>,
}

impl<'a> Draw<'a> {
    pub fn new(app: &'a Entity<AppView>, traits: &'a Traits, cx: &'a App) -> Self {
        let view = app.read(cx);
        Self {
            portals: view.portals(),
            view,
            entity: app.downgrade(),
            traits,
            overlay_top: 0.,
            ghost: false,
            near: None,
        }
    }

    /// Drawn as a picture of what's dragged.
    fn ghostly(mut self) -> Self {
        self.ghost = true;
        self.near = None;
        self
    }

    /// Long containers draw only their rows near a window this size
    /// (`cull.rs`); None draws everything.
    pub fn culling(mut self, window: Option<gpui::Size<gpui::Pixels>>) -> Self {
        self.near = window.map(crate::cull::near);
        self
    }

    /// Sheets start `top` down the window, clear of the toolbar.
    pub fn with_overlay_top(mut self, top: f32) -> Self {
        self.overlay_top = top;
        self
    }

    pub fn stopped(&self) -> Option<&str> {
        self.view.stopped.as_deref()
    }

    pub fn waiting(&self) -> Option<&str> {
        self.view.waiting.as_deref()
    }

    pub fn title(&self) -> &str {
        &self.view.title
    }

    /// What the app put in `region` (`main`: its root).
    pub fn region(&self, region: &str) -> Vec<AnyElement> {
        if region == "main" {
            let mut children = self.children(self.view.tree.root());
            children.extend(self.drag_watch());
            return children;
        }
        self.portals
            .get(region)
            .into_iter()
            .flatten()
            .flat_map(|&id| match self.view.tree.get(id) {
                Some(node) if node.tag() == Some("Sheet") => vec![self.sheet(id, node)],
                Some(node) if node.tag() == Some("Dialog") => vec![self.dialog(id, node)],
                Some(node) => self.children(node),
                None => Vec::new(),
            })
            .collect()
    }

    /// A bar region's items as its platter pads them (`FollowBars`): how
    /// many it shows, and whether the first and the last hold a control
    /// (a text at an end sits further in).
    pub fn region_ends(&self, region: &str) -> (usize, bool, bool) {
        let mut ids = Vec::new();
        for &id in self.portals.get(region).into_iter().flatten() {
            if let Some(node) = self.view.tree.get(id) {
                self.flatten(node, &mut ids, 0);
            }
        }
        let holds = |id: Option<&u32>| {
            id.and_then(|&id| self.view.tree.get(id)).is_some_and(|node| self.holds_control(node, 0))
        };
        (ids.len(), holds(ids.first()), holds(ids.last()))
    }

    /// Whether a node is, or holds, something that takes focus
    /// (`ui::HoldsControl`).
    fn holds_control(&self, node: &Node, depth: usize) -> bool {
        self.role_of(node).is_some_and(crate::a11y::takes_focus)
            || (depth < 64
                && node.children.iter().any(|&id| {
                    self.view.tree.get(id).is_some_and(|child| self.holds_control(child, depth + 1))
                }))
    }

    fn tokens(&self) -> Ink<'_> {
        Ink(self.traits)
    }

    fn color(&self, path: &str) -> Rgba {
        self.tokens().color(path)
    }

    fn number(&self, path: &str, fallback: f32) -> f32 {
        self.tokens().number(path, fallback)
    }

    /// A node's children, drawn; a fragment's in its place, as CSS's
    /// `display: contents` lays it out (`yel_renderer.cc`'s fragments): a
    /// `for`'s rows are the row's, and a `h: full` in a component sees past
    /// it.
    fn children(&self, node: &Node) -> Vec<AnyElement> {
        let mut out = Vec::with_capacity(node.children.len());
        self.children_into(node, &mut out, 0);
        // A pane's bars go after its content, to be drawn over it.
        out.extend(self.scrollbars(node));
        out
    }

    /// The axes a node scrolls on (its `overflow`): across, down.
    fn scrolls(node: &Node) -> (bool, bool) {
        let scrolls = |name: &str| {
            matches!(node.styles.get(name).and_then(Value::as_str), Some("auto" | "scroll"))
        };
        (scrolls("overflow.x"), scrolls("overflow") || scrolls("overflow.y"))
    }

    /// A node's id, from its parent's children.
    fn id_of(&self, node: &Node) -> Option<u32> {
        let parent = self.view.tree.get(node.parent)?;
        parent
            .children
            .iter()
            .copied()
            .find(|&id| self.view.tree.get(id).is_some_and(|child| std::ptr::eq(child, node)))
    }

    /// Node `id`'s scroll, kept from frame to frame.
    fn scroll_of(&self, id: u32) -> Rc<crate::scrollbar::Scroll> {
        self.view.scrolls.borrow_mut().entry(id).or_default().clone()
    }

    /// The bars of a node that scrolls.
    fn scrollbars(&self, node: &Node) -> Vec<AnyElement> {
        let (across, down) = Self::scrolls(node);
        if self.ghost || !(across || down) {
            return Vec::new();
        }
        let Some(id) = self.id_of(node) else {
            return Vec::new();
        };
        self.bars(id, across, down)
    }

    fn bars(&self, id: u32, across: bool, down: bool) -> Vec<AnyElement> {
        let scroll = self.scroll_of(id);
        let ink = self.color("fg.default");
        [(across, gpui::Axis::Horizontal), (down, gpui::Axis::Vertical)]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, axis)| crate::scrollbar::Scrollbar::new(scroll.clone(), axis, ink).into_any_element())
            .collect()
    }

    fn children_into(&self, node: &Node, out: &mut Vec<AnyElement>, depth: usize) {
        let mut ids = Vec::with_capacity(node.children.len());
        self.flatten(node, &mut ids, depth);
        let Some(near) = self.near.filter(|_| ids.len() >= crate::cull::FEWEST) else {
            out.extend(ids.into_iter().filter_map(|id| self.node(id)));
            return;
        };
        let plans = crate::cull::plan(&ids, &self.view.rows.borrow(), near);
        for (id, plan) in ids.into_iter().zip(plans) {
            let (drawn, row) = match plan {
                crate::cull::Plan::Draw => match self.node(id) {
                    Some(row) => (true, row),
                    None => continue,
                },
                crate::cull::Plan::StandIn(size) => (false, crate::cull::stand_in(size)),
            };
            out.push(crate::cull::Placed::new(id, drawn, row, self.view.rows.clone(), near).into_any_element());
        }
    }

    /// A node's children that draw where they are, a fragment's in its place.
    fn flatten(&self, node: &Node, ids: &mut Vec<u32>, depth: usize) {
        for &id in &node.children {
            let Some(child) = self.view.tree.get(id) else {
                continue;
            };
            match &child.kind {
                Kind::Fragment if depth < 64 => self.flatten(child, ids, depth + 1),
                // A box that draws nothing (`display: contents`), its
                // children laid out as its parent's, as a fragment's are.
                Kind::Element(_) if depth < 64 && Self::contents_only(child) => self.flatten(child, ids, depth + 1),
                Kind::Comment => {}
                Kind::Element(tag) if !Self::drawn_in_place(tag) => {}
                _ => ids.push(id),
            }
        }
    }

    /// Whether a node is a box of no box of its own (`display: contents`).
    fn contents_only(node: &Node) -> bool {
        node.styles.get("display").and_then(Value::as_str) == Some("contents")
    }

    fn node(&self, id: u32) -> Option<AnyElement> {
        let node = self.view.tree.get(id)?;
        match &node.kind {
            // Text is read where it is, unless a control above says it
            // (`a11y.rs`).
            Kind::Text(text) => Some(self.words(id, node, text.clone())),
            Kind::Comment => None,
            Kind::Fragment => Some(div().children(self.children(node)).into_any_element()),
            Kind::Element(tag) => self.element(id, node, tag),
        }
    }

    /// `text`, as assistive technology reads it: a label of its own, or
    /// nothing where a control above is named by it.
    fn words(&self, id: u32, node: &Node, text: String) -> AnyElement {
        if self.named_above(node) {
            SharedString::from(text).into_any_element()
        } else {
            gpui::Text::new(("yel-text", id as usize).into(), text.into()).into_any_element()
        }
    }

    fn parent_of(&self, node: &Node) -> Option<&Node> {
        (node.parent != 0).then(|| self.view.tree.get(node.parent)).flatten()
    }

    /// What a node is to assistive technology, if it's more than layout. A
    /// box that says nothing but goes somewhere is a link, and one that
    /// takes presses a button (`clickable`), so neither is out of reach.
    fn role_of(&self, node: &Node) -> Option<gpui::Role> {
        let role = node.attribute("role").and_then(Value::as_str);
        crate::a11y::role_for(node.tag()?, role).or_else(|| {
            if role.is_some() {
                None
            } else if node.attribute("to").and_then(Value::as_str).is_some_and(|to| !to.is_empty()) {
                Some(gpui::Role::Link)
            } else {
                node.listener("click").map(|_| gpui::Role::Button)
            }
        })
    }

    /// Whether a control at or above `node` is named by the text in it.
    fn named_above(&self, node: &Node) -> bool {
        let mut at = Some(node);
        while let Some(n) = at {
            if self.role_of(n).is_some_and(crate::a11y::named_by_content) {
                return true;
            }
            at = self.parent_of(n);
        }
        false
    }

    /// The text a node shows, as its name: its text children and a `Text`'s
    /// `text`, joined, spaces collapsed.
    fn spoken(&self, node: &Node) -> String {
        fn walk(draw: &Draw, node: &Node, out: &mut String) {
            if node.children.is_empty()
                && let Some(text) = node.attribute("text").and_then(Value::as_str)
            {
                out.push(' ');
                out.push_str(text);
            }
            for &child in &node.children {
                let Some(child) = draw.view.tree.get(child) else {
                    continue;
                };
                // Each node's words apart: a row's cells are laid out apart,
                // and read so.
                match &child.kind {
                    Kind::Text(t) => {
                        out.push(' ');
                        out.push_str(t);
                    }
                    Kind::Element(_) if child.attribute("aria-hidden").is_some_and(Value::truthy) => {}
                    Kind::Element(_) => {
                        out.push(' ');
                        walk(draw, child, out);
                    }
                    _ => {}
                }
            }
        }
        let mut out = String::new();
        walk(self, node, &mut out);
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The node's role, name and state for assistive technology, from its
    /// component and its `role` and `aria-*` attributes (`a11y.rs`).
    fn accessible(&self, el: Stateful<Div>, node: &Node) -> Stateful<Div> {
        let attr = |name: &str| node.attribute(name);
        let text = |name: &str| attr(name).and_then(Value::as_str).filter(|s| !s.is_empty());
        let flag = |name: &str| attr(name).map(|v| v.truthy());
        if flag("aria-hidden") == Some(true) {
            return el.aria_hidden();
        }
        let Some(role) = self.role_of(node) else {
            return el;
        };
        let mut el = el.role(role);
        // A control the keyboard reaches, as the web's buttons, links and
        // fields are; a disabled one isn't.
        let disabled = flag("aria-disabled").or(flag("disabled")) == Some(true);
        if !disabled
            && (crate::a11y::takes_focus(role)
                || matches!(role, gpui::Role::TextInput | gpui::Role::MultilineTextInput | gpui::Role::SearchInput))
        {
            el = el.reachable(self.color("border.focus-ring"));
        }
        let name = text("aria-label")
            .map(str::to_string)
            .or_else(|| {
                crate::a11y::named_by_content(role)
                    .then(|| self.spoken(node))
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| text("label").map(str::to_string))
            .or_else(|| text("title").map(str::to_string));
        if let Some(name) = name {
            el = el.aria_label(name);
        }
        if let Some(description) = text("aria-description") {
            el = el.aria_description(description.to_string());
        }
        if let Some(selected) = flag("aria-selected").or(flag("aria-current")) {
            el = el.aria_selected(selected);
        }
        if let Some(expanded) = flag("aria-expanded") {
            el = el.aria_expanded(expanded);
        }
        let checked = attr("aria-checked").or(attr("checked"));
        if let Some(checked) = checked {
            el = el.aria_toggled(match checked.as_str() {
                Some("mixed") => gpui::Toggled::Mixed,
                _ if checked.truthy() => gpui::Toggled::True,
                _ => gpui::Toggled::False,
            });
        }
        if let Some(disabled) = flag("aria-disabled").or(flag("disabled")).filter(|d| *d) {
            el = el.aria_disabled(disabled);
        }
        if let Some(level) = attr("aria-level").and_then(Value::as_f64) {
            el = el.aria_level(level as usize);
        }
        if flag("aria-modal") == Some(true) {
            el = el.aria_modal(true);
        }
        if matches!(role, gpui::Role::TextInput | gpui::Role::MultilineTextInput | gpui::Role::SearchInput) {
            if let Some(value) = text("value") {
                el = el.aria_value(value.to_string());
            }
            if let Some(placeholder) = text("placeholder") {
                el = el.aria_placeholder(placeholder.to_string());
            }
        }
        el
    }

    /// The text of a node's text children, joined.
    fn text_of(&self, node: &Node) -> String {
        let mut out = String::new();
        for &child in &node.children {
            let Some(node) = self.view.tree.get(child) else {
                continue;
            };
            match &node.kind {
                Kind::Text(t) => out.push_str(t),
                Kind::Element(_) => out.push_str(&self.text_of(node)),
                _ => {}
            }
        }
        out
    }

    /// Whether a tag draws where it is. Portals, sheets and dialogs draw in
    /// their regions. A toast is the shell's, over the window, and an
    /// EventSource a stream the shell holds (`shell_widgets.h`); neither is
    /// here yet.
    fn drawn_in_place(tag: &str) -> bool {
        !matches!(tag, "Portal" | "Sheet" | "Dialog" | "Toast" | "EventSource")
    }

    fn element(&self, id: u32, node: &Node, tag: &str) -> Option<AnyElement> {
        if !Self::drawn_in_place(tag) {
            return None;
        }
        let el = self.content(self.accessible(div().id(("yel", id as usize)), node), id, node);
        Some(match tag {
            "VStack" | "HStack" => {
                let el = if tag == "VStack" {
                    el.flex().flex_col()
                } else {
                    el.flex().flex_row()
                };
                let el = self.style(el.gap(px(8.)), node);
                self.clickable(el, id, node)
                    .children(self.children(node))
                    .into_any_element()
            }
            // The web's reorderable lists (`widgets/sortable.svelte`): a box
            // each, the dragging theirs (`yel_drag.rs`).
            "Box" | "div" | "section" | "span" | "p" | "Sortable" | "SortableItem" | "DropZone" => self
                .clickable(self.style(el, node), id, node)
                .children(self.children(node))
                .into_any_element(),
            "Text" => {
                let el = match node
                    .attribute("aria-level")
                    .and_then(Value::as_f64)
                    .filter(|_| node.attribute("role").and_then(Value::as_str) == Some("heading"))
                {
                    Some(level) => self.type_role(el, heading(level)),
                    None => el,
                };
                // Its text as an attribute (`Text { text: row.title }`), or
                // its children.
                let said = node
                    .children
                    .is_empty()
                    .then(|| node.attribute("text").and_then(Value::as_str))
                    .flatten()
                    .map(|text| self.words(id, node, text.to_string()));
                self.clickable(self.style(el, node), id, node)
                    .children(said)
                    .children(self.children(node))
                    .into_any_element()
            }
            "Separator" => {
                let vertical = node.attribute("orientation").and_then(Value::as_str) == Some("vertical");
                crate::ui::Separator::new(el, *self.traits, vertical)
                    .over(self.restyle(node).over())
                    .into_any_element()
            }
            "Swatch" => {
                let hue = node.attribute("hue").and_then(Value::as_str).unwrap_or_default();
                crate::ui::Swatch::new(el, *self.traits, hue.to_string())
                    .over(self.restyle(node).over())
                    .into_any_element()
            }
            "Button" => self.button(el, id, node),
            "Icon" => self.icon(el, node),
            "Input" | "Textarea" => self.input(el, id, node, tag == "Textarea"),
            "NavSection" => self.nav_section(el, node),
            "NavLink" => self.nav_link(el, node),
            "NavSwitcher" => self.nav_switcher(el, node),
            "NavTree" => self.nav_tree(el, node),
            "List" => self.list(el, node),
            "Tabs" => self.tabs(el, node),
            "SegmentedControl" => self.segmented_control(el, node),
            "Chip" => self.chip(el, node),
            "ListGroup" => self.list_group(el, node),
            "ListRow" => self.list_row(el, node),
            "Popover" => self.popover(el, id, node),
            "Select" => self.select(el, id, node),
            "Menu" => self.menu(el, id, node),
            "ActionMenu" => self.action_menu(el, id, node),
            "ButtonGroup" => {
                let vertical = node.attribute("orientation").and_then(Value::as_str) == Some("vertical");
                let nested = node
                    .children
                    .iter()
                    .any(|&c| self.view.tree.get(c).is_some_and(|c| c.tag() == Some("ButtonGroup")));
                crate::ui::ButtonGroup::new(el, vertical)
                    .nested(nested)
                    .children(self.children(node))
                    .over(self.restyle(node).over())
                    .into_any_element()
            }
            "Spinner" => self.spinner(el, node),
            "Avatar" => self.avatar(el, node),
            "StatusBadge" => self.status_badge(el, node),
            "DescriptionList" => self.description_list(el, node),
            "Alert" => self.alert(el, node),
            "Tooltip" => self.tooltip(el, id, node),
            "Html" => self.html(el, id, node),
            "Switch" | "Checkbox" => self.toggle_control(el, node, tag == "Switch"),
            "ScrollLane" => self.scroll_lane(el, node),
            "InlineMessage" => self.inline_message(el, node),
            "Badge" => self.badge(el, node),
            "Kbd" => self.kbd(el, node),
            "EmptyState" => self.empty_state(el, node),
            "Item" => self.item(el, id, node),
            "Tree" => self.tree_view(el, id, node),
            "Breadcrumb" => self.breadcrumb(el, node),
            "Table" => self.table(el, node),
            "FormField" => self.form_field(el, node),
            "RadioGroup" => self.radio_group(el, id, node),
            "Plot" => self.plot(el, id, node),
            // Out of a Plot, only what it holds: a box, as a block.
            "Mark" => self.mark(el, node).into_any_element(),
            _ => self.placeholder(el, node, tag),
        })
    }

    /// A node with a `click` listener tells the app; one with a `to` goes there.
    fn clickable(&self, el: Stateful<Div>, _id: u32, node: &Node) -> Stateful<Div> {
        match self.on_click_of(node) {
            Some(handler) => el.cursor_pointer().on_click(handler),
            None => el,
        }
    }

    /// What a press on `node` does: tell the app (`click`), go to its `to`.
    fn on_click_of(
        &self,
        node: &Node,
    ) -> Option<impl Fn(&ClickEvent, &mut gpui::Window, &mut App) + 'static> {
        let handler = node.listener("click");
        let to = node
            .attribute("to")
            .and_then(Value::as_str)
            .map(str::to_string);
        if handler.is_none() && to.is_none() {
            return None;
        }
        let handle = self.view.handle.clone();
        let entity = self.entity.clone();
        Some(move |event: &ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            if let Some(to) = &to {
                go_to(&entity, &handle, to, cx);
            }
            if let Some(handler) = handler {
                handle.dispatch(handler, click(event));
            }
        })
    }

    /// Sends `event` to the node's `name` listener, if it has one.
    fn tell(&self, node: &Node, name: &str) -> Option<impl Fn(Event) + 'static> {
        let handler = node.listener(name)?;
        let handle = self.view.handle.clone();
        Some(move |event| handle.dispatch(handler, event))
    }

    fn type_role(&self, el: Stateful<Div>, role: &str) -> Stateful<Div> {
        self.tokens().type_role(el, role)
    }

    /// yel's style vocabulary on `el`. What it doesn't draw yet it leaves.
    fn style(&self, el: Stateful<Div>, node: &Node) -> Stateful<Div> {
        let stack = matches!(node.tag(), Some("VStack") | Some("HStack"));
        let el = restyle(&self.tokens(), el, &node.styles, stack);
        // A pane's scroll is kept, for its bars to read and move.
        let (across, down) = Self::scrolls(node);
        match (across || down).then(|| self.id_of(node)).flatten() {
            Some(id) => el.track_scroll(&self.scroll_of(id).handle),
            None => el,
        }
    }

    /// `node`'s own style, as data a component applies over its look.
    fn restyle(&self, node: &Node) -> Restyle {
        let (across, down) = Self::scrolls(node);
        let scroll = (across || down).then(|| self.id_of(node)).flatten().map(|id| self.scroll_of(id));
        Restyle {
            traits: *self.traits,
            styles: node.styles.clone(),
            stack: matches!(node.tag(), Some("VStack") | Some("HStack")),
            scroll,
        }
    }

    /// The colour an icon takes when it names none: its own or the nearest
    /// `fg` above it, a button's ink, else the default.
    fn ink(&self, node: &Node) -> Rgba {
        let mut at = Some(node);
        while let Some(node) = at {
            if let Some(color) = node
                .styles
                .get("fg")
                .and_then(|v| self.named_color("fg", v))
            {
                return color;
            }
            match node.tag() {
                Some("Button") => return self.button_ink(node, "default"),
                Some("Menu") => return self.button_ink(node, "ghost"),
                _ => {}
            }
            at = (node.parent != 0)
                .then(|| self.view.tree.get(node.parent))
                .flatten();
        }
        self.color("fg.default")
    }

    /// `muted` as an `fg`: `fg.muted`, else `color.muted`; `bg/layer` as it says.
    fn named_color(&self, role: &str, value: &Value) -> Option<Rgba> {
        self.tokens().named_color(role, value)
    }

    /// A Button's ink (`components/button.cc`'s `ColorsOf`): its filled or
    /// secondary variant's, else the foreground; disabled, the foreground at
    /// 55%.
    fn button_ink(&self, node: &Node, default_variant: &str) -> Rgba {
        self.variant_ink(
            node.attribute("variant").and_then(Value::as_str).unwrap_or(default_variant),
            node.attribute("disabled").is_some_and(Value::truthy),
        )
    }

    /// A button variant's ink; disabled, the foreground at 55%.
    fn variant_ink(&self, variant: &str, disabled: bool) -> Rgba {
        crate::ui::variant_ink(&self.tokens(), variant, disabled)
    }

    /// The component library's Button, as `components/button.cc` styles an
    /// app's: its variant's surface, hover, ink and edge, its size's box and
    /// type, `capsule` round ends; disabled the foreground at 10% and 55%.
    fn button(&self, el: Stateful<Div>, _id: u32, node: &Node) -> AnyElement {
        let button = self.button_look(el, node, "default", "default");
        match self.on_click_of(node) {
            Some(handler) if button.enabled() => button.on_click(handler).into_any_element(),
            _ => button.into_any_element(),
        }
    }

    /// A button on `el` as the node says (`StyleButton`, `StyleBarItem`):
    /// `variant` and `size` from it, else these; its children, and its own
    /// style over its look.
    fn button_look(
        &self,
        el: Stateful<Div>,
        node: &Node,
        default_variant: &str,
        default_size: &str,
    ) -> crate::ui::Button {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let disabled = node
            .attribute("disabled")
            .is_some_and(|v| v.truthy() && v.as_str() != Some("false"));
        crate::ui::Button::new(el, *self.traits)
            .variant(attr("variant").unwrap_or(default_variant).to_string())
            .size(attr("size").unwrap_or(default_size).to_string())
            .disabled(disabled)
            .capsule(attr("shape") == Some("capsule"))
            .ink(self.button_ink(node, default_variant))
            .in_bar(self.in_bar(node))
            .square(self.joined(node))
            .children(self.children(node))
            .over(self.restyle(node).over())
    }

    /// A Phosphor glyph (`ui::Icon`): `name`, `variant`, `size` (the ladder
    /// or pixels), `color` (a colour token's name, else the ink it sits in).
    fn icon(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let color = attr("color")
            .filter(|c| *c != "default")
            .and_then(|c| self.named_color("fg", &Value::Str(c.into())))
            .unwrap_or_else(|| self.ink(node));
        crate::ui::Icon::new(el, attr("name").map(str::to_string), crate::icons::size(attr("size")), color)
            .variant(attr("variant").unwrap_or_default().to_string())
            .into_any_element()
    }

    /// A text field the user edits (`ui::TextField`): its text the field's
    /// state (`sync_fields`). Its `keyup` goes to the app, ahead of the
    /// field's bindings (its `keydown` is `AppView::key_down`'s); Enter in
    /// one line is its `change`.
    fn input(&self, el: Stateful<Div>, id: u32, node: &Node, multiline: bool) -> AnyElement {
        let text = |name: &str| node.attribute(name).and_then(Value::as_str).unwrap_or_default().to_string();
        let name = Some(text("aria-label")).filter(|n| !n.is_empty()).unwrap_or_else(|| text("placeholder"));
        let (up, entity) = (self.entity.clone(), self.entity.clone());
        crate::ui::TextField::new(("yel-field", id as usize), el, *self.traits, multiline)
            .title(text("variant") == "title")
            .disabled(node.attribute("disabled").is_some_and(Value::truthy))
            .readonly(node.attribute("readonly").is_some_and(Value::truthy))
            .state(self.view.fields.get(&id).map(|field| field.state.clone()))
            .label(name)
            .placeholder(text("placeholder"))
            .on_key_up(move |event, cx| {
                let _ = up.update(cx, |view, _| view.bubble(id, "keyup", key_event(&event.keystroke, false)));
            })
            .on_commit(move |cx| {
                let _ = entity.update(cx, |view, cx| view.committed(id, cx));
            })
            .over(self.restyle(node).over())
            .into_any_element()
    }

    /// A labelled group of nav rows (`ui::NavSection`): `label`, `separated`.
    fn nav_section(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        crate::ui::NavSection::new(el, *self.traits)
            .label(node.attribute("label").and_then(Value::as_str).map(str::to_string))
            .separated(node.attribute("separated").is_some_and(Value::truthy))
            .children(self.children(node))
            .into_any_element()
    }

    /// The sidebar's tree (`ui::NavTree`): its `items` (JSON: id, label,
    /// icon, to, badge, open, children). A row goes to its `to`; what the
    /// user opens or closes stays for as long as the app runs. `color-dot`:
    /// each row's `icon` is a label hue (`cyan`), drawn as a dot.
    fn nav_tree(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let items: Vec<crate::ui::NavItem> = node
            .attribute("items")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let (entity, handle) = (self.entity.clone(), self.view.handle.clone());
        crate::ui::NavTree::new(el, *self.traits, items)
            .flipped(self.view.flipped.clone())
            .location(self.view.location.clone())
            .dots(node.attribute("variant").and_then(Value::as_str) == Some("color-dot"))
            .on_go(move |to, cx| go_to(&entity, &handle, to, cx))
            .on_toggle(self.flip(String::new()))
            .into_any_element()
    }



    /// A choice of one (`ui::Select`): its `items` (value, label, icon,
    /// disabled), `value` chosen, `placeholder`, `size`, `variant`. Choosing
    /// tells the app the value (`change`).
    fn select(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let choices: Vec<crate::ui::Choice> = attr("items")
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let select = crate::ui::Select::new(
            ("select", id as usize),
            el,
            *self.traits,
            choices,
            attr("value").unwrap_or_default(),
        )
        .size(attr("size").unwrap_or("default").to_string())
        .secondary(attr("variant") == Some("secondary"))
        .form(self.in_settings_row(node))
        .disabled(node.attribute("disabled").is_some_and(Value::truthy))
        .placeholder(attr("placeholder").unwrap_or_default().to_string())
        .over(self.restyle(node).over());
        match self.tell(node, "change") {
            Some(tell) => select.on_change(move |value, _| tell(Event::Value(value.to_string()))).into_any_element(),
            None => select.into_any_element(),
        }
    }

    /// A menu button (`ui::Menu`): a Button (ghost, sm unless said) around
    /// its children; pressed, its `items` (id, label, icon, shortcut, to,
    /// variant, disabled, separator) under it at its `align` edge, after
    /// its `heading`.
    fn menu(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let trigger = self.button_look(div().id("trigger"), node, "ghost", "sm");
        crate::ui::Menu::new(("menu", id as usize), el, *self.traits, trigger, menu_items(node))
            .heading(attr("heading").map(str::to_string))
            .align_end(attr("align") == Some("end"))
            .on_choose(self.choose(node))
            .into_any_element()
    }

    /// What choosing a menu's row does: go to its `to`, or tell the
    /// owner's `action` its id.
    fn choose(&self, node: &Node) -> impl Fn(&crate::ui::MenuItem, &mut App) + 'static {
        let (entity, handle, action) = (self.entity.clone(), self.view.handle.clone(), node.listener("action"));
        move |item, cx| {
            if !item.to.is_empty() {
                go_to(&entity, &handle, &item.to, cx);
            } else if let Some(action) = action {
                handle.dispatch(action, Event::Value(item.id.clone()));
            }
        }
    }

    /// A modal (`ui::Dialog`), while `open`: its `title`, `description` and
    /// children. Closing it tells the app (`close`); its `open` decides.
    fn dialog(&self, id: u32, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let tell = self.tell(node, "close");
        crate::ui::Dialog::new(id as usize, *self.traits, attr("title").unwrap_or_default().to_string())
            .description(attr("description").map(str::to_string))
            .on_close(move |_| {
                if let Some(tell) = &tell {
                    tell(Event::None);
                }
            })
            .children(self.children(node))
            .into_any_element()
    }

    /// The busy mark (`ui::Spinner`), in the current ink.
    fn spinner(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let size = node.attribute("size").and_then(Value::as_str).unwrap_or("sm");
        crate::ui::Spinner::new(el, size, self.ink(node)).over(self.restyle(node).over()).into_any_element()
    }

    /// A person (`ui::Avatar`): `label`'s initials, `size`, `variant`
    /// square, `ring`, a `status` or `presence` dot.
    fn avatar(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str).map(str::to_string);
        crate::ui::Avatar::new(el, *self.traits, attr("label").unwrap_or_default())
            .size(attr("size").unwrap_or_else(|| "md".into()))
            .square(attr("variant").as_deref() == Some("square"))
            .status(attr("status"))
            .presence(attr("presence"))
            .ring(attr("ring"))
            .over(self.restyle(node).over())
            .into_any_element()
    }

    /// A verdict (`ui::StatusBadge`): `variant`'s mark, `icon` over its
    /// glyph, `size`, then `text`.
    fn status_badge(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        crate::ui::StatusBadge::new(
            el,
            *self.traits,
            attr("variant").unwrap_or("success").to_string(),
            attr("size").unwrap_or("sm").to_string(),
            attr("text").unwrap_or_default().to_string(),
        )
        .icon(attr("icon").map(str::to_string))
        .over(self.restyle(node).over())
        .into_any_element()
    }

    /// Labelled values (`ui::DescriptionList`): its `items` (label, value,
    /// format, mono, status, to), `labelPosition` `side`, `columns`. A
    /// value is a status, the reader's words (`format`), or a link (`to`,
    /// said as `navigate`).
    fn description_list(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let items: Vec<serde_json::Value> = node
            .attribute("items")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let field = |item: &serde_json::Value, name: &str| item[name].as_str().unwrap_or_default().to_string();
        let some = |s: String| (!s.is_empty()).then(|| SharedString::from(s));
        let descriptions = items
            .iter()
            .map(|item| {
                let (value, status) = (field(item, "value"), field(item, "status"));
                crate::ui::Description {
                    label: field(item, "label").into(),
                    value: if status.is_empty() { described_value(&value, &field(item, "format")) } else { value }.into(),
                    status: some(status),
                    to: some(field(item, "to")),
                    mono: item["mono"].as_bool().unwrap_or(false),
                }
            })
            .collect();
        let columns = node.attribute("columns").and_then(Value::as_f64).map_or(2, |c| (c as i64).clamp(1, 4) as usize);
        let list = crate::ui::DescriptionList::new(el, *self.traits, descriptions)
            .side(node.attribute("labelPosition").and_then(Value::as_str) == Some("side"))
            .columns(columns)
            .over(self.restyle(node).over());
        match self.tell(node, "navigate") {
            Some(tell) => list.on_navigate(move |to, _| tell(Event::Value(to.to_string()))).into_any_element(),
            None => list.into_any_element(),
        }
    }

    /// A block notice (`ui::Alert`): `variant`, `icon`, `title`, then its
    /// children.
    fn alert(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        crate::ui::Alert::new(
            el,
            *self.traits,
            attr("variant").unwrap_or("default").to_string(),
            attr("icon").map(str::to_string),
            attr("title").unwrap_or_default().to_string(),
        )
        .children(self.children(node))
        .over(self.restyle(node).over())
        .into_any_element()
    }

    /// A hint over what it wraps (`components/tooltip.cc`): after
    /// `motion.tooltip-delay` on it, a bubble 6px off its `side` (top unless
    /// said), `px-1.5 py-1 rounded-md` in the default button's colours,
    /// 12px on 16.2. A tab in a line puts the rest at its end, at 80%.
    fn tooltip(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let text = attr("text").unwrap_or_default().to_string();
        let el = el
            .flex()
            .flex_row()
            .flex_none()
            .children(self.children(node));
        if text.is_empty() {
            return self.style(el, node).into_any_element();
        }
        let delay =
            std::time::Duration::from_millis(self.number("motion.tooltip-delay", 700.) as u64);
        let heading = node.attribute("heading").is_some_and(Value::truthy);
        let side = attr("side").unwrap_or("top").to_string();
        let traits = *self.traits;
        let el = self.style(el.relative(), node);
        crate::ui::Tooltip::new(("tooltip", id as usize), el, delay, move || {
            crate::ui::tooltip_bubble(&Ink(&traits), &text, heading, &side)
        })
        .into_any_element()
    }
}

impl Draw<'_> {

    /// A Switch or a Checkbox (`ui::Toggle`): `checked`, `disabled`, its
    /// `label`. A press tells the app the new state (`change`, "true" or
    /// "false").
    fn toggle_control(&self, el: Stateful<Div>, node: &Node, switch: bool) -> AnyElement {
        let checked = node.attribute("checked").is_some_and(Value::truthy);
        let toggle = crate::ui::Toggle::new(el, *self.traits, switch, checked)
            .form(self.in_settings_row(node))
            .disabled(node.attribute("disabled").is_some_and(Value::truthy))
            .label(node.attribute("label").and_then(Value::as_str).map(str::to_string))
            .over(self.restyle(node).over());
        match node.listener("change") {
            Some(change) => {
                let handle = self.view.handle.clone();
                toggle
                    .on_toggle(move |on, _| handle.dispatch(change, Event::Value(on.to_string())))
                    .into_any_element()
            }
            None => toggle.into_any_element(),
        }
    }

    /// A lane that scrolls along its `axis` (`ui::ScrollLane`), `reverse`d
    /// or not, with its bars, its ends faded or blurred (`edge`) over `fade`.
    fn scroll_lane(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let horizontal = node.attribute("axis").and_then(Value::as_str) != Some("vertical");
        // On the Mac look, AppKit 26's soft scroll edge, whichever is asked.
        let edge = match node.attribute("edge").and_then(Value::as_str) {
            _ if crate::ui::select::mac_pop_ups(self.traits) => gpui::EdgeKind::Soft,
            Some("blur") => gpui::EdgeKind::Blur,
            _ => gpui::EdgeKind::Fade,
        };
        let reach = node.attribute("fade").and_then(Value::as_f64).unwrap_or(0.) as f32;
        let lane = crate::ui::ScrollLane::new(el, horizontal)
            .reversed(!horizontal && node.attribute("reverse").is_some_and(Value::truthy))
            .edge(edge, reach, gpui::rgb_to_hsla(self.color("bg.default")))
            .children(self.children(node))
            .over(self.restyle(node).over());
        match self.id_of(node).filter(|_| !self.ghost) {
            Some(id) => lane.scroll(self.scroll_of(id), self.bars(id, horizontal, !horizontal)),
            None => lane,
        }
        .into_any_element()
    }

    /// A Plot (`components/plot.cc`): its scales and rules from its props,
    /// its Marks (through an app's `for`) placed on it, and a drag on empty
    /// space told as `select`.
    fn plot(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let text = |name: &str| node.attribute(name).and_then(Value::as_str);
        let number = |name: &str| node.attribute(name).and_then(Value::as_f64).map(|n| n as f32);
        let x = text("x").and_then(crate::ui::Scale::parse).unwrap_or_default();
        let y = text("y").and_then(crate::ui::Scale::parse).unwrap_or_else(|| crate::ui::Scale::linear(0., 1.));
        let ticks = text("yTicks").map(crate::ui::Tick::parse_all).unwrap_or_default();
        let ink = crate::ui::PlotInk {
            rule: self.color("border.default"),
            minor: self.color("border.subtle"),
            label: self.color("fg.muted"),
            accent: self.color("color.accent"),
        };
        // Its Marks, and anything else it holds, over its surface.
        let mut ids = Vec::new();
        self.flatten(node, &mut ids, 0);
        let (mut marks, mut others) = (Vec::new(), Vec::new());
        for child in ids {
            let Some(child_node) = self.view.tree.get(child) else {
                continue;
            };
            if child_node.tag() == Some("Mark") {
                let word = |name: &str| child_node.attribute(name).map(value_text);
                let element = self.content(self.accessible(div().id(("yel", child as usize)), child_node), child, child_node);
                marks.push(crate::ui::Mark {
                    x: word("x"),
                    y0: word("y0"),
                    y1: word("y1"),
                    element: self.mark(element, child_node),
                });
            } else {
                others.extend(self.node(child));
            }
        }
        let plot = crate::ui::Plot::new(("yel-plot", id as usize), el, ink)
            .scales(x, y)
            .grid(number("gridY").unwrap_or(0.), number("gridYMinor").unwrap_or(0.))
            .steps(number("stepHeight").unwrap_or(0.), number("scrollTo"))
            .now_line(text("nowLine") == Some("minutes-of-day"))
            .ticks(ticks, number("gutter").unwrap_or(56.))
            .label(text("label").unwrap_or("Plot").to_string())
            .marks(marks)
            .children(others)
            .over(self.restyle(node).over());
        let plot = match self.id_of(node).filter(|_| !self.ghost) {
            Some(at) => plot.scroll(self.scroll_of(at), self.bars(at, false, true)),
            None => plot,
        };
        match self.tell(node, "select") {
            Some(tell) => plot.on_select(move |x, y0, y1, _| tell(Event::Select { x, y0, y1 })).into_any_element(),
            None => plot.into_any_element(),
        }
    }

    /// A Mark's own box: what's in it fills its width, as a block's does.
    fn mark(&self, el: Stateful<Div>, node: &Node) -> Stateful<Div> {
        self.style(el.flex().flex_col(), node).children(self.children(node))
    }

    /// Whether a node is drawn in the toolbar (a Portal to `app-title` or
    /// `app-actions` holds it).
    /// Whether `node` is a settings row's control (a ListRow's child, or in
    /// a stack in one), which a Mac draws as a form's.
    fn in_settings_row(&self, node: &Node) -> bool {
        let mut at = self.view.tree.get(node.parent);
        while let Some(parent) = at {
            match parent.tag() {
                Some("ListRow") => return true,
                Some("HStack") | Some("VStack") => at = self.view.tree.get(parent.parent),
                _ => return false,
            }
        }
        false
    }

    fn in_bar(&self, node: &Node) -> bool {
        matches!(self.portal_of(node), Some("app-title") | Some("app-actions"))
    }

    /// Where a button sits in the ButtonGroup it's in (`JoinButtonGroup`):
    /// square after the first and before the last.
    fn joined(&self, node: &Node) -> crate::ui::Square {
        let Some(group) = self.view.tree.get(node.parent).filter(|g| g.tag() == Some("ButtonGroup")) else {
            return crate::ui::Square::NONE;
        };
        let at = group
            .children
            .iter()
            .position(|&c| self.view.tree.get(c).is_some_and(|c| std::ptr::eq(c, node)));
        let Some(at) = at else {
            return crate::ui::Square::NONE;
        };
        crate::ui::Square {
            start: at > 0,
            end: at + 1 < group.children.len(),
            vertical: group.attribute("orientation").and_then(Value::as_str) == Some("vertical"),
        }
    }

    /// The region the nearest Portal over `node` draws it in, if one does.
    fn portal_of(&self, node: &Node) -> Option<&str> {
        let mut at = self.view.tree.get(node.parent);
        while let Some(node) = at {
            if node.tag() == Some("Portal") {
                return node.attribute("to").and_then(Value::as_str);
            }
            at = (node.parent != 0)
                .then(|| self.view.tree.get(node.parent))
                .flatten();
        }
        None
    }

    /// An app's actions (`ui::ActionMenu`): the main action (its children
    /// its face, the node's own click it) and a caret that opens the rest,
    /// `items` (a row with a `to` goes there; the rest tell `action` their
    /// id).
    fn action_menu(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let disabled = node
            .attribute("disabled")
            .is_some_and(|v| v.truthy() && v.as_str() != Some("false"));
        let menu = crate::ui::ActionMenu::new(("action-menu", id as usize), el, *self.traits, menu_items(node))
            .variant(attr("variant").unwrap_or("accent").to_string())
            .size(attr("size").unwrap_or("sm").to_string())
            .disabled(disabled)
            .ink(self.button_ink(node, "accent"))
            .in_bar(self.in_bar(node))
            .label(attr("label").map(str::to_string))
            .on_choose(self.choose(node))
            .children(self.children(node))
            .over(self.restyle(node).over());
        match self.on_click_of(node) {
            Some(handler) => menu.on_click(handler).into_any_element(),
            None => menu.into_any_element(),
        }
    }

    /// A segmented control (`ui::Tabs`) of its Tab children (each a
    /// `value`, else its text). A press tells the app the tab's `value`
    /// (`change`).
    fn tabs(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let variant = attr("variant").unwrap_or("secondary");
        let tabs = node
            .children
            .iter()
            .filter_map(|&c| self.view.tree.get(c))
            .filter(|n| n.tag() == Some("Tab"))
            .map(|tab| crate::ui::Tab {
                value: tab
                    .attribute("value")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| self.text_of(tab))
                    .into(),
                label: self.spoken(tab).into(),
                children: self.children(tab),
            })
            .collect();
        let chosen = attr("value").map(|v| SharedString::from(v.to_string()));
        let tabs = crate::ui::Tabs::new(el, *self.traits, tabs, chosen)
            .variant(variant.to_string())
            .size(attr("size").unwrap_or("md").to_string())
            .capsule(attr("shape") == Some("capsule"))
            .in_bar(self.in_bar(node))
            .over(self.restyle(node).over());
        match node.listener("change") {
            Some(change) => {
                let handle = self.view.handle.clone();
                tabs.on_change(move |value, _| handle.dispatch(change, Event::Value(value.to_string())))
                    .into_any_element()
            }
            None => tabs.into_any_element(),
        }
    }

    /// A few exclusive choices in one track (`SegmentedControl`): the
    /// shell's tabs track, as the web shell's is, its segments the `items`
    /// (value, label, icon, title), `value` chosen. A choice tells the app
    /// (`change`, the segment's value).
    fn segmented_control(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct Segment {
            value: String,
            label: String,
            icon: String,
            title: String,
        }
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        let segments: Vec<Segment> = attr("items").and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        let ink = self.ink(node);
        let tabs = segments
            .into_iter()
            .map(|segment| {
                let mut children = Vec::new();
                if !segment.icon.is_empty() {
                    children.push(crate::icons::icon(&segment.icon, "", crate::icons::size(Some("chrome")), ink).into_any_element());
                }
                if !segment.label.is_empty() {
                    children.push(div().child(SharedString::from(segment.label.clone())).into_any_element());
                }
                let said = [&segment.label, &segment.title, &segment.value].into_iter().find(|s| !s.is_empty()).cloned();
                crate::ui::Tab {
                    value: segment.value.into(),
                    label: said.unwrap_or_default().into(),
                    children,
                }
            })
            .collect();
        let el = match attr("label") {
            Some(label) if !label.is_empty() => el.aria_label(label.to_string()),
            _ => el,
        };
        let chosen = attr("value").map(|v| SharedString::from(v.to_string()));
        let tabs = crate::ui::Tabs::new(el, *self.traits, tabs, chosen)
            .variant("secondary")
            .size(attr("size").unwrap_or("sm").to_string())
            .over(self.restyle(node).over());
        match node.listener("change") {
            Some(change) => {
                let handle = self.view.handle.clone();
                tabs.on_change(move |value, _| handle.dispatch(change, Event::Value(value.to_string())))
                    .into_any_element()
            }
            None => tabs.into_any_element(),
        }
    }

    /// A token (`ui::Chip`): a hue's `dot` or an `icon`, its children its
    /// text; pressed, the app's `click`; `removable`, a remove mark telling
    /// its `remove`.
    fn chip(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str).map(str::to_string);
        let flag = |name: &str| node.attribute(name).is_some_and(|v| v.truthy() && v.as_str() != Some("false"));
        let chip = crate::ui::Chip::new(el, *self.traits)
            .size(attr("size").as_deref().unwrap_or("md"))
            .dot(attr("dot"))
            .icon(attr("icon"))
            .selected(flag("selected"))
            .disabled(flag("disabled"))
            .label(attr("label").unwrap_or_default())
            .children(self.children(node))
            .over(self.restyle(node).over());
        let chip = match self.on_click_of(node) {
            Some(press) => chip.on_click(press),
            None => chip,
        };
        match node.listener("remove").filter(|_| flag("removable")) {
            Some(remove) => {
                let handle = self.view.handle.clone();
                chip.on_remove(move |event, _, _| handle.dispatch(remove, click(event))).into_any_element()
            }
            None => chip.into_any_element(),
        }
    }

    /// Settings rows under a `label`, a `description` under them
    /// (`ui::SettingsGroup`).
    fn list_group(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str).map(str::to_string);
        crate::ui::SettingsGroup::new(el, *self.traits)
            .label(attr("label"))
            .description(attr("description"))
            .children(self.children(node))
            .over(self.restyle(node).over())
            .into_any_element()
    }

    /// A settings row (`ui::SettingsRow`): its `label`, `description`,
    /// `icon` or `dot`, `value`, and its control (its children). With no
    /// control, its `to` or `click` makes it a button.
    fn list_row(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str).map(str::to_string);
        let row = crate::ui::SettingsRow::new(el, *self.traits, attr("label").unwrap_or_default())
            .description(attr("description"))
            .icon(attr("icon"))
            .dot(attr("dot"))
            .value(attr("value"))
            .disabled(node.attribute("disabled").is_some_and(|v| v.truthy() && v.as_str() != Some("false")))
            .children(self.children(node))
            .over(self.restyle(node).over());
        match self.on_click_of(node) {
            Some(press) => row.on_click(press).into_any_element(),
            None => row.into_any_element(),
        }
    }

    /// A floating panel beside a button (`Popover`): its `PopoverTrigger`
    /// is the button (`variant` ghost and `size` icon-sm unless said, named
    /// by `label`, its children its face); its `PopoverContent` what opens,
    /// hung from the button's `align` edge, kept open while its controls
    /// change if it `keep`s, named by its `title`.
    fn popover(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let part = |tag: &str| {
            node.children
                .iter()
                .filter_map(|&c| self.view.tree.get(c))
                .find(|n| n.tag() == Some(tag))
        };
        let trigger_node = part("PopoverTrigger");
        let content_node = part("PopoverContent");
        let text = |node: Option<&Node>, name: &str| {
            node.and_then(|n| n.attribute(name)).and_then(Value::as_str).map(str::to_string)
        };
        let base = match text(trigger_node, "label").filter(|l| !l.is_empty()) {
            Some(label) => div().id("trigger").aria_label(label),
            None => div().id("trigger"),
        };
        let trigger = match trigger_node {
            Some(trigger) => self.button_look(base, trigger, "ghost", "icon-sm"),
            None => crate::ui::Button::new(base, *self.traits).variant("ghost").size("icon-sm"),
        };
        let align = crate::ui::Align::named(text(content_node, "align").as_deref());
        let keep = content_node.and_then(|n| n.attribute("keep")).is_some_and(|v| v.truthy() && v.as_str() != Some("false"));
        let title = text(content_node, "title").filter(|t| !t.is_empty());
        let traits = *self.traits;
        let live = trigger.enabled();
        let root = self.style(el, node).relative().flex().flex_none();
        // On a Mac, a window of its own, as AppKit's popovers are: what it
        // holds drawn there from its node, as the app changes it.
        if crate::ui::select::mac_pop_ups(self.traits) {
            let content_id = node
                .children
                .iter()
                .copied()
                .find(|&c| self.view.tree.get(c).is_some_and(|n| n.tag() == Some("PopoverContent")));
            let entity = self.entity.clone();
            let content: crate::ui::PanelContent = Rc::new(move |_, cx| {
                let (Some(app), Some(content_id)) = (entity.upgrade(), content_id) else {
                    return Vec::new();
                };
                let draw = Draw::new(&app, &traits, cx);
                draw.view.tree.get(content_id).map(|n| draw.children(n)).unwrap_or_default()
            });
            // (It reads the app as it draws, so gpui draws it again as the
            // app changes.)
            let (dark, fg) = (traits.is_dark(), self.color("fg.default"));
            let open: crate::ui::popover::OpenWindow = Rc::new(move |at, dismiss, _, cx| {
                crate::ui::open_panel(at, align, dark, keep, title.clone(), fg, content.clone(), dismiss, cx)
            });
            return crate::ui::Popover::new(("popover", id as usize), root, trigger, live, |_| div().into_any_element())
                .in_window(Some(open))
                .into_any_element();
        }
        let content = content_node.map(|n| self.children(n)).unwrap_or_default();
        crate::ui::Popover::new(("popover", id as usize), root, trigger, live, move |dismiss| {
            crate::ui::panel(&Ink(&traits), align, keep, title, content, dismiss)
        })
        .into_any_element()
    }

    /// A status line (`ui::InlineMessage`): `variant`'s icon (`icon` over
    /// it) and its text.
    fn inline_message(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        crate::ui::InlineMessage::new(
            el,
            *self.traits,
            attr("variant").unwrap_or("warning").to_string(),
            attr("icon").map(str::to_string),
            attr("size") == Some("small"),
            self.text_of(node),
        )
        .over(self.restyle(node).over())
        .into_any_element()
    }

    /// A pill (`ui::Badge`).
    fn badge(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str).unwrap_or_default();
        let size = Some(attr("size")).filter(|s| !s.is_empty()).unwrap_or("md");
        crate::ui::Badge::new(el, *self.traits, attr("color").to_string(), size.to_string())
            .children(self.children(node))
            .over(self.restyle(node).over())
            .into_any_element()
    }

    /// A shortcut (`ui::Kbd`): each of its `keys` a cap.
    fn kbd(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let keys = node.attribute("keys").and_then(Value::as_str).unwrap_or_default();
        crate::ui::Kbd::new(el, *self.traits, keys).over(self.restyle(node).over()).into_any_element()
    }

    /// Nothing to show yet (`ui::EmptyState`): an icon, a title, a
    /// description, and an action that goes to `to` or tells the app.
    fn empty_state(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| {
            node.attribute(name).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
        };
        let on_action: Option<Box<dyn Fn(&mut App)>> = match attr("to") {
            Some(to) => {
                let (handle, entity) = (self.view.handle.clone(), self.entity.clone());
                Some(Box::new(move |cx: &mut App| go_to(&entity, &handle, &to, cx)))
            }
            None => self
                .tell(node, "action")
                .map(|tell| Box::new(move |_: &mut App| tell(Event::None)) as Box<dyn Fn(&mut App)>),
        };
        crate::ui::EmptyState::new(el, *self.traits, attr("title").unwrap_or_default())
            .size(attr("size").unwrap_or_else(|| "medium".into()))
            .icon(attr("icon"))
            .description(attr("description"))
            .action(attr("actionLabel"), attr("actionIcon"), on_action)
            .border(node.attribute("border").is_some_and(Value::truthy))
            .over(self.restyle(node).over())
            .into_any_element()
    }

    /// A list of rows (`ui::List`); its `emptyLabel` when it has none.
    fn list(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        crate::ui::List::new(el, *self.traits)
            .empty(node.attribute("emptyLabel").and_then(Value::as_str).map(str::to_string))
            .children(self.children(node))
            .over(self.restyle(node).over())
            .into_any_element()
    }

    /// A Tree (`ui::Tree`): its Items nested by `parent` (the `value` of the
    /// one it's under). Parents start open, or closed with `collapsed`; what
    /// the user opens or closes stays for as long as the app runs. `layers`,
    /// `dividers`, `isEmphasized`. Its rows may be a data handle's (bound
    /// by the tree, `runtime::dom`).
    fn tree_view(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let tree = &self.view.tree;
        let items: Vec<(u32, &Node)> = node
            .children
            .iter()
            .filter_map(|&c| Some((c, tree.get(c)?)))
            .filter(|(_, n)| n.tag() == Some("Item"))
            .collect();
        let text = |n: &Node, name: &str| n.attribute(name).and_then(Value::as_str).unwrap_or_default().to_string();
        let entries: Vec<crate::ui::TreeEntry> = items
            .iter()
            .map(|(_, n)| {
                let to = text(n, "to");
                crate::ui::TreeEntry {
                    key: text(n, "value"),
                    parent: text(n, "parent"),
                    selected: !to.is_empty() && self.view.location == to,
                }
            })
            .collect();
        let prefix = format!("tree:{id}:");
        let flipped = self.view.flipped.iter().filter_map(|k| k.strip_prefix(&prefix)).map(str::to_string).collect();
        let flag = |name: &str| node.attribute(name).is_some_and(Value::truthy);
        crate::ui::Tree::new(el, *self.traits)
            .collapsed(flag("collapsed"))
            .flipped(flipped)
            .layers(flag("layers"))
            .dividers(flag("dividers"))
            .emphasized(flag("isEmphasized"))
            .on_toggle(self.flip(prefix))
            .rows(&entries, |i| {
                let (row_id, item) = items[i];
                let to = text(item, "to");
                let on_click: Option<crate::ui::OnClick> = if to.is_empty() {
                    self.on_click_of(item).map(|h| Box::new(h) as crate::ui::OnClick)
                } else {
                    let (handle, entity) = (self.view.handle.clone(), self.entity.clone());
                    Some(Box::new(move |_, _, cx| go_to(&entity, &handle, &to, cx)))
                };
                crate::ui::TreeRow {
                    id: row_id as usize,
                    base: self.content(div().id(("tree-row", row_id as usize)), row_id, item),
                    label: Some(text(item, "label")).filter(|l| !l.is_empty()).unwrap_or_else(|| self.spoken(item)).into(),
                    children: self.children(item),
                    on_click,
                    over: Some(Box::new(self.restyle(item).over())),
                }
            })
            .over(self.restyle(node).over())
            .into_any_element()
    }

    /// A List's row (`ui::ListRow`): its content, and current while the app
    /// is where its `to` goes; a press goes there.
    fn item(&self, el: Stateful<Div>, _id: u32, node: &Node) -> AnyElement {
        let to = node.attribute("to").and_then(Value::as_str).unwrap_or_default();
        let current = !to.is_empty() && self.view.location == to;
        // Where it is among its list's rows, and whether the one above is current.
        let (index, above_current) = self
            .view
            .tree
            .get(node.parent)
            .map(|list| {
                let rows: Vec<&Node> = list
                    .children
                    .iter()
                    .filter_map(|&c| self.view.tree.get(c))
                    .filter(|n| n.tag() == Some("Item"))
                    .collect();
                let at = rows.iter().position(|n| std::ptr::eq(*n, node)).unwrap_or(0);
                let above = at
                    .checked_sub(1)
                    .and_then(|i| rows[i].attribute("to").and_then(Value::as_str))
                    .is_some_and(|t| !t.is_empty() && self.view.location == t);
                (at, above)
            })
            .unwrap_or((0, false));
        let row = crate::ui::ListRow::new(el, *self.traits)
            .place(index == 0, above_current)
            .current(current)
            .children(self.children(node))
            .over(self.restyle(node).over());
        if to.is_empty() {
            return match self.on_click_of(node) {
                Some(handler) => row.on_click(handler).into_any_element(),
                None => row.into_any_element(),
            };
        }
        let (handle, entity, to) = (self.view.handle.clone(), self.entity.clone(), to.to_string());
        row.on_click(move |_, _, cx| go_to(&entity, &handle, &to, cx)).into_any_element()
    }

    /// Opens or closes a tree's row (its key after `prefix`), for as long
    /// as the app runs.
    fn flip(&self, prefix: String) -> impl Fn(&str, &mut App) + 'static {
        let entity = self.entity.clone();
        move |key, cx| {
            let key = format!("{prefix}{key}");
            let _ = entity.update(cx, |view, cx| {
                if !view.flipped.remove(&key) {
                    view.flipped.insert(key);
                }
                cx.notify();
            });
        }
    }

    /// One sidebar row (`ui::NavLink`): its text, `icon`, `badge`; current
    /// while the app is at its `to`, where a press goes; `disabled`.
    fn nav_link(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str).unwrap_or_default();
        let to = attr("to");
        let (handle, entity, target) = (self.view.handle.clone(), self.entity.clone(), to.to_string());
        crate::ui::NavLink::new(el, *self.traits, self.text_of(node))
            .icon(attr("icon"))
            .badge(attr("badge"))
            .current(!to.is_empty() && self.view.location == to)
            .disabled(node.attribute("disabled").is_some_and(Value::truthy))
            .on_click(move |_, _, cx| go_to(&entity, &handle, &target, cx))
            .into_any_element()
    }



    /// The application chooser's trigger (`ui::NavSwitcher`).
    fn nav_switcher(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let label = node.attribute("label").and_then(Value::as_str).unwrap_or_default();
        crate::ui::NavSwitcher::new(el, *self.traits, label.to_string()).into_any_element()
    }

    /// Where the page is (`ui::Breadcrumb`): its `items`' labels.
    fn breadcrumb(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let items: Vec<serde_json::Value> = node
            .attribute("items")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let crumbs = items
            .iter()
            .map(|item| SharedString::from(item["label"].as_str().unwrap_or_default().to_string()))
            .collect();
        crate::ui::Breadcrumb::new(el, *self.traits, crumbs).over(self.restyle(node).over()).into_any_element()
    }

    /// Columns' labels over rows of cells (`ui::Table`): its Column
    /// children (their text, `width`), then its Rows, each a cell a child.
    fn table(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let tree = &self.view.tree;
        let columns = node
            .children
            .iter()
            .filter_map(|&c| tree.get(c))
            .filter(|c| c.tag() == Some("Column"))
            .map(|c| crate::ui::Column {
                label: self.text_of(c).into(),
                width: c.attribute("width").and_then(Value::as_f64).map(|w| w as f32),
            })
            .collect();
        let rows = node
            .children
            .iter()
            .filter_map(|&row_id| Some((row_id, tree.get(row_id).filter(|r| r.tag() == Some("Row"))?)))
            .map(|(row_id, row)| crate::ui::TableRow {
                base: self.content(div().id(("yel", row_id as usize)), row_id, row),
                cells: row.children.iter().map(|&c| self.node(c)).collect(),
                on_click: self.on_click_of(row).map(|h| Box::new(h) as crate::ui::OnClick),
            })
            .collect();
        crate::ui::Table::new(el, *self.traits, columns, rows)
            .empty(node.attribute("emptyLabel").and_then(Value::as_str).map(str::to_string))
            .into_any_element()
    }

    /// A labelled field (`ui::FormField`): `label`, `required`,
    /// `description`, its children the control.
    fn form_field(&self, el: Stateful<Div>, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str);
        crate::ui::FormField::new(el, *self.traits, attr("label").unwrap_or_default().to_string())
            .required(node.attribute("required").is_some_and(Value::truthy))
            .description(attr("description").map(str::to_string))
            .children(self.children(node))
            .into_any_element()
    }

    /// A choice of one (`ui::RadioGroup`): its `items` (value, label,
    /// description), `value` chosen. A press tells the app the option's
    /// value (`change`).
    fn radio_group(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let items: Vec<serde_json::Value> = node
            .attribute("items")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let text = |item: &serde_json::Value, name: &str| item[name].as_str().map(|s| SharedString::from(s.to_string()));
        let options = items
            .iter()
            .map(|item| crate::ui::Radio {
                value: text(item, "value").unwrap_or_default(),
                label: text(item, "label").unwrap_or_default(),
                description: text(item, "description"),
            })
            .collect();
        let selected = node.attribute("value").and_then(Value::as_str).unwrap_or_default().to_string();
        let group = crate::ui::RadioGroup::new(el, *self.traits, id as usize, options, selected)
            .over(self.restyle(node).over());
        match self.tell(node, "change") {
            Some(tell) => group.on_change(move |value, _| tell(Event::Value(value.to_string()))).into_any_element(),
            None => group.into_any_element(),
        }
    }

    /// A sheet, open (`ui::Sheet`): its `title` and children, under the
    /// toolbar. Its close button tells the app (`close`).
    fn sheet(&self, id: u32, node: &Node) -> AnyElement {
        let title = node.attribute("title").and_then(Value::as_str).unwrap_or_default();
        let tell = self.tell(node, "close");
        crate::ui::Sheet::new(id as usize, *self.traits, title.to_string(), self.overlay_top)
            .on_close(move |_| {
                if let Some(tell) = &tell {
                    tell(Event::None);
                }
            })
            .children(self.children(node))
            .into_any_element()
    }

    /// What the shell doesn't draw yet (`ui::Placeholder`), as the C++
    /// shell shows it.
    fn placeholder(&self, el: Stateful<Div>, node: &Node, tag: &str) -> AnyElement {
        crate::ui::Placeholder::new(el, *self.traits, tag.to_string())
            .children(self.children(node))
            .into_any_element()
    }
}



impl Draw<'_> {
    /// `components/html.cc`: the report line (`report`), then the body,
    /// `rounded-lg overflow-hidden`, on white when it's an island. `text`
    /// stands in for `html` as paragraphs.
    fn html(&self, el: Stateful<Div>, id: u32, node: &Node) -> AnyElement {
        let attr = |name: &str| node.attribute(name).and_then(Value::as_str).unwrap_or_default();
        let html = match attr("html") {
            "" => crate::html::plain_text_to_html(attr("text")),
            html => html.to_string(),
        };
        let content = {
            let mut bodies = self.view.html.borrow_mut();
            let entry = bodies.entry(id).or_insert_with(|| {
                Rc::new(std::cell::RefCell::new(crate::html::HtmlContent::new(html.clone(), self.traits)))
            });
            if !entry.borrow().matches(&html, self.traits) {
                *entry = Rc::new(std::cell::RefCell::new(crate::html::HtmlContent::new(html, self.traits)));
            }
            entry.clone()
        };
        let (island, report) = {
            let c = content.borrow();
            (c.island(), c.report())
        };
        let show_report = node.attribute("report").is_some_and(Value::truthy);
        let report_row = show_report.then(|| {
            let (label, ink) = if report.is_empty() {
                ("Nothing was left out.", self.color("fg.muted"))
            } else {
                ("Left out:", self.color("fg.warning"))
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .py(px(8.))
                .px(px(12.))
                .rounded(px(8.))
                .border_1()
                .border_color(self.color("border.default"))
                .bg(self.color("bg.layer"))
                .text_color(self.color("fg.muted"))
                .text_size(px(12.))
                .line_height(px(16.))
                .child(div().flex_shrink_0().text_color(ink).child(label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(report.summary()),
                )
        });
        let (handle, entity) = (self.view.handle.clone(), self.entity.clone());
        let refresh = self.entity.clone();
        let body = crate::html::HtmlBody::new(
            ("yel-html-body", id as usize),
            content,
            // The page's link, for the shell to open (a browser for the web,
            // the app for one of its own intents): never followed in place.
            move |href, _, cx| {
                if href.starts_with("meshx://") {
                    go_to(&entity, &handle, &href, cx);
                } else if !href.starts_with('#') {
                    cx.open_url(&href);
                }
            },
            move |_, cx| {
                let _ = refresh.update(cx, |_, cx| cx.notify());
            },
        );
        self.style(el.flex().flex_col().gap(px(8.)).flex_shrink_0(), node)
            .children(report_row)
            .child(
                div()
                    .rounded(px(8.))
                    .overflow_hidden()
                    .when(island, |e| e.bg(gpui::white()))
                    .child(body),
            )
            .into_any_element()
    }
}

fn go_to(entity: &WeakEntity<AppView>, handle: &AppHandle, to: &str, cx: &mut App) {
    let to = to.to_string();
    let _ = entity.update(cx, |view, cx| {
        view.location = to.clone();
        cx.notify();
    });
    handle.set_intent(Intent::view(to));
}

fn click(event: &ClickEvent) -> Event {
    let m = event.modifiers();
    Event::Click {
        ctrl: m.control,
        shift: m.shift,
        alt: m.alt,
        meta: m.platform,
    }
}

fn heading(level: f64) -> &'static str {
    match level as u32 {
        0 | 1 => "heading-24",
        2 => "heading-20",
        3 => "heading-16",
        _ => "heading-14",
    }
}

fn apply<E, T>(el: E, value: Option<T>, f: impl FnOnce(E, T) -> E) -> E {
    match value {
        Some(v) => f(el, v),
        None => el,
    }
}

/// yel's space scale (`100` is 8px).
fn space(value: &Value) -> Option<f32> {
    let key = match value {
        Value::Str(s) => s.clone(),
        other => format!("{}", other.as_f64()?),
    };
    Some(match key.as_str() {
        "0" => 0.,
        "25" => 2.,
        "50" => 4.,
        "75" => 6.,
        "100" => 8.,
        "150" => 12.,
        "200" => 16.,
        "250" => 20.,
        "300" => 24.,
        "400" => 32.,
        "500" => 40.,
        "600" => 48.,
        "800" => 64.,
        "1000" => 80.,
        _ => return None,
    })
}

/// `color` at its own OKLCH lightness with `chroma` and `hue` (degrees):
/// `css::Oklch`, in sRGB.
pub(crate) fn oklch_at(color: Rgba, chroma: f32, hue: f32) -> Rgba {
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (linear(color.red), linear(color.green), linear(color.blue));
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    let lightness = 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s;
    let (a, bb) = {
        let h = hue.to_radians();
        (chroma * h.cos(), chroma * h.sin())
    };
    let l = (lightness + 0.396_337_78 * a + 0.215_803_76 * bb).powi(3);
    let m = (lightness - 0.105_561_346 * a - 0.063_854_17 * bb).powi(3);
    let s = (lightness - 0.089_484_18 * a - 1.291_485_5 * bb).powi(3);
    let gamma = |c: f32| {
        let c = c.clamp(0., 1.);
        if c <= 0.003_130_8 {
            12.92 * c
        } else {
            1.055 * c.powf(1. / 2.4) - 0.055
        }
    };
    Rgba::new(
        gamma(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s),
        gamma(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s),
        gamma(-0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s),
        color.alpha,
    )
}

/// `color` at `alpha` of its opacity.
/// A key as the web names it (`platform/events.cc`'s `WebKeyName` and
/// `WebKeyCode`): `key` what it types or its name, `code` the key itself.
fn web_key(key: &str, shift: bool) -> (String, String) {
    let named = |name: &str, code: Option<&str>| (name.to_string(), code.unwrap_or(name).to_string());
    match key {
        "tab" => named("Tab", None),
        "enter" => named("Enter", None),
        "space" => named(" ", Some("Space")),
        "escape" => named("Escape", None),
        "backspace" => named("Backspace", None),
        "delete" => named("Delete", None),
        "insert" => named("Insert", None),
        "left" => named("ArrowLeft", None),
        "right" => named("ArrowRight", None),
        "up" => named("ArrowUp", None),
        "down" => named("ArrowDown", None),
        "home" => named("Home", None),
        "end" => named("End", None),
        "pageup" => named("PageUp", None),
        "pagedown" => named("PageDown", None),
        "shift" => named("Shift", Some("ShiftLeft")),
        "control" => named("Control", Some("ControlLeft")),
        "alt" => named("Alt", Some("AltLeft")),
        "platform" => named("Meta", Some("MetaLeft")),
        "," => named(",", Some("Comma")),
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => {
                    let c = c.to_ascii_lowercase();
                    let typed = if shift { c.to_ascii_uppercase() } else { c };
                    (typed.to_string(), format!("Key{}", c.to_ascii_uppercase()))
                }
                (Some(c), None) if c.is_ascii_digit() => (c.to_string(), format!("Digit{c}")),
                _ => match key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                    Some(n @ 1..=12) => named(&format!("F{n}"), None),
                    _ => ("Unidentified".into(), String::new()),
                },
            }
        }
    }
}

fn key_event(keystroke: &gpui::Keystroke, repeat: bool) -> Event {
    let m = keystroke.modifiers;
    let (key, code) = web_key(&keystroke.key, m.shift);
    Event::Key {
        key,
        code,
        ctrl: m.control,
        shift: m.shift,
        alt: m.alt,
        meta: m.platform,
        repeat,
    }
}

/// `text`'s first `most` bytes, whole characters only.
fn clamp(text: &str, most: usize) -> &str {
    if text.len() <= most {
        return text;
    }
    let mut end = most;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn faded(mut color: Rgba, alpha: f32) -> Rgba {
    color.alpha *= alpha;
    color
}

/// An offset (a margin or an inset): a step of the space ladder, either way.
fn offset(value: &Value) -> Option<f32> {
    if let Some(n) = value.as_f64().filter(|n| *n < 0.) {
        return space(&Value::Float(-n)).map(|v| -v);
    }
    if let Some(s) = value.as_str().and_then(|s| s.strip_prefix('-')) {
        return space(&Value::Str(s.into())).map(|v| -v);
    }
    space(value)
}

fn size(value: &Value) -> Option<Length> {
    if let Some(v) = space(value) {
        return Some(px(v).into());
    }
    let fraction = |f: f32| Some(Length::Definite(DefiniteLength::Relative(relative(f))));
    match value.as_str()? {
        "full" => fraction(1.),
        "auto" => Some(Length::Auto),
        "1/2" => fraction(0.5),
        "1/3" => fraction(1. / 3.),
        "2/3" => fraction(2. / 3.),
        "1/4" => fraction(0.25),
        "3/4" => fraction(0.75),
        "sm" => Some(px(640.).into()),
        "md" => Some(px(768.).into()),
        "lg" => Some(px(1024.).into()),
        "xl" => Some(px(1280.).into()),
        "2xl" => Some(px(1536.).into()),
        _ => None,
    }
}

fn stroke(value: &Value) -> Option<f32> {
    value
        .as_f64()
        .filter(|v| (0. ..=4.).contains(v))
        .map(|v| v as f32)
}

fn radius(value: &Value) -> Option<f32> {
    Some(match value.as_str()? {
        "card" => 16.,
        "card-lg" => 20.,
        "card-sm" => 10.,
        "input" | "button" => 6.,
        "none" => 0.,
        "full" => 9999.,
        other => other.strip_suffix("px")?.parse().ok()?,
    })
}

/// A token colour as gpui takes it.
pub fn paint(color: Color) -> Rgba {
    rgba(color.to_rgba_u32())
}

/// Tokens as they resolve under some traits: what the app's drawing and the
/// shell's own popups (the app selector) paint with.
pub(crate) struct Ink<'a>(pub &'a Traits);

impl Ink<'_> {
    /// A lengths token (`list.row-padding`) as CSS sides: top, right,
    /// bottom, left.
    pub(crate) fn sides(&self, path: &str) -> [f32; 4] {
        let v: Vec<f32> = tokens::find_adaptive(path)
            .map(|t| t.resolve(self.0).items(self.0))
            .unwrap_or_default()
            .iter()
            .map(|v| v.px(self.0).unwrap_or(0.))
            .collect();
        match v.as_slice() {
            [all] => [*all; 4],
            [y, x] => [*y, *x, *y, *x],
            [t, x, b] => [*t, *x, *b, *x],
            [t, r, b, l, ..] => [*t, *r, *b, *l],
            [] => [0.; 4],
        }
    }

    /// A label hue's dot (`label.cyan.dot`); blue when it names none.
    pub(crate) fn label_dot(&self, hue: &str) -> Rgba {
        let hue = if hue.is_empty() { "blue" } else { hue };
        tokens::find_color(&format!("label.{hue}.dot"))
            .or_else(|| tokens::find_color("label.blue.dot"))
            .map_or_else(|| self.color("fg.muted"), |t| paint(t.resolve(self.0)))
    }

    /// A palette stop (`blue-500`) at `alpha`; clear if there's none.
    pub(crate) fn stop(&self, name: &str, alpha: f32) -> Rgba {
        tokens::find_palette_stop(name)
            .map(|s| faded(paint(tokens::palette_color(s, self.0)), alpha))
            .unwrap_or(rgba(0))
    }

    /// A padding: a step of the space ladder, or a named inset (`page`, the
    /// page margin, as the C++ shell's `kInset`).
    pub(crate) fn inset(&self, value: &Value) -> Option<f32> {
        space(value).or_else(|| match value.as_str()? {
            "page" => tokens::adaptive::layout::PAGE_MARGIN.px(self.0),
            _ => None,
        })
    }

    /// `muted` as an `fg`: `fg.muted`, else `color.muted`; `bg/layer` as it says.
    pub(crate) fn named_color(&self, role: &str, value: &Value) -> Option<Rgba> {
        if let Value::Color([r, g, b, a]) = value {
            return Some(rgba(u32::from_be_bytes([*r, *g, *b, *a])));
        }
        let name = value.as_str()?;
        let token = if name.contains('/') {
            tokens::find_color(&name.replace('/', "."))
        } else {
            tokens::find_color(&format!("{role}.{name}"))
                .or_else(|| tokens::find_color(&format!("color.{name}")))
        };
        token.map(|t| paint(t.resolve(self.0)))
    }

    /// A type role (`type.{role}`: its size, leading and weight) on `el`.
    pub(crate) fn type_role<E: Styled>(&self, el: E, role: &str) -> E {
        let size = self.px(&format!("type.{role}"), 14.);
        let leading = self.number(&format!("type.{role}-leading"), 1.4);
        let el = el.text_size(px(size)).line_height(relative(leading));
        let el = if role.starts_with("mono") {
            el.font_family(MONO)
        } else {
            el
        };
        match tokens::find_adaptive(&format!("type.{role}-weight"))
            .and_then(|t| t.resolve(self.0).number(self.0))
        {
            Some(weight) => el.font_weight(FontWeight(weight)),
            None if role.starts_with("label") => el.font_weight(FontWeight::MEDIUM),
            None => el,
        }
    }

    pub(crate) fn number(&self, path: &str, fallback: f32) -> f32 {
        tokens::find_adaptive(path)
            .and_then(|t| t.resolve(self.0).number(self.0))
            .unwrap_or(fallback)
    }

    pub(crate) fn color(&self, path: &str) -> Rgba {
        paint(
            tokens::find_color(path)
                .map_or(Color::rgba(255, 0, 255, 255), |t| t.resolve(self.0)),
        )
    }

    /// An adaptive paint (`list.row-ink`), as it resolves here.
    pub(crate) fn tint(&self, path: &str) -> Rgba {
        tokens::find_adaptive(path)
            .and_then(|t| {
                t.resolve(self.0)
                    .color(self.0, Color::rgba(0, 0, 0, 255))
            })
            .map_or_else(|| self.color(path), paint)
    }

    pub(crate) fn px(&self, path: &str, fallback: f32) -> f32 {
        tokens::find_adaptive(path)
            .and_then(|t| t.resolve(self.0).px(self.0))
            .unwrap_or(fallback)
    }

    /// A shadow token (`menu.drop`): its layers, each `[x, y, blur, spread,
    /// color]`, as gpui paints them (the first CSS layer on top, so last).
    /// CSS's blur is twice the Gaussian's deviation, gpui's is the deviation.
    pub(crate) fn shadows(&self, path: &str) -> Vec<gpui::BoxShadow> {
        let traits = self.0;
        let Some(token) = tokens::find_adaptive(path) else {
            return Vec::new();
        };
        let mut out: Vec<gpui::BoxShadow> = token
            .resolve(traits)
            .items(traits)
            .iter()
            .filter_map(|layer| {
                let parts = layer.items(traits);
                let len = |i: usize| parts.get(i).and_then(|v| v.px(traits)).unwrap_or(0.);
                let color = parts.get(4)?.color(traits, Color::rgba(0, 0, 0, 255))?;
                Some(gpui::BoxShadow {
                    color: paint(color).into(),
                    offset: gpui::point(px(len(0)), px(len(1))),
                    blur_radius: px(len(2) / 2.),
                    spread_radius: px(len(3)),
                    inset: false,
                })
            })
            .collect();
        out.reverse();
        out
    }

    /// The floating surface menus and listboxes sit on (`popups.cc`):
    /// `rounded-10px bg-overlay ring-1 ring-overlay shadow-md p-1`, the ring
    /// and the drop as box shadows (they take no room).
    pub(crate) fn popup_surface(&self) -> Div {
        let mut shadows = self.shadows("menu.drop");
        shadows.push(gpui::BoxShadow {
            color: self.tint("menu.ring").into(),
            offset: gpui::point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(self.px("menu.ring-width", 1.)),
            inset: false,
        });
        div()
            .flex()
            .flex_col()
            .p(px(self.px("menu.padding", 4.)))
            .rounded(px(self.px("menu.radius", 10.)))
            .bg(self.tint("menu.fill"))
            .text_color(self.color("fg.default"))
            .shadow(shadows)
    }
}

/// A DescriptionList value as the reader has it (`description_list.cc`'s
/// `Shown`): `date` and `datetime` as `Nov 25, 2026` (`, 6:00 PM` after);
/// `number` with its thousands set off; else, or what doesn't parse, as
/// it's given.
fn described_value(value: &str, format: &str) -> String {
    match format {
        "date" | "datetime" => date_text(value, format == "datetime").unwrap_or_else(|| value.to_string()),
        "number" => number_text(value),
        _ => value.to_string(),
    }
}

fn date_text(iso: &str, with_time: bool) -> Option<String> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (date, time) = match iso.split_once(['T', ' ']) {
        Some((d, t)) => (d, Some(t)),
        None => (iso, None),
    };
    let mut parts = date.splitn(3, '-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: usize = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut text = format!("{} {day}, {year}", MONTHS[month - 1]);
    let clock = time.and_then(|t| {
        let mut hm = t.splitn(3, ':');
        let hour: u32 = hm.next()?.parse().ok()?;
        let minute: u32 = hm.next()?.get(..2)?.parse().ok()?;
        (hour < 24 && minute < 60).then_some((hour, minute))
    });
    if let (true, Some((hour, minute))) = (with_time, clock) {
        let twelve = if hour % 12 == 0 { 12 } else { hour % 12 };
        text += &format!(", {twelve}:{minute:02} {}", if hour < 12 { "AM" } else { "PM" });
    }
    Some(text)
}

/// `1234567.5` as `1,234,567.5`; not a number, as it's given.
fn number_text(digits: &str) -> String {
    let (sign, rest) = digits.strip_prefix('-').map_or(("", digits), |r| ("-", r));
    let (whole, fraction) = rest.split_once('.').map_or((rest, None), |(w, f)| (w, Some(f)));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.is_some_and(|f| !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return digits.to_string();
    }
    let mut grouped = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    match fraction {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp, described_value, web_key};

    #[test]
    fn keys_are_named_as_the_web_names_them() {
        let k = |key: &str, shift: bool| {
            let (key, code) = web_key(key, shift);
            format!("{key}/{code}")
        };
        assert_eq!(k("h", true), "H/KeyH");
        assert_eq!(k("h", false), "h/KeyH");
        assert_eq!(k("7", false), "7/Digit7");
        assert_eq!(k("enter", false), "Enter/Enter");
        assert_eq!(k("space", false), " /Space");
        assert_eq!(k("left", false), "ArrowLeft/ArrowLeft");
        assert_eq!(k("shift", true), "Shift/ShiftLeft");
        assert_eq!(k("f5", false), "F5/F5");
        assert_eq!(k("§", false), "Unidentified/");
    }

    #[test]
    fn a_fields_text_is_clamped_on_a_character() {
        assert_eq!(clamp("abc", 8), "abc");
        assert_eq!(clamp("abc", 2), "ab");
        // é is two bytes: cut before it, not through it.
        assert_eq!(clamp("aé", 2), "a");
    }

    #[test]
    fn description_values_read_as_the_c_shells() {
        for (value, format, shown) in [
            ("2026-11-25", "date", "Nov 25, 2026"),
            ("2026-11-25T18:05:00Z", "datetime", "Nov 25, 2026, 6:05 PM"),
            ("2026-03-31T00:30", "datetime", "Mar 31, 2026, 12:30 AM"),
            ("2026-11-25T18:05:00Z", "date", "Nov 25, 2026"),
            ("soon", "date", "soon"),
            ("2026-13-01", "date", "2026-13-01"),
            ("1234567", "number", "1,234,567"),
            ("-1234.50", "number", "-1,234.50"),
            ("123", "number", "123"),
            ("12a", "number", "12a"),
            ("UPS", "text", "UPS"),
        ] {
            assert_eq!(described_value(value, format), shown, "{value} as {format}");
        }
    }
}

/// A node's own style, as data (the C++ shell's `entry.styles`): what a
/// widget puts over its look, last, so the app's word wins
/// (`YelRenderer::DrawUnder`). It owns what it needs, so a component can
/// apply it when it renders, after the frame that made it.
#[derive(Clone)]
pub(crate) struct Restyle {
    traits: Traits,
    styles: std::collections::BTreeMap<String, Value>,
    /// A VStack's or HStack's: `display: flex` keeps its direction.
    stack: bool,
    /// Its scroll, when it scrolls: kept for its bars to read and move.
    scroll: Option<Rc<crate::scrollbar::Scroll>>,
}

impl Restyle {
    pub(crate) fn apply(&self, el: Stateful<Div>) -> Stateful<Div> {
        let el = restyle(&Ink(&self.traits), el, &self.styles, self.stack);
        match &self.scroll {
            Some(scroll) => el.track_scroll(&scroll.handle),
            None => el,
        }
    }

    /// For a component to apply as it renders.
    pub(crate) fn over(self) -> impl FnOnce(Stateful<Div>) -> Stateful<Div> + 'static {
        move |el| self.apply(el)
    }
}

/// yel's style vocabulary (`styles`) on `el`. What it doesn't draw yet it
/// leaves.
fn restyle(
    ink: &Ink,
    mut el: Stateful<Div>,
    styles: &std::collections::BTreeMap<String, Value>,
    stack: bool,
) -> Stateful<Div> {
    // The type role first: a `font.weight` beside it is said over it.
    if let Some(role) = styles.get("type").and_then(Value::as_str) {
        el = ink.type_role(el, role);
    }
    for (name, value) in styles {
        el = match name.as_str() {
            "pad" => apply(el, ink.inset(value), |e, v| e.p(px(v))),
            "pad.x" => apply(el, ink.inset(value), |e, v| e.px(px(v))),
            "pad.y" => apply(el, ink.inset(value), |e, v| e.py(px(v))),
            "pad.top" => apply(el, ink.inset(value), |e, v| e.pt(px(v))),
            "pad.bottom" => apply(el, ink.inset(value), |e, v| e.pb(px(v))),
            "pad.start" => apply(el, ink.inset(value), |e, v| e.pl(px(v))),
            "pad.end" => apply(el, ink.inset(value), |e, v| e.pr(px(v))),
            "margin" => apply(el, offset(value), |e, v| e.m(px(v))),
            "margin.x" => apply(el, offset(value), |e, v| e.mx(px(v))),
            "margin.y" => apply(el, offset(value), |e, v| e.my(px(v))),
            "margin.top" => apply(el, offset(value), |e, v| e.mt(px(v))),
            "margin.bottom" => apply(el, offset(value), |e, v| e.mb(px(v))),
            "margin.start" => apply(el, offset(value), |e, v| e.ml(px(v))),
            "margin.end" => apply(el, offset(value), |e, v| e.mr(px(v))),
            "inset" => apply(el, offset(value), |e, v| {
                e.top(px(v)).bottom(px(v)).left(px(v)).right(px(v))
            }),
            "inset.top" => apply(el, offset(value), |e, v| e.top(px(v))),
            "inset.bottom" => apply(el, offset(value), |e, v| e.bottom(px(v))),
            "inset.start" => apply(el, offset(value), |e, v| e.left(px(v))),
            "inset.end" => apply(el, offset(value), |e, v| e.right(px(v))),
            "position" => el.relative(),
            // CSS's `flex: n`: grows by n from nothing, and shrinks.
            "flex" => apply(el, value.as_f64(), |e, v| {
                let mut e = e;
                e.style().flex_grow = Some(v as f32);
                e.style().flex_shrink = Some(1.);
                e.flex_basis(px(0.))
            }),
            // A box made a flex one is a row, as CSS's is, unless its
            // `flow` says otherwise (`yel_renderer.cc`); block is a column.
            "display" => match value.as_str() {
                Some("none") => el.hidden(),
                Some("flex") | Some("inline-flex") => {
                    let el = el.flex();
                    if stack || styles.contains_key("flow") {
                        el
                    } else {
                        el.flex_row()
                    }
                }
                Some("block") | Some("inline-block") => el.flex(),
                _ => el,
            },
            "flow" => match value.as_str() {
                Some("row") => el.flex().flex_row(),
                Some("column") => el.flex().flex_col(),
                Some("row-reverse") => el.flex().flex_row_reverse(),
                Some("column-reverse") => el.flex().flex_col_reverse(),
                _ => el,
            },
            "self" => match value.as_str() {
                Some("start") => el.self_start(),
                Some("center") => el.self_center(),
                Some("end") => el.self_end(),
                Some("stretch") => el.self_stretch(),
                Some("baseline") => el.self_baseline(),
                _ => el,
            },
            "font.style" if value.as_str() == Some("italic") => el.italic(),
            "font.family" if value.as_str() == Some("mono") => el.font_family(MONO),
            "text.decoration" => match value.as_str() {
                Some("underline") => el.underline(),
                Some("line-through") => el.line_through(),
                _ => el,
            },
            "cursor" => match value.as_str() {
                Some("pointer") => el.cursor_pointer(),
                Some("grab") => el.cursor_grab(),
                Some("grabbing") => el.cursor_grabbing(),
                Some("move") => el.cursor_move(),
                Some("text") => el.cursor_text(),
                _ => el,
            },
            "gap" => apply(el, space(value), |e, v| e.gap(px(v))),
            "gap.x" => apply(el, space(value), |e, v| e.gap_x(px(v))),
            "gap.y" => apply(el, space(value), |e, v| e.gap_y(px(v))),
            "w" => apply(el, size(value), |e, v| e.w(v)),
            "h" => apply(el, size(value), |e, v| e.h(v)),
            "minW" => apply(el, size(value), |e, v| e.min_w(v)),
            "maxW" => apply(el, size(value), |e, v| e.max_w(v)),
            "minH" => apply(el, size(value), |e, v| e.min_h(v)),
            "maxH" => apply(el, size(value), |e, v| e.max_h(v)),
            "basis" => apply(el, size(value), |e, v| e.flex_basis(v)),
            "grow" => apply(el, value.as_f64(), |e, v| {
                let mut e = e;
                e.style().flex_grow = Some(v as f32);
                e
            }),
            "shrink" => apply(el, value.as_f64(), |e, v| {
                let mut e = e;
                e.style().flex_shrink = Some(v as f32);
                e
            }),
            "align" => match value.as_str() {
                Some("start") => el.items_start(),
                Some("center") => el.items_center(),
                Some("end") => el.items_end(),
                Some("baseline") => el.items_baseline(),
                Some("stretch") => el.items_stretch(),
                _ => el,
            },
            "justify" => match value.as_str() {
                Some("start") => el.justify_start(),
                Some("center") => el.justify_center(),
                Some("end") => el.justify_end(),
                Some("between") => el.justify_between(),
                Some("around") => el.justify_around(),
                Some("evenly") => el.justify_evenly(),
                _ => el,
            },
            "wrap" => match value.as_str() {
                Some("wrap") => el.flex_wrap(),
                _ => el,
            },
            "overflow" | "overflow.x" | "overflow.y" => match value.as_str() {
                Some("hidden") | Some("clip") => el.overflow_hidden(),
                Some("auto") | Some("scroll") if name == "overflow.x" => el.overflow_x_scroll(),
                Some("auto") | Some("scroll") => el.overflow_y_scroll(),
                _ => el,
            },
            "font.weight" => match value.as_str() {
                Some("medium") => el.font_weight(FontWeight::MEDIUM),
                Some("semibold") => el.font_weight(FontWeight::SEMIBOLD),
                Some("bold") => el.font_weight(FontWeight::BOLD),
                Some("normal") => el.font_weight(FontWeight::NORMAL),
                _ => el,
            },
            // Both set `white-space` (`yel_style.generated.h`).
            "text.space" | "text.wrap" => match value.as_str() {
                Some("nowrap") => el.whitespace_nowrap(),
                Some("normal") | Some("wrap") => el.whitespace_normal(),
                _ => el,
            },
            "text.overflow" if value.as_str() == Some("ellipsis") => el.text_ellipsis(),
            "text.align" => match value.as_str() {
                Some("center") => el.text_center(),
                Some("end") | Some("right") => el.text_right(),
                _ => el,
            },
            "fg" => match ink.named_color("fg", value) {
                Some(c) => el.text_color(c),
                None => el,
            },
            "bg" => match ink.named_color("bg", value) {
                Some(c) => el.bg(c),
                None => el,
            },
            "border.color" => match ink.named_color("border", value) {
                Some(c) => el.border_color(c),
                None => el,
            },
            "border.width" => apply(el, stroke(value), |e, v| e.border(px(v))),
            "border.top" => apply(el, stroke(value), |e, v| e.border_t(px(v))),
            "border.bottom" => apply(el, stroke(value), |e, v| e.border_b(px(v))),
            "border.start" => apply(el, stroke(value), |e, v| e.border_l(px(v))),
            "border.end" => apply(el, stroke(value), |e, v| e.border_r(px(v))),
            "radius" => apply(el, radius(value), |e, v| e.rounded(px(v))),
            "opacity" => apply(el, value.as_f64(), |e, v| e.opacity(v.clamp(0., 1.) as f32)),
            _ => el,
        };
    }
    el
}







/// A Menu's or ActionMenu's `items` (JSON).
fn menu_items(node: &Node) -> Vec<crate::ui::MenuItem> {
    node.attribute("items")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default()
}

