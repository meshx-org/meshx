//! An app's `meshx:query/store@0.2.0`, answered by the workspace's
//! fiber-server over HTTP: what the browser does (yel-host's
//! store-wire.ts and store-host.ts), so the desktop and the web reach one
//! store the same way (docs/local-mode-design.md, decision 1).
//!
//! ```text
//! POST {base}/{source}/query     a query, as JSON         -> one result, as JSON
//! POST {base}/{source}/mutate    {"mutations": [..]}       -> {"ids": [..]}
//! GET  {base}/{source}           the claim's state and its tables' names
//! GET  {base}/{source}/tables    each table's primary key
//! GET  {base}/{source}/tables/{table}/fields   its columns
//! ```
//!
//! The wire is fiber-server's: a nested filter
//! (`["and", ["eq", "status", "open"], ..]`) where the WIT has an arena, and
//! JSON values with five kinds `$`-tagged (`{"$decimal": "12.50"}`,
//! `$date`, `$uuid`, `$json`, `$bytes` as standard base64). Answers are
//! asked for as `application/json`; the column frame is the browser's
//! business, not ours.
//!
//! What the JSON can't say, and so doesn't come back:
//! - A result's decimal, date, uuid and timestamp cells are plain strings,
//!   so they arrive as `text`; a json cell is inlined as its document, so an
//!   object or a list arrives as `json` but a json scalar as the scalar.
//!   Only `$bytes` stays tagged. A request has no `$timestamp`: a timestamp
//!   goes as text.
//! - `describe` is assembled from the schema routes, which carry each
//!   column's kind, nullability, uniqueness, reference and `index`. The
//!   capabilities are derived from those as the host derives them for its SQL
//!   sources (an indexed column is filterable by every operator and
//!   sortable; a numeric one aggregatable; a keyed table keyset-pageable);
//!   the source's own capabilities and the rest of a table's aren't on the
//!   wire, and are left out rather than guessed.
//!
//! Integers are `s64` on both sides and serde_json keeps every digit, so
//! there's nothing for us to do that the browser's `rawJSON` does.

use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use futures::StreamExt as _;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Method, Url};
use serde_json::{json, Map, Value as Json};

use crate::egress::Credentials;
use crate::store::{schema, store, Reply};

use schema::Value;
use store::StoreError;

/// The query store's bounds (`meshx_query_store`), kept here
/// so a request past one fails as the in-process store fails it
/// (`limit-exceeded`, or a clamped page) rather than as fiber-server's
/// untyped `400`.
const MAX_LIMIT: u32 = 1_000;
const MAX_COLLECTION_LIMIT: u32 = 100;
const MAX_COLLECTIONS: usize = 4;
const MAX_FILTER_NODES: usize = 128;
const MAX_FILTER_DEPTH: usize = 8;
/// fiber-server's: one batch is one transaction, and it holds no more.
const MAX_MUTATIONS: usize = 1_000;

/// A describe's per-table requests in flight at once.
const DESCRIBE_FAN_OUT: usize = 8;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A [`Store`](crate::Store) that is a workspace's fiber-server.
#[derive(Clone)]
pub struct FiberStore {
    inner: Arc<Inner>,
}

struct Inner {
    /// `…/v1/sources`, or why it isn't a URL (said by every call).
    base: Result<Url, String>,
    /// `scheme://host[:port]`, what [`Credentials`] is asked about.
    origin: String,
    http: reqwest::Client,
    credentials: Option<Arc<dyn Credentials>>,
}

impl std::fmt::Debug for FiberStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FiberStore")
            .field("base", &self.inner.base.as_ref().map(Url::as_str))
            .field("credentials", &self.inner.credentials.is_some())
            .finish()
    }
}

impl FiberStore {
    /// The store at `base`, fiber-server's `/v1/sources` (e.g.
    /// `http://fiber-server.localhost:8090/v1/sources`). Each request carries
    /// `credentials`' `Authorization` for the base's origin, when it gives one.
    ///
    /// Its calls run on the caller's tokio runtime (reqwest's).
    pub fn new(base: impl Into<String>, credentials: Option<Arc<dyn Credentials>>) -> Self {
        let base = base.into();
        let parsed = Url::parse(base.trim_end_matches('/'))
            .map_err(|e| format!("the store's URL {base:?} isn't one: {e}"))
            .and_then(|url| {
                if url.cannot_be_a_base() {
                    Err(format!("the store's URL {base:?} can't have a path"))
                } else {
                    Ok(url)
                }
            });
        let origin = parsed
            .as_ref()
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default();
        let http = reqwest::Client::builder()
            // A redirect would take the credential somewhere we didn't send it.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("MeshX-Shell/", env!("CARGO_PKG_VERSION")))
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .expect("an HTTP client");
        Self {
            inner: Arc::new(Inner {
                base: parsed,
                origin,
                http,
                credentials,
            }),
        }
    }
}

impl crate::Store for FiberStore {
    /// Any identifier: whether the server has it, and lets this user open
    /// it, is the first call's answer (`not-claimed`).
    fn has_source(&self, source: &str) -> bool {
        is_identifier(source)
    }

    fn query(&self, source: &str, q: store::Query) -> Reply<store::QueryResult> {
        let inner = self.inner.clone();
        let source = source.to_string();
        Box::pin(async move {
            let body = query_to_json(&q)?;
            let url = inner.url(&source, &["query"])?;
            let answer = inner.send(Method::POST, url, Some(body)).await?;
            result_from_json(&answer, &q.aggregates).map_err(answer_error)
        })
    }

    fn mutate(&self, source: &str, batch: Vec<store::Mutation>) -> Reply<Vec<String>> {
        let inner = self.inner.clone();
        let source = source.to_string();
        Box::pin(async move {
            let body = mutations_to_json(&batch)?;
            let url = inner.url(&source, &["mutate"])?;
            let answer = inner.send(Method::POST, url, Some(body)).await?;
            ids_from_json(&answer).map_err(answer_error)
        })
    }

    fn describe(&self, source: &str) -> Reply<schema::Description> {
        let inner = self.inner.clone();
        let source = source.to_string();
        Box::pin(async move { inner.describe(&source).await })
    }
}

impl Inner {
    /// `{base}/{source}/{rest..}`, each segment escaped.
    fn url(&self, source: &str, rest: &[&str]) -> Result<Url, StoreError> {
        if !is_identifier(source) {
            let quoted: String = source.chars().take(80).collect();
            return Err(StoreError::NotClaimed(format!("no binding named {quoted:?}")));
        }
        let mut url = self.base.clone().map_err(StoreError::Unavailable)?;
        url.path_segments_mut()
            .map_err(|()| StoreError::Unavailable("the store's URL can't have a path".into()))?
            .pop_if_empty()
            .push(source)
            .extend(rest);
        Ok(url)
    }

    /// One request; a JSON answer, or the store error a failure is.
    async fn send(&self, method: Method, url: Url, body: Option<Json>) -> Result<Json, StoreError> {
        let mut request = self
            .http
            .request(method, url)
            .header(ACCEPT, "application/json");
        if let Some(credentials) = &self.credentials {
            if let Some(authorization) = credentials.authorization(&self.origin).await {
                request = request.header(AUTHORIZATION, authorization);
            }
        }
        if let Some(body) = body {
            let bytes = serde_json::to_vec(&body)
                .map_err(|e| StoreError::Backend(format!("a request that isn't JSON: {e}")))?;
            request = request.header(CONTENT_TYPE, "application/json").body(bytes);
        }
        let response = request.send().await.map_err(transport_error)?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(transport_error)?;
        if !(200..300).contains(&status) {
            return Err(error_from_answer(status, &bytes));
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| StoreError::Backend(format!("fiber-server's answer isn't JSON: {e}")))
    }

    /// The claim's state, then each table's key, then each table's columns,
    /// a few tables at a time.
    async fn describe(&self, source: &str) -> Result<schema::Description, StoreError> {
        let summary = self.send(Method::GET, self.url(source, &[])?, None).await?;
        let state = summary
            .get("state")
            .ok_or("no `state`".to_string())
            .and_then(state_from_json)
            .map_err(answer_error)?;

        let listing = self
            .send(Method::GET, self.url(source, &["tables"])?, None)
            .await?;
        let keys = tables_from_json(&listing).map_err(answer_error)?;

        let tables: Vec<schema::TableInfo> = futures::stream::iter(keys)
            .map(|(name, primary_key)| async move {
                let url = self.url(source, &["tables", &name, "fields"])?;
                let fields = self.send(Method::GET, url, None).await?;
                table_from_json(name, primary_key, &fields).map_err(answer_error)
            })
            .buffered(DESCRIBE_FAN_OUT)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<_, _>>()?;

        Ok(schema::Description {
            state,
            capabilities: Vec::new(),
            tables,
        })
    }
}

/// A source name as a path segment: a letter, then letters, digits, `_` and
/// `-`; at most 64 (the runtime's and the browser's rule).
fn is_identifier(source: &str) -> bool {
    let mut chars = source.chars();
    source.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

// ---------------------------------------------------------------------------
// Failures
// ---------------------------------------------------------------------------

/// The request never got an answer.
fn transport_error(e: reqwest::Error) -> StoreError {
    let mut message = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    if e.is_timeout() {
        StoreError::Timeout(message)
    } else {
        StoreError::Unavailable(message)
    }
}

/// An answer that isn't what the route answers.
fn answer_error(why: String) -> StoreError {
    StoreError::Backend(format!("fiber-server's answer: {why}"))
}

/// A failed answer: fiber-server says `{"error", "kind"}` for a store error,
/// `kind` the variant's name (its `status_of`), and only `{"error"}` for a
/// request it couldn't read. Without a kind, the status says what it can.
fn error_from_answer(status: u16, body: &[u8]) -> StoreError {
    let parsed: Option<Json> = serde_json::from_slice(body).ok();
    let field = |key: &str| {
        parsed
            .as_ref()
            .and_then(|b| b.get(key))
            .and_then(Json::as_str)
            .map(str::to_string)
    };
    let message = field("error").unwrap_or_else(|| {
        let text = String::from_utf8_lossy(body);
        let text = text.trim();
        if text.is_empty() {
            format!("HTTP {status}")
        } else {
            text.chars().take(200).collect()
        }
    });
    if let Some(e) = field("kind").and_then(|kind| error_of_kind(&kind, message.clone())) {
        return e;
    }
    match status {
        401 | 403 => StoreError::Forbidden(message),
        408 | 504 => StoreError::Timeout(message),
        429 => StoreError::Throttled(message),
        502 | 503 => StoreError::Unavailable(message),
        _ => StoreError::Backend(format!("{status}: {message}")),
    }
}

/// A `store-error` by its WIT name.
fn error_of_kind(kind: &str, message: String) -> Option<StoreError> {
    Some(match kind {
        "not-claimed" => StoreError::NotClaimed(message),
        "not-indexed" => StoreError::NotIndexed(message),
        "read-only" => StoreError::ReadOnly(message),
        "schema-pending" => StoreError::SchemaPending,
        "conflict" => StoreError::Conflict(message),
        "unsatisfiable" => StoreError::Unsatisfiable(message),
        "limit-exceeded" => StoreError::LimitExceeded(message),
        "not-found" => StoreError::NotFound(message),
        "forbidden" => StoreError::Forbidden(message),
        "timeout" => StoreError::Timeout(message),
        "throttled" => StoreError::Throttled(message),
        "unavailable" => StoreError::Unavailable(message),
        "backend" => StoreError::Backend(message),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Requests: WIT in, the wire's JSON out
// ---------------------------------------------------------------------------

/// A value as a request carries it.
fn value_to_json(v: &Value) -> Result<Json, StoreError> {
    Ok(match v {
        Value::Null => Json::Null,
        Value::Text(s) => json!(s),
        Value::Integer(i) => json!(i),
        Value::Float(f) => {
            // serde_json would write `null`: a filter or a write on a
            // different value than the app gave.
            if !f.is_finite() {
                return Err(StoreError::Backend(format!(
                    "{f} can't be sent: JSON has no such number"
                )));
            }
            json!(f)
        }
        Value::Boolean(b) => json!(b),
        // The wire has no tag for it: the store reads RFC 3339 text.
        Value::Timestamp(s) => json!(s),
        Value::Decimal(s) => json!({ "$decimal": s }),
        Value::Date(s) => json!({ "$date": s }),
        Value::Uuid(s) => json!({ "$uuid": s }),
        Value::Json(s) => {
            let document: Json = serde_json::from_str(s).map_err(|e| {
                StoreError::Backend(format!("a json value that isn't a JSON document: {e}"))
            })?;
            json!({ "$json": document })
        }
        Value::Bytes(b) => json!({ "$bytes": BASE64.encode(b) }),
    })
}

fn compare_op_name(op: schema::CompareOp) -> &'static str {
    match op {
        schema::CompareOp::Eq => "eq",
        schema::CompareOp::Ne => "ne",
        schema::CompareOp::Lt => "lt",
        schema::CompareOp::Lte => "lte",
        schema::CompareOp::Gt => "gt",
        schema::CompareOp::Gte => "gte",
    }
}

/// The arena under `root` as the wire's nested filter, with the host's
/// bounds: depth ≤ 8 and ≤ 128 nodes visited (a node reached twice counts
/// twice, as the tree it becomes has it twice; a cycle runs into the depth).
fn filter_to_json(nodes: &[store::FilterNode], root: u32) -> Result<Json, StoreError> {
    fn walk(
        nodes: &[store::FilterNode],
        at: u32,
        depth: usize,
        visited: &mut usize,
    ) -> Result<Json, StoreError> {
        if depth > MAX_FILTER_DEPTH {
            return Err(StoreError::LimitExceeded(format!(
                "filter nesting deeper than {MAX_FILTER_DEPTH}"
            )));
        }
        *visited += 1;
        if *visited > MAX_FILTER_NODES {
            return Err(StoreError::LimitExceeded(format!(
                "filter has more than {MAX_FILTER_NODES} nodes"
            )));
        }
        let node = nodes
            .get(at as usize)
            .ok_or_else(|| StoreError::Backend(format!("filter node {at} out of range")))?;
        let mut children = |head: &str, of: &[u32]| -> Result<Json, StoreError> {
            let mut out = vec![json!(head)];
            for child in of {
                out.push(walk(nodes, *child, depth + 1, visited)?);
            }
            Ok(Json::Array(out))
        };
        Ok(match node {
            store::FilterNode::Compare(c) => {
                json!([compare_op_name(c.op), c.column, value_to_json(&c.value)?])
            }
            store::FilterNode::SetTest(s) => {
                let values = s.values.iter().map(value_to_json).collect::<Result<Vec<_>, _>>()?;
                json!([if s.negate { "not-in" } else { "in" }, s.column, values])
            }
            store::FilterNode::NullTest(n) => {
                let head = if n.negate { "is-not-null" } else { "is-null" };
                if n.or_empty {
                    json!([head, n.column, true])
                } else {
                    json!([head, n.column])
                }
            }
            store::FilterNode::All(of) => children("and", of)?,
            store::FilterNode::Any(of) => children("or", of)?,
            store::FilterNode::Not(child) => children("not", &[*child])?,
        })
    }
    walk(nodes, root, 0, &mut 0)
}

fn sort_to_json(sort: &[store::Sort]) -> Json {
    sort.iter()
        .map(|s| json!([s.column, if s.descending { "desc" } else { "asc" }]))
        .collect()
}

fn aggregate_fn_name(f: store::AggregateFn) -> &'static str {
    match f {
        store::AggregateFn::Count => "count",
        store::AggregateFn::Sum => "sum",
        store::AggregateFn::Avg => "avg",
        store::AggregateFn::Min => "min",
        store::AggregateFn::Max => "max",
    }
}

fn aggregates_to_json(aggregates: &[store::Aggregate]) -> Json {
    aggregates
        .iter()
        .map(|a| {
            let mut out = Map::new();
            out.insert("name".into(), json!(a.name));
            out.insert("fn".into(), json!(aggregate_fn_name(a.function)));
            // Ignored for `count`, and refused there if empty: left out.
            if !a.column.is_empty() {
                out.insert("column".into(), json!(a.column));
            }
            Json::Object(out)
        })
        .collect()
}

/// The parts a query and a collection share: `select`, `filter`, `sort`,
/// `aggregates`, each only when set.
fn list_parts(
    out: &mut Map<String, Json>,
    select: &[String],
    nodes: &[store::FilterNode],
    root: Option<u32>,
    sort: &[store::Sort],
    aggregates: &[store::Aggregate],
) -> Result<(), StoreError> {
    if !select.is_empty() {
        out.insert("select".into(), json!(select));
    }
    if let Some(root) = root {
        out.insert("filter".into(), filter_to_json(nodes, root)?);
    }
    if !sort.is_empty() {
        out.insert("sort".into(), sort_to_json(sort));
    }
    if !aggregates.is_empty() {
        out.insert("aggregates".into(), aggregates_to_json(aggregates));
    }
    Ok(())
}

/// A query as `POST …/query` takes it. `limit` always goes, `0` too (the
/// server's default is 100, and `0` asks for no rows); a page past the
/// source's bound is clamped to it, as the in-process store clamps it.
fn query_to_json(q: &store::Query) -> Result<Json, StoreError> {
    if q.collections.len() > MAX_COLLECTIONS {
        return Err(StoreError::LimitExceeded(format!(
            "{} collections exceed the maximum of {MAX_COLLECTIONS}",
            q.collections.len()
        )));
    }
    let mut out = Map::new();
    out.insert("table".into(), json!(q.table));
    list_parts(&mut out, &q.select, &q.nodes, q.root, &q.sort, &q.aggregates)?;
    out.insert("limit".into(), json!(q.limit.min(MAX_LIMIT)));
    if let Some(anchor) = &q.anchor {
        out.insert("anchor".into(), json!(anchor));
    }
    if q.total {
        out.insert("total".into(), json!(true));
    }
    if !q.collections.is_empty() {
        let collections = q
            .collections
            .iter()
            .map(|c| {
                let mut one = Map::new();
                one.insert("name".into(), json!(c.name));
                one.insert("table".into(), json!(c.table));
                one.insert("via".into(), json!(c.via));
                list_parts(&mut one, &c.select, &c.nodes, c.root, &c.sort, &c.aggregates)?;
                one.insert("limit".into(), json!(c.limit.min(MAX_COLLECTION_LIMIT)));
                Ok(Json::Object(one))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        out.insert("collections".into(), Json::Array(collections));
    }
    Ok(Json::Object(out))
}

/// A mutation's values, by column. (A column given twice is given once: the
/// last one, as the store would have applied it.)
fn row_to_json(row: &[(String, Value)]) -> Result<Json, StoreError> {
    let mut out = Map::new();
    for (column, value) in row {
        out.insert(column.clone(), value_to_json(value)?);
    }
    Ok(Json::Object(out))
}

/// A batch as `POST …/mutate` takes it.
fn mutations_to_json(batch: &[store::Mutation]) -> Result<Json, StoreError> {
    if batch.len() > MAX_MUTATIONS {
        return Err(StoreError::LimitExceeded(format!(
            "a batch is one transaction; {} mutations is past the limit of {MAX_MUTATIONS}",
            batch.len()
        )));
    }
    let mutations = batch
        .iter()
        .map(|m| {
            Ok(match m {
                store::Mutation::Insert(i) => json!({
                    "op": "insert", "table": i.table, "values": row_to_json(&i.values)?,
                }),
                store::Mutation::Patch(p) => json!({
                    "op": "patch", "table": p.table, "id": p.id, "values": row_to_json(&p.values)?,
                }),
                store::Mutation::Delete(d) => json!({
                    "op": "delete", "table": d.table, "id": d.id,
                }),
                store::Mutation::Upsert(u) => json!({
                    "op": "upsert", "table": u.table, "key": u.key_column,
                    "values": row_to_json(&u.values)?,
                }),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(json!({ "mutations": mutations }))
}

// ---------------------------------------------------------------------------
// Answers: the wire's JSON in, WIT out
// ---------------------------------------------------------------------------

/// A result cell (or a whole-result aggregate). A number with no point or
/// exponent is an `integer`, any other a `float`; a string is `text`; an
/// object with one `$`-tag is that kind; any other object or list is a json
/// cell inlined.
fn value_from_json(v: &Json) -> Value {
    match v {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Boolean(*b),
        Json::String(s) => Value::Text(s.clone()),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Integer(i),
            // (a whole number past `s64` isn't one the store writes)
            None => Value::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Json::Object(o) => tagged_from_json(o).unwrap_or_else(|| Value::Json(v.to_string())),
        Json::Array(_) => Value::Json(v.to_string()),
    }
}

fn tagged_from_json(o: &Map<String, Json>) -> Option<Value> {
    let mut entries = o.iter();
    let (Some((tag, v)), None) = (entries.next(), entries.next()) else {
        return None;
    };
    let text = || v.as_str().map(str::to_string);
    Some(match tag.as_str() {
        "$bytes" => Value::Bytes(BASE64.decode(v.as_str()?).ok()?),
        "$decimal" => Value::Decimal(text()?),
        "$date" => Value::Date(text()?),
        "$uuid" => Value::Uuid(text()?),
        "$json" => Value::Json(v.to_string()),
        _ => return None,
    })
}

fn strings_from_json(v: Option<&Json>, what: &str) -> Result<Vec<String>, String> {
    v.and_then(Json::as_array)
        .ok_or_else(|| format!("`{what}` isn't a list"))?
        .iter()
        .map(|s| {
            s.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("`{what}` isn't a list of strings"))
        })
        .collect()
}

fn rows_from_json(v: Option<&Json>) -> Result<Vec<Vec<Value>>, String> {
    v.and_then(Json::as_array)
        .ok_or("`rows` isn't a list")?
        .iter()
        .map(|row| {
            row.as_array()
                .map(|cells| cells.iter().map(value_from_json).collect())
                .ok_or_else(|| "a row isn't a list".to_string())
        })
        .collect()
}

/// `POST …/query`'s answer. Its `aggregates` are an object, which
/// fiber-server writes in name order: they're put back in the order `asked`.
fn result_from_json(
    body: &Json,
    asked: &[store::Aggregate],
) -> Result<store::QueryResult, String> {
    let position = match body.get("position") {
        None | Some(Json::Null) => 0,
        Some(p) => p
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .ok_or_else(|| format!("`position` is {p}"))?,
    };
    let total = match body.get("total") {
        None | Some(Json::Null) => None,
        Some(t) => Some(t.as_u64().ok_or_else(|| format!("`total` is {t}"))?),
    };

    let mut aggregates: Vec<(String, Value)> = match body.get("aggregates") {
        None | Some(Json::Null) => Vec::new(),
        Some(Json::Object(o)) => o
            .iter()
            .map(|(name, v)| (name.clone(), value_from_json(v)))
            .collect(),
        Some(other) => return Err(format!("`aggregates` is {other}")),
    };
    let order = |name: &str| {
        asked
            .iter()
            .position(|a| a.name == name)
            .unwrap_or(usize::MAX)
    };
    aggregates.sort_by_key(|(name, _)| order(name));

    let children = match body.get("children") {
        None | Some(Json::Null) => Vec::new(),
        Some(Json::Array(list)) => list
            .iter()
            .map(|c| {
                Ok(store::ChildRows {
                    collection: c
                        .get("collection")
                        .and_then(Json::as_str)
                        .ok_or("a child's `collection` isn't a string")?
                        .to_string(),
                    parent: c
                        .get("parent")
                        .and_then(Json::as_str)
                        .ok_or("a child's `parent` isn't a string")?
                        .to_string(),
                    columns: strings_from_json(c.get("columns"), "columns")?,
                    rows: rows_from_json(c.get("rows"))?,
                })
            })
            .collect::<Result<_, String>>()?,
        Some(other) => return Err(format!("`children` is {other}")),
    };

    Ok(store::QueryResult {
        columns: strings_from_json(body.get("columns"), "columns")?,
        rows: rows_from_json(body.get("rows"))?,
        position,
        total,
        aggregates,
        children,
    })
}

/// `POST …/mutate`'s answer.
fn ids_from_json(body: &Json) -> Result<Vec<String>, String> {
    strings_from_json(body.get("ids"), "ids")
}

/// `GET …/{source}`'s `state`: a variant's name, or `{name: payload}`.
fn state_from_json(v: &Json) -> Result<schema::State, String> {
    if let Some(name) = v.as_str() {
        return match name {
            "satisfied" => Ok(schema::State::Satisfied),
            "pending" => Ok(schema::State::Pending),
            other => Err(format!("an unknown state {other:?}")),
        };
    }
    let o = v.as_object().ok_or_else(|| format!("the state is {v}"))?;
    let text = |key: &str| {
        o.get(key)
            .map(|why| why.as_str().map(str::to_string).unwrap_or_else(|| why.to_string()))
    };
    if let Some(why) = text("unsatisfiable") {
        return Ok(schema::State::Unsatisfiable(why));
    }
    if let Some(why) = text("broken") {
        return Ok(schema::State::Broken(why));
    }
    if let Some(c) = o.get("conflict") {
        let field = |key: &str| {
            c.get(key)
                .and_then(Json::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("a conflict's `{key}` isn't a string"))
        };
        return Ok(schema::State::Conflict(schema::Conflict {
            table: field("table")?,
            column: field("column")?,
            ours: field("ours")?,
            theirs: field("theirs")?,
            holder: field("holder")?,
        }));
    }
    Err(format!("an unknown state {v}"))
}

/// `GET …/tables`: each table's name and primary key.
fn tables_from_json(body: &Json) -> Result<Vec<(String, Vec<String>)>, String> {
    body.get("tables")
        .and_then(Json::as_array)
        .ok_or("`tables` isn't a list")?
        .iter()
        .map(|t| {
            let name = t
                .get("slug")
                .and_then(Json::as_str)
                .ok_or("a table's `slug` isn't a string")?
                .to_string();
            let key = match t.get("primary_key") {
                None | Some(Json::Null) => Vec::new(),
                key => strings_from_json(key, "primary_key")?,
            };
            Ok((name, key))
        })
        .collect()
}

fn kind_from_name(name: &str) -> Option<schema::Kind> {
    use schema::Kind as K;
    Some(match name {
        "text" => K::Text,
        "integer" => K::Integer,
        "bigint" => K::Bigint,
        "decimal" => K::Decimal,
        "float" => K::Float,
        "boolean" => K::Boolean,
        "timestamp" => K::Timestamp,
        "date" => K::Date,
        "uuid" => K::Uuid,
        "json" => K::Json,
        "bytes" => K::Bytes,
        _ => return None,
    })
}

/// One table from `GET …/tables/{table}/fields`, its capabilities derived
/// as the host derives them for a SQL source (see the module's docs).
fn table_from_json(
    name: String,
    primary_key: Vec<String>,
    body: &Json,
) -> Result<schema::TableInfo, String> {
    use schema::{ColumnCapability, CompareOp, Kind};

    let columns = body
        .get("fields")
        .and_then(Json::as_array)
        .ok_or_else(|| format!("{name}: `fields` isn't a list"))?
        .iter()
        .map(|f| {
            let slug = f
                .get("slug")
                .and_then(Json::as_str)
                .ok_or_else(|| format!("{name}: a field's `slug` isn't a string"))?
                .to_string();
            let type_name = f.get("type").and_then(Json::as_str).unwrap_or_default();
            let kind = kind_from_name(type_name)
                .ok_or_else(|| format!("{name}.{slug}: an unknown type {type_name:?}"))?;
            let flag = |key: &str| f.get(key).and_then(Json::as_bool).unwrap_or(false);

            let mut capabilities = Vec::new();
            if flag("index") {
                capabilities.push(ColumnCapability::Filterable(vec![
                    CompareOp::Eq,
                    CompareOp::Ne,
                    CompareOp::Lt,
                    CompareOp::Lte,
                    CompareOp::Gt,
                    CompareOp::Gte,
                ]));
                capabilities.push(ColumnCapability::Sortable);
            }
            if matches!(kind, Kind::Integer | Kind::Bigint | Kind::Decimal | Kind::Float) {
                capabilities.push(ColumnCapability::Aggregatable);
            }
            Ok(schema::ColumnInfo {
                name: slug,
                kind,
                nullable: flag("nullable"),
                unique: flag("unique"),
                references: f
                    .get("references")
                    .and_then(Json::as_str)
                    .map(str::to_string),
                capabilities,
            })
        })
        .collect::<Result<_, String>>()?;

    let capabilities = if primary_key.is_empty() {
        Vec::new()
    } else {
        vec![schema::TableCapability::KeysetPaging]
    };
    Ok(schema::TableInfo {
        name,
        primary_key,
        capabilities,
        columns,
    })
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use schema::CompareOp;
    use store::FilterNode;

    fn query(table: &str) -> store::Query {
        store::Query {
            table: table.into(),
            nodes: vec![],
            root: None,
            select: vec![],
            sort: vec![],
            limit: 50,
            anchor: None,
            total: false,
            aggregates: vec![],
            collections: vec![],
        }
    }

    fn compare(column: &str, op: CompareOp, value: Value) -> FilterNode {
        FilterNode::Compare(store::Compare {
            column: column.into(),
            op,
            value,
        })
    }

    fn debug<T: std::fmt::Debug>(v: T) -> String {
        format!("{v:?}")
    }

    // --- values -----------------------------------------------------------

    #[test]
    fn every_value_kind_has_its_wire_form() {
        let cases = [
            (Value::Null, json!(null)),
            (Value::Text("hi".into()), json!("hi")),
            (Value::Integer(-7), json!(-7)),
            (Value::Float(2.5), json!(2.5)),
            (Value::Boolean(true), json!(true)),
            (
                Value::Timestamp("2026-01-02T03:04:05Z".into()),
                json!("2026-01-02T03:04:05Z"),
            ),
            (Value::Decimal("12.50".into()), json!({ "$decimal": "12.50" })),
            (Value::Date("2026-01-02".into()), json!({ "$date": "2026-01-02" })),
            (
                Value::Uuid("0189a1b2-0000-7000-8000-000000000001".into()),
                json!({ "$uuid": "0189a1b2-0000-7000-8000-000000000001" }),
            ),
            (
                Value::Json(r#"{"a":[1,2]}"#.into()),
                json!({ "$json": { "a": [1, 2] } }),
            ),
            (Value::Bytes(vec![0, 1, 254, 255]), json!({ "$bytes": "AAH+/w==" })),
        ];
        for (value, wire) in cases {
            assert_eq!(value_to_json(&value).unwrap(), wire, "{value:?}");
        }
    }

    #[test]
    fn integers_keep_every_digit_both_ways() {
        for i in [i64::MAX, i64::MIN, 9_007_199_254_740_993] {
            let text = serde_json::to_string(&value_to_json(&Value::Integer(i)).unwrap()).unwrap();
            assert_eq!(text, i.to_string());
            let back: Json = serde_json::from_str(&text).unwrap();
            assert_eq!(debug(value_from_json(&back)), debug(Value::Integer(i)));
        }
    }

    /// `3` is an integer and `3.0` a float, as the store wrote them.
    #[test]
    fn a_whole_float_stays_a_float() {
        let text = serde_json::to_string(&value_to_json(&Value::Float(3.0)).unwrap()).unwrap();
        assert_eq!(text, "3.0");
        let three: Json = serde_json::from_str("3").unwrap();
        let three_point: Json = serde_json::from_str("3.0").unwrap();
        assert!(matches!(value_from_json(&three), Value::Integer(3)));
        assert!(matches!(value_from_json(&three_point), Value::Float(f) if f == 3.0));
    }

    #[test]
    fn what_json_cannot_carry_is_refused_not_rounded() {
        for f in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                value_to_json(&Value::Float(f)),
                Err(StoreError::Backend(_))
            ));
        }
        assert!(matches!(
            value_to_json(&Value::Json("{not json".into())),
            Err(StoreError::Backend(_))
        ));
    }

    #[test]
    fn result_cells_read_as_the_server_writes_them() {
        let cases = [
            (json!(null), Value::Null),
            (json!("x"), Value::Text("x".into())),
            (json!(false), Value::Boolean(false)),
            (json!(1.5), Value::Float(1.5)),
            (json!({ "$bytes": "AAH+/w==" }), Value::Bytes(vec![0, 1, 254, 255])),
            (json!({ "$decimal": "1.10" }), Value::Decimal("1.10".into())),
            (json!({ "$date": "2026-01-02" }), Value::Date("2026-01-02".into())),
            (json!({ "$uuid": "u" }), Value::Uuid("u".into())),
            (json!({ "$json": [1] }), Value::Json("[1]".into())),
            // a json cell, inlined as its document
            (json!({ "a": 1 }), Value::Json(r#"{"a":1}"#.into())),
            (json!([1, "b"]), Value::Json(r#"[1,"b"]"#.into())),
            // a tag that doesn't fit its kind is a document that looks like one
            (json!({ "$bytes": 5 }), Value::Json(r#"{"$bytes":5}"#.into())),
            (
                json!({ "$bytes": "AA", "b": 1 }),
                Value::Json(r#"{"$bytes":"AA","b":1}"#.into()),
            ),
        ];
        for (wire, value) in cases {
            assert_eq!(debug(value_from_json(&wire)), debug(&value), "{wire}");
        }
    }

    // --- filters ----------------------------------------------------------

    #[test]
    fn the_arena_becomes_a_nested_filter() {
        // and(eq(status, open), or(in(kind, [a, b]), not(is-null(due))), is-not-null-or-empty(t))
        let nodes = vec![
            FilterNode::All(vec![1, 2, 6]),
            compare("status", CompareOp::Eq, Value::Text("open".into())),
            FilterNode::Any(vec![3, 4]),
            FilterNode::SetTest(store::SetTest {
                column: "kind".into(),
                values: vec![Value::Text("a".into()), Value::Integer(2)],
                negate: false,
            }),
            FilterNode::Not(5),
            FilterNode::NullTest(store::NullTest {
                column: "due".into(),
                negate: false,
                or_empty: false,
            }),
            FilterNode::NullTest(store::NullTest {
                column: "owner.name".into(),
                negate: true,
                or_empty: true,
            }),
        ];
        assert_eq!(
            filter_to_json(&nodes, 0).unwrap(),
            json!([
                "and",
                ["eq", "status", "open"],
                ["or", ["in", "kind", ["a", 2]], ["not", ["is-null", "due"]]],
                ["is-not-null", "owner.name", true]
            ])
        );
    }

    #[test]
    fn every_operator_and_the_empty_compounds() {
        for (op, name) in [
            (CompareOp::Eq, "eq"),
            (CompareOp::Ne, "ne"),
            (CompareOp::Lt, "lt"),
            (CompareOp::Lte, "lte"),
            (CompareOp::Gt, "gt"),
            (CompareOp::Gte, "gte"),
        ] {
            let nodes = vec![compare("n", op, Value::Integer(1))];
            assert_eq!(filter_to_json(&nodes, 0).unwrap(), json!([name, "n", 1]));
        }
        let nodes = vec![
            FilterNode::Any(vec![]),
            FilterNode::All(vec![]),
            FilterNode::SetTest(store::SetTest {
                column: "c".into(),
                values: vec![],
                negate: true,
            }),
        ];
        assert_eq!(filter_to_json(&nodes, 0).unwrap(), json!(["or"]));
        assert_eq!(filter_to_json(&nodes, 1).unwrap(), json!(["and"]));
        assert_eq!(filter_to_json(&nodes, 2).unwrap(), json!(["not-in", "c", []]));
    }

    #[test]
    fn a_bad_arena_fails_as_the_store_fails_it() {
        let out_of_range = vec![FilterNode::Not(9)];
        assert!(matches!(
            filter_to_json(&out_of_range, 0),
            Err(StoreError::Backend(_))
        ));
        assert!(matches!(filter_to_json(&[], 0), Err(StoreError::Backend(_))));

        let cycle = vec![FilterNode::Not(0)];
        assert!(matches!(
            filter_to_json(&cycle, 0),
            Err(StoreError::LimitExceeded(_))
        ));

        // nine deep
        let mut deep: Vec<FilterNode> = (1..=9).map(|i| FilterNode::Not(i)).collect();
        deep.push(FilterNode::All(vec![]));
        assert!(matches!(
            filter_to_json(&deep, 0),
            Err(StoreError::LimitExceeded(_))
        ));
        // eight deep is fine
        assert!(filter_to_json(&deep, 1).is_ok());

        // 129 leaves under one `and`
        let mut wide = vec![FilterNode::All((1..=129).collect())];
        wide.extend((0..129).map(|_| compare("n", CompareOp::Eq, Value::Null)));
        assert!(matches!(
            filter_to_json(&wide, 0),
            Err(StoreError::LimitExceeded(_))
        ));
    }

    // --- queries ----------------------------------------------------------

    #[test]
    fn a_bare_query_sends_its_table_and_limit() {
        assert_eq!(
            query_to_json(&query("users")).unwrap(),
            json!({ "table": "users", "limit": 50 })
        );
        // `0` asks for no rows, and goes; a page past the bound is clamped
        let mut q = query("users");
        q.limit = 0;
        assert_eq!(query_to_json(&q).unwrap()["limit"], json!(0));
        q.limit = 50_000;
        assert_eq!(query_to_json(&q).unwrap()["limit"], json!(1000));
    }

    #[test]
    fn every_part_of_a_query() {
        let q = store::Query {
            table: "task".into(),
            nodes: vec![compare(
                "due",
                CompareOp::Gte,
                Value::Date("2026-01-01".into()),
            )],
            root: Some(0),
            select: vec!["title".into(), "owner.name".into()],
            sort: vec![
                store::Sort { column: "due".into(), descending: true },
                store::Sort { column: "title".into(), descending: false },
            ],
            limit: 20,
            anchor: Some("t_9".into()),
            total: true,
            aggregates: vec![
                store::Aggregate {
                    name: "n".into(),
                    function: store::AggregateFn::Count,
                    column: String::new(),
                },
                store::Aggregate {
                    name: "spent".into(),
                    function: store::AggregateFn::Sum,
                    column: "hours".into(),
                },
            ],
            collections: vec![store::Collection {
                name: "comments".into(),
                table: "comment".into(),
                via: "task_id".into(),
                select: vec!["body".into()],
                nodes: vec![FilterNode::NullTest(store::NullTest {
                    column: "deleted".into(),
                    negate: false,
                    or_empty: false,
                })],
                root: Some(0),
                sort: vec![store::Sort { column: "at".into(), descending: false }],
                limit: 500,
                aggregates: vec![store::Aggregate {
                    name: "latest".into(),
                    function: store::AggregateFn::Max,
                    column: "at".into(),
                }],
            }],
        };
        assert_eq!(
            query_to_json(&q).unwrap(),
            json!({
                "table": "task",
                "select": ["title", "owner.name"],
                "filter": ["gte", "due", { "$date": "2026-01-01" }],
                "sort": [["due", "desc"], ["title", "asc"]],
                "aggregates": [
                    { "name": "n", "fn": "count" },
                    { "name": "spent", "fn": "sum", "column": "hours" },
                ],
                "limit": 20,
                "anchor": "t_9",
                "total": true,
                "collections": [{
                    "name": "comments",
                    "table": "comment",
                    "via": "task_id",
                    "select": ["body"],
                    "filter": ["is-null", "deleted"],
                    "sort": [["at", "asc"]],
                    "aggregates": [{ "name": "latest", "fn": "max", "column": "at" }],
                    "limit": 100,
                }],
            })
        );
    }

    #[test]
    fn every_aggregate_function() {
        for (function, name) in [
            (store::AggregateFn::Count, "count"),
            (store::AggregateFn::Sum, "sum"),
            (store::AggregateFn::Avg, "avg"),
            (store::AggregateFn::Min, "min"),
            (store::AggregateFn::Max, "max"),
        ] {
            let a = store::Aggregate { name: "a".into(), function, column: "c".into() };
            assert_eq!(aggregates_to_json(&[a])[0]["fn"], json!(name));
        }
    }

    #[test]
    fn five_collections_are_past_the_bound() {
        let mut q = query("t");
        q.collections = (0..5)
            .map(|i| store::Collection {
                name: format!("c{i}"),
                table: "u".into(),
                via: "t_id".into(),
                select: vec![],
                nodes: vec![],
                root: None,
                sort: vec![],
                limit: 1,
                aggregates: vec![],
            })
            .collect();
        assert!(matches!(query_to_json(&q), Err(StoreError::LimitExceeded(_))));
    }

    // --- mutations --------------------------------------------------------

    #[test]
    fn every_mutation_kind() {
        let batch = vec![
            store::Mutation::Insert(store::Insert {
                table: "t".into(),
                values: vec![
                    ("title".into(), Value::Text("a".into())),
                    ("blob".into(), Value::Bytes(vec![1, 2, 3])),
                    ("n".into(), Value::Integer(i64::MAX)),
                ],
            }),
            store::Mutation::Patch(store::Patch {
                table: "t".into(),
                id: "r1".into(),
                values: vec![("done".into(), Value::Boolean(true))],
            }),
            store::Mutation::Delete(store::Delete { table: "t".into(), id: "r2".into() }),
            store::Mutation::Upsert(store::Upsert {
                table: "u".into(),
                key_column: "email".into(),
                values: vec![
                    ("email".into(), Value::Text("a@b".into())),
                    ("meta".into(), Value::Json("{\"k\":true}".into())),
                ],
            }),
        ];
        let wire = mutations_to_json(&batch).unwrap();
        assert_eq!(
            wire,
            json!({ "mutations": [
                { "op": "insert", "table": "t",
                  "values": { "title": "a", "blob": { "$bytes": "AQID" }, "n": i64::MAX } },
                { "op": "patch", "table": "t", "id": "r1", "values": { "done": true } },
                { "op": "delete", "table": "t", "id": "r2" },
                { "op": "upsert", "table": "u", "key": "email",
                  "values": { "email": "a@b", "meta": { "$json": { "k": true } } } },
            ]})
        );
        // the row's columns go in the order given
        let text = serde_json::to_string(&wire).unwrap();
        assert!(text.find("\"title\"").unwrap() < text.find("\"blob\"").unwrap());
    }

    #[test]
    fn a_batch_past_the_bound_is_refused() {
        let one = store::Mutation::Delete(store::Delete { table: "t".into(), id: "r".into() });
        let batch = vec![one; MAX_MUTATIONS + 1];
        assert!(matches!(
            mutations_to_json(&batch),
            Err(StoreError::LimitExceeded(_))
        ));
    }

    // --- answers ----------------------------------------------------------

    #[test]
    fn a_result_with_everything_in_it() {
        // the server writes `aggregates` in name order
        let wire: Json = serde_json::from_str(
            r#"{"aggregates":{"a_last":2.5,"n":29,"z_first":"2026-03-21T14:30:00Z"},
                "children":[{"collection":"c","parent":"p1","columns":["id","body"],"rows":[["c1","hi"]]}],
                "columns":["id","name","data"],
                "position":40,
                "rows":[["r1","Alex",{"$bytes":"AQ=="}],["r2",null,{"k":1}]],
                "total":9007199254740993}"#,
        )
        .unwrap();
        let asked = ["z_first", "n", "a_last"].map(|name| store::Aggregate {
            name: name.into(),
            function: store::AggregateFn::Count,
            column: String::new(),
        });
        let r = result_from_json(&wire, &asked).unwrap();
        assert_eq!(r.columns, ["id", "name", "data"]);
        assert_eq!(r.position, 40);
        assert_eq!(r.total, Some(9_007_199_254_740_993));
        assert_eq!(
            debug(&r.rows),
            debug(vec![
                vec![
                    Value::Text("r1".into()),
                    Value::Text("Alex".into()),
                    Value::Bytes(vec![1]),
                ],
                vec![
                    Value::Text("r2".into()),
                    Value::Null,
                    Value::Json(r#"{"k":1}"#.into()),
                ],
            ])
        );
        assert_eq!(
            debug(&r.aggregates),
            debug(vec![
                ("z_first".to_string(), Value::Text("2026-03-21T14:30:00Z".into())),
                ("n".to_string(), Value::Integer(29)),
                ("a_last".to_string(), Value::Float(2.5)),
            ])
        );
        assert_eq!(r.children.len(), 1);
        assert_eq!(r.children[0].collection, "c");
        assert_eq!(r.children[0].parent, "p1");
        assert_eq!(r.children[0].columns, ["id", "body"]);
    }

    #[test]
    fn a_plain_result_and_a_bad_one() {
        let wire = json!({ "columns": ["id"], "rows": [], "position": 0, "total": null,
                           "aggregates": {}, "children": [] });
        let r = result_from_json(&wire, &[]).unwrap();
        assert!(r.rows.is_empty() && r.total.is_none() && r.aggregates.is_empty());

        assert!(result_from_json(&json!({ "rows": [] }), &[]).is_err());
        assert!(result_from_json(&json!({ "columns": [], "rows": [1] }), &[]).is_err());
        assert!(
            result_from_json(&json!({ "columns": [], "rows": [], "position": -1 }), &[]).is_err()
        );
    }

    #[test]
    fn a_mutate_answer_is_its_ids() {
        assert_eq!(ids_from_json(&json!({ "ids": ["a", "b"] })).unwrap(), ["a", "b"]);
        assert!(ids_from_json(&json!({ "ids": [1] })).is_err());
    }

    #[test]
    fn every_state() {
        let cases = [
            (json!("satisfied"), schema::State::Satisfied),
            (json!("pending"), schema::State::Pending),
            (json!({ "unsatisfiable": "no" }), schema::State::Unsatisfiable("no".into())),
            (json!({ "broken": "gone" }), schema::State::Broken("gone".into())),
            (
                json!({ "conflict": { "table": "t", "column": "c", "ours": "text",
                                      "theirs": "integer", "holder": "h" } }),
                schema::State::Conflict(schema::Conflict {
                    table: "t".into(),
                    column: "c".into(),
                    ours: "text".into(),
                    theirs: "integer".into(),
                    holder: "h".into(),
                }),
            ),
        ];
        for (wire, state) in cases {
            assert_eq!(debug(state_from_json(&wire).unwrap()), debug(state), "{wire}");
        }
        assert!(state_from_json(&json!("weird")).is_err());
        assert!(state_from_json(&json!(3)).is_err());
    }

    #[test]
    fn a_table_from_the_schema_routes() {
        let tables = tables_from_json(&json!({ "source": "content", "tables": [
            { "slug": "users", "primary_key": ["id"], "columns": 2 },
            { "slug": "v", "primary_key": [], "columns": 0 },
        ]}))
        .unwrap();
        assert_eq!(tables, [("users".to_string(), vec!["id".to_string()]), ("v".into(), vec![])]);

        let fields = json!({ "table": "users", "fields": [
            { "slug": "email", "type": "text", "nullable": true, "index": true,
              "unique": true, "references": null },
            { "slug": "team_id", "type": "uuid", "nullable": false, "index": false,
              "unique": false, "references": "team" },
            { "slug": "size", "type": "bigint", "nullable": true, "index": false,
              "unique": false, "references": null },
        ]});
        let t = table_from_json("users".into(), vec!["id".into()], &fields).unwrap();
        let all_ops = vec![
            CompareOp::Eq,
            CompareOp::Ne,
            CompareOp::Lt,
            CompareOp::Lte,
            CompareOp::Gt,
            CompareOp::Gte,
        ];
        assert_eq!(
            debug(&t),
            debug(schema::TableInfo {
                name: "users".into(),
                primary_key: vec!["id".into()],
                capabilities: vec![schema::TableCapability::KeysetPaging],
                columns: vec![
                    schema::ColumnInfo {
                        name: "email".into(),
                        kind: schema::Kind::Text,
                        nullable: true,
                        unique: true,
                        references: None,
                        capabilities: vec![
                            schema::ColumnCapability::Filterable(all_ops),
                            schema::ColumnCapability::Sortable,
                        ],
                    },
                    schema::ColumnInfo {
                        name: "team_id".into(),
                        kind: schema::Kind::Uuid,
                        nullable: false,
                        unique: false,
                        references: Some("team".into()),
                        capabilities: vec![],
                    },
                    schema::ColumnInfo {
                        name: "size".into(),
                        kind: schema::Kind::Bigint,
                        nullable: true,
                        unique: false,
                        references: None,
                        capabilities: vec![schema::ColumnCapability::Aggregatable],
                    },
                ],
            })
        );

        let keyless = table_from_json("v".into(), vec![], &json!({ "fields": [] })).unwrap();
        assert!(keyless.capabilities.is_empty());
        let odd = json!({ "fields": [{ "slug": "x", "type": "geometry" }] });
        assert!(table_from_json("t".into(), vec![], &odd).is_err());
    }

    // --- failures ---------------------------------------------------------

    #[test]
    fn every_kind_comes_back_as_its_variant() {
        let kinds = [
            ("not-claimed", 403),
            ("not-indexed", 400),
            ("read-only", 403),
            ("schema-pending", 503),
            ("conflict", 409),
            ("unsatisfiable", 409),
            ("limit-exceeded", 400),
            ("not-found", 404),
            ("forbidden", 403),
            ("timeout", 504),
            ("throttled", 429),
            ("unavailable", 503),
            ("backend", 502),
        ];
        for (kind, status) in kinds {
            let body = json!({ "error": "m", "kind": kind }).to_string();
            let e = error_from_answer(status, body.as_bytes());
            let expected = error_of_kind(kind, "m".into()).unwrap();
            assert_eq!(debug(&e), debug(&expected), "{kind}");
        }
        assert!(error_of_kind("new-thing", "m".into()).is_none());
    }

    #[test]
    fn without_a_kind_the_status_says_what_it_can() {
        let bad_request = error_from_answer(400, br#"{"error":"`table` is required"}"#);
        assert!(
            matches!(&bad_request, StoreError::Backend(m) if m == "400: `table` is required"),
            "{bad_request:?}"
        );
        assert!(matches!(error_from_answer(401, b""), StoreError::Forbidden(m) if m == "HTTP 401"));
        assert!(matches!(error_from_answer(429, b"slow down"), StoreError::Throttled(m) if m == "slow down"));
        assert!(matches!(error_from_answer(503, b"<html>"), StoreError::Unavailable(_)));
        assert!(matches!(error_from_answer(504, b""), StoreError::Timeout(_)));
        // an unknown kind is read as if there were none
        let e = error_from_answer(418, br#"{"error":"m","kind":"teapot"}"#);
        assert!(matches!(&e, StoreError::Backend(m) if m == "418: m"), "{e:?}");
    }

    // --- the store itself -------------------------------------------------

    #[test]
    fn urls_are_built_by_segment() {
        let store = FiberStore::new("http://fiber.localhost:8090/v1/sources/", None);
        assert_eq!(store.inner.origin, "http://fiber.localhost:8090");
        let url = store.inner.url("content", &["query"]).unwrap();
        assert_eq!(url.as_str(), "http://fiber.localhost:8090/v1/sources/content/query");
        let url = store.inner.url("content", &[]).unwrap();
        assert_eq!(url.as_str(), "http://fiber.localhost:8090/v1/sources/content");
        let url = store
            .inner
            .url("content", &["tables", "a/b?c", "fields"])
            .unwrap();
        assert_eq!(
            url.as_str(),
            "http://fiber.localhost:8090/v1/sources/content/tables/a%2Fb%3Fc/fields"
        );
        assert!(matches!(
            store.inner.url("../cloud", &[]),
            Err(StoreError::NotClaimed(_))
        ));
    }

    #[test]
    fn sources_are_identifiers() {
        use crate::Store as _;
        let store = FiberStore::new("https://example.test/v1/sources", None);
        assert!(store.has_source("content"));
        assert!(store.has_source("pages_2-x"));
        assert!(!store.has_source("../etc"));
        assert!(!store.has_source("a/b"));
        assert!(!store.has_source("2x"));
        assert!(!store.has_source(""));
        assert!(!store.has_source(&"a".repeat(65)));
    }

    #[tokio::test]
    async fn a_bad_base_is_said_by_every_call() {
        use crate::Store as _;
        let store = FiberStore::new("not a url", None);
        let e = store.describe("content").await.unwrap_err();
        assert!(matches!(e, StoreError::Unavailable(_)), "{e:?}");
    }

    /// Nothing listening: the source can't be reached, which is worth a retry.
    #[tokio::test]
    async fn an_unreachable_server_is_unavailable() {
        use crate::Store as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let store = FiberStore::new(format!("http://127.0.0.1:{port}/v1/sources"), None);
        let e = store.query("content", query("users")).await.unwrap_err();
        assert!(matches!(e, StoreError::Unavailable(_)), "{e:?}");
    }

    /// The credential's header goes with the request, asked for the base's
    /// origin; the answer's status and kind come back as the variant.
    #[tokio::test]
    async fn the_credential_goes_and_the_error_comes_back() {
        use crate::Store as _;
        use std::io::{Read as _, Write as _};

        struct Token;
        #[async_trait::async_trait]
        impl Credentials for Token {
            async fn authorization(&self, origin: &str) -> Option<String> {
                Some(format!("Bearer for {origin}"))
            }
        }

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            // headers, then the body's `content-length`
            loop {
                let n = socket.read(&mut buf).unwrap();
                seen.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&seen).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if seen.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let body = r#"{"error":"table 'nope' is not in this handle's claim","kind":"not-claimed"}"#;
            write!(
                socket,
                "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            String::from_utf8(seen).unwrap()
        });

        let store = FiberStore::new(
            format!("http://127.0.0.1:{port}/v1/sources"),
            Some(Arc::new(Token)),
        );
        let e = store.query("content", query("nope")).await.unwrap_err();
        assert!(
            matches!(&e, StoreError::NotClaimed(m) if m.contains("'nope'")),
            "{e:?}"
        );

        let request = server.join().unwrap();
        let lower = request.to_ascii_lowercase();
        assert!(request.starts_with("POST /v1/sources/content/query HTTP/1.1\r\n"), "{request}");
        assert!(
            lower.contains(&format!("authorization: bearer for http://127.0.0.1:{port}\r\n")),
            "{request}"
        );
        assert!(lower.contains("accept: application/json\r\n"), "{request}");
        assert!(lower.contains("content-type: application/json\r\n"), "{request}");
        assert!(request.ends_with(r#"{"table":"nope","limit":50}"#), "{request}");
    }

    // --- a live fiber-server ----------------------------------------------

    /// `MX_FIBER_TEST=http://fiber-server.localhost:8090/v1/sources cargo test
    /// -p meshx-runtime -- --ignored fiber`: the query-demo with the
    /// workspace fixtures (source `content`). Writes one `pages_page` row and
    /// deletes it.
    #[tokio::test]
    #[ignore = "needs a fiber-server at MX_FIBER_TEST"]
    async fn against_a_live_fiber_server() {
        use crate::Store as _;
        let base = std::env::var("MX_FIBER_TEST").expect("MX_FIBER_TEST");
        let store = FiberStore::new(base, None);

        // describe
        let d = store.describe("content").await.unwrap();
        assert!(matches!(d.state, schema::State::Satisfied), "{:?}", d.state);
        let users = d.tables.iter().find(|t| t.name == "users").expect("users");
        assert_eq!(users.primary_key, ["id"]);
        let email = users.columns.iter().find(|c| c.name == "email").expect("email");
        assert!(email.unique && matches!(email.kind, schema::Kind::Text));
        assert!(d.tables.iter().any(|t| t.name == "pages_page"));
        eprintln!("describe: {} tables", d.tables.len());

        // a query: filter, sort, total, aggregates, select
        let mut q = query("users");
        q.nodes = vec![
            FilterNode::All(vec![1, 2]),
            FilterNode::SetTest(store::SetTest {
                column: "kind".into(),
                values: vec![Value::Text("person".into()), Value::Text("service".into())],
                negate: false,
            }),
            FilterNode::Not(3),
            FilterNode::NullTest(store::NullTest {
                column: "email".into(),
                negate: false,
                or_empty: false,
            }),
        ];
        q.root = Some(0);
        q.select = vec!["name".into(), "email".into()];
        q.sort = vec![store::Sort { column: "name".into(), descending: false }];
        q.limit = 3;
        q.total = true;
        q.aggregates = vec![store::Aggregate {
            name: "n".into(),
            function: store::AggregateFn::Count,
            column: String::new(),
        }];
        let r = store.query("content", q).await.unwrap();
        assert_eq!(r.columns, ["id", "name", "email"]);
        assert!(!r.rows.is_empty() && r.rows.len() <= 3);
        let total = r.total.expect("a total");
        assert!(total >= r.rows.len() as u64);
        assert_eq!(r.aggregates.len(), 1);
        assert!(matches!(r.aggregates[0], (ref n, Value::Integer(c)) if n == "n" && c as u64 == total));
        eprintln!("query: {} of {total}, first {:?}", r.rows.len(), r.rows[0]);

        // the variants a caller acts on
        let e = store.query("content", query("nope")).await.unwrap_err();
        assert!(matches!(e, StoreError::NotClaimed(_)), "{e:?}");
        let mut q = query("projects_task_list");
        q.nodes = vec![compare("start_date", CompareOp::Eq, Value::Date("2026-01-01".into()))];
        q.root = Some(0);
        let e = store.query("content", q).await.unwrap_err();
        assert!(matches!(e, StoreError::NotIndexed(_)), "{e:?}");

        // mutate: insert, patch, read back, delete, delete again
        let ids = store
            .mutate(
                "content",
                vec![store::Mutation::Insert(store::Insert {
                    table: "pages_page".into(),
                    values: vec![
                        ("title".into(), Value::Text("fiber.rs round trip".into())),
                        ("position".into(), Value::Integer(9_999)),
                        ("is_archived".into(), Value::Boolean(false)),
                    ],
                })],
            )
            .await
            .unwrap();
        assert_eq!(ids.len(), 1);
        let id = ids[0].clone();
        let patched = store
            .mutate(
                "content",
                vec![store::Mutation::Patch(store::Patch {
                    table: "pages_page".into(),
                    id: id.clone(),
                    values: vec![("title".into(), Value::Text("patched".into()))],
                })],
            )
            .await
            .unwrap();
        assert_eq!(patched, std::slice::from_ref(&id));

        let mut q = query("pages_page");
        q.nodes = vec![compare("id", CompareOp::Eq, Value::Text(id.clone()))];
        q.root = Some(0);
        q.select = vec!["title".into(), "position".into(), "is_archived".into()];
        let r = store.query("content", q).await.unwrap();
        assert_eq!(
            debug(&r.rows),
            debug(vec![vec![
                Value::Text(id.clone()),
                Value::Text("patched".into()),
                Value::Integer(9_999),
                Value::Boolean(false),
            ]])
        );

        let delete = || {
            vec![store::Mutation::Delete(store::Delete {
                table: "pages_page".into(),
                id: id.clone(),
            })]
        };
        store.mutate("content", delete()).await.unwrap();
        let e = store.mutate("content", delete()).await.unwrap_err();
        assert!(matches!(e, StoreError::NotFound(_)), "{e:?}");
        eprintln!("mutate: inserted, patched, read and deleted {id}");
    }
}
