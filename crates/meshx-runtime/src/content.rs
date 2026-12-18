//! What moves between elements and apps (`yel:ui/content`), as the shell
//! keeps it: what an element gives when it's dragged (`offers`), what it
//! takes when something's dropped on it (`accepts`), and the `receive` it
//! hears. Plain data, mirroring `wit/yel-ui/content.wit`.

use wasmtime::component::Val;

use crate::host::bindings::yel::ui::content as wit;

/// What the holder of a handle may do with what it names. Each allows those before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    #[default]
    Bind,
    Send,
    Read,
    Write,
}

/// How far a representation may go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    App,
    Shell,
    Everywhere,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContentValue {
    Text(String),
    Handle(String),
    Url(String),
    Uri(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Representation {
    pub media_type: String,
    pub value: ContentValue,
    pub visible_to: Visibility,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub name: Option<String>,
    pub path: Option<String>,
    pub size: Option<u64>,
    pub pixels: Option<(u32, u32)>,
    /// The best first.
    pub representations: Vec<Representation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Copy,
    Move,
    Link,
}

impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Operation::Copy => "copy",
            Operation::Move => "move",
            Operation::Link => "link",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Operations {
    pub copy: bool,
    pub move_: bool,
    pub link: bool,
}

impl Operations {
    pub const ANY: Self = Self { copy: true, move_: true, link: true };

    pub fn has(self, operation: Operation) -> bool {
        match operation {
            Operation::Copy => self.copy,
            Operation::Move => self.move_,
            Operation::Link => self.link,
        }
    }

    pub fn any(self) -> bool {
        self.copy || self.move_ || self.link
    }
}

/// What an element gives when it's dragged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    pub items: Vec<Item>,
    pub operations: Operations,
    pub access: Access,
    /// Under the pointer as it's dragged; none: the element itself.
    pub label: Option<String>,
}

impl Offer {
    /// Whether it gives anything, in some way.
    pub fn offers(&self) -> bool {
        !self.items.is_empty() && self.operations.any()
    }
}

/// What an element takes when something's dropped on it or pasted into it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Accepts {
    pub types: Vec<String>,
    pub operations: Operations,
    pub access: Access,
    pub multiple: bool,
    /// Also hear it come over and leave.
    pub follow: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Door {
    Drop,
    Paste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Enter,
    Leave,
    Receive,
}

/// What an element that accepts hears.
#[derive(Clone, Debug, PartialEq)]
pub struct Receive {
    pub phase: Phase,
    pub door: Door,
    pub types: Vec<String>,
    pub items: Vec<Item>,
    pub operation: Operation,
    /// Where among the element's children.
    pub index: Option<u32>,
}

/// A folder: accepted only when it's named, never by a wildcard.
pub const FOLDER_TYPE: &str = "inode/directory";

/// Whether media type `pattern` (`image/*`, `*/*`, `text/plain`) takes `ty`.
pub fn types_meet(pattern: &str, ty: &str) -> bool {
    let split = |t: &str| {
        let t = t.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        match t.split_once('/') {
            Some((a, b)) => (a.to_string(), b.to_string()),
            None => (t, String::new()),
        }
    };
    let ((pa, ps), (ta, ts)) = (split(pattern), split(ty));
    (pa == "*" || pa == ta) && (ps == "*" || ps == ts)
}

impl Accepts {
    /// Whether it takes anything.
    pub fn takes_anything(&self) -> bool {
        !self.types.is_empty() && self.operations.any()
    }

    /// Whether it takes `ty` (`matching.ts`'s `acceptsType`).
    pub fn takes(&self, ty: &str) -> bool {
        if ty == FOLDER_TYPE {
            return self.types.iter().any(|t| t == FOLDER_TYPE);
        }
        self.types.iter().any(|p| p != FOLDER_TYPE && types_meet(p, ty))
    }

    /// The items of `items` it takes, each with the representations it may
    /// have of the types it takes, best first (`acceptedItems`). `same`: the
    /// items are its own app's, so `app` representations reach it.
    pub fn taken(&self, items: &[Item], same: bool) -> Vec<Item> {
        let taken: Vec<Item> = items
            .iter()
            .map(|item| Item {
                representations: item
                    .representations
                    .iter()
                    .filter(|r| (same || r.visible_to != Visibility::App) && self.takes(&r.media_type))
                    .cloned()
                    .collect(),
                ..item.clone()
            })
            .filter(|item| !item.representations.is_empty())
            .collect();
        if self.multiple { taken } else { taken.into_iter().take(1).collect() }
    }
}

/// The types of `items` a receiver may see (`same`: of its own app), once each.
pub fn visible_types(items: &[Item], same: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in items.iter().flat_map(|i| &i.representations) {
        if (same || r.visible_to != Visibility::App) && !out.contains(&r.media_type) {
            out.push(r.media_type.clone());
        }
    }
    out
}

/// How what's offered with `offered` is taken by what takes with `accepted`:
/// within an app a move first, from elsewhere (or asking for a copy) a copy
/// first (`chosenOperation`). None when they share none.
pub fn chosen_operation(offered: Operations, accepted: Operations, same: bool, copying: bool) -> Option<Operation> {
    let order = if same && !copying {
        [Operation::Move, Operation::Copy, Operation::Link]
    } else {
        [Operation::Copy, Operation::Move, Operation::Link]
    };
    order.into_iter().find(|&o| offered.has(o) && accepted.has(o))
}

// --- From the app's WIT -----------------------------------------------------

impl From<wit::Access> for Access {
    fn from(a: wit::Access) -> Self {
        match a {
            wit::Access::Bind => Access::Bind,
            wit::Access::Send => Access::Send,
            wit::Access::Read => Access::Read,
            wit::Access::Write => Access::Write,
        }
    }
}

impl From<wit::Operations> for Operations {
    fn from(o: wit::Operations) -> Self {
        Operations {
            copy: o.contains(wit::Operations::COPY),
            move_: o.contains(wit::Operations::MOVE),
            link: o.contains(wit::Operations::LINK),
        }
    }
}

impl From<wit::Item> for Item {
    fn from(i: wit::Item) -> Self {
        Item {
            name: i.name,
            path: i.path,
            size: i.size,
            pixels: i.pixels,
            representations: i
                .representations
                .into_iter()
                .map(|r| Representation {
                    media_type: r.media_type,
                    value: match r.value {
                        wit::Value::Text(t) => ContentValue::Text(t),
                        wit::Value::Handle(t) => ContentValue::Handle(t),
                        wit::Value::Url(t) => ContentValue::Url(t),
                        wit::Value::Uri(t) => ContentValue::Uri(t),
                    },
                    visible_to: match r.visible_to {
                        wit::Visibility::App => Visibility::App,
                        wit::Visibility::Shell => Visibility::Shell,
                        wit::Visibility::Everywhere => Visibility::Everywhere,
                    },
                })
                .collect(),
        }
    }
}

impl From<wit::Offer> for Offer {
    fn from(o: wit::Offer) -> Self {
        Offer {
            items: o.items.into_iter().map(Item::from).collect(),
            operations: o.operations.into(),
            access: o.access.into(),
            label: o.label,
        }
    }
}

impl From<wit::Accepts> for Accepts {
    fn from(a: wit::Accepts) -> Self {
        Accepts {
            types: a.types,
            operations: a.operations.into(),
            access: a.access.into(),
            multiple: a.multiple,
            follow: a.follow,
        }
    }
}

// --- To the app's handler (`event-payload`) ---------------------------------

fn text(s: &str) -> Val {
    Val::String(s.to_string())
}

fn option(v: Option<Val>) -> Val {
    Val::Option(v.map(Box::new))
}

impl Item {
    pub(crate) fn to_val(&self) -> Val {
        let representations = self
            .representations
            .iter()
            .map(|r| {
                let (case, v) = match &r.value {
                    ContentValue::Text(v) => ("text", v),
                    ContentValue::Handle(v) => ("handle", v),
                    ContentValue::Url(v) => ("url", v),
                    ContentValue::Uri(v) => ("uri", v),
                };
                let visible = match r.visible_to {
                    Visibility::App => "app",
                    Visibility::Shell => "shell",
                    Visibility::Everywhere => "everywhere",
                };
                Val::Record(vec![
                    ("media-type".into(), text(&r.media_type)),
                    ("value".into(), Val::Variant(case.into(), Some(Box::new(text(v))))),
                    ("visible-to".into(), Val::Enum(visible.into())),
                ])
            })
            .collect();
        Val::Record(vec![
            ("name".into(), option(self.name.as_deref().map(text))),
            ("path".into(), option(self.path.as_deref().map(text))),
            ("size".into(), option(self.size.map(Val::U64))),
            ("pixels".into(), option(self.pixels.map(|(w, h)| Val::Tuple(vec![Val::U32(w), Val::U32(h)])))),
            ("representations".into(), Val::List(representations)),
        ])
    }
}

impl Receive {
    pub(crate) fn to_val(&self) -> Val {
        let phase = match self.phase {
            Phase::Enter => "enter",
            Phase::Leave => "leave",
            Phase::Receive => "receive",
        };
        let door = match self.door {
            Door::Drop => "drop",
            Door::Paste => "paste",
        };
        Val::Record(vec![
            ("phase".into(), Val::Enum(phase.into())),
            ("door".into(), Val::Enum(door.into())),
            ("types".into(), Val::List(self.types.iter().map(|t| text(t)).collect())),
            ("items".into(), Val::List(self.items.iter().map(Item::to_val).collect())),
            ("operation".into(), Val::Enum(self.operation.name().into())),
            ("index".into(), option(self.index.map(Val::U32))),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(ty: &str, visible_to: Visibility) -> Representation {
        Representation { media_type: ty.into(), value: ContentValue::Text("x".into()), visible_to }
    }

    #[test]
    fn types_meet_as_the_web_matches_them() {
        assert!(types_meet("image/*", "image/png"));
        assert!(types_meet("*/*", "text/plain"));
        assert!(types_meet("text/plain", "text/plain; charset=utf-8"));
        assert!(!types_meet("image/*", "text/plain"));
    }

    #[test]
    fn what_an_element_takes_is_only_what_it_may_see() {
        let accepts = Accepts {
            types: vec!["application/x-parcel".into(), "text/*".into()],
            operations: Operations::ANY,
            multiple: true,
            ..Default::default()
        };
        let item = Item {
            representations: vec![
                rep("application/x-parcel", Visibility::App),
                rep("text/plain", Visibility::Shell),
                rep("image/png", Visibility::Everywhere),
            ],
            ..Default::default()
        };
        let own = accepts.taken(std::slice::from_ref(&item), true);
        assert_eq!(own[0].representations.len(), 2);
        let other = accepts.taken(&[item], false);
        assert_eq!(other[0].representations.len(), 1);
        assert_eq!(other[0].representations[0].media_type, "text/plain");
    }

    #[test]
    fn within_an_app_a_move_comes_first() {
        let both = Operations { copy: true, move_: true, link: false };
        assert_eq!(chosen_operation(both, Operations::ANY, true, false), Some(Operation::Move));
        assert_eq!(chosen_operation(both, Operations::ANY, true, true), Some(Operation::Copy));
        assert_eq!(chosen_operation(both, Operations::ANY, false, false), Some(Operation::Copy));
        let link = Operations { link: true, ..Default::default() };
        assert_eq!(chosen_operation(both, link, true, false), None);
    }
}
