//! The SQLite profile: the third engine, and the one with no
//! server. A source is a file; the org namespace is SQLite's `main` schema of
//! that file, so one file is one source and nothing is shared between two.
//!
//! What differs from the two servers, and how the store keeps it inside the
//! capability model rather than letting it reach a guest:
//!
//! | Concern                     | SQLite                                        | Here                                                     |
//! | --------------------------- | --------------------------------------------- | -------------------------------------------------------- |
//! | schema / namespace          | `main` (or an attached database)              | `qualify` writes `"main"."t"`; `create_namespace` is none |
//! | types                       | affinities, not types                         | declared as `text`/`integer`/`numeric`/`real`/`blob`     |
//! | `integer` vs `bigint`       | every integer is 64-bit                       | both are `integer`; nothing ever widens                  |
//! | booleans                    | `0` / `1`                                     | bound and read through a `case`, so `true` is `1`        |
//! | `alter column … not null`   | not expressible                               | `can_require_existing_column` is false → unsatisfiable   |
//! | foreign keys on a live table| only at `create table`                        | `add_foreign_key` emits nothing; `references` is claim-checked, not engine-enforced |
//! | `create index` syntax       | the schema qualifies the **index**, not the table | `create_index_sql`                                    |
//! | reconcile lock              | no advisory locks                             | an in-process mutex per (file, key); one edge per file   |
//! | DDL in a transaction        | yes                                           | `transactional-ddl` is reported                          |
//! | driver                      | async (sqlx-sqlite)                           | pool + async queries, no `spawn_blocking`                |
//!
//! Intended for the mock edge, a single-node install and tests without
//! Docker: it is a real backend the conformance suites run against, not a
//! stub, but it is not where a multi-node edge should keep tenant data.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context as _, bail};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::{AssertSqlSafe, Column as _, Row as _, TypeInfo as _, ValueRef as _};

use super::{Compatibility, Connection, Dialect, Engine, INDEXED_TEXT_WIDTH, TextRow, ident_ok};
use crate::bindings::meshx::query::schema::{Kind, SourceCapability};
use crate::introspect::{
    Column, ForeignKey, Index, LEDGER_PREFIX, Schema, Table, TableKind, classify_default,
    infer_relationships,
};

// ---------------------------------------------------------------------------
// Dialect
// ---------------------------------------------------------------------------

pub struct SqliteDialect;

impl Dialect for SqliteDialect {
    fn engine(&self) -> Engine {
        Engine::Sqlite
    }

    fn quote(&self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    fn placeholder(&self, _n: usize) -> String {
        "?".to_string()
    }

    /// Declared types chosen for their affinity: `numeric` keeps a decimal's
    /// digits when they fit, `real` is a float, `integer` is 64-bit for both
    /// integral kinds, and everything textual is `text`.
    fn column_type(&self, kind: Kind) -> String {
        use Kind::*;
        match kind {
            Text | Timestamp | Date | Uuid | Json => "text",
            Integer | Bigint | Boolean => "integer",
            Decimal => "numeric",
            Float => "real",
            Bytes => "blob",
        }
        .to_string()
    }

    fn cast(&self, expr: &str, kind: Kind) -> String {
        use Kind::*;
        match kind {
            Integer | Bigint => format!("cast({expr} as integer)"),
            Decimal | Float => format!("cast({expr} as real)"),
            // Text `true`/`false` from `value_to_text`, or a `1`/`0` already.
            Boolean => format!("(case when {expr} in ('1', 'true', 't') then 1 else 0 end)"),
            Bytes => format!("cast({expr} as blob)"),
            Text | Timestamp | Date | Uuid | Json => format!("cast({expr} as text)"),
        }
    }

    /// Parameters arrive as text (`value_to_text`); SQLite compares text with
    /// text unless told otherwise, so numeric kinds are cast and bytes are
    /// decoded from the hex they travel as.
    fn bind_cast(&self, marker: &str, kind: Kind) -> String {
        use Kind::*;
        match kind {
            Text | Timestamp | Date | Uuid | Json => marker.to_string(),
            Bytes => format!("unhex({marker})"),
            _ => self.cast(marker, kind),
        }
    }

    fn as_text(&self, expr: &str) -> String {
        format!("cast({expr} as text)")
    }

    fn column_text(&self, expr: &str, kind: Kind) -> String {
        match kind {
            Kind::Bytes => format!("hex({expr})"),
            _ => self.as_text(expr),
        }
    }

    fn concat_ws(&self, sep: &str, parts: &[String]) -> String {
        let sep = format!("'{}'", sep.replace('\'', "''"));
        format!("({})", parts.join(&format!(" || {sep} || ")))
    }

    fn json_type(&self) -> &'static str {
        "text"
    }

    fn timestamp_type(&self) -> &'static str {
        "text"
    }

    fn now(&self) -> &'static str {
        "current_timestamp"
    }

    /// The host generates platform ids itself; the default is for rows that
    /// arrive through `sqlite3` rather than the store.
    fn platform_key_def(&self) -> &'static str {
        "text not null primary key default (lower(hex(randomblob(16))))"
    }

    /// `main` always exists: the file is the namespace.
    fn create_namespace(&self, _ns: &str) -> Option<String> {
        None
    }

    fn qualify(&self, ns: &str, table: &str) -> String {
        format!("{}.{}", self.quote(ns), self.quote(table))
    }

    fn upsert(&self, key: &[&str], assignments: &[String]) -> String {
        let key = key
            .iter()
            .map(|k| self.quote(k))
            .collect::<Vec<_>>()
            .join(", ");
        if assignments.is_empty() {
            format!("on conflict ({key}) do nothing")
        } else {
            format!(
                "on conflict ({key}) do update set {}",
                assignments.join(", ")
            )
        }
    }

    fn excluded(&self, column: &str) -> String {
        format!("excluded.{}", self.quote(column))
    }

    /// Never reached: `compatible` never asks to widen, because every integer
    /// is already 64-bit. A valid no-op, should a future kind need it.
    fn alter_column_type(&self, column: &str, _ty: &str) -> String {
        format!("rename column {column} to {column}")
    }

    fn set_column_required(&self, _column: &str, _ty: &str, _default_literal: &str) -> Vec<String> {
        Vec::new()
    }

    /// SQLite cannot add a constraint to an existing column; making one
    /// required after the fact is refused rather than rebuilt (a claim
    /// the engine cannot honour is unsatisfiable at deploy).
    fn can_require_existing_column(&self) -> bool {
        false
    }

    /// A foreign key can only be declared at `create table`. The claim still
    /// checks that the referenced table is held and that a deref target
    /// exists; what is missing is the engine refusing a dangling id on
    /// insert, which `describe` reports by leaving `references` empty.
    fn add_foreign_key(
        &self,
        _constraint: &str,
        _column: &str,
        _target_table: &str,
        _target_column: &str,
    ) -> Vec<String> {
        Vec::new()
    }

    /// `create index main.ix on t (...)`: the schema qualifies the index name.
    fn create_index_sql(
        &self,
        unique: bool,
        guard: &str,
        name: &str,
        schema: &str,
        table: &str,
        key: &str,
    ) -> String {
        format!(
            "create {}index {guard}{schema}.{name} on {table} ({key})",
            if unique { "unique " } else { "" }
        )
    }

    fn transactional_ddl(&self) -> bool {
        true
    }

    /// `create index if not exists` exists, `add column if not exists` does
    /// not; the reconciler guards both by introspection when this is false.
    fn ddl_if_not_exists(&self) -> bool {
        false
    }

    fn deferred_fk_validation(&self) -> bool {
        false
    }

    fn concurrent_index(&self) -> bool {
        false
    }

    fn returning(&self) -> bool {
        true
    }

    fn last_insert_id(&self) -> &'static str {
        "last_insert_rowid()"
    }

    /// Declared types as `pragma table_info` reports them, lowercased and
    /// stripped of their length (`Column::udt`). A table created outside the
    /// store may declare anything, so the match is by affinity family.
    fn compatible(&self, live_type: &str, kind: Kind) -> Compatibility {
        use Kind::*;
        let t = live_type;
        let textual = matches!(
            t,
            "text"
                | "varchar"
                | "char"
                | "clob"
                | "character"
                | "nvarchar"
                | "nchar"
                | "string"
                | ""
        );
        let integral = matches!(
            t,
            "integer" | "int" | "bigint" | "smallint" | "tinyint" | "mediumint" | "int2" | "int8"
        );
        let numeric = matches!(
            t,
            "numeric" | "decimal" | "real" | "double" | "float" | "number"
        );
        let ok = match kind {
            Text | Uuid | Json => textual,
            Timestamp => textual || matches!(t, "datetime" | "timestamp"),
            Date => textual || t == "date",
            // Every integer is 64-bit: nothing to widen, either way round.
            Integer | Bigint => integral,
            Decimal | Float => numeric || integral,
            Boolean => integral || matches!(t, "boolean" | "bool"),
            Bytes => t == "blob",
        };
        if ok {
            Compatibility::Ok
        } else {
            Compatibility::Mismatch
        }
    }

    /// DDL is transactional and everything is one file, so schema, joins and
    /// transactional writes all hold; there is no concurrent index build.
    fn capabilities(&self) -> Vec<SourceCapability> {
        vec![
            SourceCapability::TransactionalDdl,
            SourceCapability::SchemaMutable,
            SourceCapability::CrossTableJoin,
            SourceCapability::TransactionalWrite,
        ]
    }
}

// Unused here: SQLite keys a `text` column whole, so `keys_whole_column`
// keeps its default and the prefix width never applies.
const _: usize = INDEXED_TEXT_WIDTH;

// ---------------------------------------------------------------------------
// Pool and connection
// ---------------------------------------------------------------------------

/// The file behind a `sqlite:` URL: `sqlite:///abs/path.db`, `sqlite:rel.db`,
/// `sqlite://rel.db`, or a bare path. `:memory:` is refused, because every
/// pooled connection would be its own empty database.
pub fn path_of(url: &str) -> anyhow::Result<PathBuf> {
    let rest = url
        .strip_prefix("sqlite:///")
        .map(|p| format!("/{p}"))
        .or_else(|| url.strip_prefix("sqlite://").map(str::to_string))
        .or_else(|| url.strip_prefix("sqlite:").map(str::to_string))
        .unwrap_or_else(|| url.to_string());
    if rest.is_empty() || rest.contains(":memory:") || rest.starts_with("file::memory") {
        bail!("a sqlite source needs a file path, not '{url}'");
    }
    Ok(PathBuf::from(rest))
}

/// sqlx-backed connection pool. `connect_lazy_with` defers the first open to
/// `acquire`, so `new()` stays synchronous.
pub struct SqlitePool {
    pool: sqlx::SqlitePool,
    path: String,
}

impl SqlitePool {
    pub fn new(url: &str, size: usize) -> anyhow::Result<Self> {
        let path = path_of(url)?;
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("create directory for sqlite source {}", dir.display()))?;
        }
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(30))
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(size as u32)
            .connect_lazy_with(options);
        let path_str = path.display().to_string();
        Ok(Self {
            pool,
            path: path_str,
        })
    }
}

#[async_trait::async_trait]
impl super::Pool for SqlitePool {
    async fn acquire(&self) -> anyhow::Result<Box<dyn Connection>> {
        let conn = self.pool.acquire().await.map_err(db_error)?;
        Ok(Box::new(SqliteConnection {
            conn,
            path: self.path.clone(),
            held: None,
        }))
    }
}

/// One pooled connection handle returned to the pool on drop.
pub struct SqliteConnection {
    conn: sqlx::pool::PoolConnection<sqlx::Sqlite>,
    path: String,
    /// The reconcile lock this session holds, if any (`lock` / `unlock`).
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
}

/// Reconcile locks: SQLite has no advisory locks, so a source's lock is an
/// in-process mutex keyed by file and key. One edge process per file is the
/// deployment this profile is for (module docs).
static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

fn db_error(e: sqlx::Error) -> anyhow::Error {
    match &e {
        sqlx::Error::Database(db_err) => anyhow::anyhow!(
            "{}: {}",
            db_err.code().unwrap_or_default(),
            db_err.message()
        ),
        _ => anyhow::anyhow!("{e}"),
    }
}

fn value_text(row: &SqliteRow, i: usize) -> Option<String> {
    let raw = row.try_get_raw(i).ok()?;
    if raw.is_null() {
        return None;
    }
    let type_name = raw.type_info().name().to_owned();
    drop(raw);
    match type_name.as_str() {
        "INTEGER" => row.try_get::<i64, _>(i).ok().map(|v| v.to_string()),
        "REAL" => row.try_get::<f64, _>(i).ok().map(|v| v.to_string()),
        "BLOB" => row
            .try_get::<Vec<u8>, _>(i)
            .ok()
            .map(|b| b.iter().map(|x| format!("{x:02x}")).collect()),
        // TEXT and anything else
        _ => row.try_get::<String, _>(i).ok(),
    }
}

async fn run_query(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    sql: &str,
    params: &[Option<String>],
) -> anyhow::Result<Vec<TextRow>> {
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for p in params {
        query = query.bind(p.as_deref());
    }
    let rows: Vec<SqliteRow> = query.fetch_all(&mut **conn).await.map_err(db_error)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let names: Arc<[String]> = rows[0]
        .columns()
        .iter()
        .map(|c| c.name().to_string())
        .collect();
    let width = names.len();
    Ok(rows
        .iter()
        .map(|row| {
            let values = (0..width).map(|i| value_text(row, i)).collect();
            TextRow::new(names.clone(), values)
        })
        .collect())
}

#[async_trait::async_trait]
impl Connection for SqliteConnection {
    async fn execute(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<u64> {
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for p in params {
            query = query.bind(*p);
        }
        let result = query.execute(&mut *self.conn).await.map_err(db_error)?;
        Ok(result.rows_affected())
    }

    async fn query(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<Vec<TextRow>> {
        let owned: Vec<Option<String>> = params.iter().map(|p| p.map(str::to_string)).collect();
        run_query(&mut self.conn, sql, &owned).await
    }

    async fn batch(&mut self, sql: &str) -> anyhow::Result<()> {
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut *self.conn)
            .await
            .map_err(db_error)
            .with_context(|| format!("statement failed: {sql}"))?;
        Ok(())
    }

    async fn begin(&mut self) -> anyhow::Result<()> {
        sqlx::query("begin immediate")
            .execute(&mut *self.conn)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn commit(&mut self) -> anyhow::Result<()> {
        sqlx::query("commit")
            .execute(&mut *self.conn)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn rollback(&mut self) -> anyhow::Result<()> {
        sqlx::query("rollback")
            .execute(&mut *self.conn)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn lock(&mut self, key: &str) -> anyhow::Result<()> {
        let mutex = {
            let mut locks = LOCKS
                .lock()
                .map_err(|_| anyhow::anyhow!("sqlite lock table poisoned"))?;
            locks
                .entry(format!("{}|{key}", self.path))
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let guard = tokio::time::timeout(LOCK_TIMEOUT, mutex.lock_owned())
            .await
            .map_err(|_| anyhow::anyhow!("timed out acquiring the reconcile lock for '{key}'"))?;
        self.held = Some(guard);
        Ok(())
    }

    async fn unlock(&mut self, _key: &str) -> anyhow::Result<()> {
        self.held = None;
        Ok(())
    }

    async fn introspect(&mut self, namespace: &str) -> anyhow::Result<Schema> {
        introspect_async(&mut self.conn, namespace).await
    }
}

// ---------------------------------------------------------------------------
// Live-schema introspection, from the `pragma_*` table-valued functions
// ---------------------------------------------------------------------------

/// `varchar(80)` → `varchar`; `INTEGER` → `integer`; a view's untyped column → ``.
fn base_type(declared: &str) -> String {
    declared
        .split('(')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

async fn introspect_async(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    namespace: &str,
) -> anyhow::Result<Schema> {
    debug_assert_eq!(
        LEDGER_PREFIX, "_meshx",
        "the filter below inlines the prefix"
    );
    let mut tables: BTreeMap<String, Table> = BTreeMap::new();

    let listed: Vec<(String, String)> = sqlx::query_as(
        "select name, type from pragma_table_list \
         where schema = ?1 and type in ('table', 'view') \
           and name not like '\\_meshx%' escape '\\' and name not like 'sqlite\\_%' escape '\\' \
         order by name",
    )
    .bind(namespace)
    .fetch_all(&mut **conn)
    .await?;

    for (name, kind) in listed {
        if !ident_ok(&name) {
            continue;
        }
        tables.insert(
            name.clone(),
            Table {
                name,
                kind: if kind == "view" {
                    TableKind::View
                } else {
                    TableKind::Base
                },
                ..Default::default()
            },
        );
    }

    for table in tables.values_mut() {
        let _ = namespace;
        let qualified = table.name.clone();

        // Columns, and the primary key in its declared order.
        let col_rows: Vec<(String, String, i64, Option<String>, i64)> = sqlx::query_as(
            "select name, type, \"notnull\", dflt_value, pk from pragma_table_info(?1) order by cid",
        )
        .bind(&qualified)
        .fetch_all(&mut **conn)
        .await?;

        let mut pk: Vec<(i64, String)> = Vec::new();
        for (name, declared, notnull, default, pk_pos) in col_rows {
            if pk_pos > 0 {
                pk.push((pk_pos, name.clone()));
            }
            table.columns.insert(
                name.clone(),
                Column {
                    name,
                    udt: base_type(&declared),
                    sql_type: declared.to_ascii_lowercase(),
                    nullable: notnull == 0,
                    default_kind: default.as_deref().map(classify_default),
                    default,
                    metadata: HashMap::new(),
                },
            );
        }
        pk.sort();
        table.primary_key = pk.into_iter().map(|(_, n)| n).collect();
        if table.primary_key.len() == 1 {
            table.unique_sets.push(table.primary_key.clone());
        }

        // Indexes: `origin` is `c` for `create index`, `u` for a unique
        // constraint, `pk` for a primary key. Auto-indexes are listed too.
        let index_rows: Vec<(String, i64, String)> = sqlx::query_as(
            "select name, \"unique\", origin from pragma_index_list(?1) order by seq",
        )
        .bind(&qualified)
        .fetch_all(&mut **conn)
        .await?;

        for (name, unique, origin) in index_rows {
            let info_rows: Vec<(String,)> =
                sqlx::query_as("select name from pragma_index_info(?1) order by seqno")
                    .bind(name.as_str())
                    .fetch_all(&mut **conn)
                    .await?;
            let columns: Vec<String> = info_rows.into_iter().map(|(n,)| n).collect();
            let index = Index {
                name,
                unique: unique != 0,
                primary: origin == "pk",
                valid: true,
                definition: String::new(),
                columns,
            };
            if index.unique && !table.unique_sets.contains(&index.columns) {
                table.unique_sets.push(index.columns.clone());
            }
            table.indexes.push(index);
        }

        // Foreign keys, grouped by constraint id (composite-safe).
        let fk_rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
            "select id, \"table\", \"from\", \"to\" from pragma_foreign_key_list(?1) order by id, seq",
        )
        .bind(&qualified)
        .fetch_all(&mut **conn)
        .await?;

        let mut grouped: BTreeMap<i64, ForeignKey> = BTreeMap::new();
        for (id, ref_table, from, to) in fk_rows {
            let fk = grouped.entry(id).or_insert_with(|| ForeignKey {
                name: format!("fk_{}_{id}", table.name),
                columns: Vec::new(),
                ref_table: ref_table.clone(),
                ref_columns: Vec::new(),
            });
            fk.columns.push(from);
            fk.ref_columns.push(to.unwrap_or_else(|| "id".to_string()));
        }
        table.foreign_keys.extend(grouped.into_values());
    }

    Ok(Schema {
        relationships: infer_relationships(&tables),
        tables,
    })
}
