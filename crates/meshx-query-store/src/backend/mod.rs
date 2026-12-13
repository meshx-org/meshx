//! Backend profiles for the query store ("each backend has a
//! mapping and a **capability profile** reported by `describe`").
//!
//! The abstraction has two axes, kept apart on purpose:
//!
//! - [`Dialect`] — **pure SQL string building, no I/O.** Almost every
//!   Postgres/MySQL difference lives here: quoting, placeholders, the type
//!   mapping, upserts, locks, and which DDL forms are even expressible.
//! - [`Connection`] — a connection that executes text-parameterized SQL and hands
//!   back text rows. Both engines share one parameter model because the store
//!   already sends **every parameter as text and casts it in SQL** to the
//!   claimed type.
//!
//! The engine name never reaches a guest (`describe` "never names the
//! backend"). What a guest sees is [`Dialect::capabilities`].

use std::sync::Arc;

use anyhow::{Context as _, bail};

use super::bindings::meshx::query::schema::{Kind, SourceCapability};

pub mod mysql;
pub mod postgres;
pub mod provider;
pub mod sqlite;

/// Which engine backs a source. Host-side only — never in a guest-facing value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Postgres,
    MySql,
    /// A file, for the mock edge, a single node and tests without Docker.
    Sqlite,
}

impl Engine {
    /// Parse the `engine` key of a `meshx:query` host-interface config entry.
    /// Absent means Postgres, so existing workload YAML keeps working.
    pub fn parse(s: Option<&str>) -> anyhow::Result<Self> {
        Ok(match s.map(str::trim) {
            None | Some("") | Some("postgres") | Some("postgresql") => Self::Postgres,
            Some("mysql") => Self::MySql,
            Some("sqlite") | Some("sqlite3") => Self::Sqlite,
            Some(other) => {
                bail!("unknown engine '{other}' (expected 'postgres', 'mysql' or 'sqlite')")
            }
        })
    }

    pub fn dialect(self) -> &'static dyn Dialect {
        match self {
            Self::Postgres => &postgres::PostgresDialect,
            Self::MySql => &mysql::MySqlDialect,
            Self::Sqlite => &sqlite::SqliteDialect,
        }
    }
}

/// How a backend spells the things the reconciler and query lowering need.
///
/// Every method is pure. Anything that needs a connection is on [`Connection`].
pub trait Dialect: Send + Sync {
    fn engine(&self) -> Engine;

    // -- identifiers and parameters ------------------------------------------

    /// Quote an already-validated identifier (`ident` does the validating).
    fn quote(&self, name: &str) -> String;

    /// Validate an identifier, then quote it for this engine. This is the only
    /// way a caller-supplied name reaches SQL.
    fn ident(&self, name: &str) -> anyhow::Result<String> {
        if !ident_ok(name) {
            bail!("invalid identifier '{name}'");
        }
        Ok(self.quote(name))
    }

    /// The `n`-th (1-based) bind marker: `$1` on Postgres, `?` on MySQL.
    fn placeholder(&self, n: usize) -> String;

    // -- types ---------------------------------------------------------------

    /// Physical column type for a claimed kind. Never claim-aware: a `text`
    /// column is unbounded on every engine whatever else is claimed on it,
    /// so the physical type cannot depend on who deployed first.
    fn column_type(&self, kind: Kind) -> String;

    /// Can this engine key a column of `kind` as it is, when its live type is
    /// `live_type` (`None`: the column is about to be created as
    /// `column_type(kind)`)? Postgres can. InnoDB cannot key an unbounded
    /// text column without a prefix length (verified: `ERROR 1170 … used in
    /// key specification without a key length`), and the store never narrows
    /// a column to fit an index ("narrowing loses data"). When this is
    /// false, a plain `index` goes over the first `INDEXED_TEXT_WIDTH`
    /// characters and a `unique` over a hidden hash column (`ensure_index`).
    fn keys_whole_column(&self, kind: Kind, live_type: Option<&str>) -> bool {
        let _ = (kind, live_type);
        true
    }

    /// The definition (type and generation clause) of the hidden hash column
    /// a unique `text` claim gets on an engine that cannot key the column
    /// itself. `column` is the quoted base column. Only asked when
    /// [`Self::keys_whole_column`] is false.
    fn unique_hash_column_def(&self, column: &str) -> String {
        let _ = column;
        String::new()
    }

    /// Cast an expression to the claimed type.
    fn cast(&self, expr: &str, kind: Kind) -> String;

    /// A `default` clause's value for a column of `kind`, from its SQL literal.
    /// MySQL refuses a literal default on a `text`/`json`/`blob` column and
    /// takes an expression default in parentheses instead (8.0.13+).
    fn default_expr(&self, kind: Kind, literal: &str) -> String {
        let _ = kind;
        literal.to_string()
    }

    /// Cast a **bind marker** to the claimed type.
    ///
    /// Distinct from [`Self::cast`] because Postgres infers a parameter's type
    /// from the cast applied to it: `$1::integer` makes the driver expect an
    /// `i32`, but every parameter here travels as text. Routing through `text`
    /// first (`($1::text)::integer`) pins the parameter as text and converts in
    /// the database.
    fn bind_cast(&self, marker: &str, kind: Kind) -> String {
        self.cast(&self.as_text(marker), kind)
    }

    /// Render an expression as text, for building a composite row identity.
    fn as_text(&self, expr: &str) -> String;

    /// Render a column of the claimed kind as the text the store hands back.
    /// Text for everything but `bytes`, which travel as hex both ways (see
    /// `value_to_text`); a bare `as_text` of a binary column would be lossy.
    fn column_text(&self, expr: &str, kind: Kind) -> String {
        let _ = kind;
        self.as_text(expr)
    }

    /// Join expressions into one string with a separator (composite keys).
    fn concat_ws(&self, sep: &str, parts: &[String]) -> String;

    // -- ledger / bootstrap --------------------------------------------------

    /// Type for the ledger's JSON column (`jsonb` vs `json`).
    fn json_type(&self) -> &'static str;

    /// Type for the ledger's timestamp columns.
    fn timestamp_type(&self) -> &'static str;

    /// Expression producing "now" in a default.
    fn now(&self) -> &'static str;

    /// Column definition for a platform-created primary key.
    fn platform_key_def(&self) -> &'static str;

    /// Statements that create the org namespace, if the engine has one that is
    /// separate from the database. MySQL's "schema" *is* the database, so the
    /// namespace is created by the deployment, not by us.
    fn create_namespace(&self, ns: &str) -> Option<String>;

    /// Qualify a table with the org namespace.
    fn qualify(&self, ns: &str, table: &str) -> String;

    /// Upsert tail: the conflict key (one or more columns) and the
    /// `column = value` assignments to apply when the row already exists.
    fn upsert(&self, key: &[&str], assignments: &[String]) -> String;

    /// Refer to the value that *would* have been inserted, inside an upsert's
    /// update clause. Lets an upsert reuse its insert parameters instead of
    /// binding them a second time — which matters because MySQL's positional
    /// `?` cannot be referenced twice.
    fn excluded(&self, column: &str) -> String;

    // -- alter forms ---------------------------------------------------------
    //
    // These take the *quoted* column and return the clause that follows
    // `alter table <t> `, because the two engines disagree about the verb:
    // Postgres alters one property at a time, MySQL restates the whole column.

    /// Widen a column to `ty` (widening only, never narrowing).
    fn alter_column_type(&self, column: &str, ty: &str) -> String;

    /// Give a column a default and make it `not null`.
    /// Returns one clause per statement the engine needs.
    fn set_column_required(&self, column: &str, ty: &str, default_literal: &str) -> Vec<String>;

    /// Can an existing column be made `not null` at all? SQLite cannot alter
    /// a column's constraints; where this is false a `required` claim on a
    /// column that already exists nullable is unsatisfiable.
    fn can_require_existing_column(&self) -> bool {
        true
    }

    /// The `create index` statement. Postgres and MySQL qualify the table;
    /// SQLite qualifies the index name instead, so the shape is the dialect's.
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
            "create {}index {guard}{name} on {schema}.{table} ({key})",
            if unique { "unique " } else { "" }
        )
    }

    /// Add a foreign key for a `ref-table` claim. Postgres can add it unvalidated
    /// and validate separately so the scan takes no exclusive lock; MySQL
    /// validates as part of the single statement.
    fn add_foreign_key(
        &self,
        constraint: &str,
        column: &str,
        target_table: &str,
        target_column: &str,
    ) -> Vec<String>;

    // -- capabilities and DDL shape -----------------------------------------

    /// Can DDL take part in a transaction and be rolled back with it?
    ///
    /// Postgres yes; MySQL auto-commits every DDL statement (verified: an
    /// `alter table … add column` survived a `rollback`). Where this
    /// is false, ledger state must be written **before and after** each
    /// statement and every op must be individually idempotent.
    fn transactional_ddl(&self) -> bool;

    /// Does the engine accept `if not exists` on `add column` / `create index`?
    /// MySQL 8 does not (verified), so those ops are guarded by introspection.
    fn ddl_if_not_exists(&self) -> bool;

    /// Can a foreign key be added unvalidated and validated afterwards?
    /// Postgres has `not valid` + `validate constraint`; MySQL validates on
    /// `add constraint`, so a violating row makes the claim unsatisfiable.
    fn deferred_fk_validation(&self) -> bool;

    /// Can an index be built without blocking writes?
    fn concurrent_index(&self) -> bool;

    /// Does `insert`/`update`/`delete` support a `returning` clause?
    ///
    /// Only needed for a table whose key the platform did not create (an
    /// adopted table with a serial key); platform tables get a host-generated
    /// id, so their inserts never need it.
    fn returning(&self) -> bool;

    /// Expression yielding the key a serial column just generated, for engines
    /// without `returning`.
    fn last_insert_id(&self) -> &'static str;

    /// Is a column that physically exists as `live_type` compatible with a
    /// claim of `kind`?
    ///
    /// `live_type` is whatever the engine's catalog calls the type, so this
    /// cannot be shared: Postgres reports `float8`/`int4`/`bool`, MySQL reports
    /// `double`/`int`/`tinyint`. Getting this wrong makes every *second*
    /// reconcile pass think the schema drifted.
    fn compatible(&self, live_type: &str, kind: Kind) -> Compatibility;

    /// What a guest may feature-detect on this source. Never contains
    /// the engine's name.
    fn capabilities(&self) -> Vec<SourceCapability>;
}

/// Whether a live column can carry a claim (widen, never narrow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    /// The live type already satisfies the claim.
    Ok,
    /// The live type is narrower; widen it to this physical type.
    Widen(String),
    /// Incompatible: the claim is unsatisfiable against this column.
    Mismatch,
}

/// One result row, with its column names, as text.
///
/// The store already sends every parameter as text and casts it in SQL to the
/// claimed type, so text is the natural shared row representation too: it is
/// what both drivers can always produce, and `text_to_value` already turns it
/// into a WIT `value` using the claimed type rather than the driver's.
#[derive(Debug, Clone)]
pub struct TextRow {
    columns: Arc<[String]>,
    values: Vec<Option<String>>,
}

impl TextRow {
    pub fn new(columns: Arc<[String]>, values: Vec<Option<String>>) -> Self {
        Self { columns, values }
    }

    /// Value at a positional index, as the driver returned it.
    pub fn at(&self, index: usize) -> Option<&str> {
        self.values.get(index).and_then(Option::as_deref)
    }

    /// Same, required: an absent column is a bug in the query, not user input.
    pub fn text(&self, index: usize) -> anyhow::Result<&str> {
        self.at(index)
            .with_context(|| format!("column {index} missing or null"))
    }

    pub fn by_name(&self, name: &str) -> Option<&str> {
        let index = self.columns.iter().position(|c| c == name)?;
        self.at(index)
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// A delimited list column (index and foreign-key column sets) split back
    /// into its parts. Both profiles build these with a separator rather than a
    /// native array so the row stays plain text.
    pub fn list(&self, index: usize) -> Vec<String> {
        match self.at(index) {
            None | Some("") => Vec::new(),
            Some(s) => s.split(LIST_SEPARATOR).map(str::to_string).collect(),
        }
    }
}

/// Separator for list-valued introspection columns. A comma is safe because
/// every value in one is an identifier, and `ident_ok` forbids commas.
pub const LIST_SEPARATOR: char = ',';

/// A live connection to one source.
///
/// Transactions are explicit rather than RAII because the two engines disagree
/// about what a transaction even covers: on MySQL, DDL auto-commits, so
/// `rollback` undoes the ledger writes but not the schema change. Callers must
/// treat [`Self::rollback`] as best-effort and rely on idempotent, individually
/// logged ops for recovery.
#[async_trait::async_trait]
pub trait Connection: Send {
    /// Run a statement, returning the number of affected rows.
    async fn execute(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<u64>;

    /// Run a query, returning every row as text.
    async fn query(&mut self, sql: &str, params: &[Option<&str>]) -> anyhow::Result<Vec<TextRow>>;

    /// Run one or more statements with no parameters, for bootstrap DDL.
    async fn batch(&mut self, sql: &str) -> anyhow::Result<()>;

    async fn begin(&mut self) -> anyhow::Result<()>;
    async fn commit(&mut self) -> anyhow::Result<()>;
    async fn rollback(&mut self) -> anyhow::Result<()>;

    /// Serialize every reconcile pass on one source.
    async fn lock(&mut self, key: &str) -> anyhow::Result<()>;
    async fn unlock(&mut self, key: &str) -> anyhow::Result<()>;

    /// Read the live schema. The model is shared; only the catalog queries and
    /// their decoding differ (`pg_catalog` vs `information_schema`).
    async fn introspect(&mut self, namespace: &str) -> anyhow::Result<super::introspect::Schema>;
}

/// A pool of connections to one source. A query path takes one for a
/// statement or a batch; a reconcile pass holds one for its whole duration,
/// because the reconcile lock is session-scoped on both engines.
#[async_trait::async_trait]
pub trait Pool: Send + Sync {
    async fn acquire(&self) -> anyhow::Result<Box<dyn Connection>>;
}

/// Open a pool to a source, choosing the driver from the engine.
pub async fn pool(engine: Engine, url: &str, size: usize) -> anyhow::Result<Box<dyn Pool>> {
    match engine {
        Engine::Postgres => Ok(Box::new(postgres::PostgresPool::new(url, size)?)),
        Engine::MySql => Ok(Box::new(mysql::MySqlPool::new(url, size)?)),
        Engine::Sqlite => Ok(Box::new(sqlite::SqlitePool::new(url, size)?)),
    }
}

/// Validate an identifier before it is quoted: lowercase snake case, short
/// enough for both engines, and never the ledger prefix.
///
/// 63 is the Postgres limit and 64 the MySQL one, so 63 is the portable floor —
/// the same identifier has to be legal on whichever engine a source is bound to
/// ("the SDK cannot know which backend a label will be bound to").
pub fn ident_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !name.starts_with("_meshx")
}

/// The prefix length a plain `index` on an unbounded text column gets on an
/// engine that cannot key the whole column (`Dialect::keys_whole_column`).
/// 255 keeps the key inside InnoDB's limits under `utf8mb4`. The column itself
/// stays unbounded; only the index is a prefix.
pub const INDEXED_TEXT_WIDTH: usize = 255;
