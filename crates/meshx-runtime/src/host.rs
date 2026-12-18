//! The shell's side of a yel app's imports: `yel:ui` and `meshx:data`, bound
//! from the WIT the C++ shell keeps (`wit/yel-ui`, `wit/meshx-data`).
//! What isn't the shell's yet answers as the C++ shell does without the
//! service behind it: nothing granted, nothing resolves.

use wasmtime::component::{Resource, ResourceTable};

use crate::dom::{AppDom, HandleWrite, Op, Row, Value};
use std::sync::Arc;

use crate::store::Store;

pub(crate) mod bindings {
    wasmtime::component::bindgen!({
        path: [
            "../../wit/yel-ui",
            "../../wit/meshx-data",
            "wit",
        ],
        world: "meshx:shell-host/yel-app",
        with: {
            "meshx:data/handle.data-handle": super::DataHandle,
        },
    });
}

use bindings::meshx::data::{handle, handles};
use bindings::yel::ui::{clipboard, content, dom, events, intents, transfers};

/// A `meshx:data/handle`: the rows live in the shell's tree, by name.
pub struct DataHandle {
    name: String,
}

/// What a store of a yel app holds.
pub(crate) struct State {
    pub dom: AppDom,
    /// Intents the app started this turn, for the shell to resolve.
    pub started: Vec<intents::Intent>,
    /// What answers `meshx:query`; none: nothing (every call is unavailable).
    pub store: Option<Arc<dyn Store>>,
    pub(crate) clients: crate::store::Clients,
    /// `meshx:settings`: its app's keys in the device's store
    /// (`settings.rs`, `providers.rs`).
    pub(crate) settings: crate::settings::Scope,
    /// The shell's resources the app holds (its data handles).
    table: ResourceTable,
}

impl State {
    pub fn new(store: Option<Arc<dyn Store>>, settings: crate::settings::Scope) -> Self {
        Self {
            dom: AppDom::default(),
            started: Vec::new(),
            store,
            clients: Default::default(),
            settings,
            table: ResourceTable::new(),
        }
    }
}

/// A store's [`State`], as the host functions reach it: locked from the
/// shell's plugin, which keeps it outside the app's instance (`service.rs`),
/// so a restart doesn't lose it.
pub(crate) struct Bound(pub(crate) parking_lot::ArcMutexGuard<parking_lot::RawMutex, State>);

impl std::ops::Deref for Bound {
    type Target = State;

    fn deref(&self) -> &State {
        &self.0
    }
}

impl std::ops::DerefMut for Bound {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.0
    }
}

/// The host functions' view of a store's data: a [`Bound`].
pub(crate) struct Binding;

impl wasmtime::component::HasData for Binding {
    type Data<'a> = Bound;
}

fn value(v: dom::AttributeValue) -> Value {
    use dom::AttributeValue as A;
    match v {
        A::Str(s) => Value::Str(s),
        A::Bool(b) => Value::Bool(b),
        A::S8(n) => Value::Int(n.into()),
        A::S16(n) => Value::Int(n.into()),
        A::S32(n) => Value::Int(n.into()),
        A::S64(n) => Value::Int(n),
        A::U8(n) => Value::Int(n.into()),
        A::U16(n) => Value::Int(n.into()),
        A::U32(n) => Value::Int(n.into()),
        A::U64(n) => i64::try_from(n).map_or(Value::Float(n as f64), Value::Int),
        A::F32(n) => Value::Float(n.into()),
        A::F64(n) => Value::Float(n),
        A::Char(c) => Value::Char(c),
        A::Color(c) => Value::Color(match c {
            dom::Color::Red => [255, 0, 0, 255],
            dom::Color::Green => [0, 128, 0, 255],
            dom::Color::Blue => [0, 0, 255, 255],
            dom::Color::White => [255, 255, 255, 255],
            dom::Color::Black => [0, 0, 0, 255],
            dom::Color::Transparent => [0, 0, 0, 0],
            dom::Color::Rgba((r, g, b, a)) => [r, g, b, a],
        }),
        A::Field(f) => Value::Field(f),
        A::Offer(o) => Value::Offer(Box::new(o.into())),
        A::Accepts(a) => Value::Accepts(Box::new(a.into())),
    }
}

impl dom::Host for Bound {
    fn create_element(&mut self, tag: String) -> u32 {
        self.dom.create_element(tag)
    }

    fn create_text(&mut self, content: String) -> u32 {
        self.dom.create_text(content)
    }

    fn create_comment(&mut self, _content: String) -> u32 {
        self.dom.create_comment()
    }

    fn create_fragment(&mut self) -> u32 {
        self.dom.create_fragment()
    }

    fn set_attribute(&mut self, node: u32, name: String, v: dom::AttributeValue) {
        self.dom.record(Op::SetAttribute {
            id: node,
            name,
            value: value(v),
        });
    }

    fn remove_attribute(&mut self, node: u32, name: String) {
        self.dom.record(Op::RemoveAttribute { id: node, name });
    }

    fn set_text_content(&mut self, node: u32, content: String) {
        self.dom.record(Op::SetTextContent {
            id: node,
            text: content,
        });
    }

    fn set_style(&mut self, node: u32, name: String, v: dom::AttributeValue) {
        self.dom.record(Op::SetStyle {
            id: node,
            name,
            value: value(v),
        });
    }

    fn append_child(&mut self, parent: u32, child: u32) {
        self.dom.append_child(parent, child);
    }

    fn insert_before(&mut self, parent: u32, node: u32, reference: u32) {
        self.dom.insert_before(parent, node, reference);
    }

    fn insert_after(&mut self, parent: u32, node: u32, anchor: u32) {
        self.dom.insert_after(parent, node, anchor);
    }

    fn remove_child(&mut self, parent: u32, child: u32) {
        self.dom.remove_child(parent, child);
    }

    fn remove(&mut self, node: u32) {
        self.dom.remove(node);
    }

    fn get_parent(&mut self, node: u32) -> u32 {
        self.dom.parent(node)
    }

    fn get_next_sibling(&mut self, node: u32) -> u32 {
        self.dom.next_sibling(node)
    }

    fn add_event_listener(&mut self, node: u32, event: String, handler_id: u32) {
        self.dom.record(Op::AddListener {
            id: node,
            event,
            handler: handler_id,
        });
    }

    fn remove_event_listener(&mut self, node: u32, event: String, handler_id: u32) {
        self.dom.record(Op::RemoveListener {
            id: node,
            event,
            handler: handler_id,
        });
    }
}

impl events::Host for Bound {}
impl content::Host for Bound {}

impl intents::Host for Bound {
    fn start(&mut self, intent: intents::Intent) {
        self.started.push(intent);
        self.dom.waker().notify_one();
    }

    fn start_for_result(&mut self, intent: intents::Intent) -> Option<intents::Intent> {
        // Nothing answers yet: as if cancelled.
        log::info!(
            "yel: {} {:?} for a result: nothing answers yet",
            intent.action,
            intent.uri
        );
        None
    }

    fn resolves(&mut self, _intent: intents::Intent) -> bool {
        false
    }

    fn finish(&mut self, _outcome: Option<intents::Intent>) {}
}

impl clipboard::Host for Bound {
    fn write(&mut self, _items: Vec<content::Item>) -> bool {
        false
    }
}

impl transfers::Host for Bound {
    fn send(
        &mut self,
        _handle: String,
        _to: transfers::Request,
    ) -> Result<u64, transfers::Refusal> {
        Err(transfers::Refusal::NotGranted)
    }

    fn cancel(&mut self, _id: u64) {}

    fn running(&mut self) -> Vec<transfers::Status> {
        Vec::new()
    }
}

impl handle::Host for Bound {}

impl handle::HostDataHandle for Bound {
    fn new(&mut self, name: String) -> Resource<DataHandle> {
        self.dom.record(Op::Handle {
            name: name.clone(),
            write: HandleWrite::Replace(Vec::new()),
        });
        self.table
            .push(DataHandle { name })
            .expect("the app's resource table is full")
    }

    fn replace(&mut self, this: Resource<DataHandle>, rows: Vec<Row>) {
        self.write_handle(&this, HandleWrite::Replace(rows));
    }

    fn insert(&mut self, this: Resource<DataHandle>, index: u32, row: Row) {
        self.write_handle(&this, HandleWrite::Insert(index, row));
    }

    fn set(&mut self, this: Resource<DataHandle>, index: u32, row: Row) {
        self.write_handle(&this, HandleWrite::Set(index, row));
    }

    fn remove(&mut self, this: Resource<DataHandle>, index: u32) {
        self.write_handle(&this, HandleWrite::Remove(index));
    }

    fn drop(&mut self, this: Resource<DataHandle>) -> wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

impl State {
    fn write_handle(&mut self, this: &Resource<DataHandle>, write: HandleWrite) {
        if let Ok(handle) = self.table.get(this) {
            let name = handle.name.clone();
            self.dom.record(Op::Handle { name, write });
        }
    }
}

fn problem(problem: crate::grants::Problem) -> handles::Problem {
    use crate::grants::Problem as P;
    match problem {
        P::NotGranted => handles::Problem::NotGranted,
        P::NotFound => handles::Problem::NotFound,
        P::TooLarge => handles::Problem::TooLarge,
        P::Failed(why) => handles::Problem::Failed(why),
    }
}

/// What the shell holds for the app (`grants.rs`): a drop's files and bytes.
impl handles::Host for Bound {
    fn open(&mut self, token: String) -> Result<handles::Opened, handles::Problem> {
        let opened = crate::grants::shared().open(self.settings.name(), &token).map_err(problem)?;
        Ok(handles::Opened {
            token: opened.token,
            uri: opened.uri,
            shape: if opened.collection { handles::Shape::Collection } else { handles::Shape::Item },
            access: match opened.access {
                crate::content::Access::Bind => handles::Access::Bind,
                crate::content::Access::Send => handles::Access::Send,
                crate::content::Access::Read => handles::Access::Read,
                crate::content::Access::Write => handles::Access::Write,
            },
        })
    }

    fn describe(&mut self, token: String) -> Result<handles::About, handles::Problem> {
        let about = crate::grants::shared().describe(self.settings.name(), &token).map_err(problem)?;
        Ok(handles::About {
            name: about.name,
            media_type: about.media_type,
            size: about.size,
            modified: about.modified,
            version: about.version,
            extra: "{}".into(),
        })
    }

    fn read(
        &mut self,
        token: String,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, handles::Problem> {
        crate::grants::shared().read(self.settings.name(), &token, offset, length).map_err(problem)
    }

    fn write(
        &mut self,
        _token: String,
        _bytes: Vec<u8>,
        _expected: Option<String>,
    ) -> Result<String, handles::Problem> {
        Err(handles::Problem::NotGranted)
    }

    fn keep(&mut self, _token: String) -> Result<(), handles::Problem> {
        Err(handles::Problem::NotGranted)
    }

    fn kept(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// `open-own`, the shell's own beside `meshx:data/handles` (the C++ shell's
/// `LinkOpenOwn`): an app's content by URI (a RichText's document), a
/// bind-only token naming it, `own:<uri>`. The token unlocks nothing by
/// itself: the shell binds it only in the app's own frame, and only for an
/// authority that's the app's own.
pub(crate) fn link_open_own<T: 'static>(
    linker: &mut wasmtime::component::Linker<T>,
) -> wasmtime::Result<()> {
    linker.instance("meshx:data/handles@0.2.0")?.func_wrap(
        "open-own",
        |_, (uri,): (String,)| -> wasmtime::Result<(Result<handles::Opened, handles::Problem>,)> {
            const SCHEME: &str = "content://";
            let named = uri.len() > SCHEME.len()
                && uri.len() <= 2048
                && uri
                    .strip_prefix(SCHEME)
                    .is_some_and(|rest| !rest.starts_with('/'));
            if !named {
                return Ok((Err(handles::Problem::NotFound),));
            }
            Ok((Ok(handles::Opened {
                token: format!("own:{uri}"),
                uri,
                shape: handles::Shape::Collection,
                access: handles::Access::Bind,
            }),))
        },
    )
}

/// `wasi:clocks/timezone@0.3.0`: wasmtime's WASI has the interface, unstable
/// and empty; the calendar's and chat's builds call it to show times in the
/// user's zone. The machine's zone, as the C++ shell reads it.
pub(crate) fn link_timezone<T: 'static>(linker: &mut wasmtime::component::Linker<T>) -> wasmtime::Result<()> {
    use wasmtime::component::Val;
    let mut zone = linker.instance("wasi:clocks/timezone@0.3.0")?;
    zone.func_new("iana-id", |_, _, _, results| {
        results[0] = Val::Option(iana_time_zone::get_timezone().ok().map(|id| Box::new(Val::String(id))));
        Ok(())
    })?;
    zone.func_new("utc-offset", |_, _, params, results| {
        let seconds = match params.first() {
            Some(Val::Record(fields)) => fields.iter().find_map(|(name, value)| match (name.as_str(), value) {
                ("seconds", Val::S64(seconds)) => Some(*seconds),
                _ => None,
            }),
            _ => None,
        };
        results[0] = Val::Option(seconds.and_then(utc_offset_ns).map(|ns| Box::new(Val::S64(ns))));
        Ok(())
    })?;
    zone.func_new("to-debug-string", |_, _, _, results| {
        let offset = utc_offset_ns(chrono::Utc::now().timestamp()).unwrap_or(0) / 1_000_000_000;
        let id = iana_time_zone::get_timezone().unwrap_or_default();
        results[0] = Val::String(format!("{id} {:+03}:{:02}", offset / 3600, (offset.abs() % 3600) / 60).trim().into());
        Ok(())
    })?;
    Ok(())
}

/// `wasi:clocks/timezone@0.2.x`, under the name the app imports it by
/// (`name`): the WASI 0.2 shape of the same thing, which builds made with
/// WASI 0.2 import (Sheets'). wasmtime's WASI has it unstable and empty. The
/// machine's zone; its name is the offset (`+01:00`), as the interface
/// allows where no abbreviation is known.
pub(crate) fn link_timezone_p2<T: 'static>(
    linker: &mut wasmtime::component::Linker<T>,
    name: &str,
) -> wasmtime::Result<()> {
    use wasmtime::component::Val;
    /// The offset in seconds at a `datetime` (`seconds` past the epoch).
    fn offset_at(params: &[Val]) -> i32 {
        let seconds = match params.first() {
            Some(Val::Record(fields)) => fields.iter().find_map(|(name, value)| match (name.as_str(), value) {
                ("seconds", Val::U64(seconds)) => i64::try_from(*seconds).ok(),
                _ => None,
            }),
            _ => None,
        };
        let ns = seconds.and_then(utc_offset_ns).unwrap_or(0);
        i32::try_from(ns / 1_000_000_000).unwrap_or(0)
    }
    let mut zone = linker.instance(name)?;
    zone.func_new("utc-offset", |_, _, params, results| {
        results[0] = Val::S32(offset_at(params));
        Ok(())
    })?;
    zone.func_new("display", |_, _, params, results| {
        let offset = offset_at(params);
        let label = format!("{}{:02}:{:02}", if offset < 0 { '-' } else { '+' }, offset.abs() / 3600, (offset.abs() % 3600) / 60);
        results[0] = Val::Record(vec![
            ("utc-offset".into(), Val::S32(offset)),
            ("name".into(), Val::String(if offset == 0 { "UTC".into() } else { label })),
            ("in-daylight-saving-time".into(), Val::Bool(false)),
        ]);
        Ok(())
    })?;
    Ok(())
}

/// The local zone's offset from UTC at `seconds` past the epoch, in
/// nanoseconds.
fn utc_offset_ns(seconds: i64) -> Option<i64> {
    use chrono::{Local, Offset, TimeZone};
    let at = chrono::DateTime::from_timestamp(seconds, 0)?;
    let offset = Local.offset_from_utc_datetime(&at.naive_utc()).fix().local_minus_utc();
    Some(i64::from(offset) * 1_000_000_000)
}

#[cfg(test)]
mod timezone_tests {
    #[test]
    fn the_offset_is_under_a_day_and_whole_seconds() {
        for seconds in [0, 1_700_000_000, 1_720_000_000] {
            let ns = super::utc_offset_ns(seconds).unwrap();
            assert!(ns.abs() < 86_400_000_000_000);
            assert_eq!(ns % 1_000_000_000, 0);
        }
    }
}

