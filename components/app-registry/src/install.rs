//! Install writes: the catalog entries a deployer applies when it renders an
//! app (the `catalog-entry`, `intent-routes` and `served-files` artifacts of
//! the app drivers; the request bodies below are the contract).
//!
//! Every write is one `mutate` batch, so one transaction where the source
//! offers `transactional-write`. "Replace" means: patch the rows the request
//! keeps, insert the new ones, delete the rest; ids are derived from the
//! request, so a repeated PUT is a no-op in effect.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use crate::error::ApiError;
use crate::query::{self, Backend};
use crate::store;

/// At most this many files per app: one listing page of the store.
pub const MAX_ASSETS: usize = 1000;

// ---------------------------------------------------------------------------
// Request bodies
// ---------------------------------------------------------------------------

/// `PUT /v1/install/apps/{app}/handlers/{workload}`: one handler's catalog
/// entry, with the app it belongs to.
#[derive(Debug, Deserialize, ToSchema)]
pub struct HandlerEntry {
    pub app: AppEntry,
    pub handler: HandlerSpec,
    /// The component's imports; one row is kept per distinct `interface`.
    #[serde(default)]
    pub imports: Vec<ImportEntry>,
    /// The endpoints the workload's http-client bindings grant.
    #[serde(default)]
    pub endpoints: Vec<EndpointEntry>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AppEntry {
    /// The app id (the manifest's `metadata.name`); must match the path.
    pub name: String,
    /// The display name, stored in `app.name`.
    pub label: String,
    pub icon: IconEntry,
    #[serde(default)]
    pub accent: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct IconEntry {
    /// `icon` (a Phosphor name) or `asset` (an `app_asset` path).
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct HandlerSpec {
    /// The workload name; must match the path.
    pub workload: String,
    /// `activity` | `service` | `receiver`.
    pub kind: String,
    #[serde(default)]
    pub layout: Option<String>,
    pub renderer: RendererEntry,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RendererEntry {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "ref", default)]
    pub reference: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ImportEntry {
    /// The component that imports it; not stored (a handler is one workload).
    #[serde(default)]
    #[allow(dead_code)]
    pub component: Option<String>,
    /// The WIT interface with its version: `meshx:query/store@0.2.0`.
    pub interface: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EndpointEntry {
    /// The http-client resource's name in the manifest.
    pub endpoint: String,
    /// Its resolved URL: scheme, host, port. A trailing slash is dropped.
    pub origin: String,
    /// `none` (the default) | `session`.
    #[serde(default = "no_auth")]
    pub auth: String,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    #[serde(default)]
    pub methods: Option<Vec<String>>,
}

fn no_auth() -> String {
    "none".to_string()
}

/// `PUT /v1/install/apps/{app}/handlers/{workload}/filters/{export}`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct FiltersBody {
    pub filters: Vec<FilterEntry>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct FilterEntry {
    pub action: String,
    /// Stored as `uri_pattern`.
    #[serde(default)]
    pub uri: Option<String>,
    /// Stored as `mime_type`.
    #[serde(default, rename = "mimeType", alias = "mime_type")]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
}

/// `PUT /v1/install/apps/{app}/assets`: every file of the app's package.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AssetsBody {
    pub assets: Vec<AssetEntry>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AssetEntry {
    /// Relative to the package root: `assets/icons/app.svg`.
    pub path: String,
    pub content_type: String,
    /// The parsed document, for a small JSON file; null otherwise.
    #[serde(default)]
    pub value: Option<Json>,
    /// The bytes, base64 (standard alphabet, padded).
    pub content: String,
    pub size: u64,
    /// sha256 of the bytes, hex (a `sha256:` prefix is accepted).
    pub hash: String,
}

// ---------------------------------------------------------------------------
// Row ids
// ---------------------------------------------------------------------------

pub fn handler_id(app: &str, workload: &str) -> String {
    format!("{app}.{workload}")
}

fn import_id(handler_id: &str, interface: &str) -> String {
    format!("{handler_id}:{interface}")
}

fn endpoint_id(handler_id: &str, endpoint: &str) -> String {
    format!("{handler_id}:{endpoint}")
}

fn filter_id(handler_id: &str, export: &str, n: usize) -> String {
    format!("{handler_id}:{export}:{n}")
}

// ---------------------------------------------------------------------------
// Cells
// ---------------------------------------------------------------------------

type Cells = Vec<(String, store::Value)>;

fn cell(name: &str, value: store::Value) -> (String, store::Value) {
    (name.to_string(), value)
}

fn text(v: &str) -> store::Value {
    store::Value::Text(v.to_string())
}

fn opt_text(v: Option<&str>) -> store::Value {
    v.map(text).unwrap_or(store::Value::Null)
}

fn json<T: serde::Serialize>(v: &T) -> store::Value {
    store::Value::Json(serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()))
}

fn opt_json<T: serde::Serialize>(v: Option<&T>) -> store::Value {
    v.map(json).unwrap_or(store::Value::Null)
}

fn insert(table: &str, id: &str, mut values: Cells) -> store::Mutation {
    values.insert(0, cell("id", text(id)));
    store::Mutation::Insert(store::Insert {
        table: table.to_string(),
        values,
    })
}

fn patch(table: &str, id: &str, values: Cells) -> store::Mutation {
    store::Mutation::Patch(store::Patch {
        table: table.to_string(),
        id: id.to_string(),
        values,
    })
}

fn delete(table: &str, id: &str) -> store::Mutation {
    store::Mutation::Delete(store::Delete {
        table: table.to_string(),
        id: id.to_string(),
    })
}

/// Bring `table`'s rows with ids in `existing` to exactly `wanted`: delete the
/// ids it drops, patch the ones it keeps, insert the new ones.
fn replace_rows(
    table: &str,
    existing: &BTreeSet<String>,
    wanted: Vec<(String, Cells)>,
    batch: &mut Vec<store::Mutation>,
) {
    let keep: BTreeSet<&str> = wanted.iter().map(|(id, _)| id.as_str()).collect();
    for id in existing {
        if !keep.contains(id.as_str()) {
            batch.push(delete(table, id));
        }
    }
    for (id, values) in wanted {
        if existing.contains(&id) {
            batch.push(patch(table, &id, values));
        } else {
            batch.push(insert(table, &id, values));
        }
    }
}

// ---------------------------------------------------------------------------
// Reads the writes need
// ---------------------------------------------------------------------------

/// The rows of `table` whose `column` is `value`, projected to `select`
/// (never the bytes of an asset).
async fn child_rows(
    client: &impl Backend,
    table: &str,
    column: &str,
    value: &str,
    select: &[&str],
) -> Result<Vec<query::Row>, ApiError> {
    let result = client
        .query(store::Query {
            select: select.iter().map(|c| c.to_string()).collect(),
            ..query::by_fk_unsorted(table, column, value)
        })
        .await?;
    Ok(query::rows(&result))
}

async fn child_ids(
    client: &impl Backend,
    table: &str,
    column: &str,
    value: &str,
) -> Result<BTreeSet<String>, ApiError> {
    Ok(child_rows(client, table, column, value, &[column])
        .await?
        .iter()
        .filter_map(|r| query::str_of(r, "id"))
        .collect())
}

async fn row_by_id(
    client: &impl Backend,
    table: &str,
    id: &str,
    select: &[&str],
) -> Result<Option<query::Row>, ApiError> {
    let result = client
        .query(store::Query {
            select: select.iter().map(|c| c.to_string()).collect(),
            ..query::by_id_unsorted(table, id)
        })
        .await?;
    Ok(query::rows(&result).into_iter().next())
}

/// The handler row `<app>.<workload>`, if it exists and belongs to `app`.
async fn owned_handler(
    client: &impl Backend,
    app: &str,
    workload: &str,
) -> Result<Option<String>, ApiError> {
    let id = handler_id(app, workload);
    let row = row_by_id(client, "app_handler", &id, &["app_id"]).await?;
    Ok(row
        .filter(|r| query::str_of(r, "app_id").as_deref() == Some(app))
        .map(|_| id))
}

/// Whether an app row would be left with nothing once the handler `gone`
/// (if any) is deleted, and its assets too when `assets_gone`. Navigation
/// and keybindings (fixture rows) keep an app as well; they reference it,
/// so deleting it would fail.
async fn app_left_empty(
    client: &impl Backend,
    app: &str,
    gone: Option<&str>,
    assets_gone: bool,
) -> Result<bool, ApiError> {
    let handlers = child_ids(client, "app_handler", "app_id", app).await?;
    if handlers.iter().any(|h| Some(h.as_str()) != gone) {
        return Ok(false);
    }
    let mut others = vec!["app_navigation", "app_keybinding"];
    if !assets_gone {
        others.push("app_asset");
    }
    for table in others {
        if !child_ids(client, table, "app_id", app).await?.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The renderer an app shows: its UI (`activity`) handler's, the first by id
/// when it has several, and none when it has no UI. `changed` is the handler
/// being written (`now`) or deleted (`now` is `None`).
async fn app_renderer(
    client: &impl Backend,
    app: &str,
    changed: &str,
    now: Option<&HandlerSpec>,
) -> Result<Cells, ApiError> {
    let rows = child_rows(
        client,
        "app_handler",
        "app_id",
        app,
        &["app_id", "kind", "renderer_type", "renderer_ref"],
    )
    .await?;
    let mut candidates: Vec<(String, Option<String>, Option<String>)> = rows
        .iter()
        .filter_map(|r| {
            let id = query::str_of(r, "id")?;
            (id != changed && query::str_of(r, "kind").as_deref() == Some("activity")).then(|| {
                (
                    id,
                    query::str_of(r, "renderer_type"),
                    query::str_of(r, "renderer_ref"),
                )
            })
        })
        .collect();
    if let Some(spec) = now.filter(|s| s.kind == "activity") {
        candidates.push((
            changed.to_string(),
            Some(spec.renderer.kind.clone()),
            spec.renderer.reference.clone(),
        ));
    }
    candidates.sort();
    let (kind, reference) = candidates
        .into_iter()
        .next()
        .map_or((None, None), |(_, k, r)| (k, r));
    Ok(vec![
        cell("renderer_type", opt_text(kind.as_deref())),
        cell("renderer_ref", opt_text(reference.as_deref())),
    ])
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn non_empty(what: &str, v: &str) -> Result<(), ApiError> {
    if v.trim().is_empty() {
        return Err(ApiError::invalid(format!("{what} is empty")));
    }
    Ok(())
}

/// A package path: relative, `/`-separated, no empty, `.` or `..` segment.
fn valid_path(what: &str, path: &str) -> Result<(), ApiError> {
    let ok = !path.is_empty()
        && !path.contains('\\')
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..");
    if !ok {
        return Err(ApiError::invalid(format!(
            "{what} \"{path}\" is not a relative package path"
        )));
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Upsert the app row and the handler `<app>.<workload>`, and replace the
/// handler's imports and endpoint grants.
pub(crate) async fn put_handler(
    client: &impl Backend,
    app: &str,
    workload: &str,
    entry: &HandlerEntry,
) -> Result<(), ApiError> {
    non_empty("app", app)?;
    non_empty("workload", workload)?;
    if entry.app.name != app {
        return Err(ApiError::invalid(format!(
            "app.name \"{}\" does not match the path's \"{app}\"",
            entry.app.name
        )));
    }
    if entry.handler.workload != workload {
        return Err(ApiError::invalid(format!(
            "handler.workload \"{}\" does not match the path's \"{workload}\"",
            entry.handler.workload
        )));
    }
    non_empty("handler.kind", &entry.handler.kind)?;
    non_empty("handler.renderer.type", &entry.handler.renderer.kind)?;
    non_empty("app.icon.value", &entry.app.icon.value)?;
    match entry.app.icon.kind.as_str() {
        "icon" => {}
        "asset" => valid_path("app.icon.value", &entry.app.icon.value)?,
        other => {
            return Err(ApiError::invalid(format!(
                "app.icon.type \"{other}\" is neither \"icon\" nor \"asset\""
            )))
        }
    }

    let handler = handler_id(app, workload);

    // One import row per distinct interface; the first label given wins.
    let mut imports: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    for import in &entry.imports {
        non_empty("imports[].interface", &import.interface)?;
        let label = imports.entry(import.interface.as_str()).or_insert(None);
        if label.is_none() {
            *label = import.label.as_deref();
        }
    }

    let mut endpoints: BTreeMap<&str, &EndpointEntry> = BTreeMap::new();
    for endpoint in &entry.endpoints {
        non_empty("endpoints[].endpoint", &endpoint.endpoint)?;
        non_empty("endpoints[].origin", &endpoint.origin)?;
        if !matches!(endpoint.auth.as_str(), "session" | "none") {
            return Err(ApiError::invalid(format!(
                "endpoints[].auth \"{}\" is neither \"session\" nor \"none\"",
                endpoint.auth
            )));
        }
        if endpoints
            .insert(endpoint.endpoint.as_str(), endpoint)
            .is_some()
        {
            return Err(ApiError::invalid(format!(
                "endpoint \"{}\" is granted twice",
                endpoint.endpoint
            )));
        }
    }

    let mut batch = Vec::new();

    let mut app_cells = vec![
        cell("name", text(&entry.app.label)),
        cell("icon_type", text(&entry.app.icon.kind)),
        cell("icon_value", text(&entry.app.icon.value)),
        cell("accent", opt_text(entry.app.accent.as_deref())),
        cell("version", opt_text(entry.app.version.as_deref())),
    ];
    app_cells.extend(app_renderer(client, app, &handler, Some(&entry.handler)).await?);
    if row_by_id(client, "app", app, &["name"]).await?.is_some() {
        batch.push(patch("app", app, app_cells));
    } else {
        let mut cells = app_cells;
        cells.push(cell("sort_order", store::Value::Integer(0)));
        batch.push(insert("app", app, cells));
    }

    let handler_cells = vec![
        cell("app_id", text(app)),
        cell("kind", text(&entry.handler.kind)),
        cell("layout", opt_text(entry.handler.layout.as_deref())),
        cell("renderer_type", text(&entry.handler.renderer.kind)),
        cell(
            "renderer_ref",
            opt_text(entry.handler.renderer.reference.as_deref()),
        ),
    ];
    match row_by_id(client, "app_handler", &handler, &["app_id"]).await? {
        Some(row) if query::str_of(&row, "app_id").as_deref() != Some(app) => {
            return Err(ApiError::conflict(format!(
                "handler \"{handler}\" belongs to another app"
            )));
        }
        Some(_) => batch.push(patch("app_handler", &handler, handler_cells)),
        None => batch.push(insert("app_handler", &handler, handler_cells)),
    }

    let existing = child_ids(client, "app_component_import", "handler_id", &handler).await?;
    let wanted = imports
        .into_iter()
        .map(|(interface, label)| {
            (
                import_id(&handler, interface),
                vec![
                    cell("handler_id", text(&handler)),
                    cell("interface", text(interface)),
                    cell("label", opt_text(label)),
                ],
            )
        })
        .collect();
    replace_rows("app_component_import", &existing, wanted, &mut batch);

    let existing = child_ids(client, "app_handler_endpoint", "handler_id", &handler).await?;
    let wanted = endpoints
        .into_values()
        .map(|e| {
            (
                endpoint_id(&handler, &e.endpoint),
                vec![
                    cell("handler_id", text(&handler)),
                    cell("endpoint", text(&e.endpoint)),
                    cell("origin", text(e.origin.trim_end_matches('/'))),
                    cell("auth", text(&e.auth)),
                    cell("paths", opt_json(e.paths.as_ref())),
                    cell("methods", opt_json(e.methods.as_ref())),
                ],
            )
        })
        .collect();
    replace_rows("app_handler_endpoint", &existing, wanted, &mut batch);

    client.mutate(batch).await?;
    Ok(())
}

/// Delete the handler with its filters, imports and endpoint grants; and the
/// app row too when nothing else is left of it.
pub(crate) async fn delete_handler(
    client: &impl Backend,
    app: &str,
    workload: &str,
) -> Result<(), ApiError> {
    let Some(handler) = owned_handler(client, app, workload).await? else {
        return Err(ApiError::not_found("handler not found"));
    };
    let mut batch = Vec::new();
    for table in [
        "app_intent_filter",
        "app_component_import",
        "app_handler_endpoint",
    ] {
        for id in child_ids(client, table, "handler_id", &handler).await? {
            batch.push(delete(table, &id));
        }
    }
    batch.push(delete("app_handler", &handler));
    if app_left_empty(client, app, Some(&handler), false).await? {
        batch.push(delete("app", app));
    } else {
        batch.push(patch(
            "app",
            app,
            app_renderer(client, app, &handler, None).await?,
        ));
    }
    client.mutate(batch).await?;
    Ok(())
}

/// The ids of the handler's filter rows written for `export`.
async fn export_filter_ids(
    client: &impl Backend,
    handler: &str,
    export: &str,
) -> Result<BTreeSet<String>, ApiError> {
    Ok(child_rows(
        client,
        "app_intent_filter",
        "handler_id",
        handler,
        &["handler_id", "export"],
    )
    .await?
    .iter()
    .filter(|r| query::str_of(r, "export").as_deref() == Some(export))
    .filter_map(|r| query::str_of(r, "id"))
    .collect())
}

/// Replace the intent filters the handler's `export` answers.
pub(crate) async fn put_filters(
    client: &impl Backend,
    app: &str,
    workload: &str,
    export: &str,
    body: &FiltersBody,
) -> Result<(), ApiError> {
    non_empty("export", export)?;
    for filter in &body.filters {
        non_empty("filters[].action", &filter.action)?;
    }
    let Some(handler) = owned_handler(client, app, workload).await? else {
        return Err(ApiError::not_found("handler not found"));
    };
    let existing = export_filter_ids(client, &handler, export).await?;
    let wanted = body
        .filters
        .iter()
        .enumerate()
        .map(|(n, f)| {
            (
                filter_id(&handler, export, n),
                vec![
                    cell("handler_id", text(&handler)),
                    cell("action", text(&f.action)),
                    cell("uri_pattern", opt_text(f.uri.as_deref())),
                    cell("mime_type", opt_text(f.mime_type.as_deref())),
                    cell("categories", json(&f.categories)),
                    cell("export", text(export)),
                ],
            )
        })
        .collect();
    let mut batch = Vec::new();
    replace_rows("app_intent_filter", &existing, wanted, &mut batch);
    if !batch.is_empty() {
        client.mutate(batch).await?;
    }
    Ok(())
}

/// Remove the intent filters the handler's `export` answers.
pub(crate) async fn delete_filters(
    client: &impl Backend,
    app: &str,
    workload: &str,
    export: &str,
) -> Result<(), ApiError> {
    let Some(handler) = owned_handler(client, app, workload).await? else {
        return Err(ApiError::not_found("handler not found"));
    };
    let existing = export_filter_ids(client, &handler, export).await?;
    if existing.is_empty() {
        return Err(ApiError::not_found("no filters for this export"));
    }
    let batch = existing
        .iter()
        .map(|id| delete("app_intent_filter", id))
        .collect();
    client.mutate(batch).await?;
    Ok(())
}

/// Replace the app's files. The app row is created (id and name only) if
/// it does not exist yet, since a package may ship files and no handler.
pub(crate) async fn put_assets(
    client: &impl Backend,
    app: &str,
    body: &AssetsBody,
) -> Result<(), ApiError> {
    non_empty("app", app)?;
    if body.assets.len() > MAX_ASSETS {
        return Err(ApiError::invalid(format!(
            "{} files; at most {MAX_ASSETS} per app",
            body.assets.len()
        )));
    }
    // No files is no files: never a bare app row that nothing can remove.
    if body.assets.is_empty() {
        remove_assets(client, app).await?;
        return Ok(());
    }

    let mut wanted = Vec::new();
    let mut seen = BTreeSet::new();
    for asset in &body.assets {
        valid_path("assets[].path", &asset.path)?;
        non_empty("assets[].content_type", &asset.content_type)?;
        if !seen.insert(asset.path.as_str()) {
            return Err(ApiError::invalid(format!(
                "file \"{}\" is listed twice",
                asset.path
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(asset.content.as_bytes())
            .map_err(|e| {
                ApiError::invalid(format!("{}: content is not base64: {e}", asset.path))
            })?;
        if bytes.len() as u64 != asset.size {
            return Err(ApiError::invalid(format!(
                "{}: size {} but the content has {} bytes",
                asset.path,
                asset.size,
                bytes.len()
            )));
        }
        let hash = hex(&Sha256::digest(&bytes));
        let claimed = asset.hash.strip_prefix("sha256:").unwrap_or(&asset.hash);
        if !claimed.eq_ignore_ascii_case(&hash) {
            return Err(ApiError::invalid(format!(
                "{}: hash does not match the content (sha256 {hash})",
                asset.path
            )));
        }
        wanted.push((asset, bytes, hash));
    }

    let mut batch = Vec::new();
    if row_by_id(client, "app", app, &["name"]).await?.is_none() {
        batch.push(insert(
            "app",
            app,
            vec![
                cell("name", text(app)),
                cell("sort_order", store::Value::Integer(0)),
            ],
        ));
    }

    // Existing rows by id, with what decides whether a file changed: a row
    // whose hash and content type stand is left alone, bytes and all.
    let existing: BTreeMap<String, (Option<String>, Option<String>)> = child_rows(
        client,
        "app_asset",
        "app_id",
        app,
        &["app_id", "hash", "content_type"],
    )
    .await?
    .iter()
    .filter_map(|r| {
        Some((
            query::str_of(r, "id")?,
            (query::str_of(r, "hash"), query::str_of(r, "content_type")),
        ))
    })
    .collect();
    let ids: BTreeSet<String> = existing.keys().cloned().collect();
    let rows = wanted
        .into_iter()
        .filter_map(|(asset, bytes, hash)| {
            let id = query::asset_id(app, &asset.path);
            let unchanged = existing.get(&id).is_some_and(|(h, ct)| {
                h.as_deref() == Some(hash.as_str())
                    && ct.as_deref() == Some(asset.content_type.as_str())
            });
            let cells = vec![
                cell("app_id", text(app)),
                cell("path", text(&asset.path)),
                cell("content_type", text(&asset.content_type)),
                cell("value", opt_json(asset.value.as_ref())),
                cell("blob", store::Value::Bytes(bytes)),
                cell("hash", text(&hash)),
                cell("size", store::Value::Integer(asset.size as i64)),
            ];
            (!unchanged).then_some((id, cells))
        })
        .collect::<Vec<_>>();
    // Unchanged rows are kept: neither deleted nor rewritten.
    let keep: BTreeSet<String> = body
        .assets
        .iter()
        .map(|a| query::asset_id(app, &a.path))
        .collect();
    for id in ids.difference(&keep) {
        batch.push(delete("app_asset", id));
    }
    for (id, values) in rows {
        if ids.contains(&id) {
            batch.push(patch("app_asset", &id, values));
        } else {
            batch.push(insert("app_asset", &id, values));
        }
    }
    if !batch.is_empty() {
        client.mutate(batch).await?;
    }
    Ok(())
}

/// Remove the app's files; and the app row too when nothing else is left
/// of it.
pub(crate) async fn delete_assets(client: &impl Backend, app: &str) -> Result<(), ApiError> {
    if !remove_assets(client, app).await? {
        return Err(ApiError::not_found("app has no files"));
    }
    Ok(())
}

/// Delete the app's files, and the app row when nothing else is left of it;
/// whether there was anything to delete.
async fn remove_assets(client: &impl Backend, app: &str) -> Result<bool, ApiError> {
    let mut batch: Vec<store::Mutation> = child_ids(client, "app_asset", "app_id", app)
        .await?
        .iter()
        .map(|id| delete("app_asset", id))
        .collect();
    if row_by_id(client, "app", app, &["name"]).await?.is_some()
        && app_left_empty(client, app, None, true).await?
    {
        batch.push(delete("app", app));
    }
    if batch.is_empty() {
        return Ok(false);
    }
    client.mutate(batch).await?;
    Ok(true)
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
