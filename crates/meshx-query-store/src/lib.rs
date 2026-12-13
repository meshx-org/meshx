//! The `meshx:query@0.2.0` host plugin for wash-runtime.
//!
//! What it does:
//! - declaration by export: at `on_workload_resolved` the component is
//!   instantiated once and its `requirements.declare()` export is called; the
//!   result is registered before the workload serves anything. `migrate` is
//!   called when the ledger's data version lags the declared version.
//! - the lattice: all live declarations for a source are joined; a type
//!   conflict fails the registration (and therefore the workload start).
//! - the ledger: `_meshx_declarations` / `_meshx_objects` inside the org
//!   schema record requirements and provenance; every pass introspects
//!   `information_schema` first; add-only DDL; platform objects nobody claims
//!   are marked orphaned, never dropped; external objects are never touched.
//! - the claim is the capability: `open()` yields a handle scoped to the
//!   component's declaration; an unclaimed table or column is `not-claimed`,
//!   filter/sort on a non-`index` column is `not-indexed`, a write to a `read`
//!   table is `read-only`.
//! - adapters: a component exporting `meshx:query/provider` is bound
//!   by this same plugin (`adapter.rs`); its `describe()` is read once at
//!   `on_workload_resolved` and its `query()` answers per guest query for a
//!   consumer bound with `config.provider` (virtual mode). Stored mode is a
//!   syncer *service* in the adapter's workload — an ordinary holder writing
//!   with `upsert` — so there is no syncer here.
//!
//! Known shortcuts:
//! - the reconciler runs **in this plugin** with a plain credential from the
//!   interface config, rather than behind a trusted edge; there are no
//!   per-declaration roles, leases, or heartbeats;
//! - `open(source)` takes the hostInterfaces instance name (the fallback for
//!   runtimes without labeled imports);
//! - the query surface is a flat filter, not the arena AST;
//! - logical renames are recorded and logged but not aliased.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use backend::{Compatibility, Connection, Dialect, Engine, TextRow};
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx, extract_active_ctx};
use wash_runtime::engine::workload::{ResolvedWorkload, WorkloadItem};
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wasmtime::component::{Accessor, Resource};
use wash_runtime::wit::{WitInterface, WitWorld};

pub const PLUGIN_ID: &str = "query-store";
const DEFAULT_BINDING: &str = "default";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Connections per source when the binding does not say (`pool_size`).
const DEFAULT_POOL_SIZE: usize = 8;
/// The hidden column a unique `text` claim gets on an engine that cannot key
/// an unbounded text column (`Dialect::keys_whole_column`): `_meshx_uq_<col>`,
/// a stored hash the unique index goes over. Platform-created, never
/// claimable (`ident_ok` refuses the prefix), collected with the claim.
const UNIQUE_HASH_PREFIX: &str = "_meshx_uq_";

pub mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: ["../../wit/query", "../../wit/query-host"],
        world: "meshx:query-host/query",
        imports: { default: async | trappable },
        exports: { default: async },
        with: { "meshx:query/store.client": super::ClientHandle },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

use bindings::meshx::query::schema::{
    self as schema, Access, Claim, Column, Conflict, Description, Kind, State, Table, Value,
};

/// Who created an object. Ledger-internal: a guest sees only the
/// `platform-owned` capability.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Provenance {
    Platform,
    External,
}
use bindings::meshx::query::store::{
    self as store, Aggregate, AggregateFn, ChildRows, Compare, CompareOp, FilterNode, Mutation,
    Query, QueryResult, Sort, StoreError,
};

/// The backend-neutral live-schema model (see its header).
pub mod introspect;

/// Per-engine profiles: the SQL dialect and the driver behind a source.
pub mod backend;

/// Adapter components: the `provider` export.
pub mod adapter;

/// JSON fixtures: a claim plus rows, loaded through the ordinary door.
pub mod seed;

use backend::provider::{
    EXTERNAL_ID, Provided, Provider, filterable, key_capabilities, key_filterable, key_of,
    key_sortable, sortable,
};

/// The WIT `client` resource: a handle scoped to one component's declaration
/// for one source.
pub struct ClientHandle {
    component_id: Arc<str>,
    source: String,
}

/// One bound data source (`database_url` + org namespace + engine profile).
struct SqlSource {
    schema: String,
    /// How this source spells SQL. Chosen once from the binding config; never
    /// visible to a guest.
    dialect: &'static dyn Dialect,
    /// Connections to the source. A statement or a batch takes one; a
    /// reconcile pass holds one, since its lock is session-scoped.
    pool: Box<dyn backend::Pool>,
    /// Last introspection of this source; refreshed after every reconcile pass
    /// and by `describe`. The query path reads primary keys from it.
    live: RwLock<Option<Arc<introspect::Schema>>>,
    /// Bumped on every refresh of `live`, so a compiled query built against an
    /// older catalog is never reused.
    live_generation: std::sync::atomic::AtomicU64,
    /// Queries compiled to SQL, by the hash of their *shape* (everything but
    /// the bound values) together with the claim and catalog they were
    /// compiled against. The SQL is deterministic per shape, so a shape is
    /// validated, projected and lowered once, and a hit only collects values.
    compiled: std::sync::Mutex<HashMap<u64, Arc<CompiledQuery>>>,
}

/// The SQL of one query shape for one holder, minus the values.
struct CompiledQuery {
    /// `c0, c1, …` select list, and what each column decodes to.
    select: String,
    cols: Vec<(String, Option<Kind>)>,
    joins: String,
    where_sql: String,
    order_by: String,
    /// `(sql, name, kind)` of each whole-result aggregate.
    aggs: Vec<(String, String, Option<Kind>)>,
}

/// Compiled queries kept per source before the cache is emptied.
const COMPILED_QUERY_CAP: usize = 4096;

impl SqlSource {
    /// `_meshx_declarations`, qualified and quoted for this engine. The ledger
    /// names bypass `ident` on purpose: `ident_ok` rejects the `_meshx` prefix
    /// precisely so no claim can name these tables.
    fn declarations(&self) -> String {
        self.dialect.qualify(&self.schema, "_meshx_declarations")
    }

    /// `_meshx_objects`, likewise.
    fn objects(&self) -> String {
        self.dialect.qualify(&self.schema, "_meshx_objects")
    }

    /// The `n`-th bind marker for this engine.
    fn param(&self, n: usize) -> String {
        self.dialect.placeholder(n)
    }
}

async fn refresh_live(
    src: &SqlSource,
    conn: &mut dyn Connection,
) -> anyhow::Result<Arc<introspect::Schema>> {
    let live = Arc::new(conn.introspect(&src.schema).await?);
    *src.live.write().await = Some(live.clone());
    src.live_generation
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(live)
}

async fn cached_live(
    src: &SqlSource,
    conn: &mut dyn Connection,
) -> anyhow::Result<Arc<introspect::Schema>> {
    if let Some(live) = src.live.read().await.clone() {
        return Ok(live);
    }
    refresh_live(src, conn).await
}

/// The row identity expression for a table: its primary key, whatever that is.
/// Platform tables have `id`; an adopted external table may have `number serial`
/// or a composite key (joined with `|`). "some primary key" suffices.
fn pk_expr(dialect: &dyn Dialect, lt: &introspect::Table) -> anyhow::Result<String> {
    pk_expr_in(dialect, lt, None)
}

/// Same, with every column qualified by a table alias (for joins).
fn pk_expr_in(
    dialect: &dyn Dialect,
    lt: &introspect::Table,
    alias: Option<&str>,
) -> anyhow::Result<String> {
    let qualified = |c: &str| -> anyhow::Result<String> {
        let column = dialect.ident(c)?;
        Ok(match alias {
            Some(a) => format!("{a}.{column}"),
            None => column,
        })
    };
    match lt.primary_key.as_slice() {
        [] => bail!("table '{}' has no primary key", lt.name),
        [one] => qualified(one),
        many => Ok(dialect.concat_ws(
            "|",
            &many
                .iter()
                .map(|c| qualified(c).map(|i| dialect.as_text(&i)))
                .collect::<anyhow::Result<Vec<_>>>()?,
        )),
    }
}

/// A bound source. SQL sources keep every path they always had; a provider
/// (virtual mode) is reached through the query AST instead, so the two
/// are only ever unified at the entry points below.
#[derive(Clone)]
enum SourceHandle {
    Sql(Arc<SqlSource>),
    Provider(Arc<ProviderSource>),
}

impl SourceHandle {
    /// The SQL source, for a path that only makes sense against a database.
    fn require_sql(&self) -> anyhow::Result<&Arc<SqlSource>> {
        match self {
            Self::Sql(s) => Ok(s),
            Self::Provider(p) => bail!(
                "'{}' is a virtual source: it has no schema to reconcile and no ledger",
                p.provider.label()
            ),
        }
    }

    fn sql(&self) -> Result<&Arc<SqlSource>, StoreError> {
        match self {
            Self::Sql(s) => Ok(s),
            Self::Provider(_) => Err(StoreError::Backend(
                "this source is virtual and does not support this operation".into(),
            )),
        }
    }
}

/// A source answered by an adapter in virtual mode.
struct ProviderSource {
    provider: Arc<dyn Provider>,
    /// `describe()` as read once at bind. Fixed: the platform creates nothing
    /// here.
    tables: Vec<Provided>,
}

impl ProviderSource {
    fn table(&self, name: &str) -> Option<&Provided> {
        backend::provider::find_table(&self.tables, name)
    }
}

/// The key under which an attached provider is a source.
pub fn provider_key(name: &str) -> String {
    format!("provider|{name}")
}

#[derive(Clone)]
struct Binding {
    source_key: String,
}

/// An item of a workload whose host interfaces carry a `provider` entry, by
/// item id. A workload's host interfaces apply to every item in it — the
/// syncer service sits next to the adapter — so which item is the
/// adapter is only known at `on_workload_resolved`, by its export.
#[derive(Clone)]
struct AdapterState {
    workload_id: String,
    /// The provider name consumers bind to (`config.provides`).
    name: String,
}

/// Per-holder registration state.
#[derive(Clone)]
struct ComponentState {
    workload_id: String,
    /// hostInterfaces instance name → source.
    bindings: HashMap<String, Binding>,
    /// The holder id, once a claim named it.
    holder: String,
    /// The holder's version as the ledger resolved it: the holder's own number,
    /// or the ledger's for a dynamic claim.
    version: u32,
    /// One claim per bound source, by binding name.
    claims: HashMap<String, Arc<Claim>>,
    state: State,
    data_version: u32,
}

#[derive(Default)]
pub struct QueryStore {
    sources: RwLock<HashMap<String, SourceHandle>>,
    components: RwLock<HashMap<String, ComponentState>>,
    adapters: RwLock<HashMap<String, AdapterState>>,
}

pub fn source_key(database_url: &str, schema: &str) -> String {
    format!("{database_url}|{schema}")
}

/// One source a holder is bound to: the deployment's half of a claim.
#[derive(Clone, Debug)]
pub struct SourceBinding {
    /// The name the declaration refers to (the import label, pre-2.7 the
    /// `open(source)` argument).
    pub name: String,
    pub database_url: String,
    pub schema: String,
    /// Which engine backs the source. A deployment decision.
    pub engine: Engine,
    /// Connections to hold to it; `None` = the default (8). The binding
    /// config key `pool_size` is the same knob for a component.
    pub pool_size: Option<usize>,
}

impl QueryStore {
    pub fn new() -> Self {
        Self::default()
    }

    // -- the dynamic path --------------------------------------------
    //
    // A holder that is not a wasm component — a UI field, a search index, an
    // external app — registers its claims directly instead of through a
    // `requirements` export. These are the same two phases the plugin runs at
    // `on_workload_bind` and `on_workload_resolved`, without the component.

    /// Bind a holder's sources, as `on_workload_bind` does for a component.
    pub async fn bind_holder(
        &self,
        holder_id: &str,
        sources: &[SourceBinding],
    ) -> anyhow::Result<()> {
        let mut bindings = HashMap::new();
        for s in sources {
            if !backend::ident_ok(&s.schema) {
                bail!("invalid schema name '{}'", s.schema);
            }
            self.source(
                &s.database_url,
                &s.schema,
                s.engine,
                s.pool_size.unwrap_or(DEFAULT_POOL_SIZE),
            )
            .await?;
            bindings.insert(
                s.name.clone(),
                Binding {
                    source_key: source_key(&s.database_url, &s.schema),
                },
            );
        }
        self.components.write().await.insert(
            holder_id.to_string(),
            ComponentState {
                workload_id: holder_id.to_string(),
                bindings,
                holder: String::new(),
                version: 0,
                claims: HashMap::new(),
                state: State::Pending,
                data_version: 0,
            },
        );
        Ok(())
    }

    /// Bind a holder to an attached provider in **virtual** mode: the
    /// binding label is the provider's name and every query is forwarded.
    /// Adds to a holder's existing bindings, so the syncer service's shape —
    /// the adapter next to a database source — is expressible here too.
    pub async fn bind_holder_to(&self, holder_id: &str, provider: &str) -> anyhow::Result<()> {
        if !self
            .sources
            .read()
            .await
            .contains_key(&provider_key(provider))
        {
            bail!("no provider named '{provider}' is attached");
        }
        let mut comps = self.components.write().await;
        let state = comps
            .entry(holder_id.to_string())
            .or_insert_with(|| ComponentState {
                workload_id: holder_id.to_string(),
                bindings: HashMap::new(),
                holder: String::new(),
                version: 0,
                claims: HashMap::new(),
                state: State::Pending,
                data_version: 0,
            });
        state.bindings.insert(
            provider.to_string(),
            Binding {
                source_key: provider_key(provider),
            },
        );
        Ok(())
    }

    /// Register one source's claim for a bound holder, as `on_workload_resolved`
    /// does for a component. `Err` is a conflict or an unsatisfiable
    /// claim — the same failure that fails a workload start. Returns the
    /// holder's data version.
    pub async fn declare(
        &self,
        holder_id: &str,
        source: &str,
        claim: Claim,
    ) -> anyhow::Result<u32> {
        self.register(holder_id, vec![(source.to_string(), claim)])
            .await
    }

    /// The bound holders of a workload — its component ids — for a runner that
    /// wants to register a claim on a component's behalf (`seed`).
    pub async fn holders_of_workload(&self, workload_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .components
            .read()
            .await
            .iter()
            .filter(|(_, c)| c.workload_id == workload_id)
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// The state the ledger last recorded for a holder.
    pub async fn state_of(&self, holder_id: &str) -> Option<State> {
        self.components
            .read()
            .await
            .get(holder_id)
            .map(|c| c.state.clone())
    }

    // -- the store surface, scoped to a holder's claim ----------------
    //
    // The WIT `client` resource is a thin wrapper over exactly these three.

    pub async fn query(
        &self,
        holder_id: &str,
        source: &str,
        q: Query,
    ) -> Result<QueryResult, StoreError> {
        run_query(self, holder_id, source, q).await
    }

    pub async fn mutate(
        &self,
        holder_id: &str,
        source: &str,
        batch: Vec<Mutation>,
    ) -> Result<Vec<String>, StoreError> {
        run_mutate(self, holder_id, source, batch).await
    }

    pub async fn describe(&self, holder_id: &str, source: &str) -> Result<Description, StoreError> {
        run_describe(self, holder_id, source).await
    }

    async fn source(
        &self,
        database_url: &str,
        schema: &str,
        engine: Engine,
        pool_size: usize,
    ) -> anyhow::Result<SourceHandle> {
        let key = source_key(database_url, schema);
        if let Some(s) = self.sources.read().await.get(&key) {
            return Ok(s.clone());
        }
        let pool = backend::pool(engine, database_url, pool_size).await?;
        let src = Arc::new(SqlSource {
            schema: schema.to_string(),
            dialect: engine.dialect(),
            pool,
            live: RwLock::new(None),
            live_generation: std::sync::atomic::AtomicU64::new(0),
            compiled: std::sync::Mutex::new(HashMap::new()),
        });
        let handle = SourceHandle::Sql(src);
        self.sources.write().await.insert(key, handle.clone());
        Ok(handle)
    }

    /// Attach a provider under `name`. Its `describe()` is read once
    /// here; the reconciler never runs against it because there is nothing to
    /// reconcile.
    pub async fn attach_provider(
        &self,
        name: &str,
        provider: Arc<dyn Provider>,
    ) -> anyhow::Result<()> {
        let tables = provider
            .describe()
            .await
            .with_context(|| format!("provider '{name}': describe"))?;
        for t in &tables {
            if !backend::ident_ok(&t.table.name) {
                bail!(
                    "provider '{name}' exposes a table with an illegal name '{}'",
                    t.table.name
                );
            }
        }
        self.sources.write().await.insert(
            provider_key(name),
            SourceHandle::Provider(Arc::new(ProviderSource { provider, tables })),
        );
        Ok(())
    }

    /// A source, waiting for a provider whose adapter is still resolving: the
    /// items of one workload resolve in no particular order, and the syncer
    /// service binds the adapter next to it.
    async fn source_by_key_ready(&self, key: &str) -> anyhow::Result<SourceHandle> {
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        loop {
            if let Some(s) = self.sources.read().await.get(key).cloned() {
                return Ok(s);
            }
            if !key.starts_with("provider|") || tokio::time::Instant::now() > deadline {
                bail!("unknown source {key}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn source_by_key(&self, key: &str) -> anyhow::Result<SourceHandle> {
        self.sources
            .read()
            .await
            .get(key)
            .cloned()
            .with_context(|| format!("unknown source {key}"))
    }

    /// Block until the component's declaration is satisfied (or has failed).
    /// Used by `open()` and by the demo runner, so plugin ordering does not matter.
    pub async fn wait_ready(&self, component_id: &str) -> anyhow::Result<()> {
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        loop {
            let state = self
                .components
                .read()
                .await
                .get(component_id)
                .map(|c| c.state.clone());
            match state {
                Some(State::Satisfied) => return Ok(()),
                Some(State::Conflict(c)) => bail!("conflict: {}", conflict_text(&c)),
                Some(State::Unsatisfiable(d)) => bail!("unsatisfiable: {d}"),
                Some(State::Broken(d)) => bail!("broken: {d}"),
                // The component was bound before any plugin's `resolved` hook runs, so
                // `None` means the workload was already torn down (registration failed).
                None => bail!(
                    "component is no longer tracked: its declaration failed and the workload was unbound"
                ),
                _ if tokio::time::Instant::now() > deadline => {
                    bail!("claim not satisfied in time")
                }
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }

    /// Register a holder's claims, one per source: one reconcile pass each.
    /// Conflict / unsatisfiable → `Err`, which fails the workload
    /// start. A source not named keeps whatever claim it had.
    async fn register(
        &self,
        component_id: &str,
        claims: Vec<(String, Claim)>,
    ) -> anyhow::Result<u32> {
        let Some((_, first)) = claims.first() else {
            bail!("nothing to register");
        };
        let holder = first.holder.clone();
        if let Some((s, c)) = claims.iter().find(|(_, c)| c.holder != holder) {
            bail!(
                "claim for source '{s}' names holder '{}', expected '{holder}'",
                c.holder
            );
        }
        let (bindings, workload_id, standing) = {
            let comps = self.components.read().await;
            let c = comps.get(component_id).context("component not bound")?;
            // A refused attempt must not revoke a capability the holder already
            // has: the ledger keeps its satisfied row, and so must the
            // in-memory state, or an open handle would break on someone else's
            // failed deploy.
            let standing = matches!(c.state, State::Satisfied)
                .then(|| (c.claims.clone(), c.version, c.data_version));
            (c.bindings.clone(), c.workload_id.clone(), standing)
        };
        let claims: Vec<(String, Arc<Claim>)> =
            claims.into_iter().map(|(s, c)| (s, Arc::new(c))).collect();
        self.set_state(component_id, &holder, None, State::Pending, None)
            .await;

        let mut data_version = u32::MAX;
        let mut resolved: Option<u32> = None;
        for (source, claim) in &claims {
            let Some(binding) = bindings.get(source) else {
                let d =
                    format!("claim names source '{source}' but the workload has no such binding");
                self.set_state(
                    component_id,
                    &holder,
                    None,
                    State::Unsatisfiable(d.clone()),
                    None,
                )
                .await;
                bail!(d);
            };
            let src = self.source_by_key_ready(&binding.source_key).await?;
            // Records the failure, then restores the standing claims if there
            // were any, so `register` still returns `Err` (failing the
            // workload start) without disarming a handle already in use.
            let fail = async |state: State| {
                self.set_state(component_id, &holder, None, state, None)
                    .await;
                if let Some((claims, version, dv)) = standing.clone() {
                    self.restore(component_id, claims, version, dv).await;
                }
            };
            let hash = claim_hash(claim);
            // A virtual source has nothing to reconcile: the platform creates
            // no objects there, so the claim is verified against the provider's
            // shape and nothing is written.
            let outcome = if let SourceHandle::Provider(p) = &src {
                Ok(verify_provider(p, &claim.tables, claim.version))
            } else {
                reconcile(
                    src.require_sql()?,
                    &holder,
                    claim.version,
                    &hash,
                    &claim.tables,
                )
                .await
            };
            match outcome {
                Ok(Outcome::Satisfied {
                    version,
                    data_version: dv,
                }) => {
                    data_version = data_version.min(dv);
                    resolved = Some(resolved.map_or(version, |v| v.max(version)));
                    self.set_claim(component_id, source, claim.clone()).await;
                }
                Ok(Outcome::Conflict(c)) => {
                    let text = conflict_text(&c);
                    fail(State::Conflict(c)).await;
                    bail!("schema conflict for holder '{holder}': {text}");
                }
                Ok(Outcome::Unsatisfiable(d)) => {
                    fail(State::Unsatisfiable(d.clone())).await;
                    bail!("claim unsatisfiable for holder '{holder}': {d}");
                }
                Err(e) => {
                    fail(State::Broken(format!("{e:#}"))).await;
                    return Err(e);
                }
            }
        }
        if data_version == u32::MAX {
            data_version = 0;
        }
        let version = resolved.unwrap_or(0);
        self.set_state(
            component_id,
            &holder,
            Some(version),
            State::Satisfied,
            Some(data_version),
        )
        .await;
        info!(holder = %holder, version, data_version, %workload_id, "claim satisfied");
        Ok(data_version)
    }

    async fn set_state(
        &self,
        component_id: &str,
        holder: &str,
        version: Option<u32>,
        state: State,
        data_version: Option<u32>,
    ) {
        if let Some(c) = self.components.write().await.get_mut(component_id) {
            c.holder = holder.to_string();
            if let Some(v) = version {
                c.version = v;
            }
            if let Some(dv) = data_version {
                c.data_version = dv;
            }
            c.state = state;
        }
    }

    async fn set_claim(&self, component_id: &str, source: &str, claim: Arc<Claim>) {
        if let Some(c) = self.components.write().await.get_mut(component_id) {
            c.claims.insert(source.to_string(), claim);
        }
    }

    async fn restore(
        &self,
        component_id: &str,
        claims: HashMap<String, Arc<Claim>>,
        version: u32,
        data_version: u32,
    ) {
        if let Some(c) = self.components.write().await.get_mut(component_id) {
            c.claims = claims;
            c.version = version;
            c.data_version = data_version;
            c.state = State::Satisfied;
        }
    }

    async fn record_data_version(&self, component_id: &str, version: u32) -> anyhow::Result<()> {
        let (bindings, holder) = {
            let comps = self.components.read().await;
            let c = comps.get(component_id).context("component not bound")?;
            (c.bindings.clone(), c.holder.clone())
        };
        let version_text = version.to_string();
        for b in bindings.values() {
            let handle = self.source_by_key(&b.source_key).await?;
            // Only a SQL source has a ledger to record a data version in.
            let Ok(src) = handle.require_sql() else {
                continue;
            };
            let mut conn = src.pool.acquire().await?;
            let sql = format!(
                "update {} set data_version = {}, updated_at = {} where holder = {}",
                src.declarations(),
                src.dialect.bind_cast(&src.param(1), Kind::Integer),
                src.dialect.now(),
                src.param(2),
            );
            conn.execute(&sql, &[Some(version_text.as_str()), Some(holder.as_str())])
                .await?;
        }
        if let Some(c) = self.components.write().await.get_mut(component_id) {
            c.data_version = version;
        }
        Ok(())
    }

    /// Human-readable dump of the ledger and the live schema, for the demo.
    pub async fn dump(
        &self,
        database_url: &str,
        schema: &str,
        engine: Engine,
    ) -> anyhow::Result<String> {
        let handle = self
            .source(database_url, schema, engine, DEFAULT_POOL_SIZE)
            .await?;
        let src = handle.require_sql()?;
        let mut conn = src.pool.acquire().await?;
        let dialect = src.dialect;
        // Nothing may have declared yet (an adapter alone has no ledger); the
        // bootstrap is idempotent and only creates the ledger tables.
        bootstrap_ledger(src, conn.as_mut())
            .await
            .context("bootstrap ledger")?;
        let mut out = String::new();
        out.push_str("ledger: declarations\n");
        let declarations_sql = format!(
            "select holder, {}, {}, state, coalesce(detail,''), last_error, {} \
             from {} order by holder",
            dialect.as_text("version"),
            dialect.as_text("data_version"),
            dialect.as_text("last_error_version"),
            src.declarations(),
        );
        for row in conn.query(&declarations_sql, &[]).await? {
            out.push_str(&format!(
                "  {:<12} version={} data_version={} state={} {}\n",
                row.text(0)?,
                row.text(1)?,
                row.text(2)?,
                row.text(3)?,
                row.at(4).unwrap_or_default(),
            ));
            if let Some(err) = row.at(5) {
                out.push_str(&format!(
                    "  {:<12}   last refused attempt: version={} — {}\n",
                    "",
                    row.at(6).unwrap_or("0"),
                    err
                ));
            }
        }
        out.push_str("ledger: objects (provenance)\n");
        let objects_sql = format!(
            "select table_name, column_name, provenance, \
                    case when orphaned_at is null then 'false' else 'true' end \
             from {} order by 1,2",
            src.objects(),
        );
        for row in conn.query(&objects_sql, &[]).await? {
            let col = row.at(1).unwrap_or_default();
            out.push_str(&format!(
                "  {}{:<20} {}{}\n",
                row.text(0)?,
                if col.is_empty() {
                    String::new()
                } else {
                    format!(".{col}")
                },
                row.text(2)?,
                if row.text(3)? == "true" {
                    "  ORPHANED"
                } else {
                    ""
                }
            ));
        }
        out.push_str("live schema (introspected)\n");
        let live = refresh_live(src, conn.as_mut()).await?;
        for (t, lt) in &live.tables {
            out.push_str(&format!(
                "  {t} (pk: {}){}\n",
                lt.primary_key.join(","),
                meta_suffix(&lt.metadata)
            ));
            for (c, lc) in &lt.columns {
                out.push_str(&format!(
                    "    {c:<14} {:<22} {}{}{}\n",
                    lc.sql_type,
                    if lc.nullable { "null" } else { "not null" },
                    match &lc.default_kind {
                        Some(introspect::DefaultKind::Nextval) => " default <sequence>".to_string(),
                        Some(introspect::DefaultKind::Uuid) => " default <uuid>".to_string(),
                        Some(introspect::DefaultKind::Now) => " default <now>".to_string(),
                        Some(introspect::DefaultKind::Literal(d)) => format!(" default {d}"),
                        None => String::new(),
                    },
                    meta_suffix(&lc.metadata)
                ));
            }
            for i in &lt.indexes {
                if !i.primary {
                    out.push_str(&format!(
                        "    index {} on ({}){}{}\n",
                        i.name,
                        i.columns.join(","),
                        if i.unique { " unique" } else { "" },
                        if i.valid { "" } else { " INVALID" }
                    ));
                }
            }
            for f in &lt.foreign_keys {
                out.push_str(&format!(
                    "    fk {} ({}) -> {}({})\n",
                    f.name,
                    f.columns.join(","),
                    f.ref_table,
                    f.ref_columns.join(",")
                ));
            }
        }
        for r in &live.relationships {
            out.push_str(&format!(
                "  relationship {:?}: {}({}) -> {}({}){}\n",
                r.kind,
                r.from_table,
                r.from_columns.join(","),
                r.to_table,
                r.to_columns.join(","),
                r.via_table
                    .as_ref()
                    .map(|v| format!(" via {v}"))
                    .unwrap_or_default()
            ));
        }
        Ok(out)
    }
}

fn meta_suffix(m: &HashMap<String, String>) -> String {
    if m.is_empty() {
        String::new()
    } else {
        let mut kv: Vec<String> = m.iter().map(|(k, v)| format!("{k}={v}")).collect();
        kv.sort();
        format!("  [{}]", kv.join("; "))
    }
}

// ---------------------------------------------------------------------------
// HostPlugin
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl HostPlugin for QueryStore {
    fn id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: [WitInterface::from("meshx:query/schema,store@0.2.0")].into(),
            exports: [WitInterface::from(
                "meshx:query/requirements,provider@0.2.0",
            )]
            .into(),
        }
    }

    fn supports_named_instances(&self) -> bool {
        true
    }

    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        let ours: Vec<&WitInterface> = interfaces
            .iter()
            .filter(|i| i.namespace == "meshx" && i.package == "query")
            .collect();
        if ours.is_empty() {
            return Ok(());
        }

        bindings::meshx::query::schema::add_to_linker::<_, SharedCtx>(
            item.linker()?,
            extract_active_ctx,
        )?;
        bindings::meshx::query::store::add_to_linker::<_, SharedCtx>(
            item.linker()?,
            extract_active_ctx,
        )?;
        // A service binds exactly like a component: the syncer is
        // one, and it is an ordinary holder.
        let (item_id, workload_id) = match item {
            WorkloadItem::Component(c) => (c.id().to_string(), c.workload_id().to_string()),
            WorkloadItem::Service(s) => (s.id().to_string(), s.workload_id().to_string()),
        };

        let mut bindings_map = HashMap::new();
        for iface in ours {
            let name = iface
                .name
                .clone()
                .unwrap_or_else(|| DEFAULT_BINDING.to_string());

            // An adapter entry: the item that exports `provider` —
            // decided at `on_workload_resolved` — becomes provider
            // `config.provides` (default: the binding name); the other items of
            // the workload ignore this entry.
            if iface.interfaces.iter().any(|i| i == "provider") {
                let provides = iface
                    .config
                    .get("provides")
                    .map(str::to_owned)
                    .unwrap_or(name);
                if !backend::ident_ok(&provides) {
                    bail!("invalid provider name '{provides}'");
                }
                self.adapters.write().await.insert(
                    item_id.clone(),
                    AdapterState {
                        workload_id: workload_id.clone(),
                        name: provides,
                    },
                );
                continue;
            }

            // Which engine backs this source, or which adapter answers for it,
            // is a **deployment** decision that lives in the binding config,
            // never in the component. The guest picks a *source*
            // by import label; it cannot pick an engine or a materialization.
            // Omitted engine means Postgres, so bindings written before the
            // MySQL profile existed keep their meaning.
            let provider = iface.config.get("provider").map(str::to_owned);
            if let Some(p) = &provider
                && !backend::ident_ok(p)
            {
                bail!("invalid provider name '{p}'");
            }
            let binding = match (provider, iface.config.expose("database_url")) {
                // Virtual mode: every query is forwarded to the adapter.
                (Some(p), None) => Binding {
                    source_key: provider_key(&p),
                },
                (None, Some(url)) => {
                    let schema = iface
                        .config
                        .get("schema")
                        .context("meshx:query binding needs config.schema")?;
                    if !backend::ident_ok(schema) {
                        bail!("invalid schema name '{schema}'");
                    }
                    let engine = Engine::parse(iface.config.get("engine"))?;
                    // Connections per source: a deployment knob like the engine.
                    let pool_size = match iface.config.get("pool_size") {
                        Some(n) => n
                            .parse::<usize>()
                            .with_context(|| format!("pool_size '{n}'"))?,
                        None => DEFAULT_POOL_SIZE,
                    };
                    self.source(url, schema, engine, pool_size).await?;
                    Binding {
                        source_key: source_key(url, schema),
                    }
                }
                (Some(_), Some(_)) => bail!(
                    "meshx:query binding names both a provider and a database; stored mode is \
                     a syncer service holding a database source"
                ),
                (None, None) => {
                    bail!("meshx:query binding needs config.database_url or config.provider")
                }
            };
            bindings_map.insert(name, binding);
        }

        if bindings_map.is_empty() {
            debug!(component_id = %item_id, "no consumer binding for meshx:query");
            return Ok(());
        }

        self.components.write().await.insert(
            item_id.clone(),
            ComponentState {
                workload_id,
                bindings: bindings_map,
                holder: String::new(),
                version: 0,
                claims: HashMap::new(),
                state: State::Pending,
                data_version: 0,
            },
        );
        debug!(component_id = %item_id, "tracking component for meshx:query");
        Ok(())
    }

    /// instantiate once, `declare()`, register, then `migrate` if the data
    /// version lags. The workload is not "running" until this returns.
    async fn on_workload_resolved(
        &self,
        workload: &ResolvedWorkload,
        component_id: &str,
    ) -> anyhow::Result<()> {
        // The item that exports `provider` is the adapter: read its shape once
        // and attach it. The other items of its workload carry the same entry
        // and are ordinary consumers (the syncer service).
        if let Some(a) = self.adapters.read().await.get(component_id).cloned() {
            match adapter::ComponentProvider::new(&a.name, workload, component_id).await {
                Ok(provider) => {
                    self.attach_provider(&a.name, Arc::new(provider)).await?;
                    info!(component_id, provider = %a.name, "adapter attached");
                    self.components.write().await.remove(component_id);
                    return Ok(());
                }
                Err(_) => {
                    self.adapters.write().await.remove(component_id);
                }
            }
        }
        if !self.components.read().await.contains_key(component_id) {
            return Ok(());
        }
        // wash_runtime::wasmtime::Error is not a std Error, so map explicitly (as mqtt_messaging does).
        let pre = bindings::QueryPre::new(workload.instantiate_pre(component_id).await?).map_err(
            |e| anyhow::anyhow!("component does not export meshx:query/requirements: {e}"),
        )?;
        let mut store = workload.new_store(component_id).await?;
        let instance = pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| anyhow::anyhow!("instantiate: {e}"))?;
        // One claim per bound source: the export is called once per
        // binding name. Async exports run under `run_concurrent`.
        let sources: Vec<String> = {
            let comps = self.components.read().await;
            let mut names: Vec<String> = comps
                .get(component_id)
                .map(|c| c.bindings.keys().cloned().collect())
                .unwrap_or_default();
            names.sort();
            names
        };
        let mut claims = Vec::with_capacity(sources.len());
        for source in &sources {
            let name = source.clone();
            let claim = store
                .run_concurrent(async |accessor| {
                    instance
                        .meshx_query_requirements()
                        .call_claim(accessor, name)
                        .await
                })
                .await
                .and_then(|r| r)
                .map_err(|e| anyhow::anyhow!("requirements.claim({source}) trapped: {e}"))?;
            info!(
                component_id, source, holder = %claim.holder, version = ?claim.version,
                tables = claim.tables.len(),
                "component stated its claim"
            );
            claims.push((source.clone(), claim));
        }
        let steps: Vec<(String, String, Option<u32>)> = claims
            .iter()
            .map(|(s, c)| (s.clone(), c.holder.clone(), c.version))
            .collect();

        let data_version = self.register(component_id, claims).await?;

        for (source, holder, version) in steps {
            // A dynamic claim has no version of its own and nothing to migrate.
            let Some(version) = version else { continue };
            if data_version < version {
                info!(holder = %holder, source, from = data_version, to = version, "running migrate");
                let name = source.clone();
                match store
                    .run_concurrent(async |accessor| {
                        instance
                            .meshx_query_requirements()
                            .call_migrate(accessor, name, data_version, version)
                            .await
                    })
                    .await
                    .and_then(|r| r)
                    .map_err(|e| anyhow::anyhow!("requirements.migrate() trapped: {e}"))?
                {
                    Ok(()) => self.record_data_version(component_id, version).await?,
                    Err(e) => bail!("migrate({source}, {data_version}, {version}) failed: {e}"),
                }
            }
        }
        Ok(())
    }

    async fn on_workload_unbind(
        &self,
        workload_id: &str,
        _interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        // Release: in the real design this drops the lease; here the ledger keeps
        // the declaration so the next pass can compute orphans against it.
        self.components
            .write()
            .await
            .retain(|_, c| c.workload_id != workload_id);
        // An adapter that goes away takes its provider source with it.
        let gone: Vec<String> = {
            let mut adapters = self.adapters.write().await;
            let gone = adapters
                .values()
                .filter(|a| a.workload_id == workload_id)
                .map(|a| a.name.clone())
                .collect();
            adapters.retain(|_, a| a.workload_id != workload_id);
            gone
        };
        let mut sources = self.sources.write().await;
        for name in gone {
            sources.remove(&provider_key(&name));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Host functions: `store`
// ---------------------------------------------------------------------------

impl schema::Host for ActiveCtx<'_> {}

// Every `meshx:query` function is `async func` in WIT, so
// wasmtime binds them concurrently: the host side is the accessor-based
// `HostWithStore` shape, the store data is touched only inside
// `accessor.with(..)`, and the database work is awaited outside it — while it
// runs, the instance's other tasks keep going instead of parking behind it.
impl store::Host for ActiveCtx<'_> {}

impl<T: Send + 'static> store::HostWithStore<T> for SharedCtx {
    async fn open(
        accessor: &Accessor<T, Self>,
        source: String,
    ) -> wash_runtime::wasmtime::Result<Result<Resource<ClientHandle>, StoreError>> {
        let (plugin, component_id) = accessor.with(|mut a| {
            let ctx = a.get();
            (
                ctx.try_get_plugin::<QueryStore>(PLUGIN_ID).ok(),
                ctx.component_id.clone(),
            )
        });
        let Some(plugin) = plugin else {
            return Ok(Err(StoreError::Backend("plugin not available".into())));
        };
        if let Err(e) = plugin.wait_ready(&component_id).await {
            debug!(%component_id, "open() before the declaration was satisfied: {e:#}");
            return Ok(Err(StoreError::SchemaPending));
        }
        let known = plugin
            .components
            .read()
            .await
            .get(component_id.as_ref())
            .map(|c| c.bindings.contains_key(&source))
            .unwrap_or(false);
        if !known {
            return Ok(Err(StoreError::NotClaimed(format!(
                "no binding named '{source}'"
            ))));
        }
        let handle = accessor.with(|mut a| {
            a.get().table.push(ClientHandle {
                component_id,
                source,
            })
        })?;
        Ok(Ok(handle))
    }
}

/// The handle's scope plus the plugin, read under the accessor.
fn handle_scope(
    accessor: &Accessor<impl Send + 'static, SharedCtx>,
    this: &Resource<ClientHandle>,
) -> wash_runtime::wasmtime::Result<(Arc<QueryStore>, Arc<str>, String)> {
    accessor.with(|mut a| {
        let ctx = a.get();
        let h = ctx.table.get(this)?;
        let (component_id, source) = (h.component_id.clone(), h.source.clone());
        let plugin = ctx.try_get_plugin::<QueryStore>(PLUGIN_ID)?;
        Ok((plugin, component_id, source))
    })
}

impl<T: Send + 'static> store::HostClientWithStore<T> for SharedCtx {
    async fn query(
        accessor: &Accessor<T, Self>,
        this: Resource<ClientHandle>,
        q: Query,
    ) -> wash_runtime::wasmtime::Result<Result<QueryResult, StoreError>> {
        let (plugin, component_id, source) = handle_scope(accessor, &this)?;
        Ok(run_query(&plugin, &component_id, &source, q).await)
    }

    async fn mutate(
        accessor: &Accessor<T, Self>,
        this: Resource<ClientHandle>,
        batch: Vec<Mutation>,
    ) -> wash_runtime::wasmtime::Result<Result<Vec<String>, StoreError>> {
        let (plugin, component_id, source) = handle_scope(accessor, &this)?;
        Ok(run_mutate(&plugin, &component_id, &source, batch).await)
    }

    async fn describe(
        accessor: &Accessor<T, Self>,
        this: Resource<ClientHandle>,
    ) -> wash_runtime::wasmtime::Result<Result<Description, StoreError>> {
        let (plugin, component_id, source) = handle_scope(accessor, &this)?;
        Ok(run_describe(&plugin, &component_id, &source).await)
    }
}

impl store::HostClient for ActiveCtx<'_> {
    async fn drop(&mut self, this: Resource<ClientHandle>) -> wash_runtime::wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

/// The claim bound to a handle: the holder's claim on one source, shared
/// rather than copied per request.
struct Scoped {
    handle: SourceHandle,
    claim: Option<Arc<Claim>>,
}

impl Scoped {
    /// The tables claimed on this source; empty when the holder claimed none,
    /// which the claim checks then report as `not-claimed`.
    fn claims(&self) -> &[Table] {
        self.claim
            .as_deref()
            .map(|c| c.tables.as_slice())
            .unwrap_or(&[])
    }

    /// An identity for the claim, for the compiled-query cache key.
    fn claim_id(&self) -> usize {
        self.claim
            .as_ref()
            .map(|c| Arc::as_ptr(c) as usize)
            .unwrap_or(0)
    }
}

async fn scoped_claims(
    plugin: &QueryStore,
    component_id: &str,
    source: &str,
) -> Result<Scoped, StoreError> {
    let (claim, source_key) = {
        let comps = plugin.components.read().await;
        let c = comps
            .get(component_id)
            .ok_or_else(|| StoreError::Backend("component not tracked".into()))?;
        if !matches!(c.state, State::Satisfied) {
            return Err(StoreError::SchemaPending);
        }
        let binding = c
            .bindings
            .get(source)
            .ok_or_else(|| StoreError::NotClaimed(format!("no binding named '{source}'")))?;
        (c.claims.get(source).cloned(), binding.source_key.clone())
    };
    let handle = plugin
        .source_by_key(&source_key)
        .await
        .map_err(|e| StoreError::Backend(e.to_string()))?;
    Ok(Scoped { handle, claim })
}

fn find_table<'a>(claims: &'a [Table], table: &str) -> Result<&'a Table, StoreError> {
    claims.iter().find(|t| t.name == table).ok_or_else(|| {
        StoreError::NotClaimed(format!("table '{table}' is not in this handle's claim"))
    })
}

fn find_column<'a>(t: &'a Table, column: &str) -> Result<&'a Column, StoreError> {
    t.columns.iter().find(|c| c.name == column).ok_or_else(|| {
        StoreError::NotClaimed(format!(
            "column '{}.{column}' is not in this handle's claim",
            t.name
        ))
    })
}

const MAX_LIMIT: u32 = 1_000;
const MAX_COLLECTIONS: usize = 4;
const MAX_COLLECTION_LIMIT: u32 = 100;
const MAX_FILTER_NODES: usize = 128;
const MAX_FILTER_DEPTH: usize = 8;

/// An expanded reference: its SQL alias, the target's claim, and the target's
/// (aliased) primary-key expression.
struct RefJoin<'a> {
    alias: String,
    claim: &'a Table,
    pk: String,
}

/// Every `<ref>.<col>` mentioned by a filter arena or sort list.
fn referenced_refs(nodes: &[FilterNode], sort: &[Sort]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut note = |c: &str| {
        if let Some((r, _)) = c.split_once('.')
            && !out.iter().any(|x| x == r)
        {
            out.push(r.to_string());
        }
    };
    for n in nodes {
        match n {
            FilterNode::Compare(c) => note(&c.column),
            FilterNode::SetTest(t) => note(&t.column),
            FilterNode::NullTest(t) => note(&t.column),
            _ => {}
        }
    }
    for sk in sort {
        note(&sk.column);
    }
    out
}

/// Projection + joins for one table: the SQL select list (aliased `c{i}`), the
/// row column names/kinds to decode with, the join clauses and the ref map.
struct Projection<'a> {
    cols: Vec<(String, Option<Kind>)>,
    select: Vec<String>,
    joins: String,
    refs: HashMap<String, RefJoin<'a>>,
}

#[allow(clippy::too_many_arguments)]
fn project<'a>(
    dialect: &dyn Dialect,
    s: &str,
    claims: &'a [Table],
    live: &introspect::Schema,
    t: &'a Table,
    pk: Option<&str>,
    select: &[String],
    also_join: &[String],
) -> Result<Projection<'a>, StoreError> {
    // Which base columns, and which reference columns; a `<ref>.<col>` select
    // is the only deref form and expands the reference with just those
    // columns. Refs only used by a filter or sort are joined with just their id.
    let mut base_cols: Vec<&Column> = Vec::new();
    let mut ref_cols: Vec<(String, Option<Vec<String>>)> = Vec::new();
    if select.is_empty() {
        base_cols.extend(t.columns.iter());
    } else {
        for sel in select {
            match sel.split_once('.') {
                None => {
                    if sel != "id" {
                        base_cols.push(find_column(t, sel)?);
                    }
                }
                Some((r, c)) => match ref_cols.iter_mut().find(|(name, _)| name == r) {
                    Some((_, subset)) => {
                        if let Some(list) = subset {
                            list.push(c.to_string());
                        }
                    }
                    None => ref_cols.push((r.to_string(), Some(vec![c.to_string()]))),
                },
            }
        }
    }
    for r in also_join {
        if !ref_cols.iter().any(|(name, _)| name == r) {
            ref_cols.push((r.clone(), Some(Vec::new())));
        }
    }

    // `id` first, when the table has one. The anchor path relies on `c0` being
    // the identity, and refuses keyless tables before it gets here.
    let mut cols: Vec<(String, Option<Kind>)> = Vec::new();
    let mut sel: Vec<String> = Vec::new();
    if let Some(pk) = pk {
        cols.push(("id".into(), None));
        sel.push(format!("{} as c0", dialect.as_text(&format!("({pk})"))));
    }
    for c in &base_cols {
        cols.push((c.name.clone(), Some(c.kind)));
        sel.push(format!(
            "{} as c{}",
            dialect.column_text(
                &format!("b.{}", dialect.ident(&c.name).map_err(backend)?),
                c.kind
            ),
            cols.len() - 1
        ));
    }

    // Deref: join on the target's primary key.
    let mut joins = String::new();
    let mut refs: HashMap<String, RefJoin<'a>> = HashMap::new();
    for (i, (col, subset)) in ref_cols.iter().enumerate() {
        let c = find_column(t, col)?;
        let Some(target) = &c.references else {
            return Err(StoreError::NotClaimed(format!(
                "'{}.{col}' is not a reference; only columns claimed with ref-table can be expanded",
                t.name
            )));
        };
        let tc = find_table(claims, target).map_err(|_| {
            StoreError::NotClaimed(format!(
                "expanding '{}.{col}': table '{target}' is not in this handle's claim",
                t.name
            ))
        })?;
        let lt_target = live.tables.get(target).ok_or_else(|| {
            StoreError::Backend(format!("table '{target}' is not in the live schema"))
        })?;
        if lt_target.primary_key.is_empty() {
            return Err(StoreError::NotClaimed(format!(
                "expanding '{}.{col}': '{target}' has no row identity",
                t.name
            )));
        }
        let alias = format!("x{i}");
        let target_pk = pk_expr_in(dialect, lt_target, Some(&alias)).map_err(backend)?;
        joins.push_str(&format!(
            " left join {s}.{} {alias} on {} = {}",
            dialect.ident(target).map_err(backend)?,
            dialect.as_text(&format!("({target_pk})")),
            dialect.as_text(&format!("b.{}", dialect.ident(col).map_err(backend)?)),
        ));
        cols.push((format!("{col}.id"), None));
        sel.push(format!(
            "{} as c{}",
            dialect.as_text(&format!("({target_pk})")),
            cols.len() - 1
        ));
        if let Some(list) = subset {
            for want in list {
                if !tc.columns.iter().any(|x| &x.name == want) {
                    return Err(StoreError::NotClaimed(format!(
                        "column '{target}.{want}' is not in this handle's claim"
                    )));
                }
            }
        }
        for tcol in &tc.columns {
            if let Some(list) = subset
                && !list.iter().any(|x| x == &tcol.name)
            {
                continue;
            }
            cols.push((format!("{col}.{}", tcol.name), Some(tcol.kind)));
            sel.push(format!(
                "{} as c{}",
                dialect.column_text(
                    &format!("{alias}.{}", dialect.ident(&tcol.name).map_err(backend)?),
                    tcol.kind
                ),
                cols.len() - 1
            ));
        }
        refs.insert(
            col.clone(),
            RefJoin {
                alias,
                claim: tc,
                pk: target_pk,
            },
        );
    }
    Ok(Projection {
        cols,
        select: sel,
        joins,
        refs,
    })
}

/// Sort keys (Fibery q/order-by): base columns or `<ref>.<col>` of a joined
/// reference; indexed on their own table. `pk` is appended as the tiebreaker.
fn order_sql(
    dialect: &dyn Dialect,
    t: &Table,
    pk: Option<&str>,
    sort: &[Sort],
    refs: &HashMap<String, RefJoin<'_>>,
) -> Result<String, StoreError> {
    let mut order: Vec<String> = Vec::new();
    for sk in sort {
        let expr = if sk.column == "id" {
            pk.map(str::to_string).ok_or_else(|| {
                StoreError::NotIndexed(format!("'{}' has no row identity to sort by", t.name))
            })?
        } else if let Some((r, c)) = sk.column.split_once('.') {
            let rj = refs.get(r).ok_or_else(|| {
                StoreError::NotClaimed(format!(
                    "sort by '{}': reference '{r}' is not a reference of '{}'",
                    sk.column, t.name
                ))
            })?;
            if c == "id" {
                format!("({})", rj.pk)
            } else {
                let tcol = find_column(rj.claim, c)?;
                if !tcol.index {
                    return Err(StoreError::NotIndexed(format!(
                        "'{}.{}' was not claimed with index",
                        rj.claim.name, tcol.name
                    )));
                }
                format!("{}.{}", rj.alias, dialect.ident(c).map_err(backend)?)
            }
        } else {
            let c = find_column(t, &sk.column)?;
            if !c.index {
                return Err(StoreError::NotIndexed(format!(
                    "'{}.{}' was not claimed with index",
                    t.name, c.name
                )));
            }
            format!("b.{}", dialect.ident(&c.name).map_err(backend)?)
        };
        order.push(format!(
            "{expr}{}",
            if sk.descending { " desc" } else { "" }
        ));
    }
    match pk {
        Some(pk) => order.push(pk.to_string()),
        // No identity to break ties with: every claimed column, so a page is
        // at least stable for identical data.
        None => {
            for c in &t.columns {
                order.push(format!("b.{}", dialect.ident(&c.name).map_err(backend)?));
            }
        }
    }
    Ok(order.join(", "))
}

/// `sum(b.x)`, `count(*)`, … over claimed columns. Returns (sql, row name, kind).
fn aggregate_sql(
    dialect: &dyn Dialect,
    t: &Table,
    aggs: &[Aggregate],
) -> Result<Vec<(String, String, Option<Kind>)>, StoreError> {
    let mut out = Vec::new();
    for a in aggs {
        dialect
            .ident(&a.name)
            .map_err(|_| StoreError::Backend(format!("invalid aggregate name '{}'", a.name)))?;
        let (sql, kind) = match a.function {
            AggregateFn::Count => ("count(*)".to_string(), Some(Kind::Bigint)),
            _ => {
                let c = find_column(t, &a.column)?;
                let numeric = matches!(
                    c.kind,
                    Kind::Integer | Kind::Bigint | Kind::Decimal | Kind::Float
                );
                let col = format!("b.{}", dialect.ident(&c.name).map_err(backend)?);
                match a.function {
                    AggregateFn::Sum | AggregateFn::Avg if !numeric => {
                        return Err(StoreError::NotClaimed(format!(
                            "aggregate '{}': '{}.{}' is not numeric",
                            a.name, t.name, c.name
                        )));
                    }
                    AggregateFn::Sum => (
                        dialect.cast(&format!("sum({col})"), Kind::Float),
                        Some(Kind::Float),
                    ),
                    AggregateFn::Avg => (
                        dialect.cast(&format!("avg({col})"), Kind::Float),
                        Some(Kind::Float),
                    ),
                    AggregateFn::Min => (format!("min({col})"), Some(c.kind)),
                    AggregateFn::Max => (format!("max({col})"), Some(c.kind)),
                    AggregateFn::Count => unreachable!(),
                }
            }
        };
        out.push((dialect.as_text(&format!("({sql})")), a.name.clone(), kind));
    }
    Ok(out)
}

async fn run_query(
    plugin: &QueryStore,
    component_id: &str,
    source: &str,
    q: Query,
) -> Result<QueryResult, StoreError> {
    let scoped = scoped_claims(plugin, component_id, source).await?;
    let claims = scoped.claims();
    let t = find_table(claims, &q.table)?;
    // A provider takes the AST itself: there is no SQL to build and no engine
    // to build it for.
    if let SourceHandle::Provider(p) = &scoped.handle {
        return query_provider(p, t, q).await;
    }
    let src = scoped.handle.sql()?;
    let dialect = src.dialect;
    let s = dialect.ident(&src.schema).map_err(backend)?;
    let tn = dialect.ident(&t.name).map_err(backend)?;
    let mut conn = src.pool.acquire().await.map_err(unavailable)?;
    let live = cached_live(src, conn.as_mut()).await.map_err(backend)?;
    let lt = live.tables.get(&t.name).ok_or_else(|| {
        StoreError::Backend(format!("table '{}' is not in the live schema", t.name))
    })?;
    if q.collections.len() > MAX_COLLECTIONS {
        return Err(StoreError::LimitExceeded(format!(
            "{} collections exceed the maximum of {MAX_COLLECTIONS}",
            q.collections.len()
        )));
    }
    // `limit: 0` asks for no rows: a `total` or aggregates without a page.
    let limit = q.limit.min(MAX_LIMIT);
    // The base table is aliased `b`; expanded references are `x0`, `x1`, …
    // A keyless virtual relation has no row identity: rows carry
    // no `id`, and anything that needs one is refused below.
    let pk: Option<String> = if lt.primary_key.is_empty() {
        None
    } else {
        Some(pk_expr_in(dialect, lt, Some("b")).map_err(backend)?)
    };
    if pk.is_none() {
        if q.anchor.is_some() {
            return Err(StoreError::LimitExceeded(format!(
                "'{}' has no row identity, so it cannot page by anchor",
                t.name
            )));
        }
        if !q.collections.is_empty() {
            return Err(StoreError::NotClaimed(format!(
                "'{}' has no row identity, so nothing can collect through it",
                t.name
            )));
        }
    }

    // ---- compile the shape, or take it from the cache.
    let shape = shape_hash(
        &q,
        scoped.claim_id(),
        src.live_generation
            .load(std::sync::atomic::Ordering::Relaxed),
    );
    let cached = src.compiled.lock().map_err(backend)?.get(&shape).cloned();
    let compiled: Arc<CompiledQuery> = match cached {
        Some(c) => c,
        None => {
            let also = referenced_refs(&q.nodes, &q.sort);
            let proj = project(
                dialect,
                &s,
                claims,
                &live,
                t,
                pk.as_deref(),
                &q.select,
                &also,
            )?;
            // The filter arena compiled to SQL; the values it binds are
            // collected again below in the same order, for hits and misses alike.
            let mut scratch: Vec<String> = Vec::new();
            let where_sql = match q.root {
                None => String::new(),
                Some(root) => {
                    let mut cx = FilterCx {
                        dialect,
                        nodes: &q.nodes,
                        table: t,
                        pk: pk.as_deref(),
                        refs: &proj.refs,
                        params: &mut scratch,
                        visited: 0,
                    };
                    format!(" where {}", cx.compile(root, 0)?)
                }
            };
            let order_by = order_sql(dialect, t, pk.as_deref(), &q.sort, &proj.refs)?;
            let aggs = if q.aggregates.is_empty() {
                Vec::new()
            } else {
                aggregate_sql(dialect, t, &q.aggregates)?
            };
            let c = Arc::new(CompiledQuery {
                select: proj.select.join(", "),
                cols: proj.cols,
                joins: proj.joins,
                where_sql,
                order_by,
                aggs,
            });
            let mut cache = src.compiled.lock().map_err(backend)?;
            if cache.len() >= COMPILED_QUERY_CAP {
                cache.clear();
            }
            cache.insert(shape, c.clone());
            c
        }
    };
    let params = collect_params(&q.nodes, q.root)?;
    let where_sql = compiled.where_sql.as_str();
    let order_by = compiled.order_by.as_str();
    let from_sql = format!("from {s}.{tn} b{}{where_sql}", compiled.joins);
    let bound: Vec<Option<&str>> = params.iter().map(|p| Some(p.as_str())).collect();

    // ---- total + whole-result aggregates (ignoring the page)
    let mut aggregates: Vec<(String, Value)> = Vec::new();
    let total = if q.total {
        let sql = format!("select {} {from_sql}", dialect.as_text("count(*)"));
        let rows = conn.query(&sql, &bound).await.map_err(sqlerr)?;
        let count: i64 = rows
            .first()
            .and_then(|r| r.at(0))
            .and_then(|v| v.parse().ok())
            .unwrap_or_default();
        Some(count.max(0) as u64)
    } else {
        None
    };
    if !compiled.aggs.is_empty() {
        let aggs = &compiled.aggs;
        let sql = format!(
            "select {} {from_sql}",
            aggs.iter()
                .map(|(sql, _, _)| sql.clone())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let rows = conn.query(&sql, &bound).await.map_err(sqlerr)?;
        for (i, (_, name, kind)) in aggs.iter().enumerate() {
            let raw = rows.first().and_then(|r| r.at(i)).map(str::to_string);
            aggregates.push((name.clone(), text_to_value(raw, *kind)));
        }
    }

    // ---- the page: the first rows in sort order, or JMAP-style from an anchor row.
    // There is no offset paging (WIT `query.anchor`): a page starts at the top
    // or at a row the caller already holds.
    let (mut rows, position) = match &q.anchor {
        _ if limit == 0 => (Vec::new(), 0),
        None => {
            let sql = format!(
                "select {} {from_sql} order by {order_by} limit {limit}",
                compiled.select
            );
            let rows = conn.query(&sql, &bound).await.map_err(sqlerr)?;
            (decode_rows(&rows, &compiled.cols), 0)
        }
        Some(anchor) => {
            let pk = pk
                .as_deref()
                .expect("anchor paging was refused without a row identity");
            // Number every row in sort order; the page starts at the anchor's number.
            let mut anchored = params.clone();
            anchored.push(anchor.clone());
            let projected: Vec<String> =
                (0..compiled.cols.len()).map(|i| format!("c{i}")).collect();
            let sql = format!(
                "with q as (select {}, row_number() over (order by {order_by}) - 1 as rn {from_sql}) \
                 select {}, {} as rn from q \
                 where rn >= (select rn from q where c0 = {}) order by rn limit {limit}",
                compiled.select,
                projected.join(", "),
                dialect.as_text("rn"),
                dialect.placeholder(anchored.len()),
            );
            let bound: Vec<Option<&str>> = anchored.iter().map(|p| Some(p.as_str())).collect();
            let rows = conn.query(&sql, &bound).await.map_err(sqlerr)?;
            if rows.is_empty() {
                // Distinguish "anchor missing" from "page past the end".
                let exists_sql = format!(
                    "select 1 from {s}.{tn} b{}{} {} = {}",
                    compiled.joins,
                    if where_sql.is_empty() {
                        " where".to_string()
                    } else {
                        format!("{where_sql} and")
                    },
                    dialect.as_text(&format!("({pk})")),
                    dialect.placeholder(anchored.len()),
                );
                if conn
                    .query(&exists_sql, &bound)
                    .await
                    .map_err(sqlerr)?
                    .is_empty()
                {
                    return Err(StoreError::NotFound(format!(
                        "anchor row {anchor} is not in this result"
                    )));
                }
            }
            let position = rows
                .first()
                .and_then(|r| r.at(compiled.cols.len()))
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0) as u32;
            (decode_rows(&rows, &compiled.cols), position)
        }
    };

    // ---- collections: reverse joins per parent row
    let mut columns: Vec<String> = compiled.cols.iter().map(|(n, _)| n.clone()).collect();
    let mut children: Vec<ChildRows> = Vec::new();
    if !q.collections.is_empty() && !rows.is_empty() {
        // Collections were refused above for a keyless table, so `id` is c0.
        let id_at = columns.iter().position(|c| c == "id").unwrap_or(0);
        let parent_ids: Vec<String> = rows
            .iter()
            .filter_map(|r| match r.get(id_at) {
                Some(Value::Text(id)) => Some(id.clone()),
                _ => None,
            })
            .collect();
        let row_of: HashMap<&str, usize> = parent_ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        for coll in &q.collections {
            dialect.ident(&coll.name).map_err(|_| {
                StoreError::Backend(format!("invalid collection name '{}'", coll.name))
            })?;
            let tc = find_table(claims, &coll.table)?;
            let via = find_column(tc, &coll.via)?;
            if via.references.as_deref() != Some(t.name.as_str()) {
                return Err(StoreError::NotClaimed(format!(
                    "collection '{}': '{}.{}' is not a reference to '{}'",
                    coll.name, tc.name, via.name, t.name
                )));
            }
            if !via.index {
                return Err(StoreError::NotIndexed(format!(
                    "'{}.{}' was not claimed with index",
                    tc.name, via.name
                )));
            }
            let lt_child = live.tables.get(&coll.table).ok_or_else(|| {
                StoreError::Backend(format!("table '{}' is not in the live schema", coll.table))
            })?;
            if lt_child.primary_key.is_empty() {
                return Err(StoreError::NotClaimed(format!(
                    "collection '{}': '{}' has no row identity",
                    coll.name, tc.name
                )));
            }
            let cpk = pk_expr_in(dialect, lt_child, Some("b")).map_err(backend)?;
            let ctn = dialect.ident(&tc.name).map_err(backend)?;
            let via_sql =
                dialect.as_text(&format!("b.{}", dialect.ident(&via.name).map_err(backend)?));
            let no_refs: HashMap<String, RefJoin<'_>> = HashMap::new();

            // One marker per parent id. An `in` list means the same thing on
            // both engines, where a Postgres array literal would not.
            let mut cparams: Vec<String> = parent_ids.clone();
            let markers: Vec<String> = (1..=parent_ids.len())
                .map(|i| dialect.placeholder(i))
                .collect();
            let mut cwhere = format!(" where {via_sql} in ({})", markers.join(", "));
            if let Some(root) = coll.root {
                let mut cx = FilterCx {
                    dialect,
                    nodes: &coll.nodes,
                    table: tc,
                    pk: Some(&cpk),
                    refs: &no_refs,
                    params: &mut cparams,
                    visited: 0,
                };
                cwhere.push_str(&format!(" and ({})", cx.compile(root, 0)?));
            }
            let cbound: Vec<Option<&str>> = cparams.iter().map(|p| Some(p.as_str())).collect();

            // Per-parent aggregates over every matching child.
            if !coll.aggregates.is_empty() {
                let aggs = aggregate_sql(dialect, tc, &coll.aggregates)?;
                let sql = format!(
                    "select {via_sql}, {} from {s}.{ctn} b{cwhere} group by {via_sql}",
                    aggs.iter()
                        .map(|(sql, _, _)| sql.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                // One `<collection>.<name>` column per aggregate; a parent with
                // no children keeps the default (a zero count, else null).
                let first = columns.len();
                for (_, name, kind) in &aggs {
                    columns.push(format!("{}.{name}", coll.name));
                    let default = match kind {
                        Some(Kind::Bigint) => Value::Integer(0),
                        _ => Value::Null,
                    };
                    for prow in rows.iter_mut() {
                        prow.push(default.clone());
                    }
                }
                for arow in conn.query(&sql, &cbound).await.map_err(sqlerr)? {
                    let parent = arow.text(0).map_err(backend)?;
                    let Some(&ri) = row_of.get(parent) else {
                        continue;
                    };
                    for (i, (_, _, kind)) in aggs.iter().enumerate() {
                        let raw = arow.at(i + 1).map(str::to_string);
                        rows[ri][first + i] = text_to_value(raw, *kind);
                    }
                }
            }

            // The child rows themselves, `limit` per parent.
            let climit = coll.limit.min(MAX_COLLECTION_LIMIT);
            if climit > 0 {
                let cproj = project(
                    dialect,
                    &s,
                    claims,
                    &live,
                    tc,
                    Some(&cpk),
                    &coll.select,
                    &[],
                )?;
                let corder = order_sql(dialect, tc, Some(&cpk), &coll.sort, &cproj.refs)?;
                let cprojected: Vec<String> =
                    (0..cproj.cols.len()).map(|i| format!("c{i}")).collect();
                let sql = format!(
                    "select {}, parent_id from (select {}, {via_sql} as parent_id, \
                     row_number() over (partition by {via_sql} order by {corder}) as rn \
                     from {s}.{ctn} b{cwhere}) sub where rn <= {climit} order by parent_id, rn",
                    cprojected.join(", "),
                    cproj.select.join(", ")
                );
                let crows = conn.query(&sql, &cbound).await.map_err(sqlerr)?;
                let parent_idx = cproj.cols.len();
                let ccolumns: Vec<String> = cproj.cols.iter().map(|(n, _)| n.clone()).collect();
                for crow in &crows {
                    let parent = crow.text(parent_idx).map_err(backend)?.to_string();
                    let decoded = decode_rows(std::slice::from_ref(crow), &cproj.cols).remove(0);
                    match children
                        .iter_mut()
                        .find(|c| c.collection == coll.name && c.parent == parent)
                    {
                        Some(c) => c.rows.push(decoded),
                        None => children.push(ChildRows {
                            collection: coll.name.clone(),
                            parent,
                            columns: ccolumns.clone(),
                            rows: vec![decoded],
                        }),
                    }
                }
            }
        }
    }

    Ok(QueryResult {
        columns,
        rows,
        position,
        total,
        aggregates,
        children,
    })
}

// ---------------------------------------------------------------------------
// Provider-backed sources, virtual mode
// ---------------------------------------------------------------------------

/// The provided column a claimed column maps to, if any. `external_id` (and
/// `id`) map to the upstream key, which need not be a listed column.
enum ProvidedRef<'a> {
    Key,
    Column(&'a schema::ColumnInfo),
}

fn provided_ref<'a>(table: &'a Provided, column: &str) -> Option<ProvidedRef<'a>> {
    if column == EXTERNAL_ID || column == "id" {
        return Some(ProvidedRef::Key);
    }
    backend::provider::find_column(table, column).map(ProvidedRef::Column)
}

/// Verify a declaration against a provider.
///
/// No DDL, no ledger, no lock: the upstream owns the shape, so every claim is
/// satisfied or unsatisfiable purely by matching. `index` asks whether the
/// upstream can filter on the column, not for an index to be built.
fn verify_provider(p: &Arc<ProviderSource>, tables: &[Table], version: Option<u32>) -> Outcome {
    for t in tables {
        if matches!(t.access, Access::ReadWrite) {
            return Outcome::Unsatisfiable(format!(
                "'{}' is claimed read-write but this source is read-only",
                t.name
            ));
        }
        let Some(upstream) = p.table(&t.name) else {
            return Outcome::Unsatisfiable(format!(
                "'{}' is not exposed by this source, and the platform cannot create it here",
                t.name
            ));
        };
        for c in &t.columns {
            let (kind, filterable, sortable) = match provided_ref(upstream, &c.name) {
                None => {
                    return Outcome::Unsatisfiable(format!(
                        "'{}.{}' is not exposed by this source",
                        t.name, c.name
                    ));
                }
                Some(ProvidedRef::Key) => {
                    (Kind::Text, key_filterable(upstream), key_sortable(upstream))
                }
                Some(ProvidedRef::Column(uc)) => (uc.kind, filterable(uc), sortable(uc)),
            };
            let _ = sortable;
            if kind != c.kind {
                return Outcome::Unsatisfiable(format!(
                    "'{}.{}' is {:?} upstream but is claimed as {:?}",
                    t.name, c.name, kind, c.kind
                ));
            }
            if c.index && filterable.is_empty() {
                return Outcome::Unsatisfiable(format!(
                    "'{}.{}' is claimed with index but this source cannot filter on it",
                    t.name, c.name
                ));
            }
            // Only the key is unique by construction; nothing else can be
            // enforced here.
            if c.unique && c.name != EXTERNAL_ID {
                return Outcome::Unsatisfiable(format!(
                    "'{}.{}' is claimed unique, which this source cannot enforce",
                    t.name, c.name
                ));
            }
        }
    }
    // The platform holds no data here, so there is never anything to migrate:
    // the data version is the claimed version, as on a first SQL deploy. A
    // dynamic claim has none; a provider has no ledger to number it, so it is 1.
    let version = version.unwrap_or(1);
    Outcome::Satisfied {
        version,
        data_version: version,
    }
}

/// One query, one upstream request.
///
/// The claim boundary is checked here exactly as it is for SQL — the provider
/// only ever sees a query it is allowed to answer — and anything the upstream
/// cannot do is refused rather than emulated. `external_id` is
/// rewritten to the upstream's own key name on the way out and back.
async fn query_provider(
    p: &Arc<ProviderSource>,
    claim: &Table,
    mut q: Query,
) -> Result<QueryResult, StoreError> {
    let table = p.table(&claim.name).ok_or_else(|| {
        StoreError::NotClaimed(format!("'{}' is not exposed by this source", claim.name))
    })?;
    let key = key_of(table).to_string();
    let wants_external_id = claim.columns.iter().any(|c| c.name == EXTERNAL_ID);

    // The upstream's spelling of a claimed column, after the claim check.
    let resolve = |column: &str, op: Option<CompareOp>| -> Result<String, StoreError> {
        let claimed = if column == "id" {
            None
        } else {
            let c = find_column(claim, column)?;
            if !c.index {
                return Err(StoreError::NotIndexed(format!(
                    "'{}.{column}' was not claimed with index",
                    claim.name
                )));
            }
            Some(c)
        };
        let _ = claimed;
        let (name, filterable) = match provided_ref(table, column) {
            Some(ProvidedRef::Key) => (key.clone(), key_filterable(table)),
            Some(ProvidedRef::Column(uc)) => (uc.name.clone(), filterable(uc)),
            None => {
                return Err(StoreError::NotClaimed(format!(
                    "'{}.{column}' is not exposed by this source",
                    claim.name
                )));
            }
        };
        match op {
            Some(op) if !filterable.contains(&op) => Err(StoreError::NotIndexed(format!(
                "this source does not accept {op:?} on '{}.{column}'",
                claim.name
            ))),
            None => Err(StoreError::NotIndexed(format!(
                "this source cannot test '{}.{column}' for null",
                claim.name
            ))),
            _ => Ok(name),
        }
    };

    // Everything the AST names must be claimed *and* supported upstream.
    for node in &mut q.nodes {
        match node {
            FilterNode::Compare(c) => c.column = resolve(&c.column, Some(c.op))?,
            FilterNode::SetTest(t) => t.column = resolve(&t.column, Some(CompareOp::Eq))?,
            FilterNode::NullTest(t) => t.column = resolve(&t.column, None)?,
            FilterNode::All(_) | FilterNode::Any(_) | FilterNode::Not(_) => {}
        }
    }
    for sk in &mut q.sort {
        let sortable = match provided_ref(table, &sk.column) {
            Some(ProvidedRef::Key) => key_sortable(table),
            Some(ProvidedRef::Column(uc)) => sortable(uc),
            None => false,
        };
        let claimed_index =
            sk.column == "id" || find_column(claim, &sk.column).is_ok_and(|c| c.index);
        if !claimed_index || !sortable {
            return Err(StoreError::NotIndexed(format!(
                "this source cannot sort by '{}.{}'",
                claim.name, sk.column
            )));
        }
        if sk.column == "id" || sk.column == EXTERNAL_ID {
            sk.column = key.clone();
        }
    }
    if q.total {
        return Err(StoreError::LimitExceeded(
            "this source does not report an exact total".into(),
        ));
    }
    if !q.aggregates.is_empty() {
        return Err(StoreError::LimitExceeded(
            "this source does not compute aggregates".into(),
        ));
    }
    if !q.collections.is_empty() {
        return Err(StoreError::NotClaimed(
            "this source cannot resolve references or collections".into(),
        ));
    }
    // Projection is applied here, not upstream: the provider answers with its
    // columns and the claim decides what a row is.
    let select = std::mem::take(&mut q.select);
    for sel in &select {
        if sel.contains('.') {
            // `<ref>.<column>` is a deref, and a plugin-virtual source has no
            // engine to join in.
            return Err(StoreError::NotClaimed(format!(
                "'{sel}': this source cannot resolve references"
            )));
        }
        if sel != "id" {
            find_column(claim, sel)?;
        }
    }

    let mut result = p.provider.query(&q).await?;
    // The provider answers with the upstream's columns; keep only what this
    // handle claimed (and selected), so the claim is still the capability.
    let id_at = result.columns.iter().position(|c| c == "id");
    if wants_external_id
        && let Some(id_at) = id_at
        && !result.columns.iter().any(|c| c == EXTERNAL_ID)
    {
        result.columns.push(EXTERNAL_ID.to_string());
        for row in &mut result.rows {
            let id = row.get(id_at).cloned().unwrap_or(Value::Null);
            row.push(id);
        }
    }
    let keep: Vec<usize> = result
        .columns
        .iter()
        .enumerate()
        .filter(|(_, name)| {
            *name == "id"
                || (claim.columns.iter().any(|c| &c.name == *name)
                    && (select.is_empty() || select.iter().any(|s| s == *name)))
        })
        .map(|(i, _)| i)
        .collect();
    result.columns = keep.iter().map(|&i| result.columns[i].clone()).collect();
    for row in &mut result.rows {
        *row = keep
            .iter()
            .map(|&i| row.get(i).cloned().unwrap_or(Value::Null))
            .collect();
    }
    Ok(result)
}

/// The description of a provider-backed source in virtual mode: the upstream's
/// capabilities rather than an engine's, and nothing the platform created.
fn describe_provider(p: &Arc<ProviderSource>, claims: &[Table]) -> Description {
    let tables = claims
        .iter()
        .map(|t| {
            let upstream = p.table(&t.name);
            schema::TableInfo {
                name: t.name.clone(),
                primary_key: upstream
                    .map(|u| u.table.primary_key.clone())
                    .unwrap_or_default(),
                // Keyset paging by the upstream key is all a virtual source
                // offers: no total, no aggregates, no writes.
                capabilities: upstream
                    .map(|_| vec![schema::TableCapability::KeysetPaging])
                    .unwrap_or_default(),
                columns: t
                    .columns
                    .iter()
                    .map(|c| {
                        let (kind, capabilities) =
                            match upstream.and_then(|u| provided_ref(u, &c.name)) {
                                Some(ProvidedRef::Key) => {
                                    let u = upstream.expect("key implies a table");
                                    (Kind::Text, key_capabilities(u))
                                }
                                Some(ProvidedRef::Column(uc)) => (uc.kind, uc.capabilities.clone()),
                                None => (c.kind, Vec::new()),
                            };
                        schema::ColumnInfo {
                            name: c.name.clone(),
                            kind,
                            nullable: true,
                            // Only the key is unique by construction.
                            unique: c.name == EXTERNAL_ID || c.name == "id",
                            references: None,
                            capabilities,
                        }
                    })
                    .collect(),
            }
        })
        .collect();
    Description {
        state: State::Satisfied,
        // None of the SQL profile's capabilities hold: nothing to create, no
        // join, no transaction. A guest sees an empty list and adapts.
        capabilities: Vec::new(),
        tables,
    }
}

/// Text rows to column-major values, in the projection's column order.
fn decode_rows(rows: &[TextRow], cols: &[(String, Option<Kind>)]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|r| {
            cols.iter()
                .enumerate()
                .map(|(i, (_, kind))| text_to_value(r.at(i).map(str::to_string), *kind))
                .collect()
        })
        .collect()
}

/// The hash of a query's **shape** — everything the SQL depends on and
/// nothing the bound values do — together with the claim (`decl`, by
/// identity) and the catalog generation it is compiled against.
fn shape_hash(q: &Query, decl: usize, live_generation: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    decl.hash(&mut h);
    live_generation.hash(&mut h);
    q.table.hash(&mut h);
    for node in &q.nodes {
        match node {
            FilterNode::Compare(c) => {
                0u8.hash(&mut h);
                c.column.hash(&mut h);
                (c.op as u8).hash(&mut h);
            }
            FilterNode::SetTest(t) => {
                1u8.hash(&mut h);
                t.column.hash(&mut h);
                t.negate.hash(&mut h);
                // One placeholder per value: the count is part of the shape.
                t.values.len().hash(&mut h);
            }
            FilterNode::NullTest(t) => {
                2u8.hash(&mut h);
                t.column.hash(&mut h);
                t.negate.hash(&mut h);
                t.or_empty.hash(&mut h);
            }
            FilterNode::All(c) => {
                3u8.hash(&mut h);
                c.hash(&mut h);
            }
            FilterNode::Any(c) => {
                4u8.hash(&mut h);
                c.hash(&mut h);
            }
            FilterNode::Not(c) => {
                5u8.hash(&mut h);
                c.hash(&mut h);
            }
        }
    }
    q.root.hash(&mut h);
    q.select.hash(&mut h);
    for sk in &q.sort {
        sk.column.hash(&mut h);
        sk.descending.hash(&mut h);
    }
    for a in &q.aggregates {
        a.name.hash(&mut h);
        (a.function as u8).hash(&mut h);
        a.column.hash(&mut h);
    }
    h.finish()
}

/// The bound values of a filter arena, in the order `FilterCx::compile`
/// numbers their placeholders: a compare binds one, a set test one per value,
/// a null test none, children in order. Guarded like `compile`, so a cyclic
/// arena is a typed error here too.
fn collect_params(nodes: &[FilterNode], root: Option<u32>) -> Result<Vec<String>, StoreError> {
    fn walk(
        nodes: &[FilterNode],
        idx: u32,
        depth: usize,
        visited: &mut usize,
        out: &mut Vec<String>,
    ) -> Result<(), StoreError> {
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
            .get(idx as usize)
            .ok_or_else(|| StoreError::Backend(format!("filter node {idx} out of range")))?;
        match node {
            FilterNode::Compare(c) => out.push(value_to_text(&c.value)),
            FilterNode::SetTest(t) => out.extend(t.values.iter().map(value_to_text)),
            FilterNode::NullTest(_) => {}
            FilterNode::All(children) | FilterNode::Any(children) => {
                for ch in children {
                    walk(nodes, *ch, depth + 1, visited, out)?;
                }
            }
            FilterNode::Not(ch) => walk(nodes, *ch, depth + 1, visited, out)?,
        }
        Ok(())
    }
    let mut out = Vec::new();
    if let Some(root) = root {
        walk(nodes, root, 0, &mut 0, &mut out)?;
    }
    Ok(out)
}

/// Compiles the filter arena (WIT `filter-node`) to a SQL boolean expression.
struct FilterCx<'a> {
    dialect: &'a dyn Dialect,
    nodes: &'a [FilterNode],
    table: &'a Table,
    /// The row identity expression (aliased), for `id` compares; `None` on a
    /// keyless relation.
    pk: Option<&'a str>,
    /// Joined references, for `<ref>.<column>` leaves.
    refs: &'a HashMap<String, RefJoin<'a>>,
    params: &'a mut Vec<String>,
    visited: usize,
}

impl FilterCx<'_> {
    fn compile(&mut self, idx: u32, depth: usize) -> Result<String, StoreError> {
        if depth > MAX_FILTER_DEPTH {
            return Err(StoreError::LimitExceeded(format!(
                "filter nesting deeper than {MAX_FILTER_DEPTH}"
            )));
        }
        self.visited += 1;
        if self.visited > MAX_FILTER_NODES {
            return Err(StoreError::LimitExceeded(format!(
                "filter has more than {MAX_FILTER_NODES} nodes"
            )));
        }
        let node = self
            .nodes
            .get(idx as usize)
            .ok_or_else(|| StoreError::Backend(format!("filter node {idx} out of range")))?;
        match node {
            FilterNode::Compare(c) => self.compare(c),
            FilterNode::SetTest(t) => self.set_test(t),
            FilterNode::NullTest(t) => self.null_test(t),
            FilterNode::All(children) => self.group(children, " and ", "true", depth),
            FilterNode::Any(children) => self.group(children, " or ", "false", depth),
            FilterNode::Not(child) => Ok(format!("(not {})", self.compile(*child, depth + 1)?)),
        }
    }

    fn group(
        &mut self,
        children: &[u32],
        joiner: &str,
        empty: &str,
        depth: usize,
    ) -> Result<String, StoreError> {
        if children.is_empty() {
            return Ok(empty.into());
        }
        let parts = children
            .iter()
            .map(|c| self.compile(*c, depth + 1))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(format!("({})", parts.join(joiner)))
    }

    /// The column of a filter leaf — claimed and indexed on its own table;
    /// `<ref>.<col>` reaches into a joined reference. Returns the left-hand SQL
    /// and the claimed type the bound parameter must be cast to; a row identity
    /// is text on every backend.
    fn column(&self, column: &str) -> Result<(String, Option<Kind>), StoreError> {
        let (claim, alias, pk, name) = match column.split_once('.') {
            Some((r, c)) => {
                let rj = self.refs.get(r).ok_or_else(|| {
                    StoreError::NotClaimed(format!(
                        "'{r}' is not a reference of '{}'",
                        self.table.name
                    ))
                })?;
                (rj.claim, rj.alias.as_str(), Some(rj.pk.as_str()), c)
            }
            None => (self.table, "b", self.pk, column),
        };
        if name == "id" {
            let pk = pk.ok_or_else(|| {
                StoreError::NotIndexed(format!("'{}' has no row identity to filter by", claim.name))
            })?;
            return Ok((self.dialect.as_text(&format!("({pk})")), None));
        }
        let c = find_column(claim, name)?;
        if !c.index {
            return Err(StoreError::NotIndexed(format!(
                "'{}.{}' was not claimed with index",
                claim.name, c.name
            )));
        }
        Ok((
            format!("{alias}.{}", self.dialect.ident(&c.name).map_err(backend)?),
            Some(c.kind),
        ))
    }

    fn set_test(&mut self, t: &store::SetTest) -> Result<String, StoreError> {
        let (lhs, kind) = self.column(&t.column)?;
        if t.values.is_empty() {
            return Ok(if t.negate { "true" } else { "false" }.into());
        }
        let dialect = self.dialect;
        let placeholders = t
            .values
            .iter()
            .map(|v| {
                self.params.push(value_to_text(v));
                bind_as(dialect, self.params.len(), kind)
            })
            .collect::<Vec<_>>()
            .join(", ");
        Ok(format!(
            "({lhs} {} ({placeholders}))",
            if t.negate { "not in" } else { "in" }
        ))
    }

    fn null_test(&mut self, t: &store::NullTest) -> Result<String, StoreError> {
        let (lhs, _) = self.column(&t.column)?;
        let test = if t.or_empty {
            format!("({lhs} is null or {} = '')", self.dialect.as_text(&lhs))
        } else {
            format!("({lhs} is null)")
        };
        Ok(if t.negate {
            format!("(not {test})")
        } else {
            test
        })
    }

    fn compare(&mut self, f: &Compare) -> Result<String, StoreError> {
        let (lhs, kind) = self.column(&f.column)?;
        self.params.push(value_to_text(&f.value));
        Ok(format!(
            "{lhs} {} {}",
            match f.op {
                CompareOp::Eq => "=",
                CompareOp::Ne => "<>",
                CompareOp::Lt => "<",
                CompareOp::Lte => "<=",
                CompareOp::Gt => ">",
                CompareOp::Gte => ">=",
            },
            bind_as(self.dialect, self.params.len(), kind)
        ))
    }
}

async fn run_mutate(
    plugin: &QueryStore,
    component_id: &str,
    source: &str,
    batch: Vec<Mutation>,
) -> Result<Vec<String>, StoreError> {
    let scoped = scoped_claims(plugin, component_id, source).await?;
    let claims = scoped.claims();
    let handle = &scoped.handle;
    if let SourceHandle::Provider(_) = handle {
        // a batch cannot be atomic across the adapter boundary, so
        // writes are not offered here at all rather than offered without the
        // guarantee.
        return Err(StoreError::ReadOnly(
            "this source is virtual and read-only".into(),
        ));
    }
    let src = handle.sql()?;
    let dialect = src.dialect;
    let s = dialect.ident(&src.schema).map_err(backend)?;
    let mut conn = src.pool.acquire().await.map_err(unavailable)?;
    let live = cached_live(src, conn.as_mut()).await.map_err(backend)?;
    // A single insert, patch or delete is one statement, and one statement is
    // already atomic: no `begin`/`commit` round trips for it. An upsert reads
    // its id back afterwards, so it keeps the transaction.
    let single = batch.len() == 1 && !matches!(batch[0], Mutation::Upsert(_));
    if !single {
        conn.begin().await.map_err(sqlerr)?;
    }
    let result = mutate_all(dialect, conn.as_mut(), claims, &live, &s, &batch).await;
    if !single {
        match &result {
            Ok(_) => conn.commit().await.map_err(sqlerr)?,
            // On MySQL this returns the ledger and data rows but not any DDL; the
            // mutate path emits no DDL, so a batch is still all-or-nothing here.
            Err(_) => conn.rollback().await.map_err(sqlerr)?,
        }
    }
    result
}

/// One batch, inside the caller's transaction (a batch is one
/// transaction).
async fn mutate_all(
    dialect: &dyn Dialect,
    conn: &mut dyn Connection,
    claims: &[Table],
    live: &introspect::Schema,
    s: &str,
    batch: &[Mutation],
) -> Result<Vec<String>, StoreError> {
    let mut ids = Vec::new();
    for m in batch {
        if let Mutation::Upsert(u) = m {
            ids.push(upsert_one(dialect, conn, claims, live, s, u).await?);
            continue;
        }
        let (table, values, id, delete) = match m {
            Mutation::Insert(i) => (&i.table, Some(&i.values), None, false),
            Mutation::Patch(p) => (&p.table, Some(&p.values), Some(&p.id), false),
            Mutation::Delete(d) => (&d.table, None, Some(&d.id), true),
            Mutation::Upsert(_) => unreachable!("handled above"),
        };
        let t = find_table(claims, table)?;
        if !matches!(t.access, Access::ReadWrite) {
            return Err(StoreError::ReadOnly(format!(
                "table '{}' was claimed read-only",
                t.name
            )));
        }
        let tn = dialect.ident(&t.name).map_err(backend)?;
        let lt = live.tables.get(&t.name).ok_or_else(|| {
            StoreError::Backend(format!("table '{}' is not in the live schema", t.name))
        })?;
        let pk = pk_expr(dialect, lt).map_err(backend)?;
        let pk_text = dialect.as_text(&format!("({pk})"));
        let touch = if lt.columns.contains_key("updated_at") {
            format!(", updated_at = {}", dialect.now())
        } else {
            String::new()
        };
        // A platform-created table has an `id` the host can generate, which is
        // what lets an insert work without `returning` (MySQL has none).
        let platform_key = platform_generated_key(lt);
        let mut generated_id: Option<String> = None;
        // An insert MAY carry its own `id` on such a table (`generated-id`:
        // "inserts may omit the key", not "must"); a fixture that wants stable
        // ids does. Anywhere else `id` is not a column a caller can set.
        let mut supplied_id: Option<String> = None;

        let mut names = Vec::new();
        let mut params: Vec<Option<String>> = Vec::new();
        let mut casts = Vec::new();
        for (name, value) in values.into_iter().flatten() {
            if name == "id" {
                if !platform_key || delete || id.is_some() {
                    return Err(StoreError::NotClaimed(format!(
                        "'{}.id' is the row identity and cannot be set here",
                        t.name
                    )));
                }
                supplied_id = Some(value_to_text(value));
                continue;
            }
            let c = find_column(t, name)?;
            names.push(dialect.ident(&c.name).map_err(backend)?);
            params.push(value_param(value));
            casts.push(dialect.bind_cast(&dialect.placeholder(params.len()), c.kind));
        }

        let sql = match (delete, id) {
            // By-id delete: never query-shaped. A row other
            // tables reference is refused by the foreign key the reconciler created.
            (true, Some(id)) => {
                params.push(Some(id.clone()));
                format!(
                    "delete from {s}.{tn} where {pk_text} = {}",
                    dialect.placeholder(params.len())
                )
            }
            (true, None) => unreachable!("delete carries an id"),
            (false, None) => {
                if platform_key {
                    let new_id = supplied_id
                        .take()
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    params.push(Some(new_id.clone()));
                    names.push(dialect.ident("id").map_err(backend)?);
                    casts.push(dialect.placeholder(params.len()));
                    generated_id = Some(new_id);
                } else if !dialect.returning() {
                    // An adopted table whose key the engine generates, on an
                    // engine that cannot return it in the same statement.
                    return Err(StoreError::Backend(format!(
                        "inserting into '{}' needs the key returned, which this source does not support",
                        t.name
                    )));
                }
                format!(
                    "insert into {s}.{tn} ({}) values ({}){}",
                    names.join(", "),
                    casts.join(", "),
                    if generated_id.is_none() {
                        format!(" returning {pk_text}")
                    } else {
                        String::new()
                    }
                )
            }
            (false, Some(id)) => {
                params.push(Some(id.clone()));
                format!(
                    "update {s}.{tn} set {}{touch} where {pk_text} = {}",
                    names
                        .iter()
                        .zip(&casts)
                        .map(|(n, c)| format!("{n} = {c}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    dialect.placeholder(params.len())
                )
            }
        };
        let bound: Vec<Option<&str>> = params.iter().map(|p| p.as_deref()).collect();

        match (&generated_id, id) {
            // Host-generated key: nothing to read back.
            (Some(new_id), _) => {
                conn.execute(&sql, &bound).await.map_err(sqlerr)?;
                ids.push(new_id.clone());
            }
            // Engine-generated key on an insert: read it from the statement.
            (None, None) => {
                let rows = conn.query(&sql, &bound).await.map_err(sqlerr)?;
                let key = rows
                    .first()
                    .and_then(|r| r.at(0))
                    .ok_or_else(|| {
                        StoreError::Backend(format!("insert into '{}' returned no key", t.name))
                    })?
                    .to_string();
                ids.push(key);
            }
            // Update or delete: the id is the input, and a zero-row result means
            // there was nothing with that id.
            (None, Some(id)) => {
                let affected = conn.execute(&sql, &bound).await.map_err(sqlerr)?;
                if affected == 0 {
                    return Err(StoreError::NotFound(format!(
                        "{}: no row with id {}",
                        t.name, id
                    )));
                }
                ids.push(id.clone());
            }
        }
    }
    Ok(ids)
}

/// `upsert`: insert, or patch the row that already
/// carries `values[key_column]`. The key column must be claimed `unique` by
/// this handle — that claim is what guarantees the unique index the engine's
/// conflict clause needs — and a value for it must be present. A platform id
/// is minted for a new row and kept for an existing one; the id that applies
/// is read back afterwards, which is the one shape both engines share (MySQL
/// has no `returning`).
async fn upsert_one(
    dialect: &dyn Dialect,
    conn: &mut dyn Connection,
    claims: &[Table],
    live: &introspect::Schema,
    s: &str,
    u: &store::Upsert,
) -> Result<String, StoreError> {
    let t = find_table(claims, &u.table)?;
    if !matches!(t.access, Access::ReadWrite) {
        return Err(StoreError::ReadOnly(format!(
            "table '{}' was claimed read-only",
            t.name
        )));
    }
    let key = find_column(t, &u.key_column)?;
    if !key.unique {
        return Err(StoreError::NotClaimed(format!(
            "'{}.{}' was not claimed unique, so it cannot key an upsert",
            t.name, key.name
        )));
    }
    let tn = dialect.ident(&t.name).map_err(backend)?;
    let lt = live.tables.get(&t.name).ok_or_else(|| {
        StoreError::Backend(format!("table '{}' is not in the live schema", t.name))
    })?;
    let pk = pk_expr(dialect, lt).map_err(backend)?;
    let pk_text = dialect.as_text(&format!("({pk})"));
    let key_ident = dialect.ident(&key.name).map_err(backend)?;

    let mut names = Vec::new();
    let mut params: Vec<Option<String>> = Vec::new();
    let mut casts = Vec::new();
    let mut assignments = Vec::new();
    let mut key_value: Option<String> = None;
    for (name, value) in &u.values {
        let c = find_column(t, name)?;
        let ident = dialect.ident(&c.name).map_err(backend)?;
        params.push(value_param(value));
        casts.push(dialect.bind_cast(&dialect.placeholder(params.len()), c.kind));
        if c.name == key.name {
            key_value = Some(value_to_text(value));
        } else {
            assignments.push(format!("{ident} = {}", dialect.excluded(&c.name)));
        }
        names.push(ident);
    }
    let Some(key_value) = key_value else {
        return Err(StoreError::NotClaimed(format!(
            "upsert into '{}' carries no value for its key column '{}'",
            t.name, key.name
        )));
    };
    if platform_generated_key(lt) {
        // A fresh id for the insert half; the update half leaves the row's own.
        params.push(Some(uuid::Uuid::new_v4().to_string()));
        names.push(dialect.ident("id").map_err(backend)?);
        casts.push(dialect.placeholder(params.len()));
    }
    if lt.columns.contains_key("updated_at") {
        assignments.push(format!(
            "{} = {}",
            dialect.quote("updated_at"),
            dialect.now()
        ));
    }
    if assignments.is_empty() {
        // Nothing to update but the key itself: a no-op update keeps the
        // statement valid on both engines.
        assignments.push(format!("{key_ident} = {}", dialect.excluded(&key.name)));
    }
    let sql = format!(
        "insert into {s}.{tn} ({}) values ({}) {}",
        names.join(", "),
        casts.join(", "),
        dialect.upsert(&[key.name.as_str()], &assignments)
    );
    let bound: Vec<Option<&str>> = params.iter().map(|p| p.as_deref()).collect();
    conn.execute(&sql, &bound).await.map_err(sqlerr)?;

    // Whichever row now carries the key is the one the caller wrote.
    let lookup = format!(
        "select {pk_text} from {s}.{tn} where {key_ident} = {}",
        dialect.bind_cast(&dialect.placeholder(1), key.kind)
    );
    let rows = conn
        .query(&lookup, &[Some(key_value.as_str())])
        .await
        .map_err(sqlerr)?;
    rows.first()
        .and_then(|r| r.at(0))
        .map(str::to_string)
        .ok_or_else(|| {
            StoreError::Backend(format!(
                "upsert into '{}' left no row with that key",
                t.name
            ))
        })
}

/// Does this table carry the platform key (`id`) the reconciler creates? If so
/// the host generates the value; otherwise the key is the table's own.
fn platform_generated_key(lt: &introspect::Table) -> bool {
    lt.primary_key.len() == 1 && lt.primary_key[0] == "id" && lt.columns.contains_key("id")
}

async fn run_describe(
    plugin: &QueryStore,
    component_id: &str,
    source: &str,
) -> Result<Description, StoreError> {
    let scoped = scoped_claims(plugin, component_id, source).await?;
    let claims = scoped.claims();
    if let SourceHandle::Provider(p) = &scoped.handle {
        return Ok(describe_provider(p, claims));
    }
    let src = scoped.handle.sql()?;
    let mut conn = src.pool.acquire().await.map_err(unavailable)?;
    let live = refresh_live(src, conn.as_mut()).await.map_err(backend)?;
    let tables = claims
        .iter()
        .map(|t| {
            let lt = live.tables.get(&t.name);
            schema::TableInfo {
                name: t.name.clone(),
                primary_key: lt.map(|l| l.primary_key.clone()).unwrap_or_default(),
                capabilities: table_capabilities(src.dialect, lt, t),
                columns: t
                    .columns
                    .iter()
                    .map(|c| {
                        let lc = lt.and_then(|l| l.columns.get(&c.name));
                        // What the live column *is*: another holder
                        // may have added the constraint this one never claimed.
                        // A unique index over the column, or over the hidden
                        // hash of it on an engine that cannot key the column.
                        let hash_column = format!("{UNIQUE_HASH_PREFIX}{}", c.name);
                        let unique = lt.is_some_and(|l| {
                            l.has_unique_on(&c.name) || l.has_unique_on(&hash_column)
                        });
                        let references = lt.and_then(|l| {
                            l.foreign_keys
                                .iter()
                                .find(|fk| fk.columns.len() == 1 && fk.columns[0] == c.name)
                                .map(|fk| fk.ref_table.clone())
                        });
                        schema::ColumnInfo {
                            name: c.name.clone(),
                            kind: c.kind,
                            nullable: lc.map(|l| l.nullable).unwrap_or(true),
                            unique,
                            references,
                            capabilities: column_capabilities(src.dialect, c),
                        }
                    })
                    .collect(),
            }
        })
        .collect();
    Ok(Description {
        state: State::Satisfied,
        // Capabilities, never the backend's name (infrastructure concern).
        capabilities: src.dialect.capabilities(),
        tables,
    })
}

/// What this table supports beyond its claim.
///
/// Each entry mirrors something the query or mutate path actually enforces, so
/// a guest that feature-detects and a guest that just tries cannot disagree.
fn table_capabilities(
    dialect: &dyn Dialect,
    lt: Option<&introspect::Table>,
    claim: &Table,
) -> Vec<schema::TableCapability> {
    use schema::TableCapability as Cap;
    let mut caps = Vec::new();
    let Some(lt) = lt else { return caps };
    let virtual_table = lt.kind.is_virtual();

    if platform_generated_key(lt) {
        // The platform key implies both: `id`/`created_at`/`updated_at` exist,
        // and an insert may omit the key because the host generates it.
        caps.push(Cap::PlatformOwned);
        caps.push(Cap::GeneratedId);
    }
    if !lt.primary_key.is_empty() {
        caps.push(Cap::KeysetPaging);
    }
    // Both SQL profiles resolve references and aggregates in one statement,
    // including across a view or foreign table (engine-virtual).
    if dialect
        .capabilities()
        .iter()
        .any(|c| matches!(c, schema::SourceCapability::CrossTableJoin))
    {
        caps.push(Cap::Deref);
    }
    caps.push(Cap::ExactTotal);
    caps.push(Cap::Aggregatable);
    // A virtual relation is not writable through the claim: the engine may
    // accept an update to a simple view, but nothing here can guarantee it.
    if matches!(claim.access, Access::ReadWrite) && !virtual_table {
        caps.push(Cap::Writable);
    }
    caps
}

/// What this column supports. `filterable` is absent rather than
/// empty when the column was not claimed with `index`, which is the same rule
/// the query path enforces as `not-indexed`.
fn column_capabilities(_dialect: &dyn Dialect, claim: &Column) -> Vec<schema::ColumnCapability> {
    use schema::ColumnCapability as Cap;
    let mut caps = Vec::new();
    if claim.index {
        // Both SQL profiles accept every comparison operator on an indexed
        // column. A source that accepted only some would list only those.
        caps.push(Cap::Filterable(vec![
            CompareOp::Eq,
            CompareOp::Ne,
            CompareOp::Lt,
            CompareOp::Lte,
            CompareOp::Gt,
            CompareOp::Gte,
        ]));
        caps.push(Cap::Sortable);
    }
    // `sum`/`avg` are refused over a non-numeric column by `aggregate_sql`;
    // `count`/`min`/`max` work anywhere and are not what this reports.
    if matches!(
        claim.kind,
        Kind::Integer | Kind::Bigint | Kind::Decimal | Kind::Float
    ) {
        caps.push(Cap::Aggregatable);
    }
    caps
}

fn backend<E: std::fmt::Display>(e: E) -> StoreError {
    StoreError::Backend(e.to_string())
}

/// The source could not be reached at all: a pool that could not hand out a
/// connection, a socket that closed. Retryable, and says so.
fn unavailable<E: std::fmt::Display>(e: E) -> StoreError {
    StoreError::Unavailable(e.to_string())
}

/// Postgres errors carry the useful part (SQLSTATE + message) behind `as_db_error`;
/// `Display` alone says only "db error".
/// A driver error on its way to a guest. Each backend profile has already
/// formatted it as `code: message` (see their `db_error`), so the code a guest
/// sees on `/boundary` is the engine's own.
fn sqlerr(e: anyhow::Error) -> StoreError {
    classify_db_error(format!("{e}"))
}

/// Sort a driver error into the `store-error` class a guest can act on
/// (WIT: `forbidden` / `timeout` / `throttled` / `unavailable`, else
/// `backend`). The profiles format a server error as `code: message`, so the
/// class is read off the code — a SQLSTATE on Postgres, a number on MySQL —
/// and the message stays verbatim in the payload.
fn classify_db_error(msg: String) -> StoreError {
    let code = msg.split_once(':').map(|(c, _)| c.trim()).unwrap_or("");
    let class = match code {
        // Postgres SQLSTATE
        "57014" | "55P03" => Some(0),
        "42501" => Some(3),
        "53300" => Some(2),
        c if c.starts_with("08") || matches!(c, "57P01" | "57P02" | "57P03") => Some(1),
        c if c.starts_with("28") => Some(3),
        c if c.starts_with("53") => Some(2),
        // MySQL error numbers
        "1205" | "1969" | "3024" => Some(0),
        "1040" | "1203" | "1226" => Some(2),
        "1044" | "1045" | "1142" | "1143" | "1227" | "1370" => Some(3),
        "1053" | "1077" | "1079" | "2002" | "2003" | "2006" | "2013" => Some(1),
        _ => None,
    };
    let class = class.or_else(|| {
        // A driver-level failure carries no code; the message is all there is.
        let lower = msg.to_ascii_lowercase();
        if lower.contains("connection closed")
            || lower.contains("connection refused")
            || lower.contains("broken pipe")
            || lower.contains("connection reset")
        {
            Some(1)
        } else if lower.contains("timed out") {
            Some(0)
        } else {
            None
        }
    });
    match class {
        Some(0) => StoreError::Timeout(msg),
        Some(1) => StoreError::Unavailable(msg),
        Some(2) => StoreError::Throttled(msg),
        Some(3) => StoreError::Forbidden(msg),
        _ => StoreError::Backend(msg),
    }
}

// ---------------------------------------------------------------------------
// The reconciler
// ---------------------------------------------------------------------------

enum Outcome {
    Satisfied { version: u32, data_version: u32 },
    Conflict(Conflict),
    Unsatisfiable(String),
}

#[derive(Clone)]
struct MergedColumn {
    kind: Kind,
    required: bool,
    default: Option<Value>,
    index: bool,
    unique: bool,
    references: Option<String>,
    holders: Vec<String>,
}

#[derive(Default)]
struct MergedTable {
    columns: BTreeMap<String, MergedColumn>,
    holders: Vec<String>,
    /// Holders claiming the table read-write.
    writers: Vec<String>,
}

type Join = BTreeMap<String, MergedTable>;

/// Join the declarations: the lattice. Order-independent; a type or default disagreement is a conflict.
fn join(decls: &[(String, Vec<Table>)]) -> Result<Join, JoinError> {
    let mut out: Join = BTreeMap::new();
    for (holder, tables) in decls {
        for t in tables {
            let mt = out.entry(t.name.clone()).or_default();
            mt.holders.push(holder.clone());
            if matches!(t.access, Access::ReadWrite) {
                mt.writers.push(holder.clone());
            }
            for c in &t.columns {
                if c.required && c.default.is_none() {
                    return Err(JoinError::Invalid(format!(
                        "{holder}: '{}.{}' is required without a default",
                        t.name, c.name
                    )));
                }
                match mt.columns.get_mut(&c.name) {
                    None => {
                        mt.columns.insert(
                            c.name.clone(),
                            MergedColumn {
                                kind: c.kind,
                                required: c.required,
                                default: c.default.clone(),
                                index: c.index,
                                unique: c.unique,
                                references: c.references.clone(),
                                holders: vec![holder.clone()],
                            },
                        );
                    }
                    Some(m) => {
                        m.kind = match widest(m.kind, c.kind) {
                            Some(k) => k,
                            None => {
                                return Err(JoinError::Conflict(Conflict {
                                    table: t.name.clone(),
                                    column: c.name.clone(),
                                    ours: kind_str(c.kind).to_string(),
                                    theirs: kind_str(m.kind).to_string(),
                                    holder: m.holders.join("/"),
                                }));
                            }
                        };
                        if let (Some(a), Some(b)) = (&m.default, &c.default)
                            && value_to_text(a) != value_to_text(b)
                        {
                            return Err(JoinError::Conflict(Conflict {
                                table: t.name.clone(),
                                column: c.name.clone(),
                                ours: format!("default {}", value_to_text(b)),
                                theirs: format!("default {}", value_to_text(a)),
                                holder: m.holders.join("/"),
                            }));
                        }
                        if c.default.is_some() {
                            m.default = c.default.clone();
                        }
                        if let (Some(a), Some(b)) = (&m.references, &c.references)
                            && a != b
                        {
                            return Err(JoinError::Conflict(Conflict {
                                table: t.name.clone(),
                                column: c.name.clone(),
                                ours: format!("references {b}"),
                                theirs: format!("references {a}"),
                                holder: m.holders.join("/"),
                            }));
                        }
                        if c.references.is_some() {
                            m.references = c.references.clone();
                        }
                        m.required |= c.required;
                        m.index |= c.index;
                        m.unique |= c.unique;
                        m.holders.push(holder.clone());
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Why a join failed: two holders disagree (a `conflict`, reported as such),
/// or one claim is malformed on its own.
enum JoinError {
    Conflict(Conflict),
    Invalid(String),
}

/// One line a person can act on: the column, what this claim asked for, what
/// stands, and who holds it.
fn conflict_text(c: &Conflict) -> String {
    format!(
        "'{}.{}': this claim wants {} but {} holds {}",
        c.table, c.column, c.ours, c.holder, c.theirs
    )
}

fn widest(a: Kind, b: Kind) -> Option<Kind> {
    use Kind::*;
    match (a, b) {
        (x, y) if x == y => Some(x),
        (Integer, Bigint) | (Bigint, Integer) => Some(Bigint),
        _ => None,
    }
}

/// One reconcile pass for one holder against one source. Runs in a
/// transaction under a per-schema advisory lock; on any DDL failure the
/// transaction is rolled back and the declaration is recorded unsatisfiable.
async fn reconcile(
    src: &SqlSource,
    holder: &str,
    version: Option<u32>,
    hash: &str,
    tables: &[Table],
) -> anyhow::Result<Outcome> {
    let dialect = src.dialect;
    for t in tables {
        dialect.ident(&t.name)?;
        for c in &t.columns {
            dialect.ident(&c.name)?;
            if matches!(c.name.as_str(), "id" | "created_at" | "updated_at") {
                return Ok(Outcome::Unsatisfiable(format!(
                    "'{}' is platform-owned and cannot be claimed",
                    c.name
                )));
            }
            // WIT `column-claim.default`: the variant must match the kind, and a
            // bytes column takes none — neither engine spells a binary default
            // the same way, and nothing needs one.
            if let Some(d) = &c.default
                && let Some(why) = default_mismatch(c.kind, d)
            {
                return Ok(Outcome::Unsatisfiable(format!(
                    "'{}.{}': {why}",
                    t.name, c.name
                )));
            }
        }
    }
    let s = dialect.ident(&src.schema)?;
    // One connection for the whole pass: the reconcile lock below is
    // session-scoped, and the transaction inside must sit on the same session.
    let mut conn = src.pool.acquire().await?;

    bootstrap_ledger(src, conn.as_mut())
        .await
        .context("bootstrap ledger")?;

    // Serialize every pass on this source. Session-scoped on both
    // profiles, so it is released explicitly rather than by the transaction.
    conn.lock(&src.schema).await?;
    let outcome = reconcile_locked(src, conn.as_mut(), holder, version, hash, tables, &s).await;
    conn.unlock(&src.schema).await?;
    let outcome = outcome?;

    // Persist a failed outcome outside the rolled-back transaction. A refused
    // attempt never touches a standing declaration: if the holder already has a
    // row (typically an older version still running), only `last_error*` is
    // written; a holder seen for the first time gets a row in the failed state,
    // which the join above ignores.
    let (state, detail) = match &outcome {
        Outcome::Satisfied { .. } => {
            if let Err(e) = refresh_live(src, conn.as_mut()).await {
                warn!("refresh live schema after reconcile: {e:#}");
            }
            return Ok(outcome);
        }
        Outcome::Conflict(c) => ("conflict", conflict_text(c)),
        Outcome::Unsatisfiable(d) => ("unsatisfiable", d.clone()),
    };
    // A dynamic claim refused before the ledger numbered it is recorded at 0:
    // the column is not null, and 0 is "never numbered" (a holder's own
    // versions start at 1).
    let version_text = Some(version.unwrap_or(0).to_string());
    let claims_json = serde_json::to_string(&claims_to_json(tables))?;
    let now = dialect.now();
    // Every marker is bound once: `version` and `detail` each appear twice in
    // the row, so their values are passed twice rather than reusing a marker.
    let failed_sql = format!(
        "insert into {} (holder, version, data_version, hash, claims, state, detail, \
                         last_error, last_error_version, last_error_at) \
         values ({}, {}, {}, {}, {}, {}, {}, {}, {}, {now}) {}",
        src.declarations(),
        dialect.placeholder(1),
        dialect.bind_cast(&dialect.placeholder(2), Kind::Integer),
        dialect.bind_cast(&dialect.placeholder(3), Kind::Integer),
        dialect.placeholder(4),
        dialect.bind_cast(&dialect.placeholder(5), Kind::Json),
        dialect.placeholder(6),
        dialect.placeholder(7),
        dialect.placeholder(8),
        dialect.bind_cast(&dialect.placeholder(9), Kind::Integer),
        dialect.upsert(
            &["holder"],
            &[
                format!("last_error = {}", dialect.excluded("last_error")),
                format!(
                    "last_error_version = {}",
                    dialect.excluded("last_error_version")
                ),
                format!("last_error_at = {now}"),
            ],
        ),
    );
    conn.execute(
        &failed_sql,
        &[
            Some(holder),
            version_text.as_deref(),
            version_text.as_deref(),
            Some(hash),
            Some(&claims_json),
            Some(state),
            Some(&detail),
            Some(&detail),
            version_text.as_deref(),
        ],
    )
    .await?;
    Ok(outcome)
}

/// The three-way diff and add-only DDL. `Ok(Err(outcome))` is a
/// clean refusal; `Err` is a DDL failure (→ unsatisfiable).
/// Org namespace + ledger tables, idempotent, outside any transaction.
async fn bootstrap_ledger(src: &SqlSource, conn: &mut dyn Connection) -> anyhow::Result<()> {
    let dialect = src.dialect;
    if let Some(create) = dialect.create_namespace(&src.schema) {
        conn.batch(&create).await?;
    }
    let timestamp = dialect.timestamp_type();
    let now = dialect.now();
    conn.batch(&format!(
        "create table if not exists {} (
           holder varchar(191) primary key, version int not null, data_version int not null default 0,
           hash text not null, claims {} not null, state text not null, detail text,
           last_error text, last_error_version int, last_error_at {timestamp},
           updated_at {timestamp} not null default {now})",
        src.declarations(),
        dialect.json_type(),
    ))
    .await?;
    conn.batch(&format!(
        "create table if not exists {} (
           table_name varchar(191) not null, column_name varchar(191) not null default '',
           provenance text not null, orphaned_at {timestamp},
           primary key (table_name, column_name))",
        src.objects(),
    ))
    .await?;
    Ok(())
}

/// One reconcile pass, with the source lock already held.
///
/// The ledger writes run in a transaction so a refused deploy leaves no
/// standing claim. On a profile without transactional DDL that transaction does
/// not cover the schema changes — but `apply` is only reached once the join has
/// succeeded, so a refusal emits no DDL on either profile.
#[allow(clippy::too_many_arguments)]
async fn reconcile_locked(
    src: &SqlSource,
    conn: &mut dyn Connection,
    holder: &str,
    version: Option<u32>,
    hash: &str,
    tables: &[Table],
    s: &str,
) -> anyhow::Result<Outcome> {
    conn.begin().await?;
    let result = reconcile_in_transaction(src, conn, holder, version, hash, tables, s).await;
    match result {
        Ok(Outcome::Satisfied {
            version,
            data_version,
        }) => {
            conn.commit().await?;
            Ok(Outcome::Satisfied {
                version,
                data_version,
            })
        }
        // A refused or failed pass leaves no standing claim. The rollback is
        // best-effort on a profile without transactional DDL, but `apply` only
        // emits DDL once the join has succeeded, so a refusal applied none.
        other => {
            conn.rollback().await?;
            other
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_in_transaction(
    src: &SqlSource,
    conn: &mut dyn Connection,
    holder: &str,
    version: Option<u32>,
    hash: &str,
    tables: &[Table],
    s: &str,
) -> anyhow::Result<Outcome> {
    let dialect = src.dialect;
    let declarations = src.declarations();

    let previous = conn
        .query(
            &format!(
                "select {}, hash from {declarations} where holder = {}",
                dialect.as_text("version"),
                dialect.placeholder(1)
            ),
            &[Some(holder)],
        )
        .await?;
    let prev_version = previous
        .first()
        .and_then(|r| r.at(0))
        .and_then(|v| v.parse::<u32>().ok());
    let prev_hash = previous.first().and_then(|r| r.at(1));
    // The holder's own number, or — for a dynamic claim — the ledger's: an
    // unchanged claim keeps its number, a changed one takes the next.
    let version: u32 = match version {
        Some(v) => v,
        None => match (prev_version, prev_hash) {
            (Some(v), Some(h)) if h == hash => v,
            (Some(v), _) => v + 1,
            _ => 1,
        },
    };
    let version_text = version.to_string();

    // A lower version than recorded is a rollback — accepted, logged.
    if let Some(prev) = prev_version
        && prev > version
    {
        info!(
            holder,
            from = prev,
            to = version,
            "rollback: lower version accepted"
        );
    }

    // Upsert this holder's declaration as pending. Every marker gets its own
    // bound value: MySQL's positional `?` cannot be referenced twice.
    let claims_json = serde_json::to_string(&claims_to_json(tables))?;
    let assignments = [
        format!("version = {}", dialect.excluded("version")),
        format!("hash = {}", dialect.excluded("hash")),
        format!("claims = {}", dialect.excluded("claims")),
        "state = 'pending'".to_string(),
        "detail = null".to_string(),
        format!("updated_at = {}", dialect.now()),
    ];
    let upsert_sql = format!(
        "insert into {declarations} (holder, version, data_version, hash, claims, state) \
         values ({}, {}, {}, {}, {}, 'pending') {}",
        dialect.placeholder(1),
        dialect.bind_cast(&dialect.placeholder(2), Kind::Integer),
        dialect.bind_cast(&dialect.placeholder(3), Kind::Integer),
        dialect.placeholder(4),
        dialect.bind_cast(&dialect.placeholder(5), Kind::Json),
        dialect.upsert(&["holder"], &assignments),
    );
    conn.execute(
        &upsert_sql,
        &[
            Some(holder),
            Some(&version_text),
            Some(&version_text),
            Some(hash),
            Some(&claims_json),
        ],
    )
    .await?;

    // Every *satisfied* holder plus this one (just written as pending). A holder
    // whose last attempt was refused keeps no standing claim, so its row must
    // not shape anyone else's join.
    let mut decls: Vec<(String, Vec<Table>)> = Vec::new();
    let mut data_version = 0u32;
    let live_sql = format!(
        "select holder, {}, {} from {declarations} where state = 'satisfied' or holder = {}",
        dialect.as_text("claims"),
        dialect.as_text("data_version"),
        dialect.placeholder(1),
    );
    for row in conn.query(&live_sql, &[Some(holder)]).await? {
        let h = row.text(0)?.to_string();
        let claims: serde_json::Value = serde_json::from_str(row.text(1)?)?;
        if h == holder {
            data_version = row.text(2)?.parse().unwrap_or_default();
        }
        decls.push((h, claims_from_json(&claims)?));
    }
    // The registering holder joins last: the standing holders already agree
    // with each other, so a conflict always surfaces while merging this claim
    // and `conflict.ours` is this claim's side of it.
    decls.sort_by_key(|(h, _)| h == holder);

    let outcome = match apply(dialect, conn, s, &decls, tables).await {
        Ok(Ok(())) => {
            let satisfied = format!(
                "update {declarations} set state = 'satisfied', detail = null, \
                 last_error = null, last_error_version = null, last_error_at = null \
                 where holder = {}",
                dialect.placeholder(1)
            );
            conn.execute(&satisfied, &[Some(holder)]).await?;
            return Ok(Outcome::Satisfied {
                version,
                data_version,
            });
        }
        Ok(Err(outcome)) => outcome,
        Err(e) => Outcome::Unsatisfiable(format!("{e:#}")),
    };
    Ok(outcome)
}

async fn apply(
    dialect: &dyn Dialect,
    conn: &mut dyn Connection,
    s: &str,
    decls: &[(String, Vec<Table>)],
    _this: &[Table],
) -> anyhow::Result<Result<(), Outcome>> {
    debug!(holders = decls.len(), "reconcile: joining declarations");
    let joined = match join(decls) {
        Ok(j) => j,
        Err(JoinError::Conflict(c)) => {
            debug!(conflict = %conflict_text(&c), "reconcile: conflict");
            return Ok(Err(Outcome::Conflict(c)));
        }
        Err(JoinError::Invalid(d)) => {
            debug!(%d, "reconcile: malformed claim");
            return Ok(Err(Outcome::Unsatisfiable(d)));
        }
    };
    let schema_name = s.trim_matches(|c| c == '"' || c == '`');
    // Introspect first: the live database is the truth. On a profile
    // without `if not exists` DDL this is also what makes each op idempotent.
    debug!("reconcile: introspecting");
    let live = conn.introspect(schema_name).await?;
    debug!(tables = live.tables.len(), "reconcile: introspected");

    // Provenance: anything live that the ledger does not know was created externally.
    let objects = dialect.qualify(schema_name, "_meshx_objects");
    let mut known: HashMap<(String, String), bool> = HashMap::new();
    for row in conn
        .query(
            &format!("select table_name, column_name, provenance from {objects}"),
            &[],
        )
        .await?
    {
        known.insert(
            (row.text(0)?.to_string(), row.text(1)?.to_string()),
            row.text(2)? == "platform",
        );
    }
    for (t, lt) in &live.tables {
        let mut unknown: Vec<(String, String)> = Vec::new();
        if !known.contains_key(&(t.clone(), String::new())) {
            unknown.push((t.clone(), String::new()));
        }
        for c in lt.columns.keys() {
            if matches!(c.as_str(), "id" | "created_at" | "updated_at") {
                continue;
            }
            if !known.contains_key(&(t.clone(), c.clone())) {
                unknown.push((t.clone(), c.clone()));
            }
        }
        for key in unknown {
            record_object(dialect, conn, schema_name, &key.0, &key.1, "external").await?;
            known.insert(key, false);
        }
    }

    let timestamp = dialect.timestamp_type();
    let now = dialect.now();
    for (table, mt) in &joined {
        let tn = dialect.ident(table)?;
        match live.tables.get(table) {
            None => {
                let mut defs = vec![
                    format!("{} {}", dialect.quote("id"), dialect.platform_key_def()),
                    format!(
                        "{} {timestamp} not null default {now}",
                        dialect.quote("created_at")
                    ),
                    format!(
                        "{} {timestamp} not null default {now}",
                        dialect.quote("updated_at")
                    ),
                ];
                for (c, mc) in &mt.columns {
                    defs.push(column_def(dialect, c, mc)?);
                }
                let ddl = format!("create table {s}.{tn} ({})", defs.join(", "));
                info!(%ddl, "reconcile");
                conn.batch(&ddl).await.with_context(|| ddl.clone())?;
                record_object(dialect, conn, schema_name, table, "", "platform").await?;
                for (c, mc) in &mt.columns {
                    record_object(dialect, conn, schema_name, table, c, "platform").await?;
                    ensure_index(dialect, conn, schema_name, s, table, c, mc, None).await?;
                }
            }
            Some(lt) => {
                if lt.primary_key.is_empty() {
                    // Decision 11: a keyless *virtual* relation is claimable
                    // read-only, without a row identity. A keyless stored table
                    // is not: needs some key to write by.
                    if !lt.kind.is_virtual() {
                        return Ok(Err(Outcome::Unsatisfiable(format!(
                            "table '{table}' has no primary key, so it has no row identity"
                        ))));
                    }
                    if !mt.writers.is_empty() {
                        return Ok(Err(Outcome::Unsatisfiable(format!(
                            "'{table}' is a keyless virtual relation and is read-only; {} claims it read-write",
                            mt.writers.join("/")
                        ))));
                    }
                }
                // a virtual object's shape is owned elsewhere. The
                // claim is satisfied or unsatisfiable by introspection alone;
                // the reconciler never alters it.
                if lt.kind.is_virtual() {
                    for (c, mc) in &mt.columns {
                        match lt.columns.get(c) {
                            None => {
                                return Ok(Err(Outcome::Unsatisfiable(format!(
                                    "'{table}.{c}' is claimed but '{table}' is virtual and does not \
                                     expose it; the platform cannot add columns here"
                                ))));
                            }
                            Some(lc) => {
                                if dialect.compatible(&lc.udt, mc.kind) == Compatibility::Mismatch {
                                    return Ok(Err(Outcome::Unsatisfiable(format!(
                                        "'{table}.{c}' exists as {} but is claimed as {:?}, and \
                                         '{table}' is virtual so it cannot be altered",
                                        lc.sql_type, mc.kind
                                    ))));
                                }
                                // `index` on a virtual column asks whether the
                                // source can filter on it, not for an index to
                                // be built.
                                if (mc.index || mc.unique) && !lt.has_index_on(c) {
                                    return Ok(Err(Outcome::Unsatisfiable(format!(
                                        "'{table}.{c}' is claimed with index but '{table}' is \
                                         virtual and exposes no index on it"
                                    ))));
                                }
                            }
                        }
                    }
                    continue;
                }
                for (c, mc) in &mt.columns {
                    let cn = dialect.ident(c)?;
                    match lt.columns.get(c) {
                        None => {
                            // The `None` arm already proves the column is absent
                            // from the live schema, so `if not exists` is only a
                            // belt-and-braces guard where the engine has it.
                            let ddl = format!(
                                "alter table {s}.{tn} add column {}{}",
                                if dialect.ddl_if_not_exists() {
                                    "if not exists "
                                } else {
                                    ""
                                },
                                column_def(dialect, c, mc)?
                            );
                            info!(%ddl, "reconcile");
                            conn.batch(&ddl).await.with_context(|| ddl.clone())?;
                            record_object(dialect, conn, schema_name, table, c, "platform").await?;
                        }
                        Some(lc) => {
                            match dialect.compatible(&lc.udt, mc.kind) {
                                Compatibility::Ok => {}
                                Compatibility::Widen(to) => {
                                    let ddl = format!(
                                        "alter table {s}.{tn} {}",
                                        dialect.alter_column_type(&cn, &to)
                                    );
                                    info!(%ddl, "reconcile (widen)");
                                    conn.batch(&ddl).await.with_context(|| ddl.clone())?;
                                }
                                Compatibility::Mismatch => {
                                    return Ok(Err(Outcome::Unsatisfiable(format!(
                                        "'{table}.{c}' exists as {} but is claimed as {:?} ({})",
                                        lc.sql_type,
                                        mc.kind,
                                        if known
                                            .get(&(table.clone(), c.clone()))
                                            .copied()
                                            .unwrap_or(false)
                                        {
                                            "platform"
                                        } else {
                                            "external"
                                        }
                                    ))));
                                }
                            }
                            if mc.required && lc.nullable {
                                if !dialect.can_require_existing_column() {
                                    return Ok(Err(Outcome::Unsatisfiable(format!(
                                        "'{table}.{c}' exists nullable and this source cannot make an existing column required"
                                    ))));
                                }
                                // Backfill, then constrain: making
                                // the column `not null` fails on existing NULLs
                                // and the claim is unsatisfiable — data is never
                                // touched either way.
                                for clause in dialect.set_column_required(
                                    &cn,
                                    &dialect.column_type(mc.kind),
                                    &dialect
                                        .default_expr(mc.kind, &sql_literal(mc.default.as_ref())),
                                ) {
                                    let ddl = format!("alter table {s}.{tn} {clause}");
                                    info!(%ddl, "reconcile (require)");
                                    conn.batch(&ddl).await.with_context(|| ddl.clone())?;
                                }
                            }
                        }
                    }
                    ensure_index(dialect, conn, schema_name, s, table, c, mc, Some(lt)).await?;
                }
            }
        }
    }

    // References (`ref-table`): a foreign key added NOT VALID and then
    // validated, so the scan takes no exclusive lock. Existing data that violates
    // it fails the statement → unsatisfiable; the data is never touched.
    for (table, mt) in &joined {
        let tn = dialect.ident(table)?;
        for (c, mc) in &mt.columns {
            let Some(target) = &mc.references else {
                continue;
            };
            if live
                .tables
                .get(table)
                .and_then(|lt| lt.foreign_key_from(c))
                .is_some()
            {
                continue;
            }
            let target_pk = match live.tables.get(target) {
                Some(lt) if lt.primary_key.len() == 1 => lt.primary_key[0].clone(),
                Some(lt) if lt.primary_key.is_empty() => {
                    return Ok(Err(Outcome::Unsatisfiable(format!(
                        "'{table}.{c}' references '{target}', which has no row identity"
                    ))));
                }
                Some(lt) => {
                    warn!(table, column = %c, target, pk = ?lt.primary_key, "reference to a composite-key table is not supported");
                    continue;
                }
                None if joined.contains_key(target) => "id".to_string(),
                None => {
                    return Ok(Err(Outcome::Unsatisfiable(format!(
                        "'{table}.{c}' references '{target}', which nobody claims and does not exist"
                    ))));
                }
            };
            // A foreign key is an index on the referencing column, and the
            // column never changes to fit an index: where the engine
            // cannot key an unbounded text column, the reference stays
            // claim-checked (the target must be held) without an
            // engine constraint, as on an engine that has none.
            let live_type = live
                .tables
                .get(table)
                .and_then(|lt| lt.columns.get(c))
                .map(|col| col.udt.as_str());
            if !dialect.keys_whole_column(mc.kind, live_type) {
                info!(table, column = %c, target, "reference is claim-checked only: this engine cannot key the column whole");
                continue;
            }
            let cn = dialect.ident(c)?;
            let constraint = dialect.quote(&format!("fk_{table}_{c}"));
            let target_qualified = format!("{s}.{}", dialect.ident(target)?);
            for clause in dialect.add_foreign_key(
                &constraint,
                &cn,
                &target_qualified,
                &dialect.ident(&target_pk)?,
            ) {
                let ddl = format!("alter table {s}.{tn} {clause}");
                info!(%ddl, "reconcile (reference)");
                conn.batch(&ddl).await.with_context(|| ddl.clone())?;
            }
        }
    }

    // Garbage collection, simple form: platform objects nobody claims are
    // marked orphaned (never dropped); re-claimed ones are un-orphaned.
    for ((t, c), is_platform) in &known {
        if !*is_platform {
            continue;
        }
        // A hidden unique-hash column is held by the unique claim on its base
        // column, and orphans with it.
        let claimed = joined
            .get(t)
            .map(|mt| {
                c.is_empty()
                    || mt.columns.contains_key(c)
                    || c.strip_prefix(UNIQUE_HASH_PREFIX)
                        .is_some_and(|base| mt.columns.get(base).is_some_and(|m| m.unique))
            })
            .unwrap_or(false);
        let set = if claimed {
            "orphaned_at = null".to_string()
        } else {
            format!("orphaned_at = coalesce(orphaned_at, {now})")
        };
        let sql = format!(
            "update {objects} set {set} where table_name = {} and column_name = {}",
            dialect.placeholder(1),
            dialect.placeholder(2),
        );
        conn.execute(&sql, &[Some(t.as_str()), Some(c.as_str())])
            .await?;
    }
    Ok(Ok(()))
}

/// Create the index a claim asks for unless the live table already has one that
/// serves it (fiber's reader did not cover indexes; this is why ours does). An
/// existing unique index also satisfies a plain `index` claim.
/// Create the index a claim asks for unless the live table already has one that
/// serves it. The `lt.has_*` checks are what make this idempotent on an engine
/// with no `create index if not exists` (MySQL, verified).
#[allow(clippy::too_many_arguments)]
async fn ensure_index(
    dialect: &dyn Dialect,
    conn: &mut dyn Connection,
    schema_name: &str,
    s: &str,
    table: &str,
    c: &str,
    mc: &MergedColumn,
    lt: Option<&introspect::Table>,
) -> anyhow::Result<()> {
    let tn = dialect.ident(table)?;
    let cn = dialect.ident(c)?;
    let guard = if dialect.ddl_if_not_exists() {
        "if not exists "
    } else {
        ""
    };
    // The same DDL whether the column already existed or is being created:
    // the physical column never changes to fit an index, the index
    // adapts to the column.
    let live_type = lt
        .and_then(|t| t.columns.get(c))
        .map(|col| col.udt.as_str());
    let whole = dialect.keys_whole_column(mc.kind, live_type);
    if mc.unique {
        let hash_column = format!("{UNIQUE_HASH_PREFIX}{c}");
        if lt.is_some_and(|t| t.has_unique_on(c) || t.has_unique_on(&hash_column)) {
            return Ok(());
        }
        let name = dialect.quote(&format!("ux_{table}_{c}"));
        let key = if whole {
            cn.clone()
        } else {
            // Uniqueness of the whole value, on an engine that cannot key it:
            // a hidden stored hash, and the unique index over that.
            let hn = dialect.quote(&hash_column);
            if !lt.is_some_and(|t| t.columns.contains_key(&hash_column)) {
                let ddl = format!(
                    "alter table {s}.{tn} add column {hn} {}",
                    dialect.unique_hash_column_def(&cn)
                );
                info!(%ddl, "reconcile (unique hash column)");
                conn.batch(&ddl).await.with_context(|| ddl.clone())?;
            }
            record_object(dialect, conn, schema_name, table, &hash_column, "platform").await?;
            hn
        };
        let ddl = dialect.create_index_sql(true, guard, &name, s, &tn, &key);
        info!(%ddl, "reconcile (unique)");
        conn.batch(&ddl).await.with_context(|| ddl.clone())?;
    } else if mc.index {
        if lt.is_some_and(|t| t.has_index_on(c)) {
            return Ok(());
        }
        let name = dialect.quote(&format!("ix_{table}_{c}"));
        let key = if whole {
            cn
        } else {
            format!("{cn}({})", backend::INDEXED_TEXT_WIDTH)
        };
        let ddl = dialect.create_index_sql(false, guard, &name, s, &tn, &key);
        info!(%ddl, "reconcile (index)");
        conn.batch(&ddl).await.with_context(|| ddl.clone())?;
    }
    Ok(())
}

async fn record_object(
    dialect: &dyn Dialect,
    conn: &mut dyn Connection,
    schema_name: &str,
    table: &str,
    column: &str,
    provenance: &str,
) -> anyhow::Result<()> {
    let sql = format!(
        "insert into {} (table_name, column_name, provenance) values ({}, {}, {}) {}",
        dialect.qualify(schema_name, "_meshx_objects"),
        dialect.placeholder(1),
        dialect.placeholder(2),
        dialect.placeholder(3),
        dialect.upsert(
            &["table_name", "column_name"],
            &["orphaned_at = null".to_string()],
        ),
    );
    conn.execute(&sql, &[Some(table), Some(column), Some(provenance)])
        .await?;
    Ok(())
}

fn column_def(dialect: &dyn Dialect, name: &str, mc: &MergedColumn) -> anyhow::Result<String> {
    let mut def = format!("{} {}", dialect.ident(name)?, dialect.column_type(mc.kind));
    if let Some(d) = &mc.default {
        def.push_str(&format!(
            " default {}",
            dialect.default_expr(mc.kind, &sql_literal(Some(d)))
        ));
    }
    if mc.required {
        def.push_str(" not null");
    }
    Ok(def)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A bound text parameter, cast to the claimed type. A row identity has no
/// claimed type and stays text.
fn bind_as(dialect: &dyn Dialect, position: usize, kind: Option<Kind>) -> String {
    let marker = dialect.placeholder(position);
    match kind {
        Some(k) => dialect.bind_cast(&marker, k),
        None => dialect.as_text(&marker),
    }
}

fn kind_str(kind: Kind) -> &'static str {
    use Kind::*;
    match kind {
        Text => "text",
        Integer => "integer",
        Bigint => "bigint",
        Decimal => "decimal",
        Float => "float",
        Boolean => "boolean",
        Timestamp => "timestamp",
        Date => "date",
        Uuid => "uuid",
        Json => "json",
        Bytes => "bytes",
    }
}

fn kind_from_str(s: &str) -> anyhow::Result<Kind> {
    use Kind::*;
    Ok(match s {
        "text" => Text,
        "integer" => Integer,
        "bigint" => Bigint,
        "decimal" => Decimal,
        "float" => Float,
        "boolean" => Boolean,
        "timestamp" => Timestamp,
        "date" => Date,
        "uuid" => Uuid,
        "json" => Json,
        "bytes" => Bytes,
        other => bail!("unknown column type {other}"),
    })
}

/// A mutation value as a bound parameter: `null` binds as SQL NULL, never as
/// the empty string `value_to_text` renders it as for filters and defaults —
/// `''` and NULL are different values, and the WIT has `null-test.or-empty`
/// precisely because they are.
fn value_param(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        other => Some(value_to_text(other)),
    }
}

/// Every parameter travels as text and is cast in SQL to the claimed type.
/// Bytes travel as hex; the dialect's `bind_cast` for a `bytes` column
/// decodes them (`decode(.., 'hex')` / `unhex(..)`) and its `column_text`
/// encodes them on the way back.
fn value_to_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Text(s)
        | Value::Timestamp(s)
        | Value::Decimal(s)
        | Value::Date(s)
        | Value::Uuid(s)
        | Value::Json(s) => s.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Bytes(b) => hex_encode(b),
    }
}

fn hex_encode(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for byte in b {
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

/// Postgres' `encode(.., 'hex')` is lowercase and MySQL's `hex()` uppercase;
/// both decode here. Anything that is not hex comes back as text rather than
/// being dropped, so a misconfigured column is visible instead of empty.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Why a claimed default cannot stand for its column, if it cannot.
fn default_mismatch(kind: Kind, d: &Value) -> Option<&'static str> {
    use Kind::*;
    let ok = match (kind, d) {
        (_, Value::Null) => true,
        (Text, Value::Text(_)) => true,
        (Integer | Bigint, Value::Integer(_)) => true,
        (Float, Value::Float(_) | Value::Integer(_)) => true,
        (Boolean, Value::Boolean(_)) => true,
        (Timestamp, Value::Timestamp(_)) => true,
        (Decimal, Value::Decimal(_) | Value::Integer(_)) => true,
        (Date, Value::Date(_)) => true,
        (Uuid, Value::Uuid(_)) => true,
        (Json, Value::Json(_)) => true,
        (Bytes, _) => return Some("a bytes column takes no default"),
        _ => false,
    };
    (!ok).then_some("the default is not a value of the column's kind")
}

fn text_to_value(raw: Option<String>, kind: Option<Kind>) -> Value {
    use Kind::*;
    let Some(s) = raw else { return Value::Null };
    match kind {
        Some(Integer | Bigint) => s.parse().map(Value::Integer).unwrap_or(Value::Text(s)),
        Some(Float) => s.parse().map(Value::Float).unwrap_or(Value::Text(s)),
        Some(Decimal) => Value::Decimal(s),
        Some(Boolean) => Value::Boolean(s == "t" || s == "true" || s == "1"),
        Some(Timestamp) => Value::Timestamp(s),
        Some(Date) => Value::Date(s),
        Some(Uuid) => Value::Uuid(s.to_ascii_lowercase()),
        Some(Json) => Value::Json(s),
        Some(Bytes) => hex_decode(&s).map(Value::Bytes).unwrap_or(Value::Text(s)),
        _ => Value::Text(s),
    }
}

fn sql_literal(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "null".into(),
        Some(Value::Integer(i)) => i.to_string(),
        Some(Value::Float(f)) => f.to_string(),
        Some(Value::Boolean(b)) => b.to_string(),
        // An unknown-typed literal; the column's type coerces it on both engines.
        Some(
            Value::Text(s)
            | Value::Timestamp(s)
            | Value::Decimal(s)
            | Value::Date(s)
            | Value::Uuid(s)
            | Value::Json(s),
        ) => format!("'{}'", s.replace('\'', "''")),
        // Refused before any DDL by `default_mismatch`; never rendered.
        Some(Value::Bytes(_)) => "null".into(),
    }
}

fn value_to_json(v: &Value) -> serde_json::Value {
    use serde_json::json;
    match v {
        Value::Null => json!(null),
        Value::Text(s) => json!({ "text": s }),
        Value::Timestamp(s) => json!({ "timestamp": s }),
        Value::Integer(i) => json!({ "integer": i }),
        Value::Float(f) => json!({ "float": f }),
        Value::Boolean(b) => json!({ "boolean": b }),
        Value::Decimal(s) => json!({ "decimal": s }),
        Value::Date(s) => json!({ "date": s }),
        Value::Uuid(s) => json!({ "uuid": s }),
        Value::Json(s) => json!({ "json": s }),
        Value::Bytes(b) => json!({ "bytes": hex_encode(b) }),
    }
}

fn value_from_json(j: &serde_json::Value) -> Value {
    if let Some(s) = j.get("text").and_then(|v| v.as_str()) {
        return Value::Text(s.into());
    }
    if let Some(s) = j.get("timestamp").and_then(|v| v.as_str()) {
        return Value::Timestamp(s.into());
    }
    if let Some(i) = j.get("integer").and_then(|v| v.as_i64()) {
        return Value::Integer(i);
    }
    if let Some(f) = j.get("float").and_then(|v| v.as_f64()) {
        return Value::Float(f);
    }
    if let Some(b) = j.get("boolean").and_then(|v| v.as_bool()) {
        return Value::Boolean(b);
    }
    for (key, make) in [
        ("decimal", Value::Decimal as fn(String) -> Value),
        ("date", Value::Date),
        ("uuid", Value::Uuid),
        ("json", Value::Json),
    ] {
        if let Some(s) = j.get(key).and_then(|v| v.as_str()) {
            return make(s.into());
        }
    }
    if let Some(b) = j.get("bytes").and_then(|v| v.as_str()).and_then(hex_decode) {
        return Value::Bytes(b);
    }
    Value::Null
}

fn claims_to_json(tables: &[Table]) -> serde_json::Value {
    use serde_json::json;
    json!(
        tables
            .iter()
            .map(|t| json!({
                "name": t.name,
                "access": if matches!(t.access, Access::ReadWrite) { "read-write" } else { "read" },
                "columns": t.columns.iter().map(|c| json!({
                    "name": c.name, "kind": kind_str(c.kind), "references": c.references,
                    "required": c.required, "default": c.default.as_ref().map(value_to_json),
                    "index": c.index, "unique": c.unique,
                })).collect::<Vec<_>>(),
            }))
            .collect::<Vec<_>>()
    )
}

fn claims_from_json(j: &serde_json::Value) -> anyhow::Result<Vec<Table>> {
    let mut out = Vec::new();
    for t in j.as_array().context("claims json is not an array")? {
        let mut columns = Vec::new();
        for c in t["columns"].as_array().context("columns")? {
            columns.push(Column {
                name: c["name"].as_str().unwrap_or_default().to_string(),
                kind: kind_from_str(c["kind"].as_str().unwrap_or_default())?,
                references: c["references"].as_str().map(String::from),
                required: c["required"].as_bool().unwrap_or(false),
                default: if c["default"].is_null() {
                    None
                } else {
                    Some(value_from_json(&c["default"]))
                },
                index: c["index"].as_bool().unwrap_or(false),
                unique: c["unique"].as_bool().unwrap_or(false),
            });
        }
        out.push(Table {
            name: t["name"].as_str().unwrap_or_default().to_string(),
            access: if t["access"] == "read-write" {
                Access::ReadWrite
            } else {
                Access::Read
            },
            columns,
        });
    }
    Ok(out)
}

fn claim_hash(d: &Claim) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{d:?}").hash(&mut h);
    format!("{:016x}", h.finish())
}
