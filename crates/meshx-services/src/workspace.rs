//! "This device": a workspace whose server runs in the shell's own process.
//!
//! On the web and with a cloud workspace, fiber-server and app-registry run on
//! a wash host in the cloud and the shell talks to them over HTTP. Here the
//! same component binaries run on a wash host the shell starts, with the
//! `local` bindings: the store (`meshx_query_store`) on a SQLite file of
//! the user's, the blobstore on a directory. The shell still reaches them only
//! over HTTP, through the same client code as with a cloud workspace
//! (docs/local-mode-design.md).
//!
//! Their ingress listens on loopback, on a port the system picks, and answers
//! only a request carrying this launch's key (`Authorization: Bearer <key>`):
//! other programs on the machine can connect but get nothing. Routing is
//! query-demo's: `<workload name>.localhost:<port>` (`fiber-server`,
//! `app-registry`).
//!
//! The workloads are the server's own workload files (meshx-cloud-services'
//! `apps/host/example/workspace-fixtures/*.yaml`, query-demo's format), read
//! with this machine's values for `${ENGINE}`, `${DATABASE_URL}`, `${SCHEMA}`
//! and `${BLOB_ROOT}`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context as _, bail};
use meshx_query_store::QueryStore;
use meshx_query_store::seed::Fixture;
use runtime::wash_runtime::{self, engine::workload::ResolvedWorkload, host::HostApi as _};
use serde::Deserialize;
use wash_runtime::host::allowed_hosts::AllowedHost;
use wash_runtime::host::http::{Ingress, RouteError, Router};
use wash_runtime::plugin::wasi_blobstore::FilesystemBlobstore;
use wash_runtime::types;
use wash_runtime::wit::WitInterface;

/// The workloads "This device" runs, by their workload files' names, in
/// start order, and whether it needs them. The fixtures are granted to the
/// first: the store's tables are fiber-server's, as on the server. The apps'
/// own servers (each claims its tables in the same source) are started when
/// they're built; without one, its app says it can't reach it.
const WORKLOADS: &[(&str, bool)] = &[
    ("fiber-server", true),
    ("app-registry", true),
    ("drive-jmap", false),
    ("mail-jmap", false),
    ("calendar-jmap", false),
    ("matrix-server", false),
];

/// The header a request to This device's services carries its key in, when
/// `Authorization` is the user's (an app's request to its server).
pub const DEVICE_KEY_HEADER: &str = "x-meshx-device";

/// Who the person at this machine is to the apps' servers: the local
/// session the JMAP and Matrix servers take as the fixtures' user.
pub const LOCAL_SESSION: &str = "dev";

/// Where a local workspace keeps its things.
#[derive(Clone, Debug)]
pub struct LocalConfig {
    /// A meshx-cloud-services checkout: its workload files, their builds
    /// (`target/wasm32-wasip2/release`), and the fixtures a new database is
    /// seeded from.
    pub cloud_services: PathBuf,
    /// The workspace's directory: `workspace.db` and `blobs/`.
    pub data: PathBuf,
    /// The apps' builds, a directory per module (meshx-shell's
    /// `apps/workspace/static`), copied into the blobstore at every start;
    /// none: the blobstore keeps what it has.
    pub artifacts: Option<PathBuf>,
}

impl Default for LocalConfig {
    /// `MESHX_CLOUD_SERVICES` (else the checkout beside this one);
    /// `MESHX_LOCAL_DATA` (else `$XDG_DATA_HOME/meshx/this-device`); the
    /// artifacts `MX_YEL_APPS/workspace/static` (else meshx-shell's beside
    /// this checkout), if it's there.
    fn default() -> Self {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cloud_services = std::env::var_os("MESHX_CLOUD_SERVICES")
            .map(PathBuf::from)
            .unwrap_or_else(|| checkout.join("../meshx-cloud-services"));
        let data = std::env::var_os("MESHX_LOCAL_DATA").map(PathBuf::from).unwrap_or_else(|| {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
                .unwrap_or_else(std::env::temp_dir)
                .join("meshx/this-device")
        });
        let apps = std::env::var_os("MX_YEL_APPS")
            .map(PathBuf::from)
            .unwrap_or_else(|| checkout.join("../meshx-shell/apps"));
        let artifacts = Some(apps.join("workspace/static")).filter(|p| p.is_dir());
        Self { cloud_services, data, artifacts }
    }
}

impl LocalConfig {
    fn fixtures(&self) -> PathBuf {
        self.cloud_services.join("apps/host/example/workspace-fixtures")
    }

    fn database(&self) -> PathBuf {
        self.data.join("workspace.db")
    }

    fn blobs(&self) -> PathBuf {
        self.data.join("blobs")
    }
}

/// A running local workspace: where its services answer, and the key they
/// want.
#[derive(Clone, Debug)]
pub struct LocalWorkspace {
    /// The ingress: `127.0.0.1:<port>`.
    pub addr: SocketAddr,
    /// This launch's key: send `Authorization: Bearer <key>`, or
    /// [`DEVICE_KEY_HEADER`].
    pub key: String,
    /// The workloads running, by name (`drive-jmap`, `matrix`).
    pub running: Vec<String>,
}

impl LocalWorkspace {
    /// `name`'s origin (`http://fiber-server.localhost:<port>`).
    pub fn origin(&self, name: &str) -> String {
        format!("http://{name}.localhost:{}", self.addr.port())
    }

    /// The `Authorization` header's value.
    pub fn authorization(&self) -> String {
        format!("Bearer {}", self.key)
    }
}

/// Starts the local workspace on a thread of its own, where it runs for as
/// long as the process does. The receiver gets where it answers, or why it
/// didn't start.
pub fn spawn_local(config: LocalConfig) -> async_channel::Receiver<Result<LocalWorkspace, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let failed = tx.clone();
    let spawned = std::thread::Builder::new().name("this-device".into()).spawn(move || {
        let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(e) => {
                let _ = tx.send_blocking(Err(e.to_string()));
                return;
            }
        };
        runtime.block_on(async move {
            match start_local(&config).await {
                Ok((workspace, _host)) => {
                    let _ = tx.send(Ok(workspace)).await;
                    // The host's workloads run here: keep the runtime, and
                    // the host.
                    std::future::pending::<()>().await;
                }
                Err(e) => {
                    log::error!("this device: {e:#}");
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

/// Starts the host and its workloads, and seeds a new database. Needs a
/// tokio runtime that outlives the host.
pub async fn start_local(config: &LocalConfig) -> anyhow::Result<(LocalWorkspace, Arc<wash_runtime::host::Host>)> {
    let started = std::time::Instant::now();
    std::fs::create_dir_all(config.blobs()).with_context(|| format!("creating {}", config.blobs().display()))?;
    if let Some(artifacts) = &config.artifacts {
        let copied = copy_artifacts(artifacts, &config.blobs())
            .with_context(|| format!("copying the apps' builds from {}", artifacts.display()))?;
        log::info!("this device: {copied} build files from {}", artifacts.display());
    }
    // The fixtures' own blobs (Matrix's media), as query-demo's
    // `--seed-blobs` takes them.
    let fixture_blobs = config.fixtures().join("blobs");
    if fixture_blobs.is_dir() {
        copy_artifacts(&fixture_blobs, &config.blobs())
            .with_context(|| format!("copying the fixtures' blobs from {}", fixture_blobs.display()))?;
    }
    let key = new_key();
    let vars: HashMap<&str, String> = HashMap::from([
        ("ENGINE", "sqlite".to_string()),
        ("DATABASE_URL", format!("sqlite://{}?mode=rwc", config.database().display())),
        ("SCHEMA", "main".to_string()),
        ("BLOB_ROOT", config.blobs().display().to_string()),
    ]);

    let ingress = Ingress::builder(KeyedRouter::new(&key), SocketAddr::from(([127, 0, 0, 1], 0)))
        .build()
        .await
        .context("starting the ingress")?;
    let addr = ingress.addr();
    let store = Arc::new(QueryStore::new());
    let host = wash_runtime::host::HostBuilder::new()
        .with_engine(wash_runtime::engine::Engine::builder().build()?)
        .with_http_handler(Arc::new(ingress))
        .with_plugin(store.clone())?
        .with_plugin(Arc::new(FilesystemBlobstore::new(config.blobs())))?
        .build()?
        .start()
        .await?;

    let dir = config.fixtures();
    let (mut running, mut names) = (Vec::new(), Vec::new());
    for (file, needed) in WORKLOADS {
        let id = format!("this-device-{file}");
        let request = match load_workload(&dir.join(format!("{file}.yaml")), &id, &vars) {
            Ok(request) => request,
            Err(e) if !needed => {
                log::warn!("this device: {file} isn't started: {e:#}");
                continue;
            }
            Err(e) => return Err(e),
        };
        let name = request.workload.name.clone();
        let started = host.workload_start(request).await.with_context(|| format!("starting {file}"));
        let failed = match &started {
            Ok(response) if format!("{:?}", response.workload_status.workload_state).contains("Error") => {
                Some(response.workload_status.message.clone())
            }
            Ok(_) => None,
            Err(e) => Some(format!("{e:#}")),
        };
        match failed {
            Some(why) if *needed => bail!("{file} didn't start: {why}"),
            Some(why) => log::warn!("this device: {file} didn't start: {why}"),
            None => {
                running.push(id);
                names.push(name);
            }
        }
    }

    let marker = seeded_marker(&config.database());
    let fresh = !marker.exists();
    seed(&store, &running[0], &dir, fresh).await?;
    if fresh {
        std::fs::write(&marker, b"").with_context(|| format!("writing {}", marker.display()))?;
    }
    log::info!("this device: {} on http://{addr} ({:.1?})", names.join(", "), started.elapsed());
    Ok((LocalWorkspace { addr, key, running: names }, host))
}

/// A key no one else could guess, for this launch.
fn new_key() -> String {
    let mut bytes = [0u8; 32];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .is_err()
    {
        // No /dev/urandom: the hasher's random keys, twice over.
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Copies `source`'s modules (directories) and their files into the
/// blobstore, a container per module (query-demo's `--seed-blobs`).
fn copy_artifacts(source: &Path, root: &Path) -> anyhow::Result<usize> {
    let mut copied = 0;
    for module in std::fs::read_dir(source)? {
        let module = module?;
        if !module.file_type()?.is_dir() {
            continue;
        }
        let target = root.join(module.file_name());
        std::fs::create_dir_all(&target)?;
        for object in std::fs::read_dir(module.path())? {
            let object = object?;
            if !object.file_type()?.is_file() {
                continue;
            }
            let to = target.join(object.file_name());
            // Unchanged since the last copy: leave it.
            let same = |a: &Path, b: &Path| -> Option<bool> {
                let (a, b) = (std::fs::metadata(a).ok()?, std::fs::metadata(b).ok()?);
                Some(a.len() == b.len() && a.modified().ok()? <= b.modified().ok()?)
            };
            if same(&object.path(), &to) != Some(true) {
                std::fs::copy(object.path(), &to)?;
                copied += 1;
            }
        }
    }
    Ok(copied)
}

fn seeded_marker(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push(".seeded");
    PathBuf::from(name)
}

/// The catalog: the apps installed here, which follow the fixtures on every
/// start (an app added or moved there shows up); the rest is the user's
/// data, seeded once.
const CATALOG: &str = "app-registry.json";

/// The fixtures' claim, granted to `workload`'s components (on every start:
/// the store keeps claims in memory), and their rows: the catalog's always,
/// the others' when `fresh`.
async fn seed(store: &QueryStore, workload: &str, dir: &Path, fresh: bool) -> anyhow::Result<()> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading the fixtures in {}", dir.display()))?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    let fixtures: Vec<(Fixture, bool)> = paths
        .iter()
        .map(|p| {
            let rows = fresh || p.file_name().is_some_and(|n| n == CATALOG);
            Ok((Fixture::from_file(p).with_context(|| format!("fixture {}", p.display()))?, rows))
        })
        .collect::<anyhow::Result<_>>()?;
    let holders = store.holders_of_workload(workload).await;
    if holders.is_empty() {
        bail!("{workload} has no component bound to meshx:query");
    }
    let mut by_source: std::collections::BTreeMap<&str, Vec<&(Fixture, bool)>> = Default::default();
    for f in &fixtures {
        by_source.entry(f.0.source()).or_default().push(f);
    }
    let (mut seeded, mut inserted, mut patched) = (0, 0, 0);
    for holder in &holders {
        for (source, group) in &by_source {
            let all: Vec<&Fixture> = group.iter().map(|(f, _)| f).collect();
            let claim = Fixture::merged_claim("urn:meshx:workspace", &all)?;
            store
                .declare(holder, source, claim)
                .await
                .with_context(|| format!("granting the fixtures' claim on {source}"))?;
            for (f, rows) in group {
                if *rows {
                    let report = store.seed_rows(holder, source, f).await?;
                    seeded += 1;
                    inserted += report.inserted;
                    patched += report.patched;
                }
            }
        }
    }
    log::info!("this device: {seeded} of {} fixtures' rows ({inserted} inserted, {patched} patched)", fixtures.len());
    Ok(())
}

// --- Workload files (query-demo's format) -----------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkloadFile {
    #[serde(default = "default_namespace")]
    namespace: String,
    name: String,
    components: Vec<ComponentFile>,
    #[serde(default)]
    host_interfaces: Vec<HostInterfaceFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComponentFile {
    name: String,
    image: String,
    #[serde(default)]
    environment: HashMap<String, String>,
    pool_size: Option<i32>,
    max_concurrency: Option<i32>,
}

#[derive(Deserialize)]
struct HostInterfaceFile {
    namespace: String,
    package: String,
    version: Option<String>,
    interfaces: Vec<String>,
    name: Option<String>,
    #[serde(default)]
    config: HashMap<String, String>,
}

fn default_namespace() -> String {
    "default".into()
}

/// `${VAR}` from `vars`, then the environment.
fn expand(value: &str, vars: &HashMap<&str, String>) -> anyhow::Result<String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find('}').with_context(|| format!("unterminated ${{…}} in {value:?}"))?;
        let var = &after[..end];
        out.push_str(&match vars.get(var) {
            Some(v) => v.clone(),
            None => std::env::var(var).with_context(|| format!("${{{var}}} is not set"))?,
        });
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn load_workload(path: &Path, id: &str, vars: &HashMap<&str, String>) -> anyhow::Result<types::WorkloadStartRequest> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: WorkloadFile = serde_yaml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut components = Vec::new();
    for c in &file.components {
        let image = dir.join(c.image.strip_prefix("file://").unwrap_or(&c.image));
        let bytes = std::fs::read(&image).with_context(|| format!("{}: reading {}", c.name, image.display()))?;
        components.push(types::Component {
            name: c.name.clone(),
            bytes: bytes.into(),
            digest: None,
            local_resources: types::LocalResources {
                // They reach nothing but the host's own plugins.
                allowed_hosts: Vec::<AllowedHost>::new().into(),
                environment: c
                    .environment
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), expand(v, vars)?)))
                    .collect::<anyhow::Result<_>>()?,
                ..Default::default()
            },
            pool_size: c.pool_size.unwrap_or(4),
            max_invocations: 0,
            max_concurrency: c.max_concurrency.unwrap_or(16),
            reclaim_min_instances: 0,
            reclaim_window_seconds: 0,
        });
    }
    let mut host_interfaces = Vec::new();
    for h in &file.host_interfaces {
        let config = h.config.iter().map(|(k, v)| Ok((k.clone(), expand(v, vars)?))).collect::<anyhow::Result<HashMap<_, _>>>()?;
        host_interfaces.push(WitInterface {
            namespace: h.namespace.clone(),
            package: h.package.clone(),
            interfaces: h.interfaces.iter().cloned().collect(),
            version: h.version.as_deref().map(str::parse).transpose().with_context(|| format!("{}:{} version", h.namespace, h.package))?,
            config: config.into(),
            name: h.name.clone(),
        });
    }
    Ok(types::WorkloadStartRequest {
        workload_id: id.to_string(),
        workload: types::Workload {
            namespace: file.namespace,
            name: file.name,
            annotations: Default::default(),
            service: None,
            components,
            host_interfaces,
            volumes: vec![],
            owner: None,
        },
    })
}

// --- The ingress's router ----------------------------------------------------------

/// Routes `<workload name>.localhost` to that workload, and only a request
/// with this launch's key.
struct KeyedRouter {
    authorization: String,
    by_host: RwLock<HashMap<String, String>>,
}

impl KeyedRouter {
    fn new(key: &str) -> Self {
        Self { authorization: format!("Bearer {key}"), by_host: RwLock::default() }
    }
}

/// Compares in time that doesn't depend on where they differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[async_trait::async_trait]
impl Router for KeyedRouter {
    async fn on_workload_resolved(&self, resolved: &ResolvedWorkload, _component_id: &str) -> anyhow::Result<()> {
        self.by_host
            .write()
            .map_err(|e| anyhow::anyhow!("router lock: {e}"))?
            .insert(format!("{}.localhost", resolved.name()), resolved.id().to_string());
        Ok(())
    }

    async fn on_workload_unbind(&self, workload_id: &str) -> anyhow::Result<()> {
        self.by_host.write().map_err(|e| anyhow::anyhow!("router lock: {e}"))?.retain(|_, id| id != workload_id);
        Ok(())
    }

    fn allow_outgoing_request(
        &self,
        _workload_id: &str,
        _request: &hyper::Request<wasmtime_wasi_http::WasiBody>,
        _options: Option<wasmtime_wasi_http::RequestOptions>,
        _allowed_hosts: &[AllowedHost],
    ) -> anyhow::Result<()> {
        bail!("this device's services reach nothing outside")
    }

    fn route_incoming_request(&self, req: &hyper::Request<hyper::body::Incoming>) -> Result<String, RouteError> {
        let host = req
            .headers()
            .get(http::header::HOST)
            .and_then(|h| h.to_str().ok())
            .or_else(|| req.uri().host())
            .ok_or(RouteError::MissingHost)?;
        let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
        // The shell's own requests carry the key as their credential; an
        // app's carry the user's session there, and the key beside it.
        let headers = req.headers();
        let keyed = headers
            .get(http::header::AUTHORIZATION)
            .is_some_and(|v| same_secret(v.as_bytes(), self.authorization.as_bytes()))
            || headers
                .get(DEVICE_KEY_HEADER)
                .is_some_and(|v| same_secret(v.as_bytes(), &self.authorization.as_bytes()["Bearer ".len()..]));
        if !keyed {
            // As if there were nothing here.
            return Err(RouteError::NoWorkloadForHost(host));
        }
        let by_host = self.by_host.read().map_err(|_| RouteError::Unavailable)?;
        by_host.get(&host).cloned().ok_or(RouteError::NoWorkloadForHost(host))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_long_and_new_each_time() {
        let (a, b) = (new_key(), new_key());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(same_secret(a.as_bytes(), a.as_bytes()));
        assert!(!same_secret(a.as_bytes(), b.as_bytes()));
        assert!(!same_secret(b"Bearer x", b"Bearer xy"));
    }

    #[test]
    fn workload_files_take_this_machines_values() {
        let vars = HashMap::from([("SCHEMA", "main".to_string())]);
        assert_eq!(expand("a ${SCHEMA} b", &vars).unwrap(), "a main b");
        assert!(expand("${NOT_SET_ANYWHERE_42}", &vars).is_err());
        assert!(expand("${OPEN", &vars).is_err());
    }

    /// The local workspace starts from the server's own workload files and
    /// answers only with its key. Needs meshx-cloud-services beside this
    /// checkout with fiber-server and app-registry built for wasm32-wasip2.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs meshx-cloud-services' wasm builds"]
    async fn runs_the_servers_workloads_behind_a_key() {
        let dir = std::env::temp_dir().join(format!("meshx-this-device-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = LocalConfig { data: dir.clone(), ..LocalConfig::default() };
        let (workspace, _host) = start_local(&config).await.expect("starting");
        let get = |key: Option<&str>| {
            let (addr, key) = (workspace.addr, key.map(str::to_string));
            async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                let auth = key.map(|k| format!("authorization: Bearer {k}\r\n")).unwrap_or_default();
                let req = format!("GET /v1/apps HTTP/1.1\r\nhost: app-registry.localhost\r\n{auth}connection: close\r\n\r\n");
                s.write_all(req.as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                out
            }
        };
        let keyed = get(Some(&workspace.key)).await;
        assert!(keyed.starts_with("HTTP/1.1 200"), "{keyed}");
        assert!(keyed.contains("meshx.axiom"), "the registry's apps: {keyed}");
        let unkeyed = get(None).await;
        assert!(unkeyed.starts_with("HTTP/1.1 404"), "{unkeyed}");
        let wrong = get(Some("nope")).await;
        assert!(wrong.starts_with("HTTP/1.1 404"), "{wrong}");

        // An app's meshx:query, as the shell sends it: through the codec to
        // fiber-server, with the key.
        use runtime::Store as _;
        use runtime::query::{schema, store};
        let base = format!("{}/v1/sources", workspace.origin("fiber-server"));
        let keyed = std::sync::Arc::new(runtime::egress::DevToken(workspace.key.clone()));
        let fiber = runtime::fiber::FiberStore::new(base.clone(), Some(keyed));
        let query = store::Query {
            table: "pages_page".into(),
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
        let pages = fiber.query("content", query.clone()).await.expect("reading through fiber-server");
        assert!(!pages.rows.is_empty(), "the fixtures' pages");
        let renamed = fiber
            .mutate(
                "content",
                vec![store::Mutation::Patch(store::Patch {
                    table: "pages_page".into(),
                    id: "pg-eng-home".into(),
                    values: vec![("title".into(), schema::Value::Text("Renamed here".into()))],
                })],
            )
            .await
            .expect("writing through fiber-server");
        assert_eq!(renamed.len(), 1);
        let after = fiber.query("content", query.clone()).await.unwrap();
        assert!(after.rows.iter().any(|r| r.iter().any(|v| matches!(v, schema::Value::Text(t) if t == "Renamed here"))));
        let unkeyed = runtime::fiber::FiberStore::new(base, None);
        assert!(unkeyed.query("content", query).await.is_err(), "no key, no data");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
