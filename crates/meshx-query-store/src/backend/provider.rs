//! Provider-backed sources: an external system reached through an
//! **adapter**, a component exporting `meshx:query/provider`.
//!
//! The SQL profiles receive SQL text; a provider receives the **query AST
//! itself**, already checked against the consumer's claim. One provider serves
//! both materializations: in virtual mode the store forwards each guest query
//! to it; in stored mode a syncer service in the adapter's workload calls the
//! same export and writes the rows into a SQL source with `upsert`, which is
//! not the store's business — this trait only ever sees virtual mode.
//!
//! The trait is implemented by [`crate::adapter::ComponentProvider`]
//! — the real thing, a wasm component instantiated per call — and by test
//! doubles. Nothing tenant-facing is host-side Rust.
//!
//! What a provider-backed source does *not* have, and why:
//!
//! - **No DDL.** The upstream owns the shape: `describe` is read once
//!   at bind and a claim is satisfied or unsatisfiable purely by matching.
//! - **No ledger**: the platform created nothing there.
//! - **No writes through the claim.** A batch cannot be atomic across the
//!   adapter boundary.

pub use crate::adapter::bindings::exports::meshx::query::provider::Provided;
use crate::bindings::meshx::query::schema::{ColumnCapability, ColumnInfo, CompareOp};
use crate::bindings::meshx::query::store::{Query, QueryResult, StoreError};

/// The column every provider-backed table exposes for the upstream's key:
/// an alias of `provided-table.key` in virtual mode, a `unique`
/// text column the syncer writes in stored mode.
pub const EXTERNAL_ID: &str = "external_id";

/// A source whose queries are answered by an adapter rather than an engine.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    /// For diagnostics and logs only. MUST NOT reach a guest.
    fn label(&self) -> &str;

    /// The shape the upstream exposes. Read once at bind.
    async fn describe(&self) -> anyhow::Result<Vec<Provided>>;

    /// One query, one upstream request. The query has been checked against the
    /// claim and against `describe`; the provider MUST refuse anything it did
    /// not promise rather than answer approximately.
    async fn query(&self, q: &Query) -> Result<QueryResult, StoreError>;
}

pub fn find_table<'a>(tables: &'a [Provided], name: &str) -> Option<&'a Provided> {
    tables.iter().find(|t| t.table.name == name)
}

/// The upstream's row identity: `table-info.primary-key`, which a provider
/// gives as one column.
pub fn key_of(table: &Provided) -> &str {
    table
        .table
        .primary_key
        .first()
        .map(String::as_str)
        .unwrap_or("id")
}

pub fn find_column<'a>(table: &'a Provided, name: &str) -> Option<&'a ColumnInfo> {
    table.table.columns.iter().find(|c| c.name == name)
}

/// The operators a provided column accepts, from its `filterable` capability;
/// empty when it lists none.
pub fn filterable(c: &ColumnInfo) -> Vec<CompareOp> {
    c.capabilities
        .iter()
        .find_map(|cap| match cap {
            ColumnCapability::Filterable(ops) => Some(ops.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn sortable(c: &ColumnInfo) -> bool {
    c.capabilities
        .iter()
        .any(|cap| matches!(cap, ColumnCapability::Sortable))
}

/// Which operators the upstream accepts on its key. A row identity can always
/// be looked up by equality — that is what "by id" means — plus whatever the
/// key's own column entry lists, when the key is also a listed column.
pub fn key_filterable(table: &Provided) -> Vec<CompareOp> {
    let mut ops = vec![CompareOp::Eq];
    if let Some(c) = find_column(table, key_of(table)) {
        for op in filterable(c) {
            if !ops.contains(&op) {
                ops.push(op);
            }
        }
    }
    ops
}

pub fn key_sortable(table: &Provided) -> bool {
    find_column(table, key_of(table)).is_some_and(sortable)
}

/// The key's column capabilities as a consumer's `describe` reports them.
pub fn key_capabilities(table: &Provided) -> Vec<ColumnCapability> {
    let mut caps = vec![ColumnCapability::Filterable(key_filterable(table))];
    if key_sortable(table) {
        caps.push(ColumnCapability::Sortable);
    }
    caps
}
