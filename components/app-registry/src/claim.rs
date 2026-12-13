//! Table definitions for the app registry claim.
//!
//! The shape follows Android's manifest: an app declares **handlers** (what
//! Android calls components — activities, services, receivers; renamed here
//! because "component" already means a wasm component), each with intent
//! filters, endpoint grants and the WIT interfaces its component imports.
//! The package's files (icons, descriptors, …) are rows of `app_asset`.
//!
//! Extension kinds (themes, icon packs, …) never add a table. A kind is an
//! action the host owns; whatever it needs beyond that travels in the
//! package's files.

use crate::schema;

fn col(name: &str, kind: schema::Kind) -> schema::Column {
    schema::Column {
        name: name.to_string(),
        kind,
        references: None,
        required: false,
        default: None,
        index: false,
        unique: false,
    }
}

fn col_indexed(name: &str, kind: schema::Kind) -> schema::Column {
    schema::Column {
        index: true,
        ..col(name, kind)
    }
}

fn col_ref(name: &str, target: &str) -> schema::Column {
    schema::Column {
        index: true,
        references: Some(target.to_string()),
        ..col(name, schema::Kind::Text)
    }
}

/// The claim's version: stepped whenever a table or column changes.
/// 2: `app_component_import`, `app_asset`, `app_handler_endpoint.origin` /
/// `.auth`, `app_intent_filter.export`.
/// 3: `app_handler_metadata` and `app_resource` removed (`app_asset` replaces them).
pub const VERSION: u32 = 3;

/// Every claimed table, in claim order.
pub fn tables() -> Vec<schema::Table> {
    vec![
        app(),
        app_handler(),
        app_intent_filter(),
        app_handler_endpoint(),
        app_keybinding(),
        app_navigation(),
        app_component_import(),
        app_asset(),
    ]
}

/// `icon_type` is `icon` (a Phosphor name in `icon_value`) or `asset` (an
/// `app_asset` path, `assets/icons/…`). Fixture rows may carry older types.
pub fn app() -> schema::Table {
    schema::Table {
        name: "app".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_indexed("name", schema::Kind::Text),
            col("icon_type", schema::Kind::Text),
            col("icon_value", schema::Kind::Text),
            col("accent", schema::Kind::Text),
            col("version", schema::Kind::Text),
            col_indexed("renderer_type", schema::Kind::Text),
            col("renderer_ref", schema::Kind::Text),
            schema::Column {
                required: true,
                default: Some(schema::Value::Integer(0)),
                ..col_indexed("sort_order", schema::Kind::Integer)
            },
            col("primary_action", schema::Kind::Json),
        ],
    }
}

/// One unit an intent resolves to. `kind` is Android's element type:
/// `activity` (has UI, one winner per dispatch), `service` (no UI, bound by a
/// host for as long as it needs it), `receiver` (no UI, delivered to every
/// match, then discarded — a theme is one, the way an app widget is).
/// `renderer_type` is `none` for anything without UI.
pub fn app_handler() -> schema::Table {
    schema::Table {
        name: "app_handler".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_ref("app_id", "app"),
            schema::Column {
                required: true,
                default: Some(schema::Value::Text("activity".to_string())),
                ..col_indexed("kind", schema::Kind::Text)
            },
            col("layout", schema::Kind::Text),
            col("renderer_type", schema::Kind::Text),
            col("renderer_ref", schema::Kind::Text),
        ],
    }
}

pub fn app_intent_filter() -> schema::Table {
    schema::Table {
        name: "app_intent_filter".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_ref("handler_id", "app_handler"),
            col_indexed("action", schema::Kind::Text),
            col("uri_pattern", schema::Kind::Text),
            col("mime_type", schema::Kind::Text),
            col("categories", schema::Kind::Json),
            // The component export the `intents` binding names; set on rows the
            // install route writes (so `PUT …/filters/{export}` replaces only its
            // own), null on fixture rows.
            col("export", schema::Kind::Text),
        ],
    }
}

/// An endpoint grant. `endpoint` is the http-client resource's name in the
/// manifest, `origin` its resolved URL (scheme, host, port; no trailing
/// slash), `auth` how the shell authenticates calls to it: `none` (the
/// default: the shell attaches no credential) or `session` (the user's bearer,
/// which the deployer writes only for first-party origins).
pub fn app_handler_endpoint() -> schema::Table {
    schema::Table {
        name: "app_handler_endpoint".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_ref("handler_id", "app_handler"),
            col("endpoint", schema::Kind::Text),
            col("paths", schema::Kind::Json),
            col("methods", schema::Kind::Json),
            col("origin", schema::Kind::Text),
            schema::Column {
                required: true,
                default: Some(schema::Value::Text("none".to_string())),
                ..col("auth", schema::Kind::Text)
            },
        ],
    }
}

/// One WIT interface a handler's component imports, with its version, as the
/// binary names it (`meshx:query/store@0.2.0`). Row ids are
/// `<handler_id>:<interface>`: one row per distinct interface. `label` is the
/// import's label, if it has one.
pub fn app_component_import() -> schema::Table {
    schema::Table {
        name: "app_component_import".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_ref("handler_id", "app_handler"),
            col_indexed("interface", schema::Kind::Text),
            col("label", schema::Kind::Text),
        ],
    }
}

/// One file of an app's package, copied in from its files layer. Row ids are
/// `<app_id>/<path>`, `path` relative to the package root
/// (`assets/icons/app.svg`). `blob` holds the bytes themselves (a `bytes`
/// column: `bytea` / `blob` in the engine); `value` also holds a small JSON
/// file parsed, null otherwise. `hash` is the sha256 of the bytes, hex.
pub fn app_asset() -> schema::Table {
    schema::Table {
        name: "app_asset".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_ref("app_id", "app"),
            col_indexed("path", schema::Kind::Text),
            col("content_type", schema::Kind::Text),
            col("value", schema::Kind::Json),
            col("blob", schema::Kind::Bytes),
            col_indexed("hash", schema::Kind::Text),
            col("size", schema::Kind::Integer),
        ],
    }
}

pub fn app_keybinding() -> schema::Table {
    schema::Table {
        name: "app_keybinding".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_ref("app_id", "app"),
            col("label", schema::Kind::Text),
            col("default_binding", schema::Kind::Text),
            col("intent_action", schema::Kind::Text),
            col("intent_uri", schema::Kind::Text),
            col("category", schema::Kind::Text),
        ],
    }
}

pub fn app_navigation() -> schema::Table {
    schema::Table {
        name: "app_navigation".to_string(),
        access: schema::Access::ReadWrite,
        columns: vec![
            col_ref("app_id", "app"),
            col_ref("parent_id", "app_navigation"),
            col_indexed("kind", schema::Kind::Text),
            col("label", schema::Kind::Text),
            col("icon_type", schema::Kind::Text),
            col("icon_value", schema::Kind::Text),
            col("style", schema::Kind::Text),
            col("badge", schema::Kind::Integer),
            col("intent_action", schema::Kind::Text),
            col("intent_uri", schema::Kind::Text),
            schema::Column {
                required: true,
                default: Some(schema::Value::Integer(0)),
                ..col_indexed("sort_order", schema::Kind::Integer)
            },
            col("block", schema::Kind::Json),
            col("checkable", schema::Kind::Boolean),
            col("checked", schema::Kind::Boolean),
            col("is_open", schema::Kind::Boolean),
            col("section_actions", schema::Kind::Json),
        ],
    }
}
