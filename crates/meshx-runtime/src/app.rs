//! What the shell and a yel app say to each other: the intent it's mounted
//! for, the events its handlers hear, and what a turn of it leaves.

use wasmtime::component::Val;

use crate::dom::Op;
use crate::host::bindings;

/// An intent, as the shell gives one to an app (`yel:ui/intents`' `intent`,
/// without what it doesn't use yet).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Intent {
    /// `VIEW`, `EDIT`, …
    pub action: String,
    pub uri: Option<String>,
}

impl Intent {
    pub fn view(uri: impl Into<String>) -> Self {
        Self {
            action: "VIEW".into(),
            uri: Some(uri.into()),
        }
    }

    pub(crate) fn to_val(&self) -> Val {
        let strings = |v: &[String]| Val::List(v.iter().cloned().map(Val::String).collect());
        Val::Record(vec![
            ("action".into(), Val::String(self.action.clone())),
            (
                "uri".into(),
                Val::Option(self.uri.clone().map(|u| Box::new(Val::String(u)))),
            ),
            ("types".into(), strings(&[])),
            ("categories".into(), strings(&[])),
            ("items".into(), Val::List(Vec::new())),
            ("grant".into(), Val::Option(None)),
        ])
    }

    pub(crate) fn from_bindings(intent: &bindings::yel::ui::intents::Intent) -> Self {
        Self {
            action: intent.action.clone(),
            uri: intent.uri.clone(),
        }
    }
}

/// What the shell tells an app's handler (`yel:ui/events`' `event-payload`,
/// as much of it as the shell sends yet).
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    None,
    Click {
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    },
    Value(String),
    Input(String),
    /// A stretch chosen on a Plot (`selection`): the band it began in, and
    /// from where to where in its own units.
    Select {
        x: String,
        y0: i32,
        y1: i32,
    },
    /// Something dropped or pasted on an element, or coming over it and leaving.
    Receive(crate::content::Receive),
    /// What became of what was dragged from an element (none: nothing took it).
    Offered(Option<crate::content::Operation>),
    /// A key down or up, named as the web names it (`KeyboardEvent.key` and `.code`).
    Key {
        key: String,
        code: String,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
        repeat: bool,
    },
}

impl Event {
    pub(crate) fn to_val(&self) -> Val {
        let case =
            |name: &str, payload: Option<Val>| Val::Variant(name.into(), payload.map(Box::new));
        match self {
            Event::None => case("none", None),
            Event::Click {
                ctrl,
                shift,
                alt,
                meta,
            } => case(
                "click",
                Some(Val::Record(vec![
                    ("ctrl".into(), Val::Bool(*ctrl)),
                    ("shift".into(), Val::Bool(*shift)),
                    ("alt".into(), Val::Bool(*alt)),
                    ("meta".into(), Val::Bool(*meta)),
                ])),
            ),
            Event::Value(v) => case("value", Some(Val::String(v.clone()))),
            Event::Select { x, y0, y1 } => case(
                "select",
                Some(Val::Record(vec![
                    ("x".into(), Val::String(x.clone())),
                    ("y0".into(), Val::S32(*y0)),
                    ("y1".into(), Val::S32(*y1)),
                ])),
            ),
            Event::Input(v) => case(
                "input",
                Some(Val::Record(vec![("value".into(), Val::String(v.clone()))])),
            ),
            Event::Receive(r) => case("receive", Some(r.to_val())),
            Event::Offered(o) => case(
                "offered",
                Some(Val::Option(o.map(|o| Box::new(Val::Enum(o.name().into()))))),
            ),
            Event::Key {
                key,
                code,
                ctrl,
                shift,
                alt,
                meta,
                repeat,
            } => case(
                "key",
                Some(Val::Record(vec![
                    ("key".into(), Val::String(key.clone())),
                    ("code".into(), Val::String(code.clone())),
                    ("ctrl".into(), Val::Bool(*ctrl)),
                    ("shift".into(), Val::Bool(*shift)),
                    ("alt".into(), Val::Bool(*alt)),
                    ("meta".into(), Val::Bool(*meta)),
                    ("repeat".into(), Val::Bool(*repeat)),
                ])),
            ),
        }
    }
}

/// What a turn of the app left for the shell.
#[derive(Debug, Default)]
pub struct Turn {
    pub ops: Vec<Op>,
    /// Intents it started.
    pub started: Vec<Intent>,
}
