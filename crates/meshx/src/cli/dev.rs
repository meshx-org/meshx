use crate::dev_host::{self, HostOptions, RunningHost, TlsPaths};
use crate::dev_router::DevRouter;
use crate::dev_utils::{DevWorkload, WorkloadKey, dev_workloads, workload_start};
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

/// Read the manifest by path each time, so a save that replaces the file
/// (write-then-rename, as many editors do) is picked up.
async fn load_workloads(path: &Path) -> anyhow::Result<Vec<DevWorkload>> {
    Ok(dev_workloads(&crate::manifest::load(path).await?))
}

/// A workload `meshx dev` started: what the manifest asked for and the id
/// the host gave it.
pub(crate) struct RunningWorkload {
    spec: DevWorkload,
    workload_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct DevCommand {
    /// The `meshx.co/v2` manifest to run
    #[clap(name = "manifest-file", default_value = "./meshx.yaml")]
    pub manifest_path: PathBuf,

    /// The address on which the HTTP server will listen. Overrides `dev.address`
    /// in config; defaults to 0.0.0.0:8080.
    #[clap(long = "address")]
    pub address: Option<String>,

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

/// Bring the running workloads in line with the manifest. A workload that
/// fails to start is logged and skipped, so one bad entry does not end the
/// session; it is retried on the next manifest change.
pub(crate) async fn reconcile(
    host: &impl HostApi,
    router: &DevRouter,
    running: &mut HashMap<WorkloadKey, RunningWorkload>,
    desired: Vec<DevWorkload>,
    base_dir: &Path,
) {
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
        match workload_start(host, router, desired_req.clone(), base_dir).await {
            Ok(workload_id) => {
                running.insert(
                    key,
                    RunningWorkload {
                        spec: desired_req,
                        workload_id,
                    },
                );
            }
            Err(e) => error!(namespace = %key.0, name = %key.1, "failed to start workload: {e:#}"),
        }
    }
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

        let manifest_path = std::path::absolute(&self.manifest_path)
            .with_context(|| format!("invalid manifest path '{}'", self.manifest_path.display()))?;
        ensure!(
            manifest_path.is_file(),
            "manifest '{}' does not exist",
            manifest_path.display()
        );
        let manifest_dir = manifest_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        info!(manifest = ?manifest_path, "watching file for updates");

        let mut running = HashMap::new();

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

        let tls = match (tls_cert_path, tls_key_path) {
            (Some(cert), Some(key)) => Some(TlsPaths {
                cert,
                key,
                ca: tls_ca_path,
            }),
            _ => None,
        };
        let RunningHost {
            host,
            router,
            scheme: protocol,
        } = dev_host::start(HostOptions {
            http_addr: http_addr
                .parse()
                .with_context(|| format!("invalid dev address '{http_addr}'"))?,
            tls,
            keyvalue_path: dev_config
                .wasi_keyvalue_path
                .as_ref()
                .map(|p| project_dir.join(p)),
            blobstore_root,
            wasi_otel: dev_config.wasi_otel,
            meters: ctx.meters(),
        })
        .await?;

        match load_workloads(&manifest_path).await {
            Ok(workloads) => {
                debug!("loaded manifest {:?}", workloads);
                reconcile(&host, &router, &mut running, workloads, &manifest_dir).await;
            }
            Err(e) => error!("failed to load manifest: {e:#}"),
        }

        let (mut watcher, mut watcher_rx) = create_async_watcher()?;

        // Watch the manifest's directory, not the file: a save that replaces
        // the file would otherwise end the watch.
        watcher.watch(&manifest_dir, RecursiveMode::NonRecursive)?;

        // Workloads are running, so from here a signal stops the session
        // cleanly instead of ending the process; a second one exits at once.
        let stopped = shutdown.ready();
        tokio::pin!(stopped);

        info!("development session started successfully");
        info!(address = %format!("{protocol}://{http_addr}"), "listening for HTTP requests");
        info!("watching the manifest for changes (Ctrl+C or SIGTERM to stop)...");

        loop {
            select! {
                _ = &mut stopped => {
                    info!("stopping development session...");
                    break;
                },
                Some(res) = watcher_rx.recv() => {
                    match res {
                        Ok(event) => {
                            let touches_manifest = event.paths.iter().any(|p| p == &manifest_path);
                            if !touches_manifest || event.kind.is_access() {
                                continue;
                            }
                            // Editors often save in several steps; let them settle
                            // and coalesce the burst into one reload.
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            while watcher_rx.try_recv().is_ok() {}
                            if !manifest_path.is_file() {
                                continue;
                            }
                            info!("manifest changed, reloading");
                            match load_workloads(&manifest_path).await {
                                Ok(workloads) => {
                                    debug!("loaded manifest {:?}", workloads);
                                    reconcile(&host, &router, &mut running, workloads, &manifest_dir).await;
                                }
                                Err(e) => error!("failed to reload manifest: {e:#}"),
                            }
                        }
                        Err(e) => error!("watch error: {:?}", e),
                    }
                }
            }
        }

        stop_all(&host, &router, &mut running).await;

        Ok(CommandOutput::ok(
            "Development command executed successfully".to_string(),
            None,
        ))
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

    /// Workload `name` of manifest `default`, its one component started with
    /// `V=<env>`. Images are relative to the directory `reconcile` is given.
    fn workload(_dir: &Path, name: &str, env: &str) -> DevWorkload {
        let manifest = crate::manifest::parse(&format!(
            "apiVersion: meshx.co/v2\nmetadata: {{name: default}}\nworkloads:\n  {name}:\n    components:\n      - {{name: c, image: file://c.wasm, localResources: {{environment: {{V: '{env}'}}}}}}\n"
        ))
        .unwrap();
        dev_workloads(&manifest).remove(0)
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
            d,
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
            d,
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
            d,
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
            d,
        )
        .await;
        assert_eq!(host.stopped(), [a1, b1]);
        assert_eq!(running.len(), 1);
        assert_eq!(id_of(&running, "alpha"), a2);

        // An empty manifest stops everything
        reconcile(&host, &router, &mut running, vec![], d).await;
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

        reconcile(&host, &router, &mut running, desired(), d).await;
        assert_eq!(running.len(), 1);
        assert!(running.contains_key(&("default".to_string(), "good".to_string())));

        // Not recorded as running, so the next reconcile tries them again
        host.fail_with_err.lock().unwrap().clear();
        host.fail_with_state.lock().unwrap().clear();
        reconcile(&host, &router, &mut running, desired(), d).await;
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
            d,
        )
        .await;
        let old = id_of(&running, "alpha");
        host.fail_with_err.lock().unwrap().insert("alpha".into());
        reconcile(
            &host,
            &router,
            &mut running,
            vec![workload(d, "alpha", "2")],
            d,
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
            d,
        )
        .await;
        assert_eq!(running.len(), 1);
    }

    #[tokio::test]
    async fn manifest_errors_name_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meshx.yaml");
        let err = load_workloads(&path).await.unwrap_err();
        assert!(format!("{err:#}").contains("meshx.yaml"), "{err:#}");

        std::fs::write(&path, "apiVersion: v1\nworkloads: [{name: a}]\n").unwrap();
        let err = format!("{:#}", load_workloads(&path).await.unwrap_err());
        assert!(
            err.contains("invalid manifest") && err.contains("meshx.yaml"),
            "{err}"
        );

        std::fs::write(&path, "apiVersion: meshx.co/v2\nmetadata: {name: theme}\n").unwrap();
        assert!(load_workloads(&path).await.unwrap().is_empty());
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
            d,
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
