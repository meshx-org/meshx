//! Install round trips against an in-memory store that enforces what the
//! real one does for this claim: only claimed tables and columns, filters
//! and sorts only on indexed columns (or `id`), `required` defaults, and
//! references (a write that leaves a dangling one is refused, whole batch).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use serde_json::json;

use super::*;
use crate::{claim, schema};

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

// ---------------------------------------------------------------------------
// In-memory store
// ---------------------------------------------------------------------------

type Record = BTreeMap<String, store::Value>;

struct Memory {
    claim: BTreeMap<String, schema::Table>,
    rows: RefCell<BTreeMap<String, BTreeMap<String, Record>>>,
}

impl Memory {
    fn new() -> Self {
        let claim: BTreeMap<String, schema::Table> = claim::tables()
            .into_iter()
            .map(|t| (t.name.clone(), t))
            .collect();
        let rows = claim.keys().map(|t| (t.clone(), BTreeMap::new())).collect();
        Self {
            claim,
            rows: RefCell::new(rows),
        }
    }

    fn table(&self, name: &str) -> Result<&schema::Table, store::StoreError> {
        self.claim
            .get(name)
            .ok_or_else(|| store::StoreError::NotClaimed(name.to_string()))
    }

    fn column<'a>(
        &self,
        table: &'a schema::Table,
        name: &str,
    ) -> Result<&'a schema::Column, store::StoreError> {
        table
            .columns
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| store::StoreError::NotClaimed(format!("{}.{name}", table.name)))
    }

    fn indexed(&self, table: &schema::Table, name: &str) -> Result<(), store::StoreError> {
        if name == "id" || self.column(table, name)?.index {
            Ok(())
        } else {
            Err(store::StoreError::NotIndexed(format!(
                "{}.{name}",
                table.name
            )))
        }
    }

    /// Seed one row directly, as the fixtures would.
    fn seed(&self, table: &str, id: &str, values: &[(&str, store::Value)]) {
        let mut row: Record = values
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        row.insert("id".to_string(), text(id));
        self.rows
            .borrow_mut()
            .get_mut(table)
            .unwrap()
            .insert(id.to_string(), row);
    }

    fn ids(&self, table: &str) -> Vec<String> {
        self.rows.borrow()[table].keys().cloned().collect()
    }

    fn get(&self, table: &str, id: &str, column: &str) -> Option<store::Value> {
        self.rows.borrow()[table]
            .get(id)
            .and_then(|r| r.get(column).cloned())
    }
}

fn same(a: &store::Value, b: &store::Value) -> bool {
    match (a, b) {
        (store::Value::Text(a), store::Value::Text(b)) => a == b,
        (store::Value::Integer(a), store::Value::Integer(b)) => a == b,
        _ => false,
    }
}

impl Backend for Memory {
    async fn query(&self, q: store::Query) -> Result<store::QueryResult, store::StoreError> {
        let table = self.table(&q.table)?;
        let filter = match q.root {
            None => None,
            Some(i) => match &q.nodes[i as usize] {
                store::FilterNode::Compare(c) if matches!(c.op, store::CompareOp::Eq) => {
                    self.indexed(table, &c.column)?;
                    Some(c.clone())
                }
                _ => {
                    return Err(store::StoreError::Backend(
                        "the test store knows only `eq`".to_string(),
                    ))
                }
            },
        };
        for sort in &q.sort {
            self.indexed(table, &sort.column)?;
        }
        let select: Vec<String> = if q.select.is_empty() {
            table.columns.iter().map(|c| c.name.clone()).collect()
        } else {
            for name in &q.select {
                self.column(table, name)?;
            }
            q.select.clone()
        };
        let mut columns = vec!["id".to_string()];
        columns.extend(select);
        let rows = self.rows.borrow();
        let rows = rows[&q.table]
            .values()
            .filter(|row| match &filter {
                None => true,
                Some(c) => row.get(&c.column).is_some_and(|v| same(v, &c.value)),
            })
            .take(q.limit as usize)
            .map(|row| {
                columns
                    .iter()
                    .map(|c| row.get(c).cloned().unwrap_or(store::Value::Null))
                    .collect()
            })
            .collect();
        Ok(store::QueryResult {
            columns,
            rows,
            position: 0,
            total: None,
            aggregates: vec![],
            children: vec![],
        })
    }

    async fn mutate(&self, batch: Vec<store::Mutation>) -> Result<Vec<String>, store::StoreError> {
        let mut next = self.rows.borrow().clone();
        let mut ids = Vec::new();
        for mutation in batch {
            match mutation {
                store::Mutation::Insert(m) => {
                    let table = self.table(&m.table)?;
                    let mut row = Record::new();
                    for (name, value) in m.values {
                        if name != "id" {
                            self.column(table, &name)?;
                        }
                        row.insert(name, value);
                    }
                    for c in &table.columns {
                        if let (true, Some(default), false) =
                            (c.required, &c.default, row.contains_key(&c.name))
                        {
                            row.insert(c.name.clone(), default.clone());
                        }
                    }
                    let Some(store::Value::Text(id)) = row.get("id").cloned() else {
                        return Err(store::StoreError::Backend("insert without id".into()));
                    };
                    let rows = next.get_mut(&m.table).unwrap();
                    if rows.contains_key(&id) {
                        return Err(store::StoreError::Conflict(format!("{}: {id}", m.table)));
                    }
                    rows.insert(id.clone(), row);
                    ids.push(id);
                }
                store::Mutation::Patch(m) => {
                    let table = self.table(&m.table)?;
                    for (name, _) in &m.values {
                        self.column(table, name)?;
                    }
                    let row = next
                        .get_mut(&m.table)
                        .unwrap()
                        .get_mut(&m.id)
                        .ok_or_else(|| store::StoreError::NotFound(m.id.clone()))?;
                    row.extend(m.values);
                    ids.push(m.id);
                }
                store::Mutation::Delete(m) => {
                    self.table(&m.table)?;
                    next.get_mut(&m.table)
                        .unwrap()
                        .remove(&m.id)
                        .ok_or_else(|| store::StoreError::NotFound(m.id.clone()))?;
                }
                store::Mutation::Upsert(_) => {
                    return Err(store::StoreError::Backend("no upsert here".into()))
                }
            }
        }
        // References hold at the end of the batch, as in one transaction.
        for table in self.claim.values() {
            for column in &table.columns {
                let Some(target) = &column.references else {
                    continue;
                };
                for (id, row) in &next[&table.name] {
                    if let Some(store::Value::Text(to)) = row.get(&column.name) {
                        if !next[target].contains_key(to) {
                            return Err(store::StoreError::Conflict(format!(
                                "{}.{} of {id} points at missing {target} {to}",
                                table.name, column.name
                            )));
                        }
                    }
                }
            }
        }
        *self.rows.borrow_mut() = next;
        Ok(ids)
    }
}

// ---------------------------------------------------------------------------
// Bodies, as a deployer sends them
// ---------------------------------------------------------------------------

fn mail_ui() -> HandlerEntry {
    serde_json::from_value(json!({
        "app": {
            "name": "mail",
            "label": "Mail",
            "icon": { "type": "asset", "value": "assets/icons/app.svg" },
            "accent": "rose"
        },
        "handler": {
            "workload": "ui",
            "kind": "activity",
            "layout": "three-column",
            "renderer": { "type": "component", "ref": "mail-ui" }
        },
        "imports": [
            { "component": "ui", "interface": "meshx:query/store@0.2.0", "label": "content" },
            { "component": "ui", "interface": "meshx:query/store@0.2.0" },
            { "component": "ui", "interface": "wasi:http/outgoing-handler@0.2.2" }
        ],
        "endpoints": [
            {
                "endpoint": "mail",
                "origin": "https://mail.example.com/",
                "auth": "session",
                "paths": ["/api/"],
                "methods": ["GET", "POST"]
            },
            { "endpoint": "avatars", "origin": "https://cdn.example.com", "auth": "none" }
        ]
    }))
    .unwrap()
}

fn mail_provider() -> HandlerEntry {
    let mut entry = mail_ui();
    entry.handler.workload = "provider".to_string();
    entry.handler.kind = "service".to_string();
    entry.imports.truncate(1);
    entry.endpoints.clear();
    entry
}

fn svg_file() -> (&'static [u8], AssetEntry) {
    let bytes: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
    let entry = AssetEntry {
        path: "assets/icons/app.svg".to_string(),
        content_type: "image/svg+xml".to_string(),
        value: None,
        content: base64::engine::general_purpose::STANDARD.encode(bytes),
        size: bytes.len() as u64,
        hash: hex(&Sha256::digest(bytes)),
    };
    (bytes, entry)
}

fn theme_json() -> AssetEntry {
    let bytes = br#"{"mode":"dark"}"#;
    AssetEntry {
        path: "assets/themes/dark.json".to_string(),
        content_type: "application/json".to_string(),
        value: Some(json!({ "mode": "dark" })),
        content: base64::engine::general_purpose::STANDARD.encode(bytes),
        size: bytes.len() as u64,
        hash: format!("sha256:{}", hex(&Sha256::digest(bytes))),
    }
}

fn status(e: ApiError) -> &'static str {
    match e {
        ApiError::Store(_) => "store",
        ApiError::NotFound(_) => "not-found",
        ApiError::Invalid(_) => "invalid",
        ApiError::Conflict(_) => "conflict",
        ApiError::Unauthorized => "unauthorized",
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn install_round_trip() {
    let db = Memory::new();
    block_on(async {
        // Install: handler, a second handler, filters, files.
        put_handler(&db, "mail", "ui", &mail_ui()).await.unwrap();
        put_handler(&db, "mail", "provider", &mail_provider())
            .await
            .unwrap();
        let filters: FiltersBody = serde_json::from_value(json!({
            "filters": [
                { "action": "VIEW", "uri": "meshx://mail", "categories": ["launcher"] },
                { "action": "COMPOSE", "mimeType": "message/rfc822", "categories": [] }
            ]
        }))
        .unwrap();
        put_filters(&db, "mail", "ui", "app-component", &filters)
            .await
            .unwrap();
        let (bytes, svg) = svg_file();
        put_assets(
            &db,
            "mail",
            &AssetsBody {
                assets: vec![svg, theme_json()],
            },
        )
        .await
        .unwrap();

        // The app row: id = app name, label in `name`.
        assert_eq!(db.ids("app"), ["mail"]);
        assert!(same(&db.get("app", "mail", "name").unwrap(), &text("Mail")));
        assert!(same(
            &db.get("app", "mail", "icon_type").unwrap(),
            &text("asset")
        ));

        // Reads: handlers with imports, endpoints with origin and auth.
        let handlers = query::handlers_with_filters(&db, "mail").await.unwrap();
        assert_eq!(handlers.len(), 2);
        let ui = handlers.iter().find(|h| h.id == "mail.ui").unwrap();
        assert_eq!(
            ui.imports,
            [
                "meshx:query/store@0.2.0",
                "wasi:http/outgoing-handler@0.2.2"
            ]
        );
        assert_eq!(ui.http_endpoints.len(), 2);
        let mail = ui
            .http_endpoints
            .iter()
            .find(|e| e.endpoint.as_deref() == Some("mail"))
            .unwrap();
        assert_eq!(mail.origin.as_deref(), Some("https://mail.example.com"));
        assert_eq!(mail.auth, "session");
        assert_eq!(mail.paths, Some(json!(["/api/"])));
        let avatars = ui
            .http_endpoints
            .iter()
            .find(|e| e.endpoint.as_deref() == Some("avatars"))
            .unwrap();
        assert_eq!(avatars.auth, "none");
        assert_eq!(avatars.methods, None);
        assert_eq!(ui.intent_filters.len(), 2);
        let compose = ui
            .intent_filters
            .iter()
            .find(|f| f.action.as_deref() == Some("COMPOSE"))
            .unwrap();
        assert_eq!(compose.mime_type.as_deref(), Some("message/rfc822"));
        assert_eq!(compose.uri_pattern, None);
        assert_eq!(compose.categories, Some(json!([])));
        // The first label given for an interface is kept.
        assert!(same(
            &db.get(
                "app_component_import",
                "mail.ui:meshx:query/store@0.2.0",
                "label"
            )
            .unwrap(),
            &text("content")
        ));
        assert_eq!(
            query::union_of_imports(&handlers),
            [
                "meshx:query/store@0.2.0",
                "wasi:http/outgoing-handler@0.2.2"
            ]
        );

        // Assets: listed without bytes, served with them.
        let assets = query::assets_for_app(&db, "mail").await.unwrap();
        let paths: Vec<&str> = assets.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(paths, ["assets/icons/app.svg", "assets/themes/dark.json"]);
        assert_eq!(assets[0].size, Some(bytes.len() as i64));
        assert_eq!(
            assets[1].hash.as_deref(),
            Some(hex(&Sha256::digest(br#"{"mode":"dark"}"#)).as_str())
        );
        let file = query::asset_file(&db, "mail", "assets/icons/app.svg")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(file.bytes, bytes);
        assert_eq!(file.content_type.as_deref(), Some("image/svg+xml"));
        assert!(query::asset_file(&db, "mail", "assets/missing.svg")
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            db.get("app_asset", "mail/assets/themes/dark.json", "value"),
            Some(store::Value::Json(v)) if v == r#"{"mode":"dark"}"#
        ));

        // Re-install with less: imports and endpoints are replaced.
        let mut smaller = mail_ui();
        smaller.imports.truncate(1);
        smaller.endpoints.truncate(1);
        smaller.app.label = "Mail 2".to_string();
        put_handler(&db, "mail", "ui", &smaller).await.unwrap();
        let handlers = query::handlers_with_filters(&db, "mail").await.unwrap();
        let ui = handlers.iter().find(|h| h.id == "mail.ui").unwrap();
        assert_eq!(ui.imports, ["meshx:query/store@0.2.0"]);
        assert_eq!(ui.http_endpoints.len(), 1);
        assert_eq!(ui.intent_filters.len(), 2, "filters are not the entry's");
        assert!(same(
            &db.get("app", "mail", "name").unwrap(),
            &text("Mail 2")
        ));

        // Filters: one export's DELETE leaves nothing behind; a second is 404.
        delete_filters(&db, "mail", "ui", "app-component")
            .await
            .unwrap();
        assert!(db.ids("app_intent_filter").is_empty());
        let again = delete_filters(&db, "mail", "ui", "app-component").await;
        assert_eq!(status(again.unwrap_err()), "not-found");

        // Handlers: the app outlives its handlers while it has files.
        delete_handler(&db, "mail", "ui").await.unwrap();
        delete_handler(&db, "mail", "provider").await.unwrap();
        assert!(db.ids("app_handler").is_empty());
        assert!(db.ids("app_component_import").is_empty());
        assert!(db.ids("app_handler_endpoint").is_empty());
        assert_eq!(db.ids("app"), ["mail"]);
        let again = delete_handler(&db, "mail", "ui").await;
        assert_eq!(status(again.unwrap_err()), "not-found");

        // ...and goes with the last of them.
        delete_assets(&db, "mail").await.unwrap();
        assert!(db.ids("app_asset").is_empty());
        assert!(db.ids("app").is_empty());
        let again = delete_assets(&db, "mail").await;
        assert_eq!(status(again.unwrap_err()), "not-found");
    });
}

#[test]
fn deleting_the_last_handler_deletes_an_app_without_files() {
    let db = Memory::new();
    block_on(async {
        put_handler(&db, "mail", "ui", &mail_ui()).await.unwrap();
        put_filters(
            &db,
            "mail",
            "ui",
            "app-component",
            &FiltersBody {
                filters: vec![FilterEntry {
                    action: "VIEW".to_string(),
                    uri: None,
                    mime_type: None,
                    categories: vec![],
                }],
            },
        )
        .await
        .unwrap();
        delete_handler(&db, "mail", "ui").await.unwrap();
        assert!(db.ids("app").is_empty());
        assert!(db.ids("app_intent_filter").is_empty());
    });
}

#[test]
fn files_alone_make_an_app_and_unchanged_files_are_not_rewritten() {
    let db = Memory::new();
    block_on(async {
        let (_, svg) = svg_file();
        put_assets(&db, "notes", &AssetsBody { assets: vec![svg] })
            .await
            .unwrap();
        assert_eq!(db.ids("app"), ["notes"]);
        assert_eq!(db.ids("app_asset"), ["notes/assets/icons/app.svg"]);

        // Same file again plus a new one: the first row is left as it is.
        db.seed(
            "app_asset",
            "notes/assets/icons/app.svg",
            &[
                ("app_id", text("notes")),
                ("path", text("assets/icons/app.svg")),
                ("content_type", text("image/svg+xml")),
                ("hash", text(&svg_hash())),
                ("blob", store::Value::Bytes(b"marker".to_vec())),
            ],
        );
        let (_, svg) = svg_file();
        put_assets(
            &db,
            "notes",
            &AssetsBody {
                assets: vec![svg, theme_json()],
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            db.get("app_asset", "notes/assets/icons/app.svg", "blob"),
            Some(store::Value::Bytes(b)) if b == b"marker"
        ));
        assert_eq!(db.ids("app_asset").len(), 2);

        // A PUT without a file drops it.
        put_assets(
            &db,
            "notes",
            &AssetsBody {
                assets: vec![theme_json()],
            },
        )
        .await
        .unwrap();
        assert_eq!(db.ids("app_asset"), ["notes/assets/themes/dark.json"]);
    });
}

#[test]
fn an_empty_file_list_leaves_no_bare_app() {
    let db = Memory::new();
    block_on(async {
        // Nothing to install: no app row appears.
        put_assets(&db, "notes", &AssetsBody { assets: vec![] })
            .await
            .unwrap();
        assert!(db.ids("app").is_empty());

        // Files, then none: the app goes with them.
        let (_, svg) = svg_file();
        put_assets(&db, "notes", &AssetsBody { assets: vec![svg] })
            .await
            .unwrap();
        put_assets(&db, "notes", &AssetsBody { assets: vec![] })
            .await
            .unwrap();
        assert!(db.ids("app").is_empty());
        assert!(db.ids("app_asset").is_empty());

        // An app with a handler keeps it.
        put_handler(&db, "mail", "ui", &mail_ui()).await.unwrap();
        put_assets(&db, "mail", &AssetsBody { assets: vec![] })
            .await
            .unwrap();
        assert_eq!(db.ids("app"), ["mail"]);

        // A bare row left by an older registry can still be removed.
        db.seed("app", "stale", &[("name", text("stale"))]);
        delete_assets(&db, "stale").await.unwrap();
        assert_eq!(db.ids("app"), ["mail"]);
        assert_eq!(
            status(delete_assets(&db, "stale").await.unwrap_err()),
            "not-found"
        );
    });
}

#[test]
fn the_app_shows_its_ui_handlers_renderer() {
    let db = Memory::new();
    block_on(async {
        put_handler(&db, "mail", "provider", &mail_provider())
            .await
            .unwrap();
        assert!(matches!(
            db.get("app", "mail", "renderer_type"),
            Some(store::Value::Null) | None
        ));

        put_handler(&db, "mail", "ui", &mail_ui()).await.unwrap();
        assert!(matches!(
            db.get("app", "mail", "renderer_type"),
            Some(store::Value::Text(t)) if t == "component"
        ));
        assert!(matches!(
            db.get("app", "mail", "renderer_ref"),
            Some(store::Value::Text(t)) if t == "mail-ui"
        ));

        // Reinstalling the service leaves the UI's renderer in place.
        put_handler(&db, "mail", "provider", &mail_provider())
            .await
            .unwrap();
        assert!(matches!(
            db.get("app", "mail", "renderer_ref"),
            Some(store::Value::Text(t)) if t == "mail-ui"
        ));

        // Without its UI the app has no renderer.
        delete_handler(&db, "mail", "ui").await.unwrap();
        assert_eq!(db.ids("app"), ["mail"]);
        assert!(matches!(
            db.get("app", "mail", "renderer_ref"),
            Some(store::Value::Null) | None
        ));
    });
}

#[test]
fn install_routes_take_the_deployers_token_when_one_is_set() {
    use crate::routes::authorized;
    assert!(authorized(None, None));
    assert!(authorized(Some(""), None));
    assert!(authorized(Some("s3cret"), Some("Bearer s3cret")));
    assert!(!authorized(Some("s3cret"), None));
    assert!(!authorized(Some("s3cret"), Some("Bearer s3cre")));
    assert!(!authorized(Some("s3cret"), Some("Bearer s3cret2")));
    assert!(!authorized(Some("s3cret"), Some("s3cret")));
}

fn svg_hash() -> String {
    let (bytes, _) = svg_file();
    hex(&Sha256::digest(bytes))
}

#[test]
fn filters_replace_only_their_own_export() {
    let db = Memory::new();
    block_on(async {
        put_handler(&db, "mail", "ui", &mail_ui()).await.unwrap();
        // A fixture-style row on the same handler, without an export.
        db.seed(
            "app_intent_filter",
            "mail.ui:0",
            &[("handler_id", text("mail.ui")), ("action", text("VIEW"))],
        );
        let one = |action: &str| FiltersBody {
            filters: vec![FilterEntry {
                action: action.to_string(),
                uri: None,
                mime_type: None,
                categories: vec!["browsable".to_string()],
            }],
        };
        put_filters(&db, "mail", "ui", "a", &one("SEND"))
            .await
            .unwrap();
        put_filters(&db, "mail", "ui", "b", &one("SHARE"))
            .await
            .unwrap();
        put_filters(&db, "mail", "ui", "a", &one("EDIT"))
            .await
            .unwrap();
        assert_eq!(
            db.ids("app_intent_filter"),
            ["mail.ui:0", "mail.ui:a:0", "mail.ui:b:0"]
        );
        assert!(same(
            &db.get("app_intent_filter", "mail.ui:a:0", "action")
                .unwrap(),
            &text("EDIT")
        ));
        put_filters(&db, "mail", "ui", "a", &FiltersBody { filters: vec![] })
            .await
            .unwrap();
        assert_eq!(db.ids("app_intent_filter"), ["mail.ui:0", "mail.ui:b:0"]);

        let missing = put_filters(&db, "mail", "nope", "a", &one("VIEW")).await;
        assert_eq!(status(missing.unwrap_err()), "not-found");
    });
}

#[test]
fn an_app_with_fixture_rows_outlives_its_last_handler() {
    let db = Memory::new();
    block_on(async {
        put_handler(&db, "mail", "ui", &mail_ui()).await.unwrap();
        db.seed(
            "app_keybinding",
            "mail.deselect",
            &[("app_id", text("mail")), ("label", text("Deselect"))],
        );
        delete_handler(&db, "mail", "ui").await.unwrap();
        assert_eq!(db.ids("app"), ["mail"]);
    });
}

#[test]
fn install_bodies_are_checked() {
    let db = Memory::new();
    block_on(async {
        let wrong_app = put_handler(&db, "calendar", "ui", &mail_ui()).await;
        assert_eq!(status(wrong_app.unwrap_err()), "invalid");
        let wrong_workload = put_handler(&db, "mail", "api", &mail_ui()).await;
        assert_eq!(status(wrong_workload.unwrap_err()), "invalid");

        let mut bad_auth = mail_ui();
        bad_auth.endpoints[0].auth = "basic".to_string();
        let r = put_handler(&db, "mail", "ui", &bad_auth).await;
        assert_eq!(status(r.unwrap_err()), "invalid");

        let mut twice = mail_ui();
        twice.endpoints[1].endpoint = "mail".to_string();
        let r = put_handler(&db, "mail", "ui", &twice).await;
        assert_eq!(status(r.unwrap_err()), "invalid");

        let mut bad_icon = mail_ui();
        bad_icon.app.icon.kind = "avatar".to_string();
        let r = put_handler(&db, "mail", "ui", &bad_icon).await;
        assert_eq!(status(r.unwrap_err()), "invalid");
        bad_icon.app.icon.kind = "asset".to_string();
        bad_icon.app.icon.value = "../secret.svg".to_string();
        let r = put_handler(&db, "mail", "ui", &bad_icon).await;
        assert_eq!(status(r.unwrap_err()), "invalid");

        let (_, mut svg) = svg_file();
        svg.size += 1;
        let r = put_assets(&db, "mail", &AssetsBody { assets: vec![svg] }).await;
        assert_eq!(status(r.unwrap_err()), "invalid");
        let (_, mut svg) = svg_file();
        svg.hash = "00".repeat(32);
        let r = put_assets(&db, "mail", &AssetsBody { assets: vec![svg] }).await;
        assert_eq!(status(r.unwrap_err()), "invalid");
        for path in ["/etc/passwd", "assets/../x", "assets//x", ""] {
            let (_, mut svg) = svg_file();
            svg.path = path.to_string();
            let r = put_assets(&db, "mail", &AssetsBody { assets: vec![svg] }).await;
            assert_eq!(status(r.unwrap_err()), "invalid", "{path}");
        }
        let (_, svg1) = svg_file();
        let (_, svg2) = svg_file();
        let r = put_assets(
            &db,
            "mail",
            &AssetsBody {
                assets: vec![svg1, svg2],
            },
        )
        .await;
        assert_eq!(status(r.unwrap_err()), "invalid");

        // Nothing above wrote anything.
        assert!(db.ids("app").is_empty());
    });
}

#[test]
fn a_handler_id_owned_by_another_app_is_a_conflict() {
    let db = Memory::new();
    block_on(async {
        // App `mail`, workload `x.ui` and app `mail.x`, workload `ui` both
        // make the id `mail.x.ui`.
        let mut first = mail_ui();
        first.handler.workload = "x.ui".to_string();
        put_handler(&db, "mail", "x.ui", &first).await.unwrap();
        let mut other = mail_ui();
        other.app.name = "mail.x".to_string();
        let r = put_handler(&db, "mail.x", "ui", &other).await;
        assert_eq!(status(r.unwrap_err()), "conflict");
        let r = delete_handler(&db, "mail.x", "ui").await;
        assert_eq!(status(r.unwrap_err()), "not-found");
        assert_eq!(db.ids("app_handler"), ["mail.x.ui"]);
        assert_eq!(db.ids("app"), ["mail"]);
    });
}

#[test]
fn endpoint_auth_defaults_to_none_in_the_body() {
    let e: EndpointEntry =
        serde_json::from_value(json!({ "endpoint": "mail", "origin": "https://x" })).unwrap();
    assert_eq!(e.auth, "none");
    let f: FilterEntry =
        serde_json::from_value(json!({ "action": "VIEW", "mime_type": "text/plain" })).unwrap();
    assert_eq!(f.mime_type.as_deref(), Some("text/plain"));
    assert!(f.categories.is_empty());
}
