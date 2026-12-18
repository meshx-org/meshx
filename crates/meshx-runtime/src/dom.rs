//! A yel app's DOM, both sides of it, as the C++ shell splits it
//! (`runtime/app_dom.h`, `runtime/dom_ops.h`):
//!
//! - [`AppDom`] is the app's side, what `yel:ui/dom` lands on. It has no UI:
//!   it assigns node ids, keeps the tree's shape so `get-parent` and
//!   `get-next-sibling` answer without asking the shell, and records every
//!   mutation as an [`Op`].
//! - [`Tree`] is the shell's: the ops of a turn, applied as one batch.
//!
//! One hand-off per turn of the app, never one per call, is what lets the app
//! move to a process of its own later (docs/app-processes.md).

use std::collections::{BTreeMap, HashMap};

/// The id of the node an app mounts on.
pub const ROOT: u32 = 1;

/// An attribute's or a style's value (`yel:ui/dom`'s `attribute-value`).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    Char(char),
    /// Straight sRGB, 0–255.
    Color([u8; 4]),
    /// A row template's binding: the name of a data handle's field.
    Field(String),
    /// What an element gives when it's dragged (`offers`).
    Offer(Box<crate::content::Offer>),
    /// What it takes when something's dropped on it (`accepts`).
    Accepts(Box<crate::content::Accepts>),
    /// What isn't drawn, kept so it shows in a dump.
    Other(String),
}

impl Value {
    /// The value as text, where it is text.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The value as a number, where it is one (or text that reads as one).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(n) => Some(*n as f64),
            Value::Float(n) => Some(*n),
            Value::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    /// Whether it's set: false, zero and empty text aren't.
    pub fn truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Float(n) => *n != 0.,
            Value::Str(s) => !s.is_empty() && s != "false",
            _ => true,
        }
    }
}

/// One row of a data handle: field name to value.
pub type Row = Vec<(String, String)>;

/// A mutation, as the app made it.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    CreateElement {
        id: u32,
        tag: String,
    },
    CreateText {
        id: u32,
        text: String,
    },
    CreateComment {
        id: u32,
    },
    CreateFragment {
        id: u32,
    },
    SetAttribute {
        id: u32,
        name: String,
        value: Value,
    },
    RemoveAttribute {
        id: u32,
        name: String,
    },
    SetTextContent {
        id: u32,
        text: String,
    },
    /// Empty text clears it.
    SetStyle {
        id: u32,
        name: String,
        value: Value,
    },
    AppendChild {
        parent: u32,
        child: u32,
    },
    /// `reference` 0: last.
    InsertBefore {
        parent: u32,
        node: u32,
        reference: u32,
    },
    /// `anchor` 0: last.
    InsertAfter {
        parent: u32,
        node: u32,
        anchor: u32,
    },
    RemoveChild {
        parent: u32,
        child: u32,
    },
    Remove {
        id: u32,
    },
    AddListener {
        id: u32,
        event: String,
        handler: u32,
    },
    RemoveListener {
        id: u32,
        event: String,
        handler: u32,
    },
    /// A `meshx:data/handle` write: data, not DOM, but in the same batch.
    Handle {
        name: String,
        write: HandleWrite,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum HandleWrite {
    Replace(Vec<Row>),
    Insert(u32, Row),
    Set(u32, Row),
    Remove(u32),
}

/// The app's side: ids, the tree's shape, and the ops of this turn.
#[derive(Debug)]
pub struct AppDom {
    next: u32,
    nodes: HashMap<u32, Shadow>,
    ops: Vec<Op>,
    /// Woken by every op: an app's task that changes the tree between
    /// turns makes a turn of its own (`lib.rs`).
    wake: std::sync::Arc<tokio::sync::Notify>,
}

#[derive(Debug, Default)]
struct Shadow {
    parent: u32,
    children: Vec<u32>,
}

impl Default for AppDom {
    fn default() -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(ROOT, Shadow::default());
        Self {
            next: ROOT + 1,
            nodes,
            ops: Vec::new(),
            wake: Default::default(),
        }
    }
}

impl AppDom {
    /// The ops since the last batch, and a fresh batch.
    pub fn take(&mut self) -> Vec<Op> {
        std::mem::take(&mut self.ops)
    }

    pub fn record(&mut self, op: Op) {
        self.push(op);
    }

    fn push(&mut self, op: Op) {
        self.ops.push(op);
        self.wake.notify_one();
    }

    /// What wakes when an op is recorded.
    pub fn waker(&self) -> std::sync::Arc<tokio::sync::Notify> {
        self.wake.clone()
    }

    /// The app's instance is gone (it trapped) and a fresh one will mount
    /// again: what it made goes, every tree of it (the one under the root,
    /// and any it made and hadn't attached), as ops of their own. Ids go on
    /// from where they were, so the new instance's never meet the old's.
    pub fn restart(&mut self) {
        let mut tops: Vec<u32> = self
            .nodes
            .iter()
            .filter(|&(&id, node)| id != ROOT && (node.parent == ROOT || node.parent == 0))
            .map(|(&id, _)| id)
            .collect();
        tops.sort_unstable();
        self.nodes.retain(|&id, _| id == ROOT);
        if let Some(root) = self.nodes.get_mut(&ROOT) {
            root.children.clear();
        }
        for id in tops {
            self.push(Op::Remove { id });
        }
    }

    fn new_node(&mut self) -> u32 {
        loop {
            let id = self.next;
            self.next = self.next.wrapping_add(1);
            // After a wrap, past the live ones.
            if id != 0 && id != ROOT && !self.nodes.contains_key(&id) {
                self.nodes.insert(id, Shadow::default());
                return id;
            }
        }
    }

    pub fn create_element(&mut self, tag: String) -> u32 {
        let id = self.new_node();
        self.push(Op::CreateElement { id, tag });
        id
    }

    pub fn create_text(&mut self, text: String) -> u32 {
        let id = self.new_node();
        self.push(Op::CreateText { id, text });
        id
    }

    pub fn create_comment(&mut self) -> u32 {
        let id = self.new_node();
        self.push(Op::CreateComment { id });
        id
    }

    pub fn create_fragment(&mut self) -> u32 {
        let id = self.new_node();
        self.push(Op::CreateFragment { id });
        id
    }

    fn index_of(&self, parent: u32, child: u32) -> Option<usize> {
        self.nodes
            .get(&parent)?
            .children
            .iter()
            .position(|&c| c == child)
    }

    fn detach(&mut self, id: u32) {
        let Some(parent) = self
            .nodes
            .get_mut(&id)
            .map(|n| std::mem::take(&mut n.parent))
        else {
            return;
        };
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.retain(|&c| c != id);
        }
    }

    /// Moves `id` under `parent` at `index` (None: last), detached first.
    fn insert(&mut self, parent: u32, id: u32, index: Option<usize>) {
        if id == ROOT || id == parent {
            return; // the shell refuses these too
        }
        self.detach(id);
        self.nodes.entry(id).or_default().parent = parent;
        let kids = &mut self.nodes.entry(parent).or_default().children;
        match index {
            Some(at) if at <= kids.len() => kids.insert(at, id),
            _ => kids.push(id),
        }
    }

    pub fn append_child(&mut self, parent: u32, child: u32) {
        self.insert(parent, child, None);
        self.push(Op::AppendChild { parent, child });
    }

    pub fn insert_before(&mut self, parent: u32, node: u32, reference: u32) {
        // The index is found after the detach: moving a node within its
        // parent shifts the ones after it.
        if node != ROOT && node != parent {
            self.detach(node);
        }
        let at = (reference != 0)
            .then(|| self.index_of(parent, reference))
            .flatten();
        self.insert(parent, node, at);
        self.push(Op::InsertBefore {
            parent,
            node,
            reference,
        });
    }

    pub fn insert_after(&mut self, parent: u32, node: u32, anchor: u32) {
        if node != ROOT && node != parent {
            self.detach(node);
        }
        let at = (anchor != 0)
            .then(|| self.index_of(parent, anchor).map(|i| i + 1))
            .flatten();
        self.insert(parent, node, at);
        self.push(Op::InsertAfter {
            parent,
            node,
            anchor,
        });
    }

    pub fn remove_child(&mut self, parent: u32, child: u32) {
        if child == ROOT || child == 0 {
            return;
        }
        self.detach(child);
        self.push(Op::RemoveChild { parent, child });
    }

    pub fn remove(&mut self, id: u32) {
        if id == ROOT || id == 0 {
            return;
        }
        self.detach(id);
        self.nodes.remove(&id);
        self.push(Op::Remove { id });
    }

    /// 0: none (a root, an unknown node).
    pub fn parent(&self, id: u32) -> u32 {
        self.nodes.get(&id).map_or(0, |n| n.parent)
    }

    /// 0: none (an unknown node, a last child).
    pub fn next_sibling(&self, id: u32) -> u32 {
        let parent = self.parent(id);
        let Some(at) = self.index_of(parent, id) else {
            return 0;
        };
        self.nodes[&parent]
            .children
            .get(at + 1)
            .copied()
            .unwrap_or(0)
    }
}

/// What a node is.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Element(String),
    Text(String),
    Comment,
    Fragment,
}

/// A node of the shell's tree.
#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    pub parent: u32,
    pub children: Vec<u32>,
    pub attributes: BTreeMap<String, Value>,
    pub styles: BTreeMap<String, Value>,
    /// (event, handler id), in the order they were added.
    pub listeners: Vec<(String, u32)>,
}

impl Node {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            parent: 0,
            children: Vec::new(),
            attributes: BTreeMap::new(),
            styles: BTreeMap::new(),
            listeners: Vec::new(),
        }
    }

    pub fn tag(&self) -> Option<&str> {
        match &self.kind {
            Kind::Element(tag) => Some(tag),
            _ => None,
        }
    }

    pub fn attribute(&self, name: &str) -> Option<&Value> {
        self.attributes.get(name)
    }

    /// The handler for `event`, the last one added.
    pub fn listener(&self, event: &str) -> Option<u32> {
        self.listeners
            .iter()
            .rev()
            .find(|(e, _)| e == event)
            .map(|&(_, handler)| handler)
    }
}

/// The shell's side: the app's tree, as its batches build it.
///
/// A List, Tree or Table whose `handle` names a data handle (the app's own,
/// `meshx:data/handle`, or one the shell granted it) is bound to it: the
/// `Item` (a Table's `Row`) the app put in it is a template, held out of the
/// tree, and the compound shows one row per record, the template said again
/// with the record's values where it has `field` bindings (the C++ shell's
/// `YelRenderer::Bind`, shell-next's template.ts). The rows are the shell's:
/// their ids are out of the app's reach, and the app never reads a value.
#[derive(Clone, Debug)]
pub struct Tree {
    nodes: HashMap<u32, Node>,
    /// The app's own handles.
    handles: HashMap<String, Handle>,
    /// The shell's, shared with the app to draw (it can't write them).
    granted: HashMap<String, Handle>,
    bindings: BTreeMap<u32, Binding>,
    /// The next id a drawn row's node gets, counting down.
    next_row: u32,
}

/// A data handle's rows, and how many times they've changed.
#[derive(Clone, Debug, Default)]
struct Handle {
    rows: Vec<Row>,
    revision: u64,
}

/// A compound bound to a handle.
#[derive(Clone, Debug, Default)]
struct Binding {
    handle: String,
    template: Option<u32>,
    /// Templates it had before, which the app may still put somewhere.
    held: Vec<u32>,
    /// What it shows, in record order.
    rows: Vec<BoundRow>,
    /// The handle's revision, as last drawn (+1; 0 for no handle).
    drawn: Option<u64>,
    /// Every row again: the template changed.
    redraw: bool,
}

#[derive(Clone, Debug)]
struct BoundRow {
    key: String,
    record: Row,
    id: u32,
}

/// The ids of the rows the shell draws (and the text it makes): far above
/// any the app assigns, and refused from it.
pub const SHELL_IDS: u32 = 0x8000_0000;

/// At most this many rows a compound draws from a handle: an app can't grow
/// the shell's tree without bound through a handle it writes.
const MAX_BOUND_ROWS: usize = 10_000;

/// The part a compound draws once per record, if it binds.
fn rows_tag(tag: &str) -> Option<&'static str> {
    match tag {
        "List" | "Tree" => Some("Item"),
        "Table" => Some("Row"),
        _ => None,
    }
}

/// How a guest without a `field` case says one: a string that starts with
/// this names a field (`"\0field:title"`), as yel-core's `field()` writes it.
/// yel can't set a `%field` attribute, so its row templates say this.
const FIELD_SIGIL: &str = "\0field:";

/// `value`, or the field its text names (`FIELD_SIGIL`).
fn unsigiled(value: Value) -> Value {
    match value {
        Value::Str(s) if s.starts_with(FIELD_SIGIL) => Value::Field(s[FIELD_SIGIL.len()..].into()),
        other => other,
    }
}

/// `value` with its `field` binding filled from `record`; none when the
/// record lacks the field (the attribute isn't said at all).
fn filled(value: &Value, record: &Row) -> Option<Value> {
    match value {
        Value::Field(name) => record
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| Value::Str(value.clone())),
        other => Some(other.clone()),
    }
}

impl Default for Tree {
    fn default() -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(ROOT, Node::new(Kind::Element("root".into())));
        Self {
            nodes,
            handles: HashMap::new(),
            granted: HashMap::new(),
            bindings: BTreeMap::new(),
            next_row: u32::MAX,
        }
    }
}

impl Tree {
    pub fn root(&self) -> &Node {
        &self.nodes[&ROOT]
    }

    pub fn get(&self, id: u32) -> Option<&Node> {
        self.nodes.get(&id)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    /// A data handle's rows (none: empty): the shell's granted one, else
    /// the app's own.
    pub fn rows(&self, handle: &str) -> &[Row] {
        self.handle(handle).map_or(&[], |h| h.rows.as_slice())
    }

    fn handle(&self, name: &str) -> Option<&Handle> {
        self.granted.get(name).or_else(|| self.handles.get(name))
    }

    /// Shares the shell's handle `name` with the app: its List or Tree can
    /// bind to it by name and draw it, but the app can't write it (or read
    /// it: what's drawn is the shell's).
    pub fn grant(&mut self, name: impl Into<String>, rows: Vec<Row>) {
        let handle = self.granted.entry(name.into()).or_default();
        handle.rows = rows;
        handle.revision += 1;
        self.draw_bindings();
    }

    /// Applies a batch. Ops on nodes it doesn't know, or that would make a
    /// cycle, are skipped and counted, never fatal: an app can't take the
    /// shell down with a bad batch.
    pub fn apply(&mut self, ops: impl IntoIterator<Item = Op>) -> usize {
        let mut refused = 0;
        for op in ops {
            if !self.apply_op(op) {
                refused += 1;
            }
        }
        self.draw_bindings();
        refused
    }

    /// One op, and what it means to a bound compound's template.
    fn apply_op(&mut self, op: Op) -> bool {
        let ids: Vec<u32> = match &op {
            Op::CreateElement { id, .. }
            | Op::CreateText { id, .. }
            | Op::CreateComment { id }
            | Op::CreateFragment { id }
            | Op::SetAttribute { id, .. }
            | Op::RemoveAttribute { id, .. }
            | Op::SetTextContent { id, .. }
            | Op::SetStyle { id, .. }
            | Op::Remove { id }
            | Op::AddListener { id, .. }
            | Op::RemoveListener { id, .. } => vec![*id],
            Op::AppendChild { parent, child } | Op::RemoveChild { parent, child } => vec![*parent, *child],
            Op::InsertBefore { parent, node, reference: other } | Op::InsertAfter { parent, node, anchor: other } => {
                vec![*parent, *node, *other]
            }
            Op::Handle { .. } => Vec::new(),
        };
        // A row the shell drew isn't the app's to touch (it can't even
        // name one).
        if ids.iter().any(|&id| id >= SHELL_IDS) {
            return false;
        }
        for &id in &ids {
            self.note_template_change(id);
        }
        let done = self.apply_one(op);
        for &id in &ids {
            self.note_template_change(id);
        }
        done
    }

    fn apply_one(&mut self, op: Op) -> bool {
        match op {
            Op::CreateElement { id, tag } => self.create(id, Kind::Element(tag)),
            Op::CreateText { id, text } => self.create_text(id, text),
            Op::CreateComment { id } => self.create(id, Kind::Comment),
            Op::CreateFragment { id } => self.create(id, Kind::Fragment),
            Op::SetAttribute { id, name, value } => {
                let value = unsigiled(value);
                let bind = (name == "handle").then(|| value.as_str().map(str::to_string));
                let done = self.with(id, |n| {
                    // A bound text's content (`{field('title')}`): a hole in
                    // a template, its record's value in a row; never the
                    // field's name on screen.
                    if name == "text"
                        && let (Kind::Text(text), Value::Str(said)) = (&mut n.kind, &value)
                    {
                        *text = said.clone();
                    }
                    n.attributes.insert(name, value);
                });
                if let Some(handle) = bind {
                    self.bind(id, handle);
                }
                done
            }
            Op::RemoveAttribute { id, name } => {
                if name == "handle" {
                    self.bind(id, None);
                }
                self.with(id, |n| {
                    n.attributes.remove(&name);
                })
            }
            Op::SetTextContent { id, text } => {
                let Some(node) = self.nodes.get_mut(&id) else {
                    return false;
                };
                if let Kind::Text(t) = &mut node.kind {
                    match unsigiled(Value::Str(text)) {
                        Value::Str(text) => {
                            *t = text;
                            node.attributes.remove("text");
                        }
                        field => {
                            t.clear();
                            node.attributes.insert("text".into(), field);
                        }
                    }
                    return true;
                }
                // An element's text content replaces its children.
                let children = std::mem::take(&mut node.children);
                for child in children {
                    self.drop_subtree(child);
                }
                let text_id = self.fresh_id();
                self.create_text(text_id, text);
                self.place(id, text_id, None)
            }
            Op::SetStyle { id, name, value } => self.with(id, |n| {
                let value = unsigiled(value);
                if value == Value::Str(String::new()) {
                    n.styles.remove(&name);
                } else {
                    n.styles.insert(name, value);
                }
            }),
            Op::AppendChild { parent, child } => self.place(parent, child, None),
            Op::InsertBefore {
                parent,
                node,
                reference,
            } => {
                if !self.can_place(parent, node) {
                    return false;
                }
                self.detach(node);
                let at = (reference != 0)
                    .then(|| self.index_of(parent, reference))
                    .flatten();
                self.place(parent, node, at)
            }
            Op::InsertAfter {
                parent,
                node,
                anchor,
            } => {
                if !self.can_place(parent, node) {
                    return false;
                }
                self.detach(node);
                let at = (anchor != 0)
                    .then(|| self.index_of(parent, anchor).map(|i| i + 1))
                    .flatten();
                self.place(parent, node, at)
            }
            Op::RemoveChild { child, .. } => {
                if child == ROOT || !self.nodes.contains_key(&child) {
                    return false;
                }
                self.detach(child);
                true
            }
            Op::Remove { id } => {
                if id == ROOT || !self.nodes.contains_key(&id) {
                    return false;
                }
                self.detach(id);
                self.drop_subtree(id);
                true
            }
            Op::AddListener { id, event, handler } => self.with(id, |n| {
                n.listeners.push((event, handler));
            }),
            Op::RemoveListener { id, event, handler } => self.with(id, |n| {
                n.listeners.retain(|(e, h)| !(e == &event && *h == handler));
            }),
            Op::Handle { name, write } => {
                if self.granted.contains_key(&name) {
                    return false; // the shell's: the app can't write it
                }
                let handle = self.handles.entry(name).or_default();
                handle.revision += 1;
                let rows = &mut handle.rows;
                match write {
                    HandleWrite::Replace(all) => *rows = all,
                    HandleWrite::Insert(at, row) => {
                        let at = (at as usize).min(rows.len());
                        rows.insert(at, row);
                    }
                    HandleWrite::Set(at, row) => match rows.get_mut(at as usize) {
                        Some(slot) => *slot = row,
                        None => return false,
                    },
                    HandleWrite::Remove(at) => {
                        if (at as usize) >= rows.len() {
                            return false;
                        }
                        rows.remove(at as usize);
                    }
                }
                true
            }
        }
    }

    fn create(&mut self, id: u32, kind: Kind) -> bool {
        if id == 0 || id == ROOT {
            return false;
        }
        // A reused id: the old node's gone.
        if self.nodes.contains_key(&id) {
            self.detach(id);
            self.drop_subtree(id);
        }
        self.nodes.insert(id, Node::new(kind));
        true
    }

    fn with(&mut self, id: u32, f: impl FnOnce(&mut Node)) -> bool {
        match self.nodes.get_mut(&id) {
            Some(node) => {
                f(node);
                true
            }
            None => false,
        }
    }

    fn fresh_id(&mut self) -> u32 {
        // The shell's, above what the app hands out, so the two never meet.
        self.next_shell_id()
    }

    fn index_of(&self, parent: u32, child: u32) -> Option<usize> {
        self.nodes
            .get(&parent)?
            .children
            .iter()
            .position(|&c| c == child)
    }

    /// Whether `node` may go under `parent`: both known, and no cycle.
    fn can_place(&self, parent: u32, node: u32) -> bool {
        if node == ROOT || !self.nodes.contains_key(&node) || !self.nodes.contains_key(&parent) {
            return false;
        }
        let mut at = parent;
        while at != 0 {
            if at == node {
                return false;
            }
            at = self.nodes.get(&at).map_or(0, |n| n.parent);
        }
        true
    }

    fn place(&mut self, parent: u32, node: u32, index: Option<usize>) -> bool {
        if !self.can_place(parent, node) {
            return false;
        }
        self.detach(node);
        // Into a bound compound, a part of the kind it draws per record is
        // its template: held out of the tree, said again for each record.
        if let Some(binding) = self.bindings.get_mut(&parent) {
            let rows = self.nodes.get(&parent).and_then(Node::tag).and_then(rows_tag);
            if rows.is_some() && rows == self.nodes.get(&node).and_then(Node::tag) {
                if let Some(old) = binding.template.filter(|&t| t != node) {
                    binding.held.push(old);
                }
                binding.held.retain(|&t| t != node);
                binding.template = Some(node);
                binding.redraw = true;
                return true;
            }
        }
        self.nodes.get_mut(&node).expect("checked").parent = parent;
        let kids = &mut self.nodes.get_mut(&parent).expect("checked").children;
        match index {
            Some(at) if at <= kids.len() => kids.insert(at, node),
            _ => kids.push(node),
        }
        true
    }

    fn detach(&mut self, id: u32) {
        let Some(parent) = self
            .nodes
            .get_mut(&id)
            .map(|n| std::mem::take(&mut n.parent))
        else {
            return;
        };
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.retain(|&c| c != id);
        }
    }

    fn drop_subtree(&mut self, id: u32) {
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            if let Some(node) = self.nodes.remove(&id) {
                stack.extend(node.children);
            }
            // A bound compound's templates go with it (its rows are among
            // its children).
            if let Some(binding) = self.bindings.remove(&id) {
                for template in binding.template.into_iter().chain(binding.held) {
                    if self.nodes.get(&template).is_some_and(|t| t.parent == 0) {
                        stack.push(template);
                    }
                }
            }
        }
    }

    /// Binds compound `id` to `handle` (none: unbinds).
    fn bind(&mut self, id: u32, handle: Option<String>) {
        let Some(rows) = self.nodes.get(&id).and_then(Node::tag).and_then(rows_tag) else {
            return;
        };
        if let Some(old) = self.bindings.get(&id) {
            if handle.as_deref() == Some(old.handle.as_str()) {
                return;
            }
            // Unbound (or bound elsewhere): its rows go, its template is a
            // part again.
            let old = self.bindings.remove(&id).expect("there");
            for row in &old.rows {
                self.discard(row.id);
            }
            if let Some(template) = old.template.filter(|t| self.nodes.get(t).is_some_and(|n| n.parent == 0)) {
                self.place(id, template, None);
            }
            for held in old.held {
                if self.nodes.get(&held).is_some_and(|n| n.parent == 0) {
                    self.drop_subtree(held); // nothing shows it any more
                }
            }
        }
        let Some(handle) = handle else {
            return;
        };
        // Its template is the first part of the kind it draws per record
        // already in it; one put in later takes over (`place`).
        let template = self.nodes[&id]
            .children
            .iter()
            .copied()
            .find(|c| self.nodes.get(c).and_then(Node::tag) == Some(rows));
        if let Some(template) = template {
            self.detach(template);
        }
        if self.handle(&handle).is_none() {
            log::info!("yel: no data handle {handle:?} yet: neither the app's nor granted to it");
        }
        self.bindings.insert(
            id,
            Binding {
                handle,
                template,
                redraw: true,
                ..Default::default()
            },
        );
    }

    /// An op on `id`: when it's (in) a template, its rows are drawn again.
    fn note_template_change(&mut self, id: u32) {
        if self.bindings.is_empty() {
            return;
        }
        let mut top = id;
        let mut steps = 0;
        while let Some(parent) = self.nodes.get(&top).map(|n| n.parent).filter(|&p| p != 0) {
            top = parent;
            steps += 1;
            if steps > 4096 {
                return;
            }
        }
        if top == ROOT || !self.nodes.contains_key(&top) {
            return; // shown, or gone: no template
        }
        for binding in self.bindings.values_mut() {
            if binding.template == Some(top) {
                binding.redraw = true;
            }
        }
    }

    /// Brings every bound compound's rows in line with its handle.
    fn draw_bindings(&mut self) {
        let compounds: Vec<u32> = self.bindings.keys().copied().collect();
        for id in compounds {
            let Some(mut binding) = self.bindings.remove(&id) else {
                continue;
            };
            // A template the app took away, or put somewhere to show, is no
            // more.
            if let Some(template) = binding.template
                && self.nodes.get(&template).is_none_or(|t| t.parent != 0)
            {
                binding.template = None;
                binding.redraw = true;
            }
            let revision = self.handle(&binding.handle).map_or(0, |h| h.revision + 1);
            if binding.redraw || binding.drawn != Some(revision) {
                binding.drawn = Some(revision);
                self.draw_rows(id, &mut binding);
            }
            self.bindings.insert(id, binding);
        }
    }

    fn draw_rows(&mut self, compound: u32, binding: &mut Binding) {
        if std::mem::take(&mut binding.redraw) {
            for row in std::mem::take(&mut binding.rows) {
                self.discard(row.id);
            }
        }
        let records: Vec<Row> = match (binding.template, self.handle(&binding.handle)) {
            (Some(_), Some(handle)) => handle.rows.iter().take(MAX_BOUND_ROWS).cloned().collect(),
            _ => Vec::new(),
        };
        let mut drawn: Vec<BoundRow> = Vec::with_capacity(records.len());
        let mut keys = std::collections::HashSet::new();
        for (at, record) in records.into_iter().enumerate() {
            // Keyed by its `id`, so a row whose record didn't change keeps
            // its nodes when others do.
            let id = record.iter().find(|(k, _)| k == "id").map(|(_, v)| format!("id:{v}"));
            let key = match id {
                Some(key) if !keys.contains(&key) => key,
                _ => format!("at:{at}"),
            };
            keys.insert(key.clone());
            if let Some(kept) = binding.rows.iter_mut().find(|r| r.id != 0 && r.key == key && r.record == record) {
                drawn.push(BoundRow { id: std::mem::take(&mut kept.id), ..kept.clone() });
                continue;
            }
            let template = binding.template.expect("records only with a template");
            let id = self.replay(template, &record);
            drawn.push(BoundRow { key, record, id });
        }
        for row in std::mem::take(&mut binding.rows) {
            if row.id != 0 {
                self.discard(row.id);
            }
        }
        // In record order, after what the app put there itself.
        let ids: Vec<u32> = drawn.iter().map(|r| r.id).filter(|id| self.nodes.contains_key(id)).collect();
        if let Some(node) = self.nodes.get_mut(&compound) {
            node.children.retain(|c| !ids.contains(c));
            node.children.extend(&ids);
        }
        for &id in &ids {
            if let Some(node) = self.nodes.get_mut(&id) {
                node.parent = compound;
            }
        }
        binding.rows = drawn;
    }

    /// Says `id` and everything in it again with `record`'s values; the new
    /// root's id.
    fn replay(&mut self, id: u32, record: &Row) -> u32 {
        let row = self.next_shell_id();
        let Some(template) = self.nodes.get(&id).cloned() else {
            return row;
        };
        let kind = match (&template.kind, template.attributes.get("text")) {
            (Kind::Text(_), Some(text)) => match filled(text, record) {
                Some(Value::Str(text)) => Kind::Text(text),
                _ => Kind::Text(String::new()),
            },
            (kind, _) => kind.clone(),
        };
        let mut node = Node::new(kind);
        node.attributes = template
            .attributes
            .iter()
            .filter_map(|(name, value)| Some((name.clone(), filled(value, record)?)))
            .collect();
        node.styles = template
            .styles
            .iter()
            .filter_map(|(name, value)| Some((name.clone(), filled(value, record)?)))
            .collect();
        // A row's listeners are the template's: the app hears which row
        // through what it's told (an Item's `value`).
        node.listeners = template.listeners.clone();
        self.nodes.insert(row, node);
        for child in template.children {
            let copy = self.replay(child, record);
            if let Some(c) = self.nodes.get_mut(&copy) {
                c.parent = row;
            }
            if let Some(n) = self.nodes.get_mut(&row) {
                n.children.push(copy);
            }
        }
        row
    }

    /// A text node; one whose text names a field (`FIELD_SIGIL`) is a hole
    /// in a template, its `text` that field.
    fn create_text(&mut self, id: u32, text: String) -> bool {
        match unsigiled(Value::Str(text)) {
            Value::Str(text) => self.create(id, Kind::Text(text)),
            field => {
                let done = self.create(id, Kind::Text(String::new()));
                self.with(id, |n| {
                    n.attributes.insert("text".into(), field);
                });
                done
            }
        }
    }

    /// Takes a drawn row away.
    fn discard(&mut self, id: u32) {
        self.detach(id);
        self.drop_subtree(id);
    }

    fn next_shell_id(&mut self) -> u32 {
        while self.nodes.contains_key(&self.next_row) && self.next_row > SHELL_IDS {
            self.next_row -= 1;
        }
        let id = self.next_row;
        self.next_row = self.next_row.saturating_sub(1).max(SHELL_IDS);
        id
    }

    /// The tree as indented text, for logs and tests.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        self.dump_node(ROOT, 0, &mut out);
        out
    }

    fn dump_node(&self, id: u32, depth: usize, out: &mut String) {
        use std::fmt::Write;
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        let pad = "  ".repeat(depth);
        match &node.kind {
            Kind::Element(tag) => {
                let _ = write!(out, "{pad}<{tag}");
                for (name, value) in &node.attributes {
                    let _ = write!(out, " {name}={value:?}");
                }
                for (name, value) in &node.styles {
                    let _ = write!(out, " style.{name}={value:?}");
                }
                for (event, handler) in &node.listeners {
                    let _ = write!(out, " on{event}=#{handler}");
                }
                let _ = writeln!(out, ">");
            }
            Kind::Text(text) => {
                let _ = writeln!(out, "{pad}{text:?}");
            }
            Kind::Comment => {}
            Kind::Fragment => {
                let _ = writeln!(out, "{pad}<>");
            }
        }
        for &child in &node.children {
            self.dump_node(child, depth + 1, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the app's side records, the shell's side builds, shape for shape.
    #[test]
    fn both_sides_agree() {
        let mut dom = AppDom::default();
        let list = dom.create_element("VStack".into());
        let a = dom.create_text("a".into());
        let b = dom.create_text("b".into());
        let c = dom.create_text("c".into());
        dom.append_child(ROOT, list);
        dom.append_child(list, a);
        dom.append_child(list, c);
        dom.insert_before(list, b, c);
        assert_eq!(dom.next_sibling(a), b);
        assert_eq!(dom.next_sibling(c), 0);
        assert_eq!(dom.parent(b), list);
        // Moving within the parent.
        dom.insert_after(list, a, c);
        assert_eq!(dom.next_sibling(c), a);

        let mut tree = Tree::default();
        assert_eq!(tree.apply(dom.take()), 0);
        assert_eq!(tree.get(list).unwrap().children, vec![b, c, a]);

        dom.remove(c);
        assert_eq!(tree.apply(dom.take()), 0);
        assert_eq!(tree.get(list).unwrap().children, vec![b, a]);
        assert!(tree.get(c).is_none());
    }

    #[test]
    fn a_restart_takes_every_tree_away_and_keeps_counting() {
        let mut dom = AppDom::default();
        let page = dom.create_element("VStack".into());
        let text = dom.create_text("hi".into());
        dom.append_child(page, text);
        dom.append_child(ROOT, page);
        // Made and never attached.
        let loose = dom.create_element("Box".into());
        let mut tree = Tree::default();
        assert_eq!(tree.apply(dom.take()), 0);

        dom.restart();
        assert_eq!(tree.apply(dom.take()), 0);
        assert!(tree.root().children.is_empty());
        assert!(tree.get(page).is_none() && tree.get(text).is_none());
        assert!(tree.get(loose).is_none());
        assert_eq!(dom.parent(text), 0);

        let again = dom.create_element("VStack".into());
        assert!(again > loose, "no id taken twice");
        dom.append_child(ROOT, again);
        assert_eq!(tree.apply(dom.take()), 0);
        assert_eq!(tree.root().children, vec![again]);
    }

    #[test]
    fn refuses_cycles_and_strangers() {
        let mut tree = Tree::default();
        let refused = tree.apply([
            Op::CreateElement {
                id: 2,
                tag: "Box".into(),
            },
            Op::CreateElement {
                id: 3,
                tag: "Box".into(),
            },
            Op::AppendChild {
                parent: ROOT,
                child: 2,
            },
            Op::AppendChild {
                parent: 2,
                child: 3,
            },
            // 2 under its own child.
            Op::AppendChild {
                parent: 3,
                child: 2,
            },
            // The root under anything.
            Op::AppendChild {
                parent: 3,
                child: ROOT,
            },
            Op::SetAttribute {
                id: 99,
                name: "x".into(),
                value: Value::Bool(true),
            },
        ]);
        assert_eq!(refused, 3);
        assert_eq!(tree.root().children, vec![2]);
    }

    #[test]
    fn text_content_replaces_children() {
        let mut tree = Tree::default();
        tree.apply([
            Op::CreateElement {
                id: 2,
                tag: "Text".into(),
            },
            Op::CreateText {
                id: 3,
                text: "old".into(),
            },
            Op::AppendChild {
                parent: 2,
                child: 3,
            },
            Op::SetTextContent {
                id: 2,
                text: "new".into(),
            },
        ]);
        let node = tree.get(2).unwrap();
        assert_eq!(node.children.len(), 1);
        assert!(tree.get(3).is_none());
        assert_eq!(
            tree.get(node.children[0]).unwrap().kind,
            Kind::Text("new".into())
        );
    }

    /// The text in each row a bound compound shows (its Items).
    fn row_texts(tree: &Tree, compound: u32) -> Vec<String> {
        fn text(tree: &Tree, id: u32, out: &mut String) {
            let Some(node) = tree.get(id) else { return };
            if let Kind::Text(t) = &node.kind {
                out.push_str(t);
            }
            for &c in &node.children {
                text(tree, c, out);
            }
        }
        tree.get(compound)
            .unwrap()
            .children
            .iter()
            .filter(|&&c| tree.get(c).and_then(Node::tag) == Some("Item"))
            .map(|&c| {
                let mut out = String::new();
                text(tree, c, &mut out);
                out
            })
            .collect()
    }

    fn row(fields: &[(&str, &str)]) -> Row {
        fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// `<List handle="items"><Item value={field('id')}><Text>{field('title')}</Text></Item></List>`.
    #[test]
    fn a_list_draws_a_handles_records_through_its_template() {
        let mut tree = Tree::default();
        let before = tree.len();
        let (list, item, text, title) = (10, 11, 12, 13);
        let field = |name: &str| Value::Field(name.into());
        // The handle is set before the template goes in, as Solid does it.
        tree.apply([
            Op::CreateElement { id: list, tag: "List".into() },
            Op::AppendChild { parent: ROOT, child: list },
            Op::SetAttribute { id: list, name: "handle".into(), value: Value::Str("items".into()) },
            Op::AddListener { id: list, event: "action".into(), handler: 7 },
            Op::CreateElement { id: item, tag: "Item".into() },
            Op::SetAttribute { id: item, name: "value".into(), value: field("id") },
            Op::CreateElement { id: text, tag: "Text".into() },
            Op::AppendChild { parent: item, child: text },
            Op::CreateText { id: title, text: String::new() },
            Op::SetAttribute { id: title, name: "text".into(), value: field("title") },
            Op::AppendChild { parent: text, child: title },
            Op::AppendChild { parent: list, child: item },
        ]);
        assert_eq!(tree.get(item).unwrap().parent, 0, "the template is never shown");
        // Not granted to this app: nothing to draw.
        assert!(row_texts(&tree, list).is_empty());

        // The shell grants it: a row per record.
        tree.grant(
            "items",
            vec![row(&[("id", "a"), ("title", "Alpha")]), row(&[("id", "b"), ("title", "Beta")]), row(&[("title", "No id")])],
        );
        assert_eq!(row_texts(&tree, list), ["Alpha", "Beta", "No id"]);
        let rows = tree.get(list).unwrap().children.clone();
        let beta = tree.get(rows[1]).unwrap();
        assert_eq!(beta.attribute("value"), Some(&Value::Str("b".into())));
        assert!(rows.iter().all(|&r| r >= SHELL_IDS), "the rows are the shell's");
        let no_id = tree.get(rows[2]).unwrap();
        assert_eq!(no_id.attribute("value"), None, "a field the record lacks isn't said");

        // A granted handle is the shell's: the app can't rewrite it.
        let forged = Op::Handle { name: "items".into(), write: HandleWrite::Insert(0, row(&[("id", "x"), ("title", "Forged")])) };
        assert_eq!(tree.apply([forged]), 1);
        assert_eq!(row_texts(&tree, list)[0], "Alpha");

        // Nor address the rows: their ids are the shell's.
        let drawn = tree.len();
        for forged in [u32::MAX, u32::MAX - 1, SHELL_IDS, rows[0]] {
            let refused = tree.apply([
                Op::SetAttribute { id: forged, name: "aria-label".into(), value: Value::Str("x".into()) },
                Op::Remove { id: forged },
                Op::CreateElement { id: forged, tag: "Box".into() },
            ]);
            assert_eq!(refused, 3);
        }
        assert_eq!(tree.len(), drawn);

        // A change to the template draws every row again, the old ones freed.
        tree.apply([Op::SetStyle { id: text, name: "opacity".into(), value: Value::Float(0.5) }]);
        assert_eq!(row_texts(&tree, list), ["Alpha", "Beta", "No id"]);
        assert_eq!(tree.len(), drawn);
        let again = tree.get(list).unwrap().children.clone();
        assert!(again.iter().all(|r| !rows.contains(r)));

        // Removing the List frees its rows and its template with it.
        tree.apply([Op::Remove { id: list }]);
        assert_eq!(tree.len(), before);
    }

    #[test]
    fn a_template_says_its_fields_with_the_sigil_too() {
        let mut tree = Tree::default();
        let (list, item, text, title) = (10, 11, 12, 13);
        let sigil = |name: &str| format!("{FIELD_SIGIL}{name}");
        // As yel says it: plain strings, a text child, its content set.
        tree.apply([
            Op::CreateElement { id: list, tag: "List".into() },
            Op::AppendChild { parent: ROOT, child: list },
            Op::SetAttribute { id: list, name: "handle".into(), value: Value::Str("items".into()) },
            Op::CreateElement { id: item, tag: "Item".into() },
            Op::SetAttribute { id: item, name: "value".into(), value: Value::Str(sigil("id")) },
            Op::CreateElement { id: text, tag: "Text".into() },
            Op::AppendChild { parent: item, child: text },
            Op::CreateText { id: title, text: sigil("title") },
            Op::AppendChild { parent: text, child: title },
            Op::AppendChild { parent: list, child: item },
        ]);
        assert_eq!(tree.get(title).unwrap().kind, Kind::Text(String::new()), "the sigil never shows");
        tree.grant("items", vec![row(&[("id", "a"), ("title", "Alpha")]), row(&[("id", "b"), ("title", "Beta")])]);
        assert_eq!(row_texts(&tree, list), ["Alpha", "Beta"]);
        let rows = tree.get(list).unwrap().children.clone();
        assert_eq!(tree.get(rows[1]).unwrap().attribute("value"), Some(&Value::Str("b".into())));

        // An element's text content, set to a field, is one too.
        tree.apply([Op::SetTextContent { id: text, text: sigil("id") }]);
        assert_eq!(row_texts(&tree, list), ["a", "b"]);
    }

    #[test]
    fn an_apps_own_handle_redraws_only_what_changed() {
        let mut tree = Tree::default();
        let (list, item, title) = (10, 11, 12);
        // In first, bound after: the same.
        tree.apply([
            Op::CreateElement { id: list, tag: "List".into() },
            Op::AppendChild { parent: ROOT, child: list },
            Op::CreateElement { id: item, tag: "Item".into() },
            Op::AppendChild { parent: list, child: item },
            Op::CreateText { id: title, text: String::new() },
            Op::SetAttribute { id: title, name: "text".into(), value: Value::Field("title".into()) },
            Op::AppendChild { parent: item, child: title },
            Op::SetAttribute { id: list, name: "handle".into(), value: Value::Str("mine".into()) },
        ]);
        assert!(row_texts(&tree, list).is_empty());

        // The app writes its own handle: the rows follow.
        let write = |write| Op::Handle { name: "mine".into(), write };
        tree.apply([
            write(HandleWrite::Insert(0, row(&[("id", "1"), ("title", "One")]))),
            write(HandleWrite::Insert(1, row(&[("id", "2"), ("title", "Two")]))),
        ]);
        assert_eq!(row_texts(&tree, list), ["One", "Two"]);
        let rows = tree.get(list).unwrap().children.clone();

        // One record changes: only its row is drawn again.
        tree.apply([write(HandleWrite::Set(1, row(&[("id", "2"), ("title", "Deux")])))]);
        assert_eq!(row_texts(&tree, list), ["One", "Deux"]);
        let now = tree.get(list).unwrap().children.clone();
        assert_eq!(now[0], rows[0], "the unchanged row keeps its nodes");
        assert!(tree.get(rows[1]).is_none(), "the changed row's old nodes freed");

        // An Item put in later takes over as the template.
        let (other, text) = (20, 21);
        tree.apply([
            Op::CreateElement { id: other, tag: "Item".into() },
            Op::CreateText { id: text, text: "Fixed".into() },
            Op::AppendChild { parent: other, child: text },
            Op::AppendChild { parent: list, child: other },
        ]);
        assert_eq!(row_texts(&tree, list), ["Fixed", "Fixed"]);

        // Unbound, the template is a row of the app's again.
        tree.apply([Op::RemoveAttribute { id: list, name: "handle".into() }]);
        assert_eq!(row_texts(&tree, list), ["Fixed"]);
    }
}
