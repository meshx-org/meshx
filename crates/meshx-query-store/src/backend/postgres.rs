//! The Postgres profile. This is the reference behaviour;
//! it is written out here so the MySQL profile has something to differ from.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Context as _;
use deadpool_postgres::{Manager, ManagerConfig, RecyclingMethod};
use tokio_postgres::NoTls;
use tokio_postgres::types::ToSql;

use super::{Compatibility, Connection, Dialect, Engine, LIST_SEPARATOR, Pool, TextRow};
use crate::bindings::meshx::query::schema::{Kind, SourceCapability};
use crate::introspect::{
    Column, ForeignKey, Index, LEDGER_PREFIX, Schema, Table, TableKind, classify_default,
    infer_relationships, parse_metadata,
};

pub struct PostgresDialect;

impl Dialect for PostgresDialect {
    fn engine(&self) -> Engine {
        Engine::Postgres
    }

    fn quote(&self, name: &str) -> String {
        format!("\"{name}\"")
    }

    fn placeholder(&self, n: usize) -> String {
        format!("${n}")
    }

    /// Postgres indexes `text` directly, so the claim's `index` flag changes
    /// nothing here.
    fn column_type(&self, kind: Kind) -> String {
        use Kind::*;
        match kind {
            Text => "text",
            Integer => "integer",
            Bigint => "bigint",
            Decimal => "numeric",
            Float => "double precision",
            Boolean => "boolean",
            Timestamp => "timestamptz",
            Date => "date",
            Uuid => "uuid",
            Json => "jsonb",
            Bytes => "bytea",
        }
        .to_string()
    }

    fn cast(&self, expr: &str, kind: Kind) -> String {
        format!("{expr}::{}", self.column_type(kind))
    }

    fn as_text(&self, expr: &str) -> String {
        format!("{expr}::text")
    }

    fn column_text(&self, expr: &str, kind: Kind) -> String {
        match kind {
            Kind::Bytes => format!("encode({expr}, 'hex')"),
            _ => self.as_text(expr),
        }
    }

    /// Bytes arrive as hex text (`value_to_text`); `bytea` input would take
    /// `\\x…` but `decode` says what it is.
    fn bind_cast(&self, marker: &str, kind: Kind) -> String {
        match kind {
            Kind::Bytes => format!("decode({}, 'hex')", self.as_text(marker)),
            _ => self.cast(&self.as_text(marker), kind),
        }
    }

    fn concat_ws(&self, sep: &str, parts: &[String]) -> String {
        format!("concat_ws('{sep}', {})", parts.join(", "))
    }

    fn json_type(&self) -> &'static str {
        "jsonb"
    }

    fn timestamp_type(&self) -> &'static str {
        "timestamptz"
    }

    fn now(&self) -> &'static str {
        "now()"
    }

    fn platform_key_def(&self) -> &'static str {
        "text primary key default gen_random_uuid()::text"
    }

    fn create_namespace(&self, ns: &str) -> Option<String> {
        Some(format!("create schema if not exists {}", self.quote(ns)))
    }

    fn qualify(&self, ns: &str, table: &str) -> String {
        format!("{}.{}", self.quote(ns), self.quote(table))
    }

    fn upsert(&self, key: &[&str], assignments: &[String]) -> String {
        let columns: Vec<String> = key.iter().map(|k| self.quote(k)).collect();
        format!(
            "on conflict ({}) do update set {}",
            columns.join(", "),
            assignments.join(", ")
        )
    }

    fn alter_column_type(&self, column: &str, ty: &str) -> String {
        format!("alter column {column} type {ty}")
    }

    fn set_column_required(&self, column: &str, _ty: &str, default_literal: &str) -> Vec<String> {
        vec![
            format!("alter column {column} set default {default_literal}"),
            format!("alter column {column} set not null"),
        ]
    }

    fn add_foreign_key(
        &self,
        constraint: &str,
        column: &str,
        target_table: &str,
        target_column: &str,
    ) -> Vec<String> {
        vec![
            format!(
                "add constraint {constraint} foreign key ({column}) \
                 references {target_table} ({target_column}) not valid"
            ),
            format!("validate constraint {constraint}"),
        ]
    }

    fn excluded(&self, column: &str) -> String {
        format!("excluded.{}", self.quote(column))
    }

    fn transactional_ddl(&self) -> bool {
        true
    }

    fn ddl_if_not_exists(&self) -> bool {
        true
    }

    fn deferred_fk_validation(&self) -> bool {
        true
    }

    fn concurrent_index(&self) -> bool {
        true
    }

    fn returning(&self) -> bool {
        true
    }

    fn last_insert_id(&self) -> &'static str {
        "lastval()"
    }

    fn compatible(&self, live_type: &str, kind: Kind) -> Compatibility {
        use Kind::*;
        match (kind, live_type) {
            (Text, "text" | "varchar" | "bpchar") => Compatibility::Ok,
            (Integer, "int4" | "int8") => Compatibility::Ok,
            (Bigint, "int8") => Compatibility::Ok,
            (Bigint, "int4") => Compatibility::Widen("bigint".into()),
            (Decimal, "numeric") => Compatibility::Ok,
            (Float, "float8" | "float4") => Compatibility::Ok,
            (Boolean, "bool") => Compatibility::Ok,
            (Timestamp, "timestamptz" | "timestamp") => Compatibility::Ok,
            (Date, "date") => Compatibility::Ok,
            (Uuid, "uuid") => Compatibility::Ok,
            (Json, "jsonb" | "json") => Compatibility::Ok,
            (Bytes, "bytea") => Compatibility::Ok,
            _ => Compatibility::Mismatch,
        }
    }

    fn capabilities(&self) -> Vec<SourceCapability> {
        vec![
            SourceCapability::TransactionalDdl,
            SourceCapability::ConcurrentIndex,
            SourceCapability::SchemaMutable,
            SourceCapability::CrossTableJoin,
            SourceCapability::TransactionalWrite,
        ]
    }
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

/// A deadpool pool, built as wash-runtime's own `wasmcloud:postgres` plugin
/// builds its: `RecyclingMethod::Fast` (no round trip on checkout), a fixed
/// `max_size`, and the pooled client's statement cache underneath.
pub struct PostgresPool {
    pool: deadpool_postgres::Pool,
}

impl PostgresPool {
    pub fn new(url: &str, size: usize) -> anyhow::Result<Self> {
        let config: tokio_postgres::Config = url.parse().context("parse postgres url")?;
        let manager = Manager::from_config(
            config,
            NoTls,
            ManagerConfig {
                recycling_method: RecyclingMethod::Fast,
            },
        );
        let pool = deadpool_postgres::Pool::builder(manager)
            .max_size(size.max(1))
            .build()
            .context("build postgres pool")?;
        Ok(Self { pool })
    }
}

#[async_trait::async_trait]
impl Pool for PostgresPool {
    async fn acquire(&self) -> anyhow::Result<Box<dyn Connection>> {
        let client = self
            .pool
            .get()
            .await
            .context("acquire postgres connection")?;
        Ok(Box::new(PostgresConnection { client }))
    }
}

/// One pooled connection; returns to the pool on drop. Every statement goes
/// through the connection's prepared-statement cache: the store's SQL is
/// deterministic per query shape, so a shape is parsed and planned once per
/// connection.
pub struct PostgresConnection {
    client: deadpool_postgres::Object,
}

/// `&[Option<&str>]` as the borrowed slice tokio-postgres wants. Every
/// parameter is text; the SQL casts it to the claimed type.
fn as_sql_params<'a>(params: &'a [Option<&'a str>]) -> Vec<&'a (dyn ToSql + Sync)> {
    params.iter().map(|p| p as &(dyn ToSql + Sync)).collect()
}

fn to_text_rows(rows: &[tokio_postgres::Row]) -> anyhow::Result<Vec<TextRow>> {
    let Some(first) = rows.first() else {
        return Ok(Vec::new());
    };
    let names: Arc<[String]> = first
        .columns()
        .iter()
        .map(|c| c.name().to_string())
        .collect();
    rows.iter()
        .map(|row| {
            let values = (0..row.len())
                .map(|i| {
                    // Every column the store selects is cast to text in SQL
                    // (`project` emits `…::text as cN`), so a decode failure
                    // here means a query forgot its cast — surface it loudly
                    // rather than silently dropping the column.
                    row.try_get::<_, Option<String>>(i).with_context(|| {
                        format!(
                            "column '{}' is not text; the query must cast it",
                            row.columns()[i].name()
                        )
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            Ok(TextRow::new(names.clone(), values))
        })
        .collect()
}

/// Render a driver error as `SQLSTATE: message`.
///
/// The store surfaces this verbatim to guests (`/boundary` shows e.g.
/// `23503: … violates foreign key constraint`), so the code has to survive the
/// crossing into `anyhow`. The MySQL profile does the same with its own codes.
fn db_error(e: tokio_postgres::Error) -> anyhow::Error {
    match e.as_db_error() {
        Some(d) => anyhow::anyhow!("{}: {}", d.code().code(), d.message()),
        None => anyhow::anyhow!("{e}"),
    }
}

#[async_trait::async_trait]
impl Connection for PostgresConnection {
    async fn execute(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<u64> {
        let statement = self.client.prepare_cached(sql).await.map_err(db_error)?;
        self.client
            .execute(&statement, &as_sql_params(params))
            .await
            .map_err(db_error)
    }

    async fn query(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<Vec<TextRow>> {
        let statement = self.client.prepare_cached(sql).await.map_err(db_error)?;
        let rows = self
            .client
            .query(&statement, &as_sql_params(params))
            .await
            .map_err(db_error)?;
        to_text_rows(&rows)
    }

    async fn batch(&mut self, sql: &str) -> anyhow::Result<()> {
        self.client.batch_execute(sql).await.map_err(db_error)
    }

    async fn begin(&mut self) -> anyhow::Result<()> {
        self.batch("begin").await
    }

    async fn commit(&mut self) -> anyhow::Result<()> {
        self.batch("commit").await
    }

    async fn rollback(&mut self) -> anyhow::Result<()> {
        self.batch("rollback").await
    }

    /// Session-scoped rather than `pg_advisory_xact_lock`, so both profiles
    /// have the same acquire/release shape (MySQL's `get_lock` is session
    /// scoped and has no transaction-bound form).
    async fn lock(&mut self, key: &str) -> anyhow::Result<()> {
        self.client
            .execute("select pg_advisory_lock(hashtext($1))", &[&key])
            .await
            .context("acquire reconcile lock")?;
        Ok(())
    }

    async fn unlock(&mut self, key: &str) -> anyhow::Result<()> {
        self.client
            .execute("select pg_advisory_unlock(hashtext($1))", &[&key])
            .await
            .context("release reconcile lock")?;
        Ok(())
    }

    async fn introspect(&mut self, namespace: &str) -> anyhow::Result<Schema> {
        introspect(&self.client, namespace).await
    }
}

// ---------------------------------------------------------------------------
// Live-schema introspection (every pass starts here)
// ---------------------------------------------------------------------------
//
// Lifted from `meshx-org/fiber` `crates/schema-provider` (commit 4a5f326,
// Apache-2.0) and adapted: parameterized by schema instead of hard-wired to
// `public`, moved from `information_schema` to `pg_catalog` so one query covers
// a table's columns, defaults and comments, and extended with indexes and
// foreign keys (composite-safe, via `pg_constraint`). Column sets come back as
// a delimited string rather than a `text[]` so the row is plain text, which is
// what both backend profiles produce.

// The relkinds we read: ordinary and partitioned tables, materialized views,
// views and foreign tables. `m` counts as *stored* — it is derived, but
// it has its own bytes; `v` and `f` are engine-virtual.
const TABLES: &str = "select c.relname, coalesce(obj_description(c.oid, 'pg_class'), ''), \
            c.relkind::text \
     from pg_class c join pg_namespace n on n.oid = c.relnamespace \
     where n.nspname = $1 and c.relkind in ('r', 'p', 'm', 'v', 'f') \
       and c.relname not like '\\_meshx%' \
     order by c.relname";

const COLUMNS: &str = "select c.relname, a.attname, t.typname, format_type(a.atttypid, a.atttypmod), \
            (not a.attnotnull)::text, pg_get_expr(d.adbin, d.adrelid), \
            coalesce(col_description(a.attrelid, a.attnum), '') \
     from pg_attribute a \
     join pg_class c on c.oid = a.attrelid \
     join pg_namespace n on n.oid = c.relnamespace \
     join pg_type t on t.oid = a.atttypid \
     left join pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum \
     where n.nspname = $1 and c.relkind in ('r', 'p', 'm', 'v', 'f') \
       and c.relname not like '\\_meshx%' \
       and a.attnum > 0 and not a.attisdropped \
     order by c.relname, a.attnum";

const INDEXES: &str = "select c.relname, i.relname, ix.indisunique::text, ix.indisprimary::text, \
            ix.indisvalid::text, pg_get_indexdef(ix.indexrelid), \
            array_to_string(array(select a.attname from unnest(ix.indkey) with ordinality k(attnum, ord) \
                  join pg_attribute a on a.attrelid = ix.indrelid and a.attnum = k.attnum \
                  order by k.ord), ',') \
     from pg_index ix \
     join pg_class c on c.oid = ix.indrelid \
     join pg_class i on i.oid = ix.indexrelid \
     join pg_namespace n on n.oid = c.relnamespace \
     where n.nspname = $1 and c.relname not like '\\_meshx%' \
     order by c.relname, i.relname";

const FOREIGN_KEYS: &str = "select con.conname, c.relname, \
            array_to_string(array(select a.attname from unnest(con.conkey) with ordinality k(attnum, ord) \
                  join pg_attribute a on a.attrelid = con.conrelid and a.attnum = k.attnum \
                  order by k.ord), ','), \
            rc.relname, \
            array_to_string(array(select a.attname from unnest(con.confkey) with ordinality k(attnum, ord) \
                  join pg_attribute a on a.attrelid = con.confrelid and a.attnum = k.attnum \
                  order by k.ord), ',') \
     from pg_constraint con \
     join pg_class c on c.oid = con.conrelid \
     join pg_class rc on rc.oid = con.confrelid \
     join pg_namespace n on n.oid = c.relnamespace \
     where con.contype = 'f' and n.nspname = $1 and c.relname not like '\\_meshx%' \
     order by c.relname, con.conname";

/// Read the live schema of one Postgres schema. Ledger tables are excluded.
async fn introspect(client: &tokio_postgres::Client, namespace: &str) -> anyhow::Result<Schema> {
    debug_assert_eq!(LEDGER_PREFIX, "_meshx", "catalog filters inline the prefix");
    debug_assert_eq!(LIST_SEPARATOR, ',', "array_to_string inlines the separator");
    let mut tables: BTreeMap<String, Table> = BTreeMap::new();

    for row in to_text_rows(&client.query(TABLES, &[&namespace]).await?)? {
        let name = row.text(0)?.to_string();
        tables.insert(
            name.clone(),
            Table {
                name,
                kind: match row.text(2)? {
                    "v" => TableKind::View,
                    "f" => TableKind::Foreign,
                    _ => TableKind::Base,
                },
                metadata: parse_metadata(row.at(1).unwrap_or_default()),
                ..Default::default()
            },
        );
    }

    for row in to_text_rows(&client.query(COLUMNS, &[&namespace]).await?)? {
        let Some(table) = tables.get_mut(row.text(0)?) else {
            continue;
        };
        let default = row.at(5).map(str::to_string);
        let name = row.text(1)?.to_string();
        table.columns.insert(
            name.clone(),
            Column {
                name,
                udt: row.text(2)?.to_string(),
                sql_type: row.text(3)?.to_string(),
                nullable: row.text(4)? == "true",
                default_kind: default.as_deref().map(classify_default),
                default,
                metadata: parse_metadata(row.at(6).unwrap_or_default()),
            },
        );
    }

    for row in to_text_rows(&client.query(INDEXES, &[&namespace]).await?)? {
        let Some(table) = tables.get_mut(row.text(0)?) else {
            continue;
        };
        let index = Index {
            name: row.text(1)?.to_string(),
            unique: row.text(2)? == "true",
            primary: row.text(3)? == "true",
            valid: row.text(4)? == "true",
            definition: row.at(5).unwrap_or_default().to_string(),
            columns: row.list(6),
        };
        if index.primary {
            table.primary_key = index.columns.clone();
        }
        if index.unique && index.valid {
            table.unique_sets.push(index.columns.clone());
        }
        table.indexes.push(index);
    }

    for row in to_text_rows(&client.query(FOREIGN_KEYS, &[&namespace]).await?)? {
        let Some(table) = tables.get_mut(row.text(1)?) else {
            continue;
        };
        table.foreign_keys.push(ForeignKey {
            name: row.text(0)?.to_string(),
            columns: row.list(2),
            ref_table: row.text(3)?.to_string(),
            ref_columns: row.list(4),
        });
    }

    let relationships = infer_relationships(&tables);
    Ok(Schema {
        tables,
        relationships,
    })
}
