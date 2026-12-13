//! Query helpers — build `meshx:query` requests and convert results.

use std::collections::HashMap;

use serde_json::{json, Map, Value as Json};

use crate::dto::*;
use crate::error::ApiError;
use crate::store;
use crate::SOURCE;

pub type Row = Map<String, Json>;

pub async fn open() -> Result<store::Client, store::StoreError> {
    store::open(SOURCE.to_string()).await
}

/// What the routes need of a store handle: `store::Client` in the component,
/// an in-memory store in the tests.
pub(crate) trait Backend {
    async fn query(&self, q: store::Query) -> Result<store::QueryResult, store::StoreError>;
    async fn mutate(&self, batch: Vec<store::Mutation>) -> Result<Vec<String>, store::StoreError>;
}

impl Backend for store::Client {
    async fn query(&self, q: store::Query) -> Result<store::QueryResult, store::StoreError> {
        store::Client::query(self, q).await
    }

    async fn mutate(&self, batch: Vec<store::Mutation>) -> Result<Vec<String>, store::StoreError> {
        store::Client::mutate(self, batch).await
    }
}

pub fn all_sorted(table: &str) -> store::Query {
    store::Query {
        table: table.to_string(),
        nodes: vec![],
        root: None,
        select: vec![],
        sort: vec![store::Sort {
            column: "sort_order".to_string(),
            descending: false,
        }],
        limit: 1000,
        anchor: None,
        total: false,
        aggregates: vec![],
        collections: vec![],
    }
}

pub fn by_id(table: &str, id: &str) -> store::Query {
    store::Query {
        nodes: vec![eq("id", id)],
        root: Some(0),
        limit: 1,
        ..all_sorted(table)
    }
}

/// `by_id` for a table without `sort_order`.
pub fn by_id_unsorted(table: &str, id: &str) -> store::Query {
    store::Query {
        sort: vec![],
        ..by_id(table, id)
    }
}

pub fn by_fk(table: &str, column: &str, value: &str) -> store::Query {
    store::Query {
        nodes: vec![eq(column, value)],
        root: Some(0),
        ..all_sorted(table)
    }
}

pub fn by_fk_unsorted(table: &str, column: &str, value: &str) -> store::Query {
    store::Query {
        sort: vec![],
        ..by_fk(table, column, value)
    }
}

fn eq(column: &str, value: &str) -> store::FilterNode {
    store::FilterNode::Compare(store::Compare {
        column: column.to_string(),
        op: store::CompareOp::Eq,
        value: store::Value::Text(value.to_string()),
    })
}

fn value_to_json(v: &store::Value) -> Json {
    match v {
        store::Value::Null => Json::Null,
        store::Value::Text(s) => json!(s),
        store::Value::Integer(i) => json!(i),
        store::Value::Float(f) => json!(f),
        store::Value::Boolean(b) => json!(b),
        store::Value::Timestamp(t) => json!(t),
        store::Value::Decimal(s) | store::Value::Date(s) | store::Value::Uuid(s) => json!(s),
        store::Value::Json(s) => serde_json::from_str(s).unwrap_or_else(|_| json!(s)),
        store::Value::Bytes(b) => json!(b),
    }
}

pub fn rows(result: &store::QueryResult) -> Vec<Row> {
    result
        .rows
        .iter()
        .map(|values| {
            result
                .columns
                .iter()
                .zip(values.iter())
                .map(|(k, v)| (k.clone(), value_to_json(v)))
                .collect()
        })
        .collect()
}

pub fn str_of(row: &Row, key: &str) -> Option<String> {
    row.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn int_of(row: &Row, key: &str) -> Option<i64> {
    row.get(key).and_then(|v| v.as_i64())
}

fn bool_of(row: &Row, key: &str) -> Option<bool> {
    row.get(key).and_then(|v| v.as_bool())
}

fn json_of(row: &Row, key: &str) -> Option<Json> {
    row.get(key).filter(|v| !v.is_null()).cloned()
}

fn icon(row: &Row) -> IconDto {
    IconDto {
        kind: str_of(row, "icon_type"),
        value: str_of(row, "icon_value"),
    }
}

fn renderer(row: &Row) -> RendererDto {
    RendererDto {
        kind: str_of(row, "renderer_type"),
        reference: str_of(row, "renderer_ref"),
    }
}

fn intent(row: &Row, action_key: &str, uri_key: &str) -> IntentDto {
    IntentDto {
        action: str_of(row, action_key),
        uri: str_of(row, uri_key),
    }
}

pub fn to_app(row: &Row) -> AppDto {
    AppDto {
        id: str_of(row, "id").unwrap_or_default(),
        name: str_of(row, "name"),
        icon: icon(row),
        accent: str_of(row, "accent"),
        version: str_of(row, "version"),
        renderer: renderer(row),
        sort_order: int_of(row, "sort_order").unwrap_or(0),
        primary_action: json_of(row, "primary_action"),
    }
}

pub fn to_navigation(row: &Row) -> NavigationItemDto {
    NavigationItemDto {
        id: str_of(row, "id").unwrap_or_default(),
        parent_id: str_of(row, "parent_id"),
        kind: str_of(row, "kind"),
        label: str_of(row, "label"),
        icon: icon(row),
        style: str_of(row, "style"),
        badge: int_of(row, "badge"),
        intent: intent(row, "intent_action", "intent_uri"),
        sort_order: int_of(row, "sort_order").unwrap_or(0),
        block: json_of(row, "block"),
        checkable: bool_of(row, "checkable"),
        checked: bool_of(row, "checked"),
        is_open: bool_of(row, "is_open"),
        section_actions: json_of(row, "section_actions"),
    }
}

fn to_intent_filter(row: &Row) -> IntentFilterDto {
    IntentFilterDto {
        id: str_of(row, "id").unwrap_or_default(),
        handler_id: str_of(row, "handler_id"),
        action: str_of(row, "action"),
        uri_pattern: str_of(row, "uri_pattern"),
        mime_type: str_of(row, "mime_type"),
        categories: json_of(row, "categories"),
    }
}

fn to_endpoint_grant(row: &Row) -> EndpointGrantDto {
    EndpointGrantDto {
        endpoint: str_of(row, "endpoint"),
        origin: str_of(row, "origin"),
        auth: str_of(row, "auth").unwrap_or_else(|| "none".to_string()),
        paths: json_of(row, "paths"),
        methods: json_of(row, "methods"),
    }
}

pub fn to_keybinding(row: &Row) -> KeybindingDto {
    KeybindingDto {
        id: str_of(row, "id").unwrap_or_default(),
        app_id: str_of(row, "app_id"),
        label: str_of(row, "label"),
        default_binding: str_of(row, "default_binding"),
        intent: intent(row, "intent_action", "intent_uri"),
        category: str_of(row, "category"),
    }
}

/// Fetch an app's handlers with their intent filters, endpoint grants and
/// imports: one query for the handlers, then one per handler per child
/// table (the WIT has no IN operator; apps rarely have more than a few
/// handlers, so this is fine).
pub(crate) async fn handlers_with_filters(
    client: &impl Backend,
    app_id: &str,
) -> Result<Vec<AppHandlerDto>, ApiError> {
    let handler_rows = rows(
        &client
            .query(by_fk_unsorted("app_handler", "app_id", app_id))
            .await?,
    );

    if handler_rows.is_empty() {
        return Ok(vec![]);
    }

    let handler_ids: Vec<&str> = handler_rows
        .iter()
        .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
        .collect();

    let mut filters_by_handler: HashMap<String, Vec<IntentFilterDto>> = HashMap::new();
    let mut endpoints_by_handler: HashMap<String, Vec<EndpointGrantDto>> = HashMap::new();
    let mut imports_by_handler: HashMap<String, Vec<String>> = HashMap::new();
    for &handler_id in &handler_ids {
        let imports = handler_imports(client, handler_id).await?;
        if !imports.is_empty() {
            imports_by_handler.insert(handler_id.to_string(), imports);
        }

        let filter_rows = rows(
            &client
                .query(by_fk_unsorted(
                    "app_intent_filter",
                    "handler_id",
                    handler_id,
                ))
                .await?,
        );
        let filters: Vec<IntentFilterDto> = filter_rows.iter().map(to_intent_filter).collect();
        if !filters.is_empty() {
            filters_by_handler.insert(handler_id.to_string(), filters);
        }

        let endpoint_rows = rows(
            &client
                .query(by_fk_unsorted(
                    "app_handler_endpoint",
                    "handler_id",
                    handler_id,
                ))
                .await?,
        );
        let endpoints: Vec<EndpointGrantDto> =
            endpoint_rows.iter().map(to_endpoint_grant).collect();
        if !endpoints.is_empty() {
            endpoints_by_handler.insert(handler_id.to_string(), endpoints);
        }
    }

    Ok(handler_rows
        .iter()
        .map(|row| {
            let id = str_of(row, "id").unwrap_or_default();
            let intent_filters = filters_by_handler.remove(&id).unwrap_or_default();
            let http_endpoints = endpoints_by_handler.remove(&id).unwrap_or_default();
            let imports = imports_by_handler.remove(&id).unwrap_or_default();
            AppHandlerDto {
                id,
                app_id: str_of(row, "app_id"),
                kind: str_of(row, "kind").unwrap_or_else(|| "activity".to_string()),
                layout: str_of(row, "layout"),
                renderer: renderer(row),
                imports,
                intent_filters,
                http_endpoints,
            }
        })
        .collect())
}

/// The interfaces one handler's component imports, sorted.
async fn handler_imports(client: &impl Backend, handler_id: &str) -> Result<Vec<String>, ApiError> {
    let result = client
        .query(by_fk_unsorted(
            "app_component_import",
            "handler_id",
            handler_id,
        ))
        .await?;
    let mut imports: Vec<String> = rows(&result)
        .iter()
        .filter_map(|r| str_of(r, "interface"))
        .collect();
    imports.sort();
    imports.dedup();
    Ok(imports)
}

/// The union of the handlers' imports, sorted.
pub fn union_of_imports(handlers: &[AppHandlerDto]) -> Vec<String> {
    let mut imports: Vec<String> = handlers
        .iter()
        .flat_map(|h| h.imports.iter().cloned())
        .collect();
    imports.sort();
    imports.dedup();
    imports
}

/// The columns of `app_asset` a listing reads: everything but the bytes.
const ASSET_LISTING: [&str; 5] = ["app_id", "path", "content_type", "size", "hash"];

/// An app's assets without their bytes, sorted by path.
pub(crate) async fn assets_for_app(
    client: &impl Backend,
    app_id: &str,
) -> Result<Vec<AssetDto>, ApiError> {
    let result = client
        .query(store::Query {
            select: ASSET_LISTING.iter().map(|c| c.to_string()).collect(),
            ..by_fk_unsorted("app_asset", "app_id", app_id)
        })
        .await?;
    let mut assets: Vec<AssetDto> = rows(&result)
        .iter()
        .map(|row| AssetDto {
            path: str_of(row, "path").unwrap_or_default(),
            content_type: str_of(row, "content_type"),
            size: int_of(row, "size"),
            hash: str_of(row, "hash"),
        })
        .collect();
    assets.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(assets)
}

/// One asset file: its content type, hash and bytes.
pub struct AssetFile {
    pub content_type: Option<String>,
    pub hash: Option<String>,
    pub bytes: Vec<u8>,
}

/// The row id of an app's asset.
pub fn asset_id(app_id: &str, path: &str) -> String {
    format!("{app_id}/{path}")
}

/// Fetch one asset with its bytes; `None` when the app has no such file.
pub(crate) async fn asset_file(
    client: &impl Backend,
    app_id: &str,
    path: &str,
) -> Result<Option<AssetFile>, ApiError> {
    let result = client
        .query(by_id_unsorted("app_asset", &asset_id(app_id, path)))
        .await?;
    let Some(values) = result.rows.first() else {
        return Ok(None);
    };
    let cell = |name: &str| {
        result
            .columns
            .iter()
            .position(|c| c == name)
            .and_then(|i| values.get(i))
    };
    let text = |name: &str| match cell(name) {
        Some(store::Value::Text(s)) => Some(s.clone()),
        _ => None,
    };
    let bytes = match cell("blob") {
        Some(store::Value::Bytes(b)) => b.clone(),
        _ => Vec::new(),
    };
    Ok(Some(AssetFile {
        content_type: text("content_type"),
        hash: text("hash"),
        bytes,
    }))
}
