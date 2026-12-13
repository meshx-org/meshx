//! Shared harness for the query-store tests: a real Postgres and a real MySQL
//! via testcontainers, driven through the library's dynamic path so
//! no wasm guest is needed.
//!
//! Every test that needs a container calls [`boot`], which returns `None`
//! (after printing a skip notice) when the Docker daemon is unreachable. Set
//! `QUERY_STORE_REQUIRE_DOCKER=1` in CI so a runner without Docker fails
//! instead of passing green.
//!
//! **Both engines run the same tests.** [`Engines::each`] is how a conformance
//! test asserts that a claim means the same thing on Postgres and MySQL without
//! either engine being named in what a guest can observe.
#![allow(dead_code)]

pub mod http_provider;

use std::time::{Duration, Instant};

use meshx_query_store::backend::Engine;
use meshx_query_store::bindings::meshx::query::schema::{
    Access, Claim, Column, Kind, Table, Value,
};
use meshx_query_store::bindings::meshx::query::store::{
    Aggregate, AggregateFn, Collection, Compare, CompareOp, FilterNode, Mutation, NullTest, Query,
    QueryResult, SetTest, Sort, Upsert,
};
use meshx_query_store::{QueryStore, SourceBinding};
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};

/// The binding label every test uses for its source.
pub const SOURCE: &str = "content";

pub struct Env {
    /// Held so the containers outlive every test in the binary. `None` when the
    /// servers were supplied rather than booted.
    _pg: Option<ContainerAsync<GenericImage>>,
    _mysql: Option<ContainerAsync<GenericImage>>,
    pub postgres_url: String,
    pub mysql_url: String,
    /// One `.db` file per case lives here; SQLite needs no container.
    pub sqlite_dir: String,
}

/// One test's isolated slice of a shared server: its own namespace, its own
/// store. Tests can therefore run in parallel against one container pair.
pub struct Case {
    pub engine: Engine,
    pub schema: String,
    pub store: QueryStore,
    /// The connection URL of this case's source: the shared server for the
    /// two servers, this case's own file for SQLite.
    database_url: String,
}

impl std::ops::Deref for Case {
    type Target = QueryStore;
    fn deref(&self) -> &QueryStore {
        &self.store
    }
}

/// Namespaces are per-test so a shared server stays isolated. Postgres gets a
/// schema, MySQL a database — the same word means different things.
fn next_namespace() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!("t{}", N.fetch_add(1, Ordering::Relaxed))
}

impl Env {
    pub fn url(&self, engine: Engine) -> &str {
        match engine {
            Engine::Postgres => &self.postgres_url,
            Engine::MySql => &self.mysql_url,
            Engine::Sqlite => &self.sqlite_dir,
        }
    }

    /// A case: a fresh namespace on the shared server, plus a store with
    /// `holder` bound to it.
    pub async fn case(&self, holder: &str, engine: Engine) -> Case {
        let namespace = next_namespace();
        self.create_namespace(engine, &namespace).await;
        // SQLite has no schemas: the namespace picks the file, and the
        // store's schema is always `main`.
        let (schema, database_url) = match engine {
            Engine::Postgres => (namespace, self.postgres_url.clone()),
            Engine::MySql => (namespace, self.mysql_url.clone()),
            Engine::Sqlite => (
                "main".to_string(),
                format!("sqlite://{}/{namespace}.db", self.sqlite_dir),
            ),
        };
        let case = Case {
            engine,
            schema,
            store: QueryStore::new(),
            database_url,
        };
        case.bind(holder).await;
        case
    }

    async fn create_namespace(&self, engine: Engine, schema: &str) {
        match engine {
            Engine::Postgres => self
                .pg_client()
                .await
                .batch_execute(&format!("create schema if not exists \"{schema}\""))
                .await
                .expect("create postgres schema"),
            Engine::MySql => {
                use mysql_async::prelude::Queryable as _;
                // The reconciler deliberately does not create a MySQL database
                // (that is the deployment's job and needs a privilege the
                // source credential should not hold), so the harness does it.
                self.mysql_conn()
                    .await
                    .query_drop(format!("create database if not exists `{schema}`"))
                    .await
                    .expect("create mysql database");
            }
            Engine::Sqlite => {}
        }
    }

    pub async fn pg_client(&self) -> tokio_postgres::Client {
        connect_pg(&self.postgres_url).await
    }

    pub async fn mysql_conn(&self) -> mysql_async::Conn {
        let opts = mysql_async::Opts::from_url(&self.mysql_url).expect("mysql url");
        mysql_async::Conn::new(opts).await.expect("connect mysql")
    }
}

async fn connect_pg(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("connect postgres");
    tokio::spawn(conn);
    client
}

impl Case {
    fn url(&self) -> &str {
        &self.database_url
    }

    /// The URL a second store in the same test binds this case's source with:
    /// the shared server, or this case's own file on SQLite.
    pub fn database_url(&self) -> &str {
        &self.database_url
    }

    /// A raw connection to this case's SQLite file, created if the store has not
    /// written it yet: the file is SQLite's namespace, so making it is the
    /// harness's job here as the schema and database are for the other engines
    /// (a case that adds an external table first, or whose declare fails, would
    /// otherwise find nothing to open).
    pub async fn sqlite_conn(&self) -> sqlx::SqliteConnection {
        let path = meshx_query_store::backend::sqlite::path_of(&self.database_url).unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(30));
        sqlx::ConnectOptions::connect(&options)
            .await
            .expect("open sqlite file")
    }

    /// Name the engine, for assertion messages only. Never guest-visible.
    pub fn name(&self) -> &'static str {
        engine_name(self.engine)
    }

    /// Bind a holder to this case's source.
    pub async fn bind(&self, holder: &str) {
        self.store
            .bind_holder(
                holder,
                &[SourceBinding {
                    name: SOURCE.to_string(),
                    database_url: self.url().to_string(),
                    schema: self.schema.clone(),
                    engine: self.engine,
                    pool_size: None,
                }],
            )
            .await
            .expect("bind holder");
    }

    pub async fn pg_client(&self) -> tokio_postgres::Client {
        connect_pg(&self.database_url).await
    }

    pub async fn mysql_conn(&self) -> mysql_async::Conn {
        use mysql_async::prelude::Queryable as _;
        let opts = mysql_async::Opts::from_url(&self.database_url).expect("mysql url");
        let mut conn = mysql_async::Conn::new(opts).await.expect("connect mysql");
        conn.query_drop(format!("use `{}`", self.schema))
            .await
            .unwrap();
        conn
    }

    /// Run a statement directly against the source, for the "somebody else did
    /// DDL" cases. `{schema}` is substituted, quoted for the engine.
    pub async fn exec(&self, sql: &str) {
        let quoted = match self.engine {
            Engine::Postgres | Engine::Sqlite => format!("\"{}\"", self.schema),
            Engine::MySql => format!("`{}`", self.schema),
        };
        let sql = sql.replace("{schema}", &quoted);
        match self.engine {
            Engine::Postgres => self.pg_client().await.batch_execute(&sql).await.unwrap(),
            Engine::MySql => {
                use mysql_async::prelude::Queryable as _;
                let mut conn = self.mysql_conn().await;
                for statement in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    conn.query_drop(statement).await.unwrap();
                }
            }
            Engine::Sqlite => {
                let mut conn = self.sqlite_conn().await;
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
                    .execute(&mut conn)
                    .await
                    .unwrap();
            }
        }
    }

    /// The version the ledger holds for a holder (a dynamic claim
    /// is numbered by the ledger, so a test reads the number back from it).
    pub async fn ledger_version(&self, holder: &str) -> Option<u32> {
        let text: Option<String> = match self.engine {
            Engine::Postgres => self
                .pg_client()
                .await
                .query_opt(
                    &format!(
                        "select version::text from \"{}\"._meshx_declarations where holder = $1",
                        self.schema
                    ),
                    &[&holder],
                )
                .await
                .unwrap()
                .map(|r| r.get(0)),
            Engine::MySql => {
                use mysql_async::prelude::Queryable as _;
                let mut conn = self.mysql_conn().await;
                conn.exec_first::<String, _, _>(
                    format!(
                        "select cast(version as char) from `{}`._meshx_declarations where holder = ?",
                        self.schema
                    ),
                    (holder,),
                )
                .await
                .unwrap()
            }
            Engine::Sqlite => {
                let mut conn = self.sqlite_conn().await;
                sqlx::query_scalar::<_, String>(
                    "select cast(version as text) from main._meshx_declarations where holder = ?1",
                )
                .bind(holder)
                .fetch_optional(&mut conn)
                .await
                .ok()
                .flatten()
            }
        };
        text.and_then(|t| t.parse().ok())
    }

    pub async fn table_exists(&self, table: &str) -> bool {
        self.catalog_has(
            "select 1 from information_schema.tables
             where table_schema = $1 and table_name = $2",
            table,
            None,
        )
        .await
    }

    pub async fn column_exists(&self, table: &str, column: &str) -> bool {
        self.catalog_has(
            "select 1 from information_schema.columns
             where table_schema = $1 and table_name = $2 and column_name = $3",
            table,
            Some(column),
        )
        .await
    }

    async fn catalog_has(&self, pg_sql: &str, table: &str, column: Option<&str>) -> bool {
        match self.engine {
            Engine::Postgres => {
                let client = self.pg_client().await;
                let row = match column {
                    Some(c) => client.query_opt(pg_sql, &[&self.schema, &table, &c]).await,
                    None => client.query_opt(pg_sql, &[&self.schema, &table]).await,
                };
                row.unwrap().is_some()
            }
            Engine::MySql => {
                use mysql_async::prelude::Queryable as _;
                let my_sql = pg_sql
                    .replace("$1", "?")
                    .replace("$2", "?")
                    .replace("$3", "?");
                let mut conn = self.mysql_conn().await;
                let found: Option<i64> = match column {
                    Some(c) => {
                        conn.exec_first(my_sql, (self.schema.as_str(), table, c))
                            .await
                    }
                    None => conn.exec_first(my_sql, (self.schema.as_str(), table)).await,
                }
                .unwrap();
                found.is_some()
            }
            Engine::Sqlite => {
                let mut conn = self.sqlite_conn().await;
                let found: Option<i64> = match column {
                    Some(c) => {
                        sqlx::query_scalar("select 1 from pragma_table_info(?1) where name = ?2")
                            .bind(table)
                            .bind(c)
                            .fetch_optional(&mut conn)
                            .await
                            .ok()
                            .flatten()
                    }
                    None => sqlx::query_scalar(
                        "select 1 from pragma_table_list where schema = 'main' and name = ?1",
                    )
                    .bind(table)
                    .fetch_optional(&mut conn)
                    .await
                    .ok()
                    .flatten(),
                };
                found.is_some()
            }
        }
    }
}

/// The containers, booted once per test binary and shared by every test in it.
/// Each test gets its own namespace, so they stay isolated while running in
/// parallel against one pair of servers.
pub async fn boot() -> Option<&'static Env> {
    static ENV: tokio::sync::OnceCell<Option<Env>> = tokio::sync::OnceCell::const_new();
    ENV.get_or_init(boot_once).await.as_ref()
}

async fn boot_once() -> Option<Env> {
    // Each test binary is its own process, so the `OnceCell` above is per
    // binary: running the whole suite boots two pairs of containers. Point both
    // at one pair with these to halve that (and to run against a server you
    // already have).
    if let (Ok(postgres_url), Ok(mysql_url)) = (
        std::env::var("QUERY_STORE_POSTGRES_URL"),
        std::env::var("QUERY_STORE_MYSQL_URL"),
    ) {
        eprintln!("using the servers named by QUERY_STORE_{{POSTGRES,MYSQL}}_URL");
        wait_for_postgres(&postgres_url, Duration::from_secs(60)).await;
        wait_for_mysql(&mysql_url, Duration::from_secs(60)).await;
        return Some(Env {
            _pg: None,
            _mysql: None,
            postgres_url,
            mysql_url,
            sqlite_dir: sqlite_dir(),
        });
    }

    let pg = GenericImage::new("postgres", "17")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ))
        .with_env_var("POSTGRES_PASSWORD", "meshx")
        .with_env_var("POSTGRES_DB", "meshx")
        .with_startup_timeout(Duration::from_secs(180));
    let pg = match pg.start().await {
        Ok(c) => c,
        Err(e) => return skip_or_fail(&e),
    };
    let pg_port = pg.get_host_port_ipv4(5432.tcp()).await.unwrap();
    let postgres_url = format!("postgres://postgres:meshx@127.0.0.1:{pg_port}/meshx");

    let mysql = GenericImage::new("mysql", "8")
        .with_exposed_port(3306.tcp())
        // The entrypoint runs a bootstrap server first and logs the very same
        // "ready for connections" line for it, with `port: 0`. Waiting on the
        // port number is what distinguishes the real server.
        .with_wait_for(WaitFor::message_on_stderr("port: 3306"))
        .with_env_var("MYSQL_ROOT_PASSWORD", "meshx")
        .with_env_var("MYSQL_DATABASE", "meshx")
        .with_startup_timeout(Duration::from_secs(300));
    let mysql = match mysql.start().await {
        Ok(c) => c,
        Err(e) => return skip_or_fail(&e),
    };
    let mysql_port = mysql.get_host_port_ipv4(3306.tcp()).await.unwrap();
    let mysql_url = format!("mysql://root:meshx@127.0.0.1:{mysql_port}/meshx");

    wait_for_postgres(&postgres_url, Duration::from_secs(120)).await;
    wait_for_mysql(&mysql_url, Duration::from_secs(420)).await;

    Some(Env {
        _pg: Some(pg),
        _mysql: Some(mysql),
        postgres_url,
        mysql_url,
        sqlite_dir: sqlite_dir(),
    })
}

/// A fresh directory per test process for the SQLite cases.
fn sqlite_dir() -> String {
    let dir = std::env::temp_dir().join(format!("meshx-query-store-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create sqlite dir");
    dir.display().to_string()
}

/// Docker unavailable: skip locally, fail in CI (`QUERY_STORE_REQUIRE_DOCKER=1`)
/// so a broken runner cannot pass as green.
pub fn skip_or_fail<T>(e: &dyn std::fmt::Display) -> Option<T> {
    if std::env::var_os("QUERY_STORE_REQUIRE_DOCKER").is_some() {
        panic!("Docker is required for the query-store tests in CI but is unavailable: {e}");
    }
    eprintln!("skipping query-store container tests (Docker unavailable): {e}");
    None
}

async fn wait_for_postgres(url: &str, patience: Duration) {
    let deadline = Instant::now() + patience;
    loop {
        match tokio_postgres::connect(url, tokio_postgres::NoTls).await {
            Ok((client, conn)) => {
                tokio::spawn(conn);
                client.batch_execute("select 1").await.unwrap();
                return;
            }
            Err(e) => {
                assert!(Instant::now() < deadline, "postgres never came up: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
}

async fn wait_for_mysql(url: &str, patience: Duration) {
    use mysql_async::prelude::Queryable as _;
    let deadline = Instant::now() + patience;
    let opts = mysql_async::Opts::from_url(url).expect("mysql url");
    loop {
        match mysql_async::Conn::new(opts.clone()).await {
            Ok(mut conn) => {
                if conn.query_drop("select 1").await.is_ok() {
                    return;
                }
            }
            Err(e) => {
                assert!(Instant::now() < deadline, "mysql never came up: {e}");
            }
        }
        assert!(Instant::now() < deadline, "mysql never came up");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// ---------------------------------------------------------------------------
// Both engines, one test body
// ---------------------------------------------------------------------------

/// The engines a conformance test runs against.
///
/// A claim is supposed to mean the same thing whichever engine a source is
/// bound to ("the same struct deploys against Postgres in dev and MySQL
/// in prod"), so the body is written once and run twice.
pub const ENGINES: [Engine; 3] = [Engine::Postgres, Engine::MySql, Engine::Sqlite];

/// Name an engine for assertion messages only. Never surfaced to a guest.
pub fn engine_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "postgres",
        Engine::MySql => "mysql",
        Engine::Sqlite => "sqlite",
    }
}

// ---------------------------------------------------------------------------
// Claim builders
// ---------------------------------------------------------------------------

/// A column with everything off; chain the helpers below.
pub fn column(name: &str, kind: Kind) -> Column {
    Column {
        name: name.to_string(),
        kind,
        references: None,
        required: false,
        default: None,
        index: false,
        unique: false,
    }
}

pub fn indexed(mut c: Column) -> Column {
    c.index = true;
    c
}

pub fn unique(mut c: Column) -> Column {
    c.unique = true;
    c.index = true;
    c
}

pub fn required(mut c: Column, default: Value) -> Column {
    c.required = true;
    c.default = Some(default);
    c
}

pub fn references(mut c: Column, table: &str) -> Column {
    c.references = Some(table.to_string());
    c
}

pub fn table(name: &str, columns: Vec<Column>) -> Table {
    Table {
        name: name.to_string(),
        access: Access::ReadWrite,
        columns,
    }
}

pub fn read_only(mut t: Table) -> Table {
    t.access = Access::Read;
    t
}

/// One holder's claim on one source: a static holder, so it has a version.
pub fn claim(holder: &str, version: u32, tables: Vec<Table>) -> Claim {
    Claim {
        holder: holder.to_string(),
        version: Some(version),
        tables,
    }
}

/// A dynamic holder's claim: no version of its own, the ledger numbers it.
pub fn dynamic_claim(holder: &str, tables: Vec<Table>) -> Claim {
    Claim {
        holder: holder.to_string(),
        version: None,
        tables,
    }
}

// ---------------------------------------------------------------------------
// Query builders
// ---------------------------------------------------------------------------

pub fn query(table: &str) -> Query {
    Query {
        table: table.to_string(),
        nodes: Vec::new(),
        root: None,
        select: Vec::new(),
        sort: Vec::new(),
        limit: 50,
        anchor: None,
        total: false,
        aggregates: Vec::new(),
        collections: Vec::new(),
    }
}

/// Attach a single-node filter, which is the common case.
pub fn filtered(mut q: Query, node: FilterNode) -> Query {
    q.nodes = vec![node];
    q.root = Some(0);
    q
}

pub fn compare(column: &str, op: CompareOp, value: Value) -> FilterNode {
    FilterNode::Compare(Compare {
        column: column.to_string(),
        op,
        value,
    })
}

pub fn set_test(column: &str, values: Vec<Value>, negate: bool) -> FilterNode {
    FilterNode::SetTest(SetTest {
        column: column.to_string(),
        values,
        negate,
    })
}

pub fn null_test(column: &str, negate: bool, or_empty: bool) -> FilterNode {
    FilterNode::NullTest(NullTest {
        column: column.to_string(),
        negate,
        or_empty,
    })
}

pub fn sort(column: &str, descending: bool) -> Sort {
    Sort {
        column: column.to_string(),
        descending,
    }
}

pub fn aggregate(name: &str, function: AggregateFn, column: &str) -> Aggregate {
    Aggregate {
        name: name.to_string(),
        function,
        column: column.to_string(),
    }
}

pub fn collection(name: &str, table: &str, via: &str) -> Collection {
    Collection {
        name: name.to_string(),
        table: table.to_string(),
        via: via.to_string(),
        select: Vec::new(),
        nodes: Vec::new(),
        root: None,
        sort: Vec::new(),
        limit: 10,
        aggregates: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Mutation + row helpers
// ---------------------------------------------------------------------------

pub fn insert(table: &str, values: Vec<(&str, Value)>) -> Mutation {
    Mutation::Insert(meshx_query_store::bindings::meshx::query::store::Insert {
        table: table.to_string(),
        values: values
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    })
}

pub fn patch(table: &str, id: &str, values: Vec<(&str, Value)>) -> Mutation {
    Mutation::Patch(meshx_query_store::bindings::meshx::query::store::Patch {
        table: table.to_string(),
        id: id.to_string(),
        values: values
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    })
}

pub fn upsert(table: &str, key_column: &str, values: Vec<(&str, Value)>) -> Mutation {
    Mutation::Upsert(Upsert {
        table: table.into(),
        key_column: key_column.into(),
        values: values
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    })
}

pub fn delete(table: &str, id: &str) -> Mutation {
    Mutation::Delete(meshx_query_store::bindings::meshx::query::store::Delete {
        table: table.to_string(),
        id: id.to_string(),
    })
}

pub fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

/// Read one column out of a returned row.
/// A column-major result's rows as (column, value) pairs, for assertions.
pub fn rows(r: &QueryResult) -> Vec<Vec<(String, Value)>> {
    r.rows
        .iter()
        .map(|row| r.columns.iter().cloned().zip(row.iter().cloned()).collect())
        .collect()
}

pub fn field<'a>(row: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    row.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

/// The text of a column, for assertions.
pub fn field_text(row: &[(String, Value)], name: &str) -> Option<String> {
    match field(row, name) {
        Some(Value::Text(s)) => Some(s.clone()),
        Some(Value::Integer(i)) => Some(i.to_string()),
        Some(Value::Float(f)) => Some(f.to_string()),
        Some(Value::Boolean(b)) => Some(b.to_string()),
        Some(Value::Timestamp(s))
        | Some(Value::Decimal(s))
        | Some(Value::Date(s))
        | Some(Value::Uuid(s))
        | Some(Value::Json(s)) => Some(s.clone()),
        Some(Value::Bytes(b)) => Some(b.iter().map(|x| format!("{x:02x}")).collect()),
        Some(Value::Null) | None => None,
    }
}
