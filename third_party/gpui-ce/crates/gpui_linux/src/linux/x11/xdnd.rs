//! XDND, freedesktop's drag-and-drop protocol (version 5), both ways: what another
//! application drags over a window, read as typed data; and a drag this application
//! started that has left its window, offered to whatever is under the pointer.
//!
//! As a target, a window reads every type it's offered as soon as the drag enters
//! (one conversion of `XdndSelection` at a time), and tells the window once it has
//! them all; a drop that comes first waits for them. As a source, the pointer is
//! already the window's (the press that started the drag grabbed it), so its moves
//! and its release come here rather than to the window: they find the XDND-aware
//! window under the pointer, and the protocol's messages follow. Each type it
//! offers is served from `XdndSelection`, which the source window owns.
//!
//! <https://www.freedesktop.org/wiki/Specifications/XDND/>

use std::time::Instant;

use gpui::{DragFormat, DragItems, DragOperation, DragOperations, Pixels, Point};
use gpui_util::ResultExt as _;
use x11rb::{
    connection::Connection as _,
    protocol::xproto::{
        self, AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt as _, EventMask,
        PropMode, SelectionNotifyEvent, SelectionRequestEvent,
    },
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};

use super::{XcbAtoms, check_reply, get_reply};

/// The protocol version spoken.
pub(crate) const VERSION: u32 = 5;

/// The most types read from a drag.
const MOST_TYPES: usize = 24;

/// The most bytes read of one type: a property longer than this is skipped.
const MOST_BYTES: u32 = 64 << 20;

/// A drag another application (or another window of this one) moves over a window.
#[derive(Debug, Default)]
pub(crate) struct Target {
    /// The window dragging, and the protocol version it speaks.
    pub source: xproto::Window,
    pub version: u32,
    /// What it offers, as atoms, and the types read from them.
    wanted: Vec<(xproto::Atom, String)>,
    /// What's been read, in the order offered.
    pub read: Vec<DragFormat>,
    /// The conversion in flight, and how many types are done with.
    pub pending: Option<xproto::Atom>,
    done: usize,
    /// The time the first position came at, which conversions are asked at
    /// (`CurrentTime` if it gave none), once one has.
    pub time: u32,
    pub positioned: bool,
    /// Where the pointer is, in the window.
    pub position: Point<Pixels>,
    /// What the source allows, and what this window answered.
    pub operations: DragOperations,
    pub action: xproto::Atom,
    /// Whether the window has been told the drag entered.
    pub entered: bool,
    /// A drop that came before everything was read.
    pub dropped: bool,
}

impl Target {
    /// What the source offers, from `XdndEnter`: its first three types, or all of them
    /// in its `XdndTypeList`.
    pub fn enter(
        xcb: &XCBConnection,
        atoms: &XcbAtoms,
        source: xproto::Window,
        flags: u32,
        inline: [u32; 3],
    ) -> Self {
        let offered: Vec<xproto::Atom> = if flags & 1 == 1 {
            get_reply(
                || "Failed to read XdndTypeList",
                xcb.get_property(false, source, atoms.XdndTypeList, AtomEnum::ATOM, 0, 1024),
            )
            .log_err()
            .and_then(|reply| Some(reply.value32()?.collect()))
            .unwrap_or_default()
        } else {
            inline.into_iter().filter(|&a| a != 0).collect()
        };
        let mut wanted: Vec<(xproto::Atom, String)> = Vec::new();
        for atom in offered {
            let Some(name) = atom_name(xcb, atom) else {
                continue;
            };
            // MIME types as they are; X's own text names as plain text, where nothing
            // else says it is.
            let mime = if name.contains('/') {
                name
            } else if atom == atoms.UTF8_STRING {
                "text/plain;charset=utf-8".to_string()
            } else {
                continue;
            };
            if !wanted.iter().any(|(_, m)| *m == mime) {
                wanted.push((atom, mime));
            }
        }
        // Plain text once: `text/plain;charset=utf-8` before `text/plain`, and X's own
        // only where neither is offered.
        let base = |m: &str| m.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        let utf8 = |atom: xproto::Atom, mime: &str| {
            mime.to_ascii_lowercase().contains("utf-8") || atom == atoms.UTF8_STRING
        };
        let any_utf8 = wanted
            .iter()
            .any(|(atom, mime)| base(mime) == "text/plain" && utf8(*atom, mime));
        let mut plain_seen = false;
        wanted.retain(|(atom, mime)| {
            if base(mime) != "text/plain" {
                return true;
            }
            if plain_seen || any_utf8 && !utf8(*atom, mime) {
                return false;
            }
            plain_seen = true;
            true
        });
        wanted.truncate(MOST_TYPES);
        Self {
            source,
            version: (flags >> 24).min(VERSION),
            wanted,
            ..Default::default()
        }
    }

    /// The next type to read, when none is being read and any is left.
    pub fn next_wanted(&self) -> Option<xproto::Atom> {
        if self.pending.is_some() {
            return None;
        }
        self.wanted.get(self.done).map(|(atom, _)| *atom)
    }

    /// Whether every type has been read (or skipped).
    pub fn complete(&self) -> bool {
        self.pending.is_none() && self.done >= self.wanted.len()
    }

    /// Takes what the conversion of `atom` brought (none: it failed, or was too big).
    pub fn took(&mut self, atom: xproto::Atom, bytes: Option<Vec<u8>>) {
        if self.pending != Some(atom) {
            return;
        }
        if let Some((_, mime)) = self.wanted.iter().find(|(a, _)| *a == atom)
            && let Some(bytes) = bytes
        {
            self.read.push(DragFormat::new(mime.clone(), bytes));
        }
        self.pending = None;
        self.done += 1;
    }

    /// What was read, as the window's drag.
    pub fn items(&self) -> DragItems {
        DragItems::from_flat(self.read.clone(), self.operations)
    }
}

/// What an XDND action atom names.
pub(crate) fn operation_of(atoms: &XcbAtoms, action: xproto::Atom) -> Option<DragOperation> {
    if action == atoms.XdndActionCopy {
        Some(DragOperation::Copy)
    } else if action == atoms.XdndActionMove {
        Some(DragOperation::Move)
    } else if action == atoms.XdndActionLink {
        Some(DragOperation::Link)
    } else if action == atoms.XdndActionAsk || action == atoms.XdndActionPrivate {
        Some(DragOperation::Copy)
    } else {
        None
    }
}

/// The XDND action atom for an operation.
pub(crate) fn action_of(atoms: &XcbAtoms, operation: DragOperation) -> xproto::Atom {
    match operation {
        DragOperation::Copy => atoms.XdndActionCopy,
        DragOperation::Move => atoms.XdndActionMove,
        DragOperation::Link => atoms.XdndActionLink,
    }
}

/// What a source allows: its `XdndActionList`, else the action it asks for.
pub(crate) fn source_operations(
    xcb: &XCBConnection,
    atoms: &XcbAtoms,
    source: xproto::Window,
    asked: xproto::Atom,
) -> DragOperations {
    let mut out = DragOperations::default();
    let listed: Vec<xproto::Atom> = get_reply(
        || "Failed to read XdndActionList",
        xcb.get_property(false, source, atoms.XdndActionList, AtomEnum::ATOM, 0, 16),
    )
    .ok()
    .and_then(|reply| Some(reply.value32()?.collect()))
    .unwrap_or_default();
    for action in listed.into_iter().chain([asked]) {
        match operation_of(atoms, action) {
            Some(DragOperation::Copy) => out.copy = true,
            Some(DragOperation::Move) => out.move_ = true,
            Some(DragOperation::Link) => out.link = true,
            None => {}
        }
    }
    if out.is_empty() {
        out = DragOperations::COPY;
    }
    out
}

fn atom_name(xcb: &XCBConnection, atom: xproto::Atom) -> Option<String> {
    let reply = get_reply(|| "Failed to name an atom", xcb.get_atom_name(atom)).ok()?;
    String::from_utf8(reply.name).ok()
}

/// Reads what a conversion left in `property` on `window`, and deletes it.
pub(crate) fn read_property(
    xcb: &XCBConnection,
    atoms: &XcbAtoms,
    window: xproto::Window,
    property: xproto::Atom,
) -> Option<Vec<u8>> {
    let reply = get_reply(
        || "Failed to read a dropped type",
        xcb.get_property(true, window, property, AtomEnum::ANY, 0, MOST_BYTES / 4),
    )
    .log_err()?;
    if reply.type_ == atoms.INCR {
        log::warn!("xdnd: a dropped type is sent in parts (INCR), which isn't read");
        return None;
    }
    if reply.bytes_after > 0 {
        log::warn!("xdnd: a dropped type is larger than {MOST_BYTES} bytes; it isn't read");
        return None;
    }
    Some(reply.value)
}

pub(crate) fn send_message(
    xcb: &XCBConnection,
    to: xproto::Window,
    type_: xproto::Atom,
    data: [u32; 5],
) {
    let message = ClientMessageEvent {
        format: 32,
        window: to,
        type_,
        data: ClientMessageData::from(data),
        sequence: 0,
        response_type: xproto::CLIENT_MESSAGE_EVENT,
    };
    check_reply(
        || "Failed to send an XDND message",
        xcb.send_event(false, to, EventMask::NO_EVENT, message),
    )
    .log_err();
    xcb.flush().log_err();
}

/// A drag this application started, offered to other windows.
#[derive(Debug)]
pub(crate) struct Source {
    /// The window it started in, which owns `XdndSelection`.
    pub window: xproto::Window,
    /// What it offers: each type's atom and its bytes.
    pub formats: Vec<(xproto::Atom, DragFormat)>,
    pub operations: DragOperations,
    /// The XDND-aware window under the pointer, and the version it speaks.
    pub target: Option<(xproto::Window, u32)>,
    /// The action the target last said it would take, if it would.
    pub accepted: Option<xproto::Atom>,
    /// A position sent that hasn't been answered, and one to send once it is.
    pub awaiting_status: bool,
    pub next_position: Option<(i16, i16, u32)>,
    /// When the drop was sent: the target says it's finished, or it's given up on.
    pub dropped: Option<Instant>,
}

impl Source {
    /// Offers `payload`'s types from `window`: owns `XdndSelection`, and lists them.
    pub fn start(
        xcb: &XCBConnection,
        atoms: &XcbAtoms,
        window: xproto::Window,
        items: &DragItems,
        time: u32,
    ) -> Option<Self> {
        let flat = items.flattened();
        if flat.is_empty() {
            return None;
        }
        let mut formats = Vec::new();
        for format in flat {
            let Some(reply) = get_reply(
                || "Failed to intern a drag type",
                xcb.intern_atom(false, format.mime_type.as_bytes()),
            )
            .log_err() else {
                continue;
            };
            formats.push((reply.atom, format));
        }
        // Plain text for X's own clients too.
        if let Some((_, text)) = formats
            .iter()
            .find(|(_, f)| f.mime_type.to_ascii_lowercase().starts_with("text/plain"))
            .cloned()
        {
            formats.push((atoms.UTF8_STRING, text.clone()));
            formats.push((atoms.STRING, text));
        }
        let operations = if items.operations.is_empty() {
            DragOperations::COPY
        } else {
            items.operations
        };
        check_reply(
            || "Failed to own XdndSelection",
            xcb.set_selection_owner(window, atoms.XdndSelection, time),
        )
        .log_err()?;
        let types: Vec<u32> = formats.iter().map(|(atom, _)| *atom).collect();
        check_reply(
            || "Failed to set XdndTypeList",
            xcb.change_property32(PropMode::REPLACE, window, atoms.XdndTypeList, AtomEnum::ATOM, &types),
        )
        .log_err();
        let actions: Vec<u32> = [DragOperation::Copy, DragOperation::Move, DragOperation::Link]
            .into_iter()
            .filter(|op| operations.contains(*op))
            .map(|op| action_of(atoms, op))
            .collect();
        check_reply(
            || "Failed to set XdndActionList",
            xcb.change_property32(PropMode::REPLACE, window, atoms.XdndActionList, AtomEnum::ATOM, &actions),
        )
        .log_err();
        xcb.flush().log_err();
        log::debug!("XDND: offering {} types from {window:#x}", formats.len());
        Some(Self {
            window,
            formats,
            operations,
            target: None,
            accepted: None,
            awaiting_status: false,
            next_position: None,
            dropped: None,
        })
    }

    /// The action it asks for: a copy if it may be copied, else a move, else a link.
    pub fn asked(&self, atoms: &XcbAtoms) -> xproto::Atom {
        action_of(atoms, self.operations.preferred().unwrap_or(DragOperation::Copy))
    }

    /// The pointer is at (`x`, `y`) on the root: finds the window under it that
    /// speaks XDND, and tells it, and the one it left.
    pub fn moved(&mut self, xcb: &XCBConnection, atoms: &XcbAtoms, root: xproto::Window, x: i16, y: i16, time: u32) {
        let target = find_target(xcb, atoms, root, x, y);
        log::trace!("XDND: at {x},{y} on {root:#x}: {target:?}");
        if target.map(|t| t.0) != self.target.map(|t| t.0) {
            if let Some((old, _)) = self.target.take() {
                send_message(xcb, old, atoms.XdndLeave, [self.window, 0, 0, 0, 0]);
            }
            self.accepted = None;
            self.awaiting_status = false;
            self.next_position = None;
            log::debug!("XDND: the pointer is over {:?}", target);
            if let Some((new, version)) = target {
                let version = version.min(VERSION);
                let more = u32::from(self.formats.len() > 3);
                let mut first = [0u32; 3];
                for (slot, (atom, _)) in first.iter_mut().zip(&self.formats) {
                    *slot = *atom;
                }
                send_message(
                    xcb,
                    new,
                    atoms.XdndEnter,
                    [self.window, (version << 24) | more, first[0], first[1], first[2]],
                );
                self.target = Some((new, version));
            }
        }
        let Some((to, _)) = self.target else {
            return;
        };
        if self.awaiting_status {
            self.next_position = Some((x, y, time));
            return;
        }
        let at = ((x as u16 as u32) << 16) | (y as u16 as u32);
        send_message(xcb, to, atoms.XdndPosition, [self.window, 0, at, time, self.asked(atoms)]);
        self.awaiting_status = true;
    }

    /// The target answered a position: whether it would take the drop, and how.
    pub fn status(&mut self, xcb: &XCBConnection, atoms: &XcbAtoms, from: xproto::Window, flags: u32, action: u32) {
        if self.target.map(|t| t.0) != Some(from) {
            return;
        }
        self.accepted = (flags & 1 == 1).then_some(if action == 0 { atoms.XdndActionCopy } else { action });
        log::trace!("XDND: {from:#x} would take it: {:?}", self.accepted);
        self.awaiting_status = false;
        if let Some((x, y, time)) = self.next_position.take() {
            let at = ((x as u16 as u32) << 16) | (y as u16 as u32);
            send_message(xcb, from, atoms.XdndPosition, [self.window, 0, at, time, self.asked(atoms)]);
            self.awaiting_status = true;
        }
    }

    /// The button was let go: drops on a target that would take it (true: wait for
    /// it to finish), or leaves the one that wouldn't.
    pub fn release(&mut self, xcb: &XCBConnection, atoms: &XcbAtoms, time: u32) -> bool {
        log::debug!("XDND: let go over {:?}, taken {:?}", self.target, self.accepted);
        let Some((to, _)) = self.target else {
            return false;
        };
        if self.accepted.is_none() {
            send_message(xcb, to, atoms.XdndLeave, [self.window, 0, 0, 0, 0]);
            self.target = None;
            return false;
        }
        send_message(xcb, to, atoms.XdndDrop, [self.window, 0, time, 0, 0]);
        self.dropped = Some(Instant::now());
        true
    }

    /// Leaves the target, if there is one (a cancel).
    pub fn leave(&mut self, xcb: &XCBConnection, atoms: &XcbAtoms) {
        if let Some((to, _)) = self.target.take() {
            send_message(xcb, to, atoms.XdndLeave, [self.window, 0, 0, 0, 0]);
        }
    }

    /// Lets `XdndSelection` go, and the lists it gave.
    pub fn end(&self, xcb: &XCBConnection, atoms: &XcbAtoms) {
        xcb.set_selection_owner(x11rb::NONE, atoms.XdndSelection, x11rb::CURRENT_TIME)
            .log_err();
        xcb.delete_property(self.window, atoms.XdndTypeList).log_err();
        xcb.delete_property(self.window, atoms.XdndActionList).log_err();
        xcb.flush().log_err();
    }

    /// Answers a target asking for one of its types.
    pub fn serve(&self, xcb: &XCBConnection, atoms: &XcbAtoms, request: &SelectionRequestEvent) {
        let property = if request.property == x11rb::NONE {
            request.target
        } else {
            request.property
        };
        let served = if request.target == atoms.TARGETS {
            let mut types: Vec<u32> = self.formats.iter().map(|(atom, _)| *atom).collect();
            types.push(atoms.TARGETS);
            xcb.change_property32(PropMode::REPLACE, request.requestor, property, AtomEnum::ATOM, &types)
                .is_ok()
        } else if let Some((atom, format)) = self.formats.iter().find(|(atom, _)| *atom == request.target) {
            xcb.change_property8(PropMode::REPLACE, request.requestor, property, *atom, &format.bytes)
                .is_ok()
        } else {
            false
        };
        let notify = SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if served { property } else { x11rb::NONE },
        };
        xcb.send_event(false, request.requestor, EventMask::NO_EVENT, notify)
            .log_err();
        xcb.flush().log_err();
    }
}

/// The window under (`x`, `y`) on the root that speaks XDND, and its version: the
/// top-level's own, or a window inside it (a frame's client).
fn find_target(
    xcb: &XCBConnection,
    atoms: &XcbAtoms,
    root: xproto::Window,
    x: i16,
    y: i16,
) -> Option<(xproto::Window, u32)> {
    let mut at = root;
    for _ in 0..8 {
        let reply = get_reply(
            || "Failed to find the window under the pointer",
            xcb.translate_coordinates(root, at, x, y),
        )
        .log_err()?;
        let child = reply.child;
        if child == x11rb::NONE {
            return None;
        }
        if let Some(version) = xdnd_aware(xcb, atoms, child) {
            return Some((child, version));
        }
        at = child;
    }
    None
}

fn xdnd_aware(xcb: &XCBConnection, atoms: &XcbAtoms, window: xproto::Window) -> Option<u32> {
    let reply = get_reply(
        || "Failed to read XdndAware",
        // Any type: some set it as other than ATOM.
        xcb.get_property(false, window, atoms.XdndAware, AtomEnum::ANY, 0, 1),
    )
    .ok()?;
    let version = reply.value32()?.next()?;
    (version >= 3).then_some(version)
}
