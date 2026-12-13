//! The MySQL profile.
//!
//! Every difference below was verified against MySQL 8.4.11, not assumed:
//!
//! | Behaviour                          | Postgres                     | MySQL 8.4                              |
//! | ---------------------------------- | ---------------------------- | -------------------------------------- |
//! | DDL in a transaction               | rolls back with it           | **auto-commits**; `rollback` is a no-op |
//! | `add column` / `create index`      | `if not exists`              | **no such clause**; guard by introspection |
//! | indexing a `text` column           | fine                         | **ERROR 1170** without a prefix length  |
//! | adding a foreign key               | `not valid` then `validate`  | validated immediately                   |
//! | the org namespace                  | `create schema`              | the schema **is** the database          |
//! | advisory lock                      | `pg_advisory_xact_lock`      | `get_lock` / `release_lock`, session-scoped |
//!
//! The consequence of the first row: where DDL cannot roll
//! back, ledger state is written before *and* after each statement and every op
//! must be individually idempotent. The conflict invariant survives anyway,
//! because a conflict is detected while computing the join — before any DDL is
//! emitted — so a refused deploy applies nothing on either engine.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Context as _;
use mysql_async::prelude::Queryable as _;

use super::{Compatibility, Connection, Dialect, Engine, LIST_SEPARATOR, TextRow};
use crate::bindings::meshx::query::schema::{Kind, SourceCapability};
use crate::introspect::{
    Column, ForeignKey, Index, LEDGER_PREFIX, Schema, Table, TableKind, classify_default,
    infer_relationships, parse_metadata,
};

pub struct MySqlDialect;

impl Dialect for MySqlDialect {
    fn engine(&self) -> Engine {
        Engine::MySql
    }

    fn quote(&self, name: &str) -> String {
        format!("`{name}`")
    }

    fn placeholder(&self, _n: usize) -> String {
        "?".to_string()
    }

    /// `text` is `text` whatever is claimed on it. InnoDB refuses a `TEXT`
    /// column in a key without a prefix length (ERROR 1170), and the first
    /// draft answered by creating an indexed `text` as `varchar(255)` — which
    /// made the physical type depend on who deployed first. Now the
    /// index adapts instead: see `keys_whole_column`.
    fn column_type(&self, kind: Kind) -> String {
        use Kind::*;
        match kind {
            Text => "text",
            Integer => "int",
            Bigint => "bigint",
            Decimal => "decimal(38,10)",
            Float => "double",
            Boolean => "tinyint(1)",
            Timestamp => "datetime(6)",
            Date => "date",
            // leaves `binary(16)` vs `char(36)` open; this plugin
            // takes `char(36)`, which keeps ids readable and comparable with
            // the Postgres profile's text keys.
            Uuid => "char(36)",
            Json => "json",
            Bytes => "blob",
        }
        .to_string()
    }

    /// MySQL's `cast` accepts a different type vocabulary than a column
    /// definition does (`signed`, not `int`; `char`, not `text`).
    fn cast(&self, expr: &str, kind: Kind) -> String {
        use Kind::*;
        let target = match kind {
            Integer | Bigint => "signed",
            Decimal => "decimal(38,10)",
            // MySQL has no `cast(... as double)`; a numeric context does the
            // conversion, and `+ 0` is the portable spelling.
            Float => return format!("({expr} + 0)"),
            Boolean => "unsigned",
            Timestamp => "datetime(6)",
            Date => "date",
            Json => "json",
            Bytes => "binary",
            Text | Uuid => "char",
        };
        format!("cast({expr} as {target})")
    }

    fn as_text(&self, expr: &str) -> String {
        format!("cast({expr} as char)")
    }

    /// `BLOB, TEXT, GEOMETRY or JSON column can't have a default value`
    /// (ERROR 1101) — unless it is an expression default, `default ('')`.
    fn default_expr(&self, kind: Kind, literal: &str) -> String {
        match kind {
            Kind::Text | Kind::Json | Kind::Bytes => format!("({literal})"),
            _ => literal.to_string(),
        }
    }

    /// A `varchar`/`char` column (adopted, or created by somebody else) can be
    /// keyed whole; a `text`-family column, including the one `column_type`
    /// creates, cannot.
    fn keys_whole_column(&self, kind: Kind, live_type: Option<&str>) -> bool {
        match kind {
            Kind::Text => live_type.is_some_and(|t| matches!(t, "varchar" | "char")),
            _ => true,
        }
    }

    /// `binary(32)` of the SHA-256 of the column, stored, so a unique index
    /// over it is uniqueness of the whole value (a prefix index would only be
    /// uniqueness of the first 255 characters). `sha2(null)` is null, so
    /// nulls do not collide, as on Postgres.
    fn unique_hash_column_def(&self, column: &str) -> String {
        format!("binary(32) generated always as (unhex(sha2({column}, 256))) stored")
    }

    fn column_text(&self, expr: &str, kind: Kind) -> String {
        match kind {
            Kind::Bytes => format!("hex({expr})"),
            _ => self.as_text(expr),
        }
    }

    /// MySQL parameters arrive untyped, so a marker needs no text hop — and a
    /// *string* marker must not be cast at all.
    ///
    /// `cast(? as char)` fixes the connection's collation on the result with
    /// IMPLICIT coercibility, and comparing that with a column that has a
    /// different one is ERROR 1267 ("illegal mix of collations"). Left bare,
    /// the parameter is merely *coercible* and adopts the column's collation.
    fn bind_cast(&self, marker: &str, kind: Kind) -> String {
        use Kind::*;
        match kind {
            Text | Uuid | Json => marker.to_string(),
            // Bytes arrive as hex text (`value_to_text`).
            Bytes => format!("unhex({marker})"),
            // `true`/`false` text: `cast('false' as unsigned)` is ERROR 1292
            // under strict mode, so the mapping is spelled out.
            Boolean => format!("(case when {marker} in ('1', 'true', 't') then 1 else 0 end)"),
            _ => self.cast(marker, kind),
        }
    }

    fn concat_ws(&self, sep: &str, parts: &[String]) -> String {
        format!("concat_ws('{sep}', {})", parts.join(", "))
    }

    fn json_type(&self) -> &'static str {
        "json"
    }

    fn timestamp_type(&self) -> &'static str {
        "datetime(6)"
    }

    fn now(&self) -> &'static str {
        "current_timestamp(6)"
    }

    /// `uuid()` needs the parenthesised-expression default form (MySQL 8.0.13+).
    fn platform_key_def(&self) -> &'static str {
        "char(36) not null primary key default (uuid())"
    }

    /// A MySQL "schema" is a database. The deployment binds a source to one
    /// already-created database, so there is no namespace for us to create —
    /// and issuing `create database` from the reconciler would need a privilege
    /// the source credential should not have.
    fn create_namespace(&self, _ns: &str) -> Option<String> {
        None
    }

    fn qualify(&self, ns: &str, table: &str) -> String {
        format!("{}.{}", self.quote(ns), self.quote(table))
    }

    /// MySQL matches on whichever unique key the row collides with, so the
    /// conflict columns are not restated.
    fn upsert(&self, _key: &[&str], assignments: &[String]) -> String {
        format!("on duplicate key update {}", assignments.join(", "))
    }

    fn alter_column_type(&self, column: &str, ty: &str) -> String {
        format!("modify column {column} {ty}")
    }

    /// One statement, because `modify column` restates the whole definition —
    /// which is also why this needs the type that Postgres's form does not.
    fn set_column_required(&self, column: &str, ty: &str, default_literal: &str) -> Vec<String> {
        vec![format!(
            "modify column {column} {ty} not null default {default_literal}"
        )]
    }

    /// No `not valid`: MySQL scans and validates as part of the statement, so a
    /// violating row fails it and the claim is unsatisfiable.
    fn add_foreign_key(
        &self,
        constraint: &str,
        column: &str,
        target_table: &str,
        target_column: &str,
    ) -> Vec<String> {
        vec![format!(
            "add constraint {constraint} foreign key ({column}) \
             references {target_table} ({target_column})"
        )]
    }

    /// `values(col)` is deprecated in favour of a row alias from 8.0.20, but
    /// still accepted in 8.4 and works without restating the insert's column
    /// list, which keeps the two profiles' upsert shape identical.
    fn excluded(&self, column: &str) -> String {
        format!("values({})", self.quote(column))
    }

    fn transactional_ddl(&self) -> bool {
        false
    }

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
        false
    }

    fn last_insert_id(&self) -> &'static str {
        "last_insert_id()"
    }

    /// MySQL's `information_schema.data_type` vocabulary, which shares almost
    /// nothing with Postgres'. `tinyint` covers `boolean`; `varchar`/`char`
    /// satisfy a `text` claim so an adopted column is not rejected.
    fn compatible(&self, live_type: &str, kind: Kind) -> Compatibility {
        use Kind::*;
        match (kind, live_type) {
            (Text, "text" | "varchar" | "char" | "longtext" | "mediumtext" | "tinytext") => {
                Compatibility::Ok
            }
            (Integer, "int" | "integer" | "bigint" | "mediumint" | "smallint") => Compatibility::Ok,
            (Bigint, "bigint") => Compatibility::Ok,
            (Bigint, "int" | "integer" | "mediumint" | "smallint") => {
                Compatibility::Widen("bigint".into())
            }
            (Decimal, "decimal" | "numeric") => Compatibility::Ok,
            (Float, "double" | "float" | "decimal") => Compatibility::Ok,
            (Boolean, "tinyint" | "bit" | "boolean") => Compatibility::Ok,
            (Timestamp, "datetime" | "timestamp") => Compatibility::Ok,
            (Date, "date") => Compatibility::Ok,
            // leaves the uuid mapping open; this plugin stores `char(36)`.
            (Uuid, "char" | "varchar" | "binary") => Compatibility::Ok,
            (Json, "json") => Compatibility::Ok,
            (Bytes, "blob" | "longblob" | "mediumblob" | "tinyblob" | "varbinary" | "binary") => {
                Compatibility::Ok
            }
            _ => Compatibility::Mismatch,
        }
    }

    /// MySQL can create schema, join across tables and wrap writes in a
    /// transaction, but has neither transactional DDL nor concurrent index
    /// builds — so a guest that feature-detects sees the difference without
    /// ever being told which engine it is talking to.
    fn capabilities(&self) -> Vec<SourceCapability> {
        vec![
            SourceCapability::SchemaMutable,
            SourceCapability::CrossTableJoin,
            SourceCapability::TransactionalWrite,
        ]
    }
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

/// mysql_async's own pool. Its connections carry a prepared-statement cache
/// (`exec` prepares and caches), sized here for the store's many query shapes.
pub struct MySqlPool {
    pool: mysql_async::Pool,
}

impl MySqlPool {
    pub fn new(url: &str, size: usize) -> anyhow::Result<Self> {
        let opts = mysql_async::Opts::from_url(url).context("parse mysql url")?;
        let constraints =
            mysql_async::PoolConstraints::new(1, size.max(1)).context("mysql pool constraints")?;
        let opts = mysql_async::OptsBuilder::from_opts(opts)
            .pool_opts(mysql_async::PoolOpts::default().with_constraints(constraints))
            .stmt_cache_size(256);
        Ok(Self {
            pool: mysql_async::Pool::new(opts),
        })
    }
}

#[async_trait::async_trait]
impl super::Pool for MySqlPool {
    async fn acquire(&self) -> anyhow::Result<Box<dyn Connection>> {
        let conn = self
            .pool
            .get_conn()
            .await
            .context("acquire mysql connection")?;
        Ok(Box::new(MySqlConnection { conn }))
    }
}

/// One pooled connection; returns to the pool on drop.
pub struct MySqlConnection {
    conn: mysql_async::Conn,
}

impl MySqlConnection {
    async fn rows(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<Vec<TextRow>> {
        let rows: Vec<mysql_async::Row> = self
            .conn
            .exec(sql, to_params(params))
            .await
            .map_err(db_error)?;
        Ok(to_text_rows(&rows))
    }
}

/// MySQL binds positionally with `?`, so the order of `params` is the order of
/// the markers. Text in, text out — the SQL casts to the claimed type.
fn to_params(params: &[Option<&str>]) -> mysql_async::Params {
    if params.is_empty() {
        return mysql_async::Params::Empty;
    }
    mysql_async::Params::Positional(
        params
            .iter()
            .map(|p| match p {
                None => mysql_async::Value::NULL,
                Some(s) => mysql_async::Value::Bytes(s.as_bytes().to_vec()),
            })
            .collect(),
    )
}

/// Render a driver value as text.
///
/// Done by hand rather than through `from_value::<String>` because MySQL
/// returns integers, floats and dates as their own variants, and the store
/// wants one text representation for all of them (`text_to_value` re-types it
/// from the *claim*, not from what the driver guessed).
fn value_to_text(value: &mysql_async::Value) -> Option<String> {
    use mysql_async::Value;
    match value {
        Value::NULL => None,
        Value::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::Int(i) => Some(i.to_string()),
        Value::UInt(u) => Some(u.to_string()),
        Value::Float(f) => Some(f.to_string()),
        Value::Double(d) => Some(d.to_string()),
        Value::Date(y, mo, d, h, mi, s, us) => Some(format!(
            "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}"
        )),
        Value::Time(neg, days, h, mi, s, us) => {
            let sign = if *neg { "-" } else { "" };
            let hours = u32::from(*h) + days * 24;
            Some(format!("{sign}{hours:02}:{mi:02}:{s:02}.{us:06}"))
        }
    }
}

fn to_text_rows(rows: &[mysql_async::Row]) -> Vec<TextRow> {
    let Some(first) = rows.first() else {
        return Vec::new();
    };
    let names: Arc<[String]> = first
        .columns_ref()
        .iter()
        .map(|c| c.name_str().into_owned())
        .collect();
    rows.iter()
        .map(|row| {
            let values = (0..row.len())
                .map(|i| row.as_ref(i).and_then(value_to_text))
                .collect();
            TextRow::new(names.clone(), values)
        })
        .collect()
}

/// Render a driver error as `code: message`, matching the Postgres profile so
/// a guest sees the same error shape whichever engine backs its source.
fn db_error(e: mysql_async::Error) -> anyhow::Error {
    match &e {
        mysql_async::Error::Server(s) => anyhow::anyhow!("{}: {}", s.code, s.message),
        _ => anyhow::anyhow!("{e}"),
    }
}

#[async_trait::async_trait]
impl Connection for MySqlConnection {
    async fn execute(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<u64> {
        self.conn
            .exec_drop(sql, to_params(params))
            .await
            .map_err(db_error)?;
        Ok(self.conn.affected_rows())
    }

    async fn query(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<Vec<TextRow>> {
        self.rows(sql, params).await
    }

    /// `query_drop` runs one statement; the caller splits multi-statement
    /// bootstrap DDL because MySQL rejects a batch on a normal connection.
    async fn batch(&mut self, sql: &str) -> anyhow::Result<()> {
        for statement in split_statements(sql) {
            self.conn
                .query_drop(&statement)
                .await
                .with_context(|| format!("statement failed: {statement}"))?;
        }
        Ok(())
    }

    async fn begin(&mut self) -> anyhow::Result<()> {
        Ok(self.conn.query_drop("start transaction").await?)
    }

    async fn commit(&mut self) -> anyhow::Result<()> {
        Ok(self.conn.query_drop("commit").await?)
    }

    /// Best-effort: this rolls back the ledger writes, but **not** any DDL that
    /// ran inside the transaction — MySQL auto-commits schema changes. Recovery
    /// is by idempotent replay of individually logged ops.
    async fn rollback(&mut self) -> anyhow::Result<()> {
        Ok(self.conn.query_drop("rollback").await?)
    }

    async fn lock(&mut self, key: &str) -> anyhow::Result<()> {
        let acquired: Option<i64> = self
            .conn
            .exec_first(
                "select get_lock(?, ?)",
                (lock_name(key), LOCK_TIMEOUT_SECONDS),
            )
            .await
            .context("acquire reconcile lock")?
            .flatten();
        match acquired {
            Some(1) => Ok(()),
            // 0 is timeout, NULL is an error such as a killed session.
            _ => anyhow::bail!("timed out acquiring the reconcile lock for '{key}'"),
        }
    }

    async fn unlock(&mut self, key: &str) -> anyhow::Result<()> {
        self.conn
            .exec_drop("select release_lock(?)", (lock_name(key),))
            .await
            .context("release reconcile lock")?;
        Ok(())
    }

    async fn introspect(&mut self, namespace: &str) -> anyhow::Result<Schema> {
        introspect(self, namespace).await
    }
}

/// MySQL lock names are capped at 64 characters, and the namespace alone can
/// approach that, so the key is hashed rather than embedded.
fn lock_name(key: &str) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    format!("meshx_query_{:016x}", hasher.finish())
}

const LOCK_TIMEOUT_SECONDS: u32 = 30;

/// Split bootstrap DDL on `;` at statement level. The bootstrap SQL is built by
/// this crate and contains no string literals with semicolons, so a plain split
/// is sufficient and keeps the two profiles' bootstrap paths identical.
fn split_statements(sql: &str) -> Vec<String> {
    sql.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// Live-schema introspection
// ---------------------------------------------------------------------------
//
// The same `Schema` model the Postgres profile produces, read from
// `information_schema`. Two mapping notes:
//
// - `data_type` is the bare type (`varchar`) and `column_type` the full one
//   (`varchar(255)`), which line up with `Column::udt` / `Column::sql_type`.
// - a serial key is `extra = 'auto_increment'`, not a default, so it is
//   classified here rather than by `classify_default`.
//
// `escape '~'` is used instead of a backslash because backslash escaping in
// `like` depends on the `NO_BACKSLASH_ESCAPES` sql_mode.

const TABLES: &str = "select table_name, ifnull(table_comment, ''), table_type \
     from information_schema.tables \
     where table_schema = ? and table_type in ('BASE TABLE', 'VIEW') \
       and table_name not like '~_meshx%' escape '~' \
     order by table_name";

const COLUMNS: &str = "select table_name, column_name, data_type, column_type, \
            if(is_nullable = 'YES', 'true', 'false'), column_default, \
            ifnull(column_comment, ''), extra \
     from information_schema.columns \
     where table_schema = ? and table_name not like '~_meshx%' escape '~' \
     order by table_name, ordinal_position";

const INDEXES: &str = "select table_name, index_name, \
            if(non_unique = 0, 'true', 'false'), \
            if(index_name = 'PRIMARY', 'true', 'false'), \
            group_concat(column_name order by seq_in_index separator ',') \
     from information_schema.statistics \
     where table_schema = ? and table_name not like '~_meshx%' escape '~' \
     group by table_name, index_name, non_unique \
     order by table_name, index_name";

const FOREIGN_KEYS: &str = "select k.constraint_name, k.table_name, \
            group_concat(k.column_name order by k.ordinal_position separator ','), \
            min(k.referenced_table_name), \
            group_concat(k.referenced_column_name order by k.ordinal_position separator ',') \
     from information_schema.key_column_usage k \
     join information_schema.referential_constraints r \
       on r.constraint_schema = k.constraint_schema \
      and r.constraint_name = k.constraint_name \
     where k.constraint_schema = ? and k.referenced_table_name is not null \
       and k.table_name not like '~_meshx%' escape '~' \
     group by k.constraint_name, k.table_name \
     order by k.table_name, k.constraint_name";

async fn introspect(conn: &mut MySqlConnection, namespace: &str) -> anyhow::Result<Schema> {
    debug_assert_eq!(LEDGER_PREFIX, "_meshx", "catalog filters inline the prefix");
    debug_assert_eq!(LIST_SEPARATOR, ',', "group_concat inlines the separator");
    let namespace_param = [Some(namespace)];
    let mut tables: BTreeMap<String, Table> = BTreeMap::new();

    for row in conn.rows(TABLES, &namespace_param).await? {
        let name = row.text(0)?.to_string();
        tables.insert(
            name.clone(),
            Table {
                name,
                // MySQL has no foreign tables, so a view is the only virtual
                // relation it can report.
                kind: match row.text(2)? {
                    "VIEW" => TableKind::View,
                    _ => TableKind::Base,
                },
                metadata: parse_metadata(row.at(1).unwrap_or_default()),
                ..Default::default()
            },
        );
    }

    for row in conn.rows(COLUMNS, &namespace_param).await? {
        let Some(table) = tables.get_mut(row.text(0)?) else {
            continue;
        };
        let default = row.at(5).map(str::to_string);
        let auto_increment = row.at(7).is_some_and(|e| e.contains("auto_increment"));
        let name = row.text(1)?.to_string();
        table.columns.insert(
            name.clone(),
            Column {
                name,
                udt: row.text(2)?.to_string(),
                sql_type: row.text(3)?.to_string(),
                nullable: row.text(4)? == "true",
                default_kind: if auto_increment {
                    Some(crate::introspect::DefaultKind::Nextval)
                } else {
                    default.as_deref().map(classify_default)
                },
                default,
                metadata: parse_metadata(row.at(6).unwrap_or_default()),
            },
        );
    }

    for row in conn.rows(INDEXES, &namespace_param).await? {
        let Some(table) = tables.get_mut(row.text(0)?) else {
            continue;
        };
        let columns = row.list(4);
        let index = Index {
            name: row.text(1)?.to_string(),
            unique: row.text(2)? == "true",
            primary: row.text(3)? == "true",
            // MySQL has no equivalent of a Postgres `INVALID` index: a failed
            // `create index` leaves nothing behind, so anything listed is live.
            valid: true,
            definition: String::new(),
            columns,
        };
        if index.primary {
            table.primary_key = index.columns.clone();
        }
        if index.unique {
            table.unique_sets.push(index.columns.clone());
        }
        table.indexes.push(index);
    }

    for row in conn.rows(FOREIGN_KEYS, &namespace_param).await? {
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
