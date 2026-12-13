//! The test double for a `Provider` over a small, **mutable**
//! Stripe-shaped HTTP upstream that runs in-process on hyper.
//!
//! In production a provider is an adapter *component* (`adapter.rs`); host-side
//! Rust is not something a tenant can write, so this exists only so the tests
//! can drive a virtual source without a wasm guest. The upstream records every
//! request it serves and can be changed between passes (rows inserted, updated,
//! deleted), which is what a test playing the syncer service needs.
//!
//! Wire shape:
//! - `GET /schema` → `{"tables":[{name,key,watermark,tracks_deletions,columns:[{name,kind,filterable,sortable}]}]}`
//! - `GET /{table}?{col}={v}&{col}[{op}]={v}&limit=N&starting_after=KEY` → `{"items":[...],"has_more":bool}`
//!   (rows in `created` order; a comma-joined value is an `in`)
//! - `GET /{table}/changes?since=W&limit=N` → `{"keys":[...],"next":null}`
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, bail};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use meshx_query_store::backend::provider::{Provided, Provider};
use meshx_query_store::bindings::meshx::query::schema::{
    ColumnCapability, ColumnInfo, CompareOp, Kind, TableCapability, TableInfo, Value,
};
use meshx_query_store::bindings::meshx::query::store::{
    FilterNode, Query, QueryResult, StoreError,
};
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// The upstream
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Charge {
    pub id: String,
    pub amount: i64,
    pub status: String,
    pub created: i64,
}

#[derive(Default)]
struct Dataset {
    rows: Vec<Charge>,
    /// (key, watermark value at deletion), for `/changes`.
    deleted: Vec<(String, i64)>,
    /// Every request path served, in order.
    seen: Vec<String>,
}

/// A running upstream and a handle to change its data.
#[derive(Clone)]
pub struct Upstream {
    pub base: String,
    data: Arc<Mutex<Dataset>>,
}

impl Upstream {
    /// Start with the three canonical charges.
    pub async fn start() -> Self {
        let data = Arc::new(Mutex::new(Dataset {
            rows: vec![
                charge("ch_1", 1200, "paid", 100),
                charge("ch_2", 3400, "pending", 200),
                charge("ch_3", 5600, "paid", 300),
            ],
            ..Default::default()
        }));
        let listener = TcpListener::bind::<SocketAddr>("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = data.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let served = served.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let served = served.clone();
                        async move {
                            let body = serve(&served, req.uri().path(), req.uri().query());
                            Ok::<_, std::convert::Infallible>(Response::new(Full::new(
                                Bytes::from(body),
                            )))
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Self { base, data }
    }

    pub fn seen(&self) -> Vec<String> {
        self.data.lock().unwrap().seen.clone()
    }

    pub fn clear_seen(&self) {
        self.data.lock().unwrap().seen.clear();
    }

    pub fn rows(&self) -> Vec<Charge> {
        self.data.lock().unwrap().rows.clone()
    }

    pub fn insert(&self, c: Charge) {
        self.data.lock().unwrap().rows.push(c);
    }

    /// Change a row in place; `created` is the watermark, so bumping it is
    /// what makes an incremental pass see the change.
    pub fn update(&self, id: &str, f: impl FnOnce(&mut Charge)) {
        let mut d = self.data.lock().unwrap();
        let row = d.rows.iter_mut().find(|r| r.id == id).expect("row exists");
        f(row);
    }

    /// Delete a row; the deletion is reported by `/changes` with a watermark
    /// just past the current maximum, so a syncer at that maximum sees it.
    pub fn delete(&self, id: &str) {
        let mut d = self.data.lock().unwrap();
        let at = d.rows.iter().map(|r| r.created).max().unwrap_or(0) + 1;
        d.rows.retain(|r| r.id != id);
        d.deleted.push((id.to_string(), at));
    }
}

pub fn charge(id: &str, amount: i64, status: &str, created: i64) -> Charge {
    Charge {
        id: id.into(),
        amount,
        status: status.into(),
        created,
    }
}

const SCHEMA_JSON: &str = r#"{"tables":[{
  "name":"charge","key":"id","watermark":"created","tracks_deletions":true,"columns":[
    {"name":"amount","kind":"bigint","filterable":[],"sortable":false},
    {"name":"status","kind":"text","filterable":["eq"],"sortable":false},
    {"name":"created","kind":"bigint","filterable":["gt","gte","lte"],"sortable":true}
  ]}]}"#;

fn serve(data: &Mutex<Dataset>, path: &str, query: Option<&str>) -> String {
    let mut d = data.lock().unwrap();
    d.seen.push(match query {
        Some(q) => format!("{path}?{q}"),
        None => path.to_string(),
    });
    let params: BTreeMap<String, String> = query
        .unwrap_or("")
        .split('&')
        .filter(|kv| !kv.is_empty())
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (decode(k), decode(v))))
        .collect();
    match path {
        "/schema" => SCHEMA_JSON.to_string(),
        "/charge/changes" => {
            let since: i64 = params
                .get("since")
                .and_then(|s| s.parse().ok())
                .unwrap_or(i64::MIN);
            let keys: Vec<String> = d
                .deleted
                .iter()
                .filter(|(_, at)| *at > since)
                .map(|(k, _)| format!("\"{k}\""))
                .collect();
            format!(r#"{{"keys":[{}],"next":null}}"#, keys.join(","))
        }
        "/charge" => {
            let mut rows: Vec<&Charge> = d.rows.iter().collect();
            rows.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));
            let want_status = params.get("status");
            let ids: Option<Vec<&str>> = params.get("id").map(|s| s.split(',').collect());
            let created_gt: Option<i64> = params.get("created[gt]").and_then(|s| s.parse().ok());
            let created_gte: Option<i64> = params.get("created[gte]").and_then(|s| s.parse().ok());
            let created_lte: Option<i64> = params.get("created[lte]").and_then(|s| s.parse().ok());
            let limit: usize = params
                .get("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(10);
            let after = params.get("starting_after");
            // The store's anchor semantics: the page starts *at* the anchor row.
            let matching: Vec<&Charge> = rows
                .into_iter()
                .filter(|r| want_status.is_none_or(|w| *w == r.status))
                .filter(|r| {
                    ids.as_ref()
                        .is_none_or(|ids| ids.iter().any(|i| *i == r.id))
                })
                .filter(|r| created_gt.is_none_or(|v| r.created > v))
                .filter(|r| created_gte.is_none_or(|v| r.created >= v))
                .filter(|r| created_lte.is_none_or(|v| r.created <= v))
                .skip_while(|r| after.is_some_and(|a| *a != r.id))
                .collect();
            let items: Vec<String> = matching
                .iter()
                .take(limit)
                .map(|r| {
                    format!(
                        r#"{{"id":"{}","amount":{},"status":"{}","created":{}}}"#,
                        r.id, r.amount, r.status, r.created
                    )
                })
                .collect();
            format!(
                r#"{{"items":[{}],"has_more":{}}}"#,
                items.join(","),
                matching.len() > limit
            )
        }
        _ => r#"{"error":"not found"}"#.to_string(),
    }
}

fn decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = &s[i + 1..i + 3];
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// The provider over it
// ---------------------------------------------------------------------------

/// A `Provider` over the upstream above — the shape an adapter component
/// would have, minus the sandbox.
pub struct HttpProvider {
    label: String,
    base: String,
}

impl HttpProvider {
    pub fn new(label: impl Into<String>, base: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            base: base.into(),
        }
    }

    async fn get(&self, path_and_query: &str) -> anyhow::Result<serde_json::Value> {
        let url = format!("{}{path_and_query}", self.base);
        let uri: hyper::Uri = url.parse().context("parse upstream url")?;
        let host = uri.host().context("no host")?.to_string();
        let port = uri.port_u16().unwrap_or(80);
        let stream = tokio::net::TcpStream::connect((host.as_str(), port))
            .await
            .with_context(|| format!("connect to {host}:{port}"))?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .context("http handshake")?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .uri(
                uri.path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/")
                    .to_string(),
            )
            .header(hyper::header::HOST, host)
            .body(String::new())?;
        let res = sender.send_request(req).await.context("send request")?;
        if !res.status().is_success() {
            bail!("upstream returned {}", res.status());
        }
        let body = res.collect().await.context("read body")?.to_bytes();
        serde_json::from_slice(&body).context("upstream returned invalid JSON")
    }
}

fn parse_kind(s: &str) -> Kind {
    match s {
        "integer" => Kind::Integer,
        "bigint" => Kind::Bigint,
        "float" => Kind::Float,
        "boolean" => Kind::Boolean,
        "timestamp" => Kind::Timestamp,
        _ => Kind::Text,
    }
}

fn parse_op(s: &str) -> Option<CompareOp> {
    Some(match s {
        "eq" => CompareOp::Eq,
        "ne" => CompareOp::Ne,
        "lt" => CompareOp::Lt,
        "lte" => CompareOp::Lte,
        "gt" => CompareOp::Gt,
        "gte" => CompareOp::Gte,
        _ => return None,
    })
}

fn op_name(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Eq => "eq",
        CompareOp::Ne => "ne",
        CompareOp::Lt => "lt",
        CompareOp::Lte => "lte",
        CompareOp::Gt => "gt",
        CompareOp::Gte => "gte",
    }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Text(s)
        | Value::Timestamp(s)
        | Value::Decimal(s)
        | Value::Date(s)
        | Value::Uuid(s)
        | Value::Json(s) => s.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Bytes(b) => b.iter().map(|x| format!("{x:02x}")).collect(),
        Value::Null => String::new(),
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b',' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[async_trait::async_trait]
impl Provider for HttpProvider {
    fn label(&self) -> &str {
        &self.label
    }

    async fn describe(&self) -> anyhow::Result<Vec<Provided>> {
        let json = self.get("/schema").await?;
        let mut tables = Vec::new();
        for t in json["tables"].as_array().cloned().unwrap_or_default() {
            let columns = t["columns"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|c| {
                    let filterable: Vec<CompareOp> = c["filterable"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|o| o.as_str().and_then(parse_op))
                        .collect();
                    let mut capabilities = Vec::new();
                    if !filterable.is_empty() {
                        capabilities.push(ColumnCapability::Filterable(filterable));
                    }
                    if c["sortable"].as_bool().unwrap_or(false) {
                        capabilities.push(ColumnCapability::Sortable);
                    }
                    ColumnInfo {
                        name: c["name"].as_str().unwrap_or_default().to_string(),
                        kind: parse_kind(c["kind"].as_str().unwrap_or("text")),
                        nullable: true,
                        unique: false,
                        references: None,
                        capabilities,
                    }
                })
                .collect();
            tables.push(Provided {
                table: TableInfo {
                    name: t["name"].as_str().unwrap_or_default().to_string(),
                    primary_key: vec![t["key"].as_str().unwrap_or("id").to_string()],
                    capabilities: vec![TableCapability::KeysetPaging],
                    columns,
                },
                watermark: t["watermark"].as_str().map(str::to_string),
                tracks_deletions: t["tracks_deletions"].as_bool().unwrap_or(false),
            });
        }
        Ok(tables)
    }

    async fn query(&self, q: &Query) -> Result<QueryResult, StoreError> {
        // One request. Every filter leaf becomes a query parameter; the store
        // has already refused anything this upstream cannot express.
        let mut params: BTreeMap<String, String> = BTreeMap::new();
        for node in &q.nodes {
            match node {
                FilterNode::Compare(c) => {
                    let key = if c.op == CompareOp::Eq {
                        c.column.clone()
                    } else {
                        format!("{}[{}]", c.column, op_name(c.op))
                    };
                    params.insert(key, value_text(&c.value));
                }
                FilterNode::SetTest(t) if !t.negate => {
                    params.insert(
                        t.column.clone(),
                        t.values
                            .iter()
                            .map(value_text)
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                }
                other => {
                    return Err(StoreError::Backend(format!(
                        "test upstream cannot express {other:?}"
                    )));
                }
            }
        }
        params.insert("limit".into(), q.limit.to_string());
        if let Some(anchor) = &q.anchor {
            params.insert("starting_after".into(), anchor.clone());
        }
        let query_string = params
            .iter()
            .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let json = self
            .get(&format!("/{}?{query_string}", q.table))
            .await
            .map_err(|e| StoreError::Backend(format!("upstream request failed: {e:#}")))?;

        // Column-major, `id` first: the Stripe-shaped upstream always sends
        // the same fields for one table.
        let columns: Vec<String> = ["id", "amount", "status", "created"]
            .map(String::from)
            .to_vec();
        let mut rows = Vec::new();
        for item in json["items"].as_array().cloned().unwrap_or_default() {
            let row = columns
                .iter()
                .map(|name| match item.get(name) {
                    None | Some(serde_json::Value::Null) => Value::Null,
                    Some(serde_json::Value::Number(n)) => n
                        .as_i64()
                        .map(Value::Integer)
                        .or_else(|| n.as_f64().map(Value::Float))
                        .unwrap_or(Value::Null),
                    Some(serde_json::Value::Bool(b)) => Value::Boolean(*b),
                    Some(serde_json::Value::String(s)) => Value::Text(s.clone()),
                    Some(other) => Value::Text(other.to_string()),
                })
                .collect();
            rows.push(row);
        }
        Ok(QueryResult {
            columns,
            rows,
            position: 0,
            total: None,
            aggregates: Vec::new(),
            children: Vec::new(),
        })
    }
}
