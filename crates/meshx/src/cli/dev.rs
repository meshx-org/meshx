use crate::dev_catalog::{self, Installer};
use crate::dev_files::Files;
use crate::dev_host::{self, HostOptions, RunningHost, TlsPaths};
use crate::dev_render::{
    Applied, DEV_RECORDS_DIR, LocalInputs, Session, load_seed, project_key, state_path,
};
use crate::dev_router::DevRouter;
use crate::dev_utils::{DevWorkload, WorkloadKey, workload_start};
use crate::{
    cli::{
        CliCommand, CliContext, CommandOutput,
        doctor::{check_project_specific_tools, detect_project_context},
    },
    config::{Config, load_config},
};
use anyhow::{Context as _, ensure};
use clap::Args;
use notify::{Config as NotifyConfig, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use tokio::{select, sync::mpsc};
use tracing::{debug, error, info, warn};
use wash_runtime::{host::HostApi, types::WorkloadStopRequest};

/// Default `wasi:blobstore` folder for `meshx dev`, under the meshx data
/// directory. `meshx config cleanup --dev-data` removes it.
pub(crate) const DEV_BLOBSTORE_DIR: &str = "dev_blobstore";

/// A workload `meshx dev` started: what the render asked for and the id the
/// host gave it.
pub(crate) struct RunningWorkload {
    spec: DevWorkload,
    workload_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct DevCommand {
    /// The `meshx.co/v2` manifests to run together. Resources they declare
    /// with the same `id` are one resource.
    #[clap(name = "manifest-file", default_value = "./meshx.yaml")]
    pub manifest_paths: Vec<PathBuf>,

    /// An overrides file: a partial manifest merged into the manifest of the
    /// app its `metadata.name` names, after that manifest's own
    /// `<name>.overrides.yaml`. May be given more than once.
    #[clap(long = "overrides", value_name = "FILE")]
    pub overrides: Vec<PathBuf>,

    /// The address on which the HTTP server will listen. Overrides `dev.address`
    /// in config; defaults to 0.0.0.0:8080.
    #[clap(long = "address")]
    pub address: Option<String>,

    /// The address on which apps' components and files are served. Defaults
    /// to the HTTP address's next port.
    #[clap(long = "files-address")]
    pub files_address: Option<String>,

    // TODO: filesystem root?
    /// The root directory for the blobstore to use for `wasi:blobstore/blobstore`. Defaults to a subfolder in the meshx data directory.
    #[clap(long = "blobstore-root")]
    pub blobstore_root: Option<PathBuf>,

    /// Path to TLS certificate file (PEM format) for HTTPS support
    #[clap(long = "tls-cert", requires = "tls_key")]
    pub tls_cert: Option<PathBuf>,

    /// Path to TLS private key file (PEM format) for HTTPS support
    #[clap(long = "tls-key", requires = "tls_cert")]
    pub tls_key: Option<PathBuf>,

    /// Path to CA certificate bundle (PEM format) for client certificate verification (optional)
    #[clap(long = "tls-ca")]
    pub tls_ca: Option<PathBuf>,
}

fn create_async_watcher() -> notify::Result<(
    RecommendedWatcher,
    mpsc::UnboundedReceiver<notify::Result<Event>>,
)> {
    let (tx, rx) = mpsc::unbounded_channel();

    // Automatically select the best implementation for your platform.
    // You can also access each implementation directly e.g. INotifyWatcher.
    let watcher = RecommendedWatcher::new(
        move |res| {
            let _ = tx.send(res);
        },
        NotifyConfig::default(),
    )?;

    Ok((watcher, rx))
}

/// Bring the running workloads in line with the render. A workload that
/// fails to start is logged and skipped, so one bad entry does not end a dev
/// session, where it is retried on the next change. Returns the workloads
/// that failed, as `namespace/name`.
pub(crate) async fn reconcile(
    host: &impl HostApi,
    router: &DevRouter,
    running: &mut HashMap<WorkloadKey, RunningWorkload>,
    desired: Vec<DevWorkload>,
) -> Vec<String> {
    let mut failed = Vec::new();
    let mut desired_indexed = HashMap::new();
    for req in desired {
        desired_indexed.insert(req.key(), req);
    }

    // Stop workloads that are no longer desired
    for key in running.keys().cloned().collect::<Vec<_>>() {
        if !desired_indexed.contains_key(&key)
            && let Some(stopped) = running.remove(&key)
        {
            info!(namespace = %key.0, name = %key.1, "stopping workload");
            stop(host, &stopped.workload_id).await;
        }
    }

    // Start or restart workloads
    for (key, desired_req) in desired_indexed {
        if let Some(existing) = running.get(&key) {
            if existing.spec == desired_req {
                continue;
            }
            info!(namespace = %key.0, name = %key.1, "restarting workload");
            stop(host, &existing.workload_id).await;
            running.remove(&key);
        } else {
            info!(namespace = %key.0, name = %key.1, "starting new workload");
        }
        match workload_start(host, router, desired_req.clone()).await {
            Ok(workload_id) => {
                running.insert(
                    key,
                    RunningWorkload {
                        spec: desired_req,
                        workload_id,
                    },
                );
            }
            Err(e) => {
                error!(namespace = %key.0, name = %key.1, "failed to start workload: {e:#}");
                failed.push(format!("{}/{}", key.0, key.1));
            }
        }
    }
    failed
}

async fn stop(host: &impl HostApi, workload_id: &str) {
    if let Err(e) = host
        .workload_stop(WorkloadStopRequest {
            workload_id: workload_id.to_string(),
        })
        .await
    {
        warn!(workload_id, "failed to stop workload: {e:#}");
    }
}

impl CliCommand for DevCommand {
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        // Armed before startup, so a signal while pulling images or starting
        // the host still ends the process rather than being ignored.
        let shutdown = crate::cli::signal::arm()?;

        let project_dir = ctx.project_dir();
        info!(path = ?project_dir, "starting development session for project");

        let config = load_config(&ctx.user_config_path(), Some(project_dir), None::<Config>)
            .context("failed to load config for development")?;

        // Check for required tools (e.g., yel, WIT)
        let project_context = detect_project_context(project_dir)
            .await
            .context("failed to detect project context")?;
        let (issues, recommendations) = check_project_specific_tools(&project_context)
            .await
            .context("failed to check project specific tools")?;
        if !issues.is_empty() {
            for issue in issues {
                warn!(issue = issue, "project tool issue");
            }
        } else {
            debug!("no issues found with project tools");
        }
        if !recommendations.is_empty() {
            for recommendation in recommendations {
                warn!(
                    recommendation = recommendation,
                    "project tool recommendation"
                );
            }
        } else {
            debug!("no recommendations found for project tools");
        }

        let dev_config = config.dev();
        // Command-line flags win over config, which wins over the defaults.
        let http_addr = self
            .address
            .clone()
            .or_else(|| dev_config.address.clone())
            .unwrap_or_else(|| "0.0.0.0:8080".to_string());
        let tls_cert_path = self.tls_cert.clone().or(dev_config.tls_cert_path.clone());
        let tls_key_path = self.tls_key.clone().or(dev_config.tls_key_path.clone());
        let tls_ca_path = self.tls_ca.clone().or(dev_config.tls_ca_path.clone());

        let mut manifest_paths = Vec::new();
        for path in &self.manifest_paths {
            let absolute = std::path::absolute(path)
                .with_context(|| format!("invalid manifest path '{}'", path.display()))?;
            ensure!(
                absolute.is_file(),
                "manifest '{}' does not exist",
                absolute.display()
            );
            manifest_paths.push(absolute);
        }
        let mut overrides = Vec::new();
        for path in &self.overrides {
            let absolute = std::path::absolute(path)
                .with_context(|| format!("invalid overrides path '{}'", path.display()))?;
            ensure!(
                absolute.is_file(),
                "overrides '{}' do not exist",
                absolute.display()
            );
            overrides.push(absolute);
        }
        info!(manifests = ?manifest_paths, "watching for updates");

        // Storage paths: CLI flag, then config (relative to the project), then
        // a folder in the meshx data directory.
        let blobstore_root = self
            .blobstore_root
            .clone()
            .or_else(|| {
                dev_config
                    .wasi_blobstore_path
                    .as_ref()
                    .map(|p| project_dir.join(p))
            })
            .unwrap_or_else(|| ctx.data_dir().join(DEV_BLOBSTORE_DIR));

        for warning in dev_config.unused_key_warnings() {
            warn!("{warning}");
        }

        let http_socket: std::net::SocketAddr = http_addr
            .parse()
            .with_context(|| format!("invalid dev address '{http_addr}'"))?;
        let tls = match (tls_cert_path, tls_key_path) {
            (Some(cert), Some(key)) => Some(TlsPaths {
                cert,
                key,
                ca: tls_ca_path,
            }),
            _ => None,
        };
        let files_address = match &self.files_address {
            Some(address) => Some(
                address
                    .parse()
                    .with_context(|| format!("invalid files address '{address}'"))?,
            ),
            None => None,
        };
        let project = project_key(project_dir);
        let mut runtime = Runtime::start(RuntimeOptions {
            http: http_socket,
            files: files_address,
            tls,
            keyvalue_path: dev_config
                .wasi_keyvalue_path
                .as_ref()
                .map(|p| project_dir.join(p)),
            blobstore_root: blobstore_root.clone(),
            wasi_otel: dev_config.wasi_otel,
            meters: ctx.meters(),
            data_dir: ctx.data_dir(),
            project: project.clone(),
            nats_url: None,
        })
        .await?;
        let state_path = state_path(&ctx.data_dir(), project_dir);
        let inputs = LocalInputs {
            http: http_socket,
            tls: runtime.protocol == "https",
            files: runtime.files_socket,
            blobstore_root,
            records_root: ctx.data_dir().join(DEV_RECORDS_DIR).join(&project),
            seed: load_seed(&state_path),
        };

        let mut session = Session::new(manifest_paths.clone(), &inputs, state_path)
            .await?
            .with_overrides(overrides);
        match session.render().await {
            Ok(applied) => {
                runtime.apply(applied).await;
            }
            Err(e) => error!("failed to render the manifests: {e:#}"),
        }

        let (mut watcher, mut watcher_rx) = create_async_watcher()?;

        // Watch each input's directory, not the file: a save that replaces
        // the file would otherwise end the watch, and a manifest's overrides
        // may not exist yet.
        let mut watched = std::collections::BTreeSet::new();
        for path in session.watched_files() {
            let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
            if watched.insert(dir.clone()) {
                watcher.watch(&dir, RecursiveMode::NonRecursive)?;
            }
        }

        // Workloads are running, so from here a signal stops the session
        // cleanly instead of ending the process; a second one exits at once.
        let stopped = shutdown.ready();
        tokio::pin!(stopped);

        info!("development session started successfully");
        runtime.log_addresses(&http_addr);
        info!("watching the manifests for changes (Ctrl+C or SIGTERM to stop)...");

        loop {
            select! {
                _ = &mut stopped => {
                    info!("stopping development session...");
                    break;
                },
                Some(res) = watcher_rx.recv() => {
                    match res {
                        Ok(event) => {
                            let watched = session.watched_files();
                            let touches_watched = event
                                .paths
                                .iter()
                                .any(|p| watched.contains(p));
                            if !touches_watched || event.kind.is_access() {
                                continue;
                            }
                            // Editors often save in several steps; let them settle
                            // and coalesce the burst into one reload.
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            while watcher_rx.try_recv().is_ok() {}
                            if let Some(missing) = session.required().find(|p| !p.is_file()) {
                                warn!(path = %missing.display(), "missing; reloading once it is back");
                                continue;
                            }
                            info!("manifests or overrides changed, reloading");
                            match session.render().await {
                                Ok(applied) => {
                                    runtime.apply(applied).await;
                                }
                                Err(e) => error!("failed to render the manifests: {e:#}"),
                            }
                        }
                        Err(e) => error!("watch error: {:?}", e),
                    }
                }
            }
        }

        runtime.stop().await;

        Ok(CommandOutput::ok(
            "Development command executed successfully".to_string(),
            None,
        ))
    }
}

/// How to start a [`Runtime`].
pub(crate) struct RuntimeOptions {
    pub http: std::net::SocketAddr,
    /// Where to serve apps' components and files; by default the HTTP
    /// address's next port.
    pub files: Option<std::net::SocketAddr>,
    pub tls: Option<TlsPaths>,
    pub keyvalue_path: Option<PathBuf>,
    pub blobstore_root: PathBuf,
    pub wasi_otel: bool,
    pub meters: wash_runtime::observability::MeterKind,
    /// Where the app catalog keeps its data, under `project`.
    pub data_dir: PathBuf,
    pub project: String,
    /// Serve `wasmcloud:messaging` through this NATS server, not in memory.
    pub nats_url: Option<String>,
}

/// What runs a render's output, for `meshx dev` and `meshx run`: the host,
/// the files listener, the app catalog and the workloads started so far.
pub(crate) struct Runtime {
    host: std::sync::Arc<wash_runtime::host::Host>,
    router: DevRouter,
    files: Files,
    catalog: Installer,
    registry_id: String,
    running: HashMap<WorkloadKey, RunningWorkload>,
    /// `http` or `https`.
    pub protocol: &'static str,
    pub files_socket: std::net::SocketAddr,
}

impl Runtime {
    /// Start the host, serve files, and start the app catalog, which runs
    /// before any app is rendered into it.
    pub(crate) async fn start(options: RuntimeOptions) -> anyhow::Result<Self> {
        let tls = options.tls.is_some();
        let RunningHost {
            host,
            router,
            scheme: protocol,
        } = dev_host::start(HostOptions {
            http_addr: options.http,
            tls: options.tls,
            keyvalue_path: options.keyvalue_path,
            blobstore_root: options.blobstore_root,
            wasi_otel: options.wasi_otel,
            meters: options.meters,
            nats_url: options.nats_url,
        })
        .await?;

        let files = Files::default();
        let files_socket = files
            .listen(
                options
                    .files
                    .unwrap_or_else(|| LocalInputs::default_files_address(options.http)),
            )
            .await?;

        let install_token = dev_catalog::install_token();
        let registry = dev_catalog::workload(&options.data_dir, &options.project, &install_token)?;
        let registry_id = workload_start(host.as_ref(), &router, registry)
            .await
            .context("failed to start the app registry")?;
        let catalog = Installer::new(options.http, tls, install_token)?;
        Ok(Self {
            host,
            router,
            files,
            catalog,
            registry_id,
            running: HashMap::new(),
            protocol,
            files_socket,
        })
    }

    /// Run, serve and catalog what a render asked for. Returns the
    /// workloads that failed to start, as `namespace/name`.
    pub(crate) async fn apply(&mut self, applied: Applied) -> Vec<String> {
        debug!("rendered {:?}", applied);
        self.files.set(applied.served);
        let failed = reconcile(
            self.host.as_ref(),
            &self.router,
            &mut self.running,
            applied.workloads,
        )
        .await;
        self.catalog.apply(&applied.catalog).await;
        failed
    }

    pub(crate) fn log_addresses(&self, http_addr: &str) {
        info!(address = %format!("{}://{http_addr}", self.protocol), "listening for HTTP requests");
        info!(address = %format!("http://{}", self.files_socket), "serving app components and files");
        info!(address = %self.catalog.url(), "serving the app catalog");
    }

    /// Stop every workload, the app catalog included.
    pub(crate) async fn stop(mut self) {
        stop_all(self.host.as_ref(), &self.router, &mut self.running).await;
        stop(self.host.as_ref(), &self.registry_id).await;
    }
}

/// Stop every workload this session started and drop their secrets.
async fn stop_all(
    host: &impl HostApi,
    router: &DevRouter,
    running: &mut HashMap<WorkloadKey, RunningWorkload>,
) {
    for ((namespace, name), workload) in running.drain() {
        info!(%namespace, %name, "stopping workload");
        stop(host, &workload.workload_id).await;
        router.unbind_secrets(&workload.workload_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev_utils::fake_host::FakeHost;

    fn wasm_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("c.wasm"), b"\0asm").unwrap();
        dir
    }

    /// Workload `name` of application `default`, its one component started
    /// with `V=<env>`.
    fn workload(dir: &Path, name: &str, env: &str) -> DevWorkload {
        use crate::render::spec::{ComponentSpec, LocalResourcesSpec, WorkloadSpec};
        DevWorkload {
            spec: WorkloadSpec {
                namespace: "default".into(),
                name: name.into(),
                components: vec![ComponentSpec {
                    name: "c".into(),
                    image: format!("file://{}", dir.join("c.wasm").display()),
                    local_resources: LocalResourcesSpec {
                        environment: [("V".to_string(), env.to_string())].into(),
                        ..LocalResourcesSpec::default()
                    },
                    ..ComponentSpec::default()
                }],
                ..WorkloadSpec::default()
            },
            secrets: vec![],
        }
    }

    fn id_of(running: &HashMap<WorkloadKey, RunningWorkload>, name: &str) -> String {
        running[&("default".to_string(), name.to_string())]
            .workload_id
            .clone()
    }

    #[tokio::test]
    async fn reconcile_starts_keeps_restarts_and_stops_by_the_real_id() {
        let dir = wasm_dir();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let mut running = HashMap::new();
        let d = dir.path();

        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "1"), workload(d, "beta", "1")],
        )
        .await;
        let mut started = host.started_names();
        started.sort();
        assert_eq!(started, ["alpha", "beta"]);
        let (a1, b1) = (id_of(&running, "alpha"), id_of(&running, "beta"));

        // Same manifest again: nothing restarts
        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "1"), workload(d, "beta", "1")],
        )
        .await;
        assert_eq!(host.started_names().len(), 2);
        assert!(host.stopped().is_empty());

        // `a` changes: the old instance stops by its id, a new one starts
        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "2"), workload(d, "beta", "1")],
        )
        .await;
        assert_eq!(host.stopped(), std::slice::from_ref(&a1));
        let a2 = id_of(&running, "alpha");
        assert_ne!(a1, a2);
        assert_eq!(id_of(&running, "beta"), b1);

        // `b` leaves the manifest: stopped by its id
        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "2")],
        )
        .await;
        assert_eq!(host.stopped(), [a1, b1]);
        assert_eq!(running.len(), 1);
        assert_eq!(id_of(&running, "alpha"), a2);

        // An empty manifest stops everything
        reconcile(&host, &router, &mut running, vec![]).await;
        assert!(running.is_empty());
        assert_eq!(host.stopped().last(), Some(&a2));
    }

    #[tokio::test]
    async fn a_failing_workload_does_not_block_the_others_and_is_retried() {
        let dir = wasm_dir();
        let d = dir.path();
        let host = FakeHost::default();
        host.fail_with_err.lock().unwrap().insert("bad".into());
        host.fail_with_state
            .lock()
            .unwrap()
            .insert("errored".into());
        let router = DevRouter::default();
        let mut running = HashMap::new();
        let desired = || {
            vec![
                workload(d, "bad", "1"),
                workload(d, "errored", "1"),
                workload(d, "good", "1"),
            ]
        };

        reconcile(&host, &router, &mut running, desired()).await;
        assert_eq!(running.len(), 1);
        assert!(running.contains_key(&("default".to_string(), "good".to_string())));

        // Not recorded as running, so the next reconcile tries them again
        host.fail_with_err.lock().unwrap().clear();
        host.fail_with_state.lock().unwrap().clear();
        reconcile(&host, &router, &mut running, desired()).await;
        assert_eq!(running.len(), 3);
        let good_starts = host.started_names().iter().filter(|n| *n == "good").count();
        assert_eq!(
            good_starts, 1,
            "an unchanged running workload is left alone"
        );
        assert!(host.stopped().is_empty());
    }

    #[tokio::test]
    async fn a_restart_that_fails_leaves_the_workload_stopped_until_fixed() {
        let dir = wasm_dir();
        let d = dir.path();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let mut running = HashMap::new();

        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "1")],
        )
        .await;
        let old = id_of(&running, "alpha");
        host.fail_with_err.lock().unwrap().insert("alpha".into());
        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "2")],
        )
        .await;
        assert_eq!(host.stopped(), [old]);
        assert!(running.is_empty());

        host.fail_with_err.lock().unwrap().clear();
        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "2")],
        )
        .await;
        assert_eq!(running.len(), 1);
    }

    #[tokio::test]
    async fn stop_all_stops_every_workload_and_drops_its_secrets() {
        let dir = wasm_dir();
        let d = dir.path();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let mut running = HashMap::new();
        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "1"), workload(d, "beta", "1")],
        )
        .await;
        let mut ids = vec![id_of(&running, "alpha"), id_of(&running, "beta")];
        router.bind_secrets(&ids[0], vec![]);

        stop_all(&host, &router, &mut running).await;
        assert!(running.is_empty());
        let mut stopped = host.stopped();
        stopped.sort();
        ids.sort();
        assert_eq!(stopped, ids);
    }
}
