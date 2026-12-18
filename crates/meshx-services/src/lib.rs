//! The store MeshX's apps read and write, in the shell's own process:
//! the meshx CLI's query store (`meshx_query_store`), the store the
//! server's workloads bind, on a SQLite database of the user's.
//!
//! On the server and on the web an app reaches the store over HTTP, through
//! fiber-server, because the app and the store are on two machines. Here
//! they're one program, so an app's `meshx:query/store` calls go to the store
//! as they are (`runtime::Store`, the canonical WIT with the store's own
//! types), through the store's dynamic path for a holder that isn't a wash
//! workload: `bind_holder`, `declare`, then `query` / `mutate` / `describe`
//! as that holder.
//!
//! The holder's claim is the workspace fixtures' (meshx-cloud-services'
//! `apps/host/example/workspace-fixtures`, what `query-demo --seed` loads),
//! registered on every start: the store keeps claims in memory. The fixtures'
//! rows are written once, into a new database; what the apps write stays.

mod workspace;

pub use workspace::{DEVICE_KEY_HEADER, LOCAL_SESSION, LocalConfig, LocalWorkspace, spawn_local, start_local};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail};
use meshx_query_store::backend::Engine;
use meshx_query_store::seed::Fixture;
use meshx_query_store::{QueryStore, SourceBinding};
use runtime::query::{schema, store};
use runtime::{Reply, Store};

/// The `meshx:query` source the apps open.
const SOURCE: &str = "content";
/// Who holds the claim the apps read and write under: the workspace.
const HOLDER: &str = "urn:meshx:workspace";

/// Where things are.
#[derive(Clone, Debug)]
pub struct Config {
    /// A meshx-cloud-services checkout: its workspace fixtures seed a new
    /// database and are the claim the apps hold.
    pub cloud_services: PathBuf,
    /// The SQLite database: the whole local store.
    pub database: PathBuf,
}

impl Default for Config {
    /// `MESHX_CLOUD_SERVICES`, else the checkout beside this one; the
    /// database `MESHX_DATABASE`, else in `$XDG_DATA_HOME/meshx`
    /// (`~/.local/share/meshx`).
    fn default() -> Self {
        let cloud_services = std::env::var_os("MESHX_CLOUD_SERVICES")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../meshx-cloud-services")
            });
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(std::env::temp_dir);
        let database = std::env::var_os("MESHX_DATABASE")
            .map(PathBuf::from)
            .unwrap_or_else(|| data.join("meshx/workspace.db"));
        Self {
            cloud_services,
            database,
        }
    }
}

impl Config {
    fn fixtures(&self) -> PathBuf {
        self.cloud_services
            .join("apps/host/example/workspace-fixtures")
    }
}

/// The store, open on the database, with the workspace's claim.
pub struct Local {
    store: Arc<QueryStore>,
    /// The runtime the store was opened on: its pools are that runtime's,
    /// so every call runs there, whichever app's thread asks.
    runtime: tokio::runtime::Handle,
}

impl Local {
    /// Runs `call` on the store's runtime.
    fn on_store<T, F>(&self, call: impl FnOnce(Arc<QueryStore>) -> F) -> Reply<T>
    where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, store::StoreError>> + Send + 'static,
    {
        let task = self.runtime.spawn(call(self.store.clone()));
        Box::pin(async move {
            task.await
                .map_err(|e| store::StoreError::Backend(format!("the store's task: {e}")))?
        })
    }
}

impl Store for Local {
    fn has_source(&self, source: &str) -> bool {
        source == SOURCE
    }

    fn query(&self, source: &str, q: store::Query) -> Reply<store::QueryResult> {
        let source = source.to_string();
        self.on_store(|s| async move { s.query(HOLDER, &source, q).await })
    }

    fn mutate(&self, source: &str, batch: Vec<store::Mutation>) -> Reply<Vec<String>> {
        let source = source.to_string();
        self.on_store(|s| async move { s.mutate(HOLDER, &source, batch).await })
    }

    fn describe(&self, source: &str) -> Reply<schema::Description> {
        let source = source.to_string();
        self.on_store(|s| async move { s.describe(HOLDER, &source).await })
    }
}

/// Opens the store on the database, registers the workspace's claim, and
/// seeds a new database. Needs a tokio runtime, which must outlive it.
pub async fn start(config: &Config) -> anyhow::Result<Local> {
    let started = std::time::Instant::now();
    if let Some(dir) = config.database.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let store = Arc::new(QueryStore::new());
    store
        .bind_holder(
            HOLDER,
            &[SourceBinding {
                name: SOURCE.into(),
                database_url: format!("sqlite://{}", config.database.display()),
                schema: "main".into(),
                engine: Engine::Sqlite,
                pool_size: None,
            }],
        )
        .await
        .with_context(|| format!("opening {}", config.database.display()))?;

    let seeded = seeded_marker(&config.database);
    let fresh = !seeded.exists();
    claim(&store, &config.fixtures(), fresh).await?;
    if fresh {
        std::fs::write(&seeded, b"").with_context(|| format!("writing {}", seeded.display()))?;
    }
    log::info!(
        "services: the store on {} ({:.1?})",
        config.database.display(),
        started.elapsed()
    );
    Ok(Local {
        store,
        runtime: tokio::runtime::Handle::current(),
    })
}

/// Opens the store on a thread of its own, where it stays for as long as the
/// process does. The receiver gets it, or why it didn't open.
pub fn spawn(config: Config) -> async_channel::Receiver<Result<Arc<dyn Store>, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let failed = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("services".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    let _ = tx.send_blocking(Err(e.to_string()));
                    return;
                }
            };
            runtime.block_on(async move {
                match start(&config).await {
                    Ok(local) => {
                        let _ = tx.send(Ok(Arc::new(local) as Arc<dyn Store>)).await;
                        // The store's calls run here: keep the runtime.
                        std::future::pending::<()>().await;
                    }
                    Err(e) => {
                        log::error!("services: {e:#}");
                        let _ = tx.send(Err(format!("{e:#}"))).await;
                    }
                }
            });
        });
    if let Err(e) = spawned {
        let _ = failed.try_send(Err(e.to_string()));
    }
    rx
}

/// Beside the database: it's been seeded (a new database is seeded once).
fn seeded_marker(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push(".seeded");
    PathBuf::from(name)
}

/// Every fixture in `dir`, merged into one claim per source for the
/// workspace, then (`rows`) their rows (query-demo's `--seed`).
async fn claim(store: &QueryStore, dir: &Path, rows: bool) -> anyhow::Result<()> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading the fixtures in {}", dir.display()))?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    let fixtures: Vec<Fixture> = paths
        .iter()
        .map(|p| Fixture::from_file(p).with_context(|| format!("fixture {}", p.display())))
        .collect::<anyhow::Result<_>>()?;
    if fixtures.is_empty() {
        bail!("no fixtures in {}", dir.display());
    }
    let mut by_source: std::collections::BTreeMap<&str, Vec<&Fixture>> = Default::default();
    for f in &fixtures {
        by_source.entry(f.source()).or_default().push(f);
    }
    let (mut inserted, mut patched) = (0, 0);
    for (source, group) in &by_source {
        let claim = Fixture::merged_claim(HOLDER, group)?;
        store
            .declare(HOLDER, source, claim)
            .await
            .with_context(|| format!("registering the fixtures' claim on {source}"))?;
        if rows {
            for f in group {
                let report = store.seed_rows(HOLDER, source, f).await?;
                inserted += report.inserted;
                patched += report.patched;
            }
        }
    }
    if rows {
        log::info!(
            "services: seeded {} fixtures ({inserted} rows inserted, {patched} patched)",
            fixtures.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The store, opened on a new database in a temporary directory, seeded
    /// from the fixtures, answers a query and keeps a write. Skipped without
    /// the meshx-cloud-services checkout beside this one.
    #[tokio::test(flavor = "multi_thread")]
    async fn reads_and_writes_the_workspace() {
        let mut config = Config::default();
        if !config.fixtures().is_dir() {
            eprintln!("skipped: no fixtures at {}", config.fixtures().display());
            return;
        }
        let dir = std::env::temp_dir().join(format!("meshx-services-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        config.database = dir.join("workspace.db");
        let local = start(&config).await.expect("starting the store");

        let query = |table: &str| store::Query {
            table: table.into(),
            nodes: vec![],
            root: None,
            select: vec!["id".into(), "title".into()],
            sort: vec![],
            limit: 100,
            anchor: None,
            total: true,
            aggregates: vec![],
            collections: vec![],
        };
        let before = local
            .query(SOURCE, query("pages_page"))
            .await
            .expect("reading");
        assert!(!before.rows.is_empty(), "the fixtures' pages are there");

        let id = local
            .mutate(
                SOURCE,
                vec![store::Mutation::Patch(store::Patch {
                    table: "pages_page".into(),
                    id: "pg-eng-home".into(),
                    values: vec![("title".into(), schema::Value::Text("Renamed".into()))],
                })],
            )
            .await
            .expect("writing");
        assert_eq!(id.len(), 1);
        let after = local
            .query(SOURCE, query("pages_page"))
            .await
            .expect("reading again");
        assert!(after.rows.iter().any(|r| {
            r.iter()
                .any(|v| matches!(v, schema::Value::Text(t) if t == "Renamed"))
        }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
