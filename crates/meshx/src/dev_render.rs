//! `meshx dev` renders its manifests for the `local` target and applies the
//! result: it runs `wash-workload` artifacts on its host, binds
//! `egress-secret` artifacts to the workloads of the applications that
//! declare them, serves `served-*` artifacts on its files listener, and
//! installs `catalog-entry` and `intent-routes` artifacts, and the files of
//! an app's `served-files`, in its app catalog.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tracing::{info, warn};

use crate::dev_catalog::{Catalog, CatalogBody, CatalogKey};
use crate::dev_files::Served;
use crate::dev_utils::{DevSecret, DevWorkload, fetch_wasm_image, image_ref};
use crate::driver::{DriverHost, Limits};
use crate::manifest::ImageRef;
use crate::overrides;
use crate::render::pipeline::{Kind, Level, Rendered, deprovision_removed};
use crate::render::spec::WorkloadSpec;
use crate::render::{Drivers, Options, Package, State, render};

/// The meshx data directory's folder for dev state, one file per project.
/// `meshx config cleanup --dev-data` removes it.
pub(crate) const DEV_STATE_DIR: &str = "dev_state";

/// The meshx data directory's folder for `records` databases, one folder per
/// project. `meshx config cleanup --dev-data` removes it.
pub(crate) const DEV_RECORDS_DIR: &str = "dev_records";

/// What the local drivers are told about this session.
#[derive(Clone, Debug)]
pub(crate) struct LocalInputs {
    /// Where HTTP ingress listens.
    pub http: SocketAddr,
    pub tls: bool,
    /// Where the files listener listens.
    pub files: SocketAddr,
    pub blobstore_root: PathBuf,
    pub records_root: PathBuf,
    /// Placeholders derive from it, so they stay the same across reloads
    /// and sessions of one project, and differ between projects.
    pub seed: String,
}

impl LocalInputs {
    /// The inputs as the local drivers read them.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "address": url_authority(self.http),
            "scheme": if self.tls { "https" } else { "http" },
            "filesUrl": format!("http://{}", url_authority(self.files)),
            "blobstoreRoot": self.blobstore_root.display().to_string(),
            "recordsRoot": self.records_root.display().to_string(),
            "seed": self.seed,
        })
    }

    /// The files listener's default address: the HTTP one, next port.
    pub(crate) fn default_files_address(http: SocketAddr) -> SocketAddr {
        SocketAddr::new(http.ip(), http.port().wrapping_add(1))
    }
}

/// How a browser on this machine reaches `address`.
fn url_authority(address: SocketAddr) -> String {
    match address.ip() {
        ip if ip.is_unspecified() || ip.is_loopback() => format!("localhost:{}", address.port()),
        IpAddr::V6(ip) => format!("[{ip}]:{}", address.port()),
        IpAddr::V4(ip) => format!("{ip}:{}", address.port()),
    }
}

/// What a session keeps between runs.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    seed: String,
    #[serde(default)]
    render: State,
}

/// The name the data directory keeps the project at `project_dir`'s files
/// under: its state, catalog and records.
pub(crate) fn project_key(project_dir: &Path) -> String {
    let project = project_dir
        .canonicalize()
        .unwrap_or_else(|_| project_dir.to_path_buf());
    let digest = Sha256::digest(project.display().to_string().as_bytes());
    digest[..12].iter().map(|b| format!("{b:02x}")).collect()
}

/// The state file for the project at `project_dir`.
pub(crate) fn state_path(data_dir: &Path, project_dir: &Path) -> PathBuf {
    data_dir
        .join(DEV_STATE_DIR)
        .join(format!("{}.json", project_key(project_dir)))
}

/// The seed saved for a project, or a new one. Read before the host starts,
/// since the inputs carry it.
pub(crate) fn load_seed(state_path: &Path) -> String {
    read_saved(state_path)
        .map(|saved| saved.seed)
        .filter(|seed| !seed.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string())
}

fn read_saved(path: &Path) -> Option<Saved> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&text) {
        Ok(saved) => Some(saved),
        Err(e) => {
            warn!(path = %path.display(), "ignoring unreadable dev state: {e}");
            None
        }
    }
}

/// What a render asks `meshx dev` to run and serve.
#[derive(Debug, Default)]
pub(crate) struct Applied {
    pub workloads: Vec<DevWorkload>,
    pub served: BTreeMap<String, Served>,
    pub catalog: Catalog,
}

/// A `meshx dev` session's manifests, drivers and state.
pub(crate) struct Session {
    manifests: Vec<PathBuf>,
    /// Overrides files given on the command line.
    overrides: Vec<PathBuf>,
    drivers: Drivers,
    options: Options,
    seed: String,
    state: State,
    state_path: PathBuf,
}

impl Session {
    pub(crate) async fn new(
        manifests: Vec<PathBuf>,
        inputs: &LocalInputs,
        state_path: PathBuf,
    ) -> anyhow::Result<Self> {
        let host = DriverHost::new(Limits::default())?;
        let drivers = Drivers::load(&host, &[]).await?;
        let state = read_saved(&state_path)
            .filter(|saved| saved.seed == inputs.seed)
            .map(|saved| saved.render)
            .unwrap_or_default();
        Ok(Self {
            manifests,
            overrides: Vec::new(),
            drivers,
            options: Options {
                target: "local".into(),
                inputs: inputs.to_json(),
                ..Options::default()
            },
            seed: inputs.seed.clone(),
            state,
            state_path,
        })
    }

    /// Apply the overrides files at `paths` too, each to the app it names.
    pub(crate) fn with_overrides(mut self, paths: Vec<PathBuf>) -> Self {
        self.overrides = paths;
        self
    }

    /// The files a render reads: the manifests, their own overrides whether
    /// they exist yet or not, and the given overrides.
    pub(crate) fn watched_files(&self) -> Vec<PathBuf> {
        let mut files = self.manifests.clone();
        files.extend(self.manifests.iter().map(|m| overrides::sibling(m)));
        files.extend(self.overrides.iter().cloned());
        files
    }

    /// The files a render needs to exist: the manifests and given overrides.
    pub(crate) fn required(&self) -> impl Iterator<Item = &PathBuf> {
        self.manifests.iter().chain(&self.overrides)
    }

    /// Render the manifests as they are now and say what to run and serve.
    /// On an error nothing is kept, so the running session is left as is.
    pub(crate) async fn render(&mut self) -> anyhow::Result<Applied> {
        let packages = Package::load_all(&self.manifests, &self.overrides).await?;
        for package in &packages {
            if !package.overrides.is_empty() {
                info!(manifest = %package.path.display(), overrides = ?package.overrides, "applying overrides");
            }
        }
        let rendered = render(&packages, &self.drivers, &self.options, &self.state).await?;
        for finding in &rendered.findings {
            let subject = finding.subject.as_deref().unwrap_or("render");
            match finding.level {
                Level::Info => info!(%subject, "{}", finding.text),
                Level::Warn => warn!(%subject, "{}", finding.text),
            }
        }
        let applied = apply(&rendered).await?;
        for finding in
            deprovision_removed(&self.drivers, &self.options, &self.state, &rendered.state).await?
        {
            warn!(
                subject = finding.subject.as_deref().unwrap_or(""),
                "{}", finding.text
            );
        }
        self.state = rendered.state;
        self.save();
        Ok(applied)
    }

    fn save(&self) {
        let saved = Saved {
            seed: self.seed.clone(),
            render: self.state.clone(),
        };
        let write = || -> anyhow::Result<()> {
            if let Some(dir) = self.state_path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&self.state_path, serde_json::to_vec_pretty(&saved)?)?;
            Ok(())
        };
        if let Err(e) = write() {
            warn!(path = %self.state_path.display(), "failed to save dev state: {e:#}");
        }
    }
}

#[derive(Deserialize)]
struct ServedImage {
    image: String,
    at: String,
}

#[derive(Deserialize)]
struct ServedFiles {
    source: String,
    at: String,
}

#[derive(Deserialize)]
struct IntentRoutes {
    app: String,
    workload: String,
    export: String,
    filters: Value,
}

/// The workloads to run and the paths to serve, from a render's artifacts.
/// A kind `meshx dev` doesn't know is refused, never skipped.
pub(crate) async fn apply(rendered: &Rendered) -> anyhow::Result<Applied> {
    let mut specs: Vec<WorkloadSpec> = Vec::new();
    let mut secrets: BTreeMap<String, Vec<DevSecret>> = BTreeMap::new();
    let mut served: BTreeMap<String, (Served, String)> = BTreeMap::new();
    let mut catalog = Catalog::new();
    let mut install = |key: CatalogKey, body: CatalogBody, uid: &str| -> anyhow::Result<()> {
        match catalog.get(&key) {
            Some(other) if *other != body => {
                bail!("`{uid}` and another subject both install {key:?}")
            }
            _ => {
                catalog.insert(key, body);
                Ok(())
            }
        }
    };
    let mut serve = |at: String, what: Served, uid: &str| -> anyhow::Result<()> {
        ensure!(
            at.starts_with('/'),
            "`{uid}` serves `{at}`, which is not a URL path"
        );
        if let Some((same, other)) = served.get(&at) {
            // Two workloads of one app both serve its package files.
            if *same == what {
                return Ok(());
            }
            bail!("`{uid}` and `{other}` both serve `{at}`");
        }
        served.insert(at, (what, uid.to_string()));
        Ok(())
    };
    for subject in &rendered.subjects {
        let uid = subject.uid.as_str();
        for artifact in &subject.artifacts {
            match artifact.kind.as_str() {
                "wash-workload" => {
                    ensure!(
                        subject.kind == Kind::Workload,
                        "resource `{uid}` returned a `wash-workload` artifact"
                    );
                    let mut spec: WorkloadSpec = artifact.json()?;
                    subscriptions_to_components(&mut spec);
                    specs.push(spec);
                }
                "egress-secret" => {
                    let secret =
                        DevSecret::from_artifact(uid, &artifact.content, &subject.base_dir)?;
                    for application in &subject.applications {
                        secrets
                            .entry(application.clone())
                            .or_default()
                            .push(secret.clone());
                    }
                }
                "served-image" => {
                    let ServedImage { image, at } = artifact.json()?;
                    let what = match image_ref(&image)? {
                        ImageRef::File(path) => Served::File {
                            path: PathBuf::from(path),
                            media_type: "application/wasm".into(),
                        },
                        other => {
                            let (bytes, _) = fetch_wasm_image(&other, Path::new("/"))
                                .await
                                .with_context(|| format!("failed to load `{image}` for `{uid}`"))?;
                            Served::Content {
                                media_type: "application/wasm".into(),
                                content: Arc::new(bytes),
                            }
                        }
                    };
                    serve(at, what, uid)?;
                }
                "served-files" => {
                    let ServedFiles { source, at } = artifact.json()?;
                    ensure!(
                        at.ends_with('/'),
                        "`{uid}` serves files at `{at}`, which must end with `/`"
                    );
                    let source = Path::new(&source);
                    ensure!(
                        source
                            .components()
                            .all(|c| matches!(c, std::path::Component::Normal(_))),
                        "`{uid}` serves files from `{}`, outside its files",
                        source.display()
                    );
                    let dir = subject.base_dir.join("assets").join(source);
                    // An app's files are in the catalog too, as on the
                    // platform.
                    if subject.kind == Kind::Workload {
                        for app in &subject.applications {
                            install(
                                CatalogKey::Assets { app: app.clone() },
                                CatalogBody::Files {
                                    root: subject.base_dir.clone(),
                                    dir: dir.clone(),
                                },
                                uid,
                            )?;
                        }
                    }
                    serve(at, Served::Dir(dir), uid)?;
                }
                "catalog-entry" => {
                    let entry: Value = artifact.json()?;
                    let app = entry.pointer("/app/name").and_then(Value::as_str);
                    let workload = entry.pointer("/handler/workload").and_then(Value::as_str);
                    let (Some(app), Some(workload)) = (app, workload) else {
                        bail!("`{uid}`'s catalog entry names no app or handler workload");
                    };
                    ensure!(
                        subject.applications.iter().any(|a| a == app),
                        "`{uid}`'s catalog entry is for `{app}`, an application it isn't in"
                    );
                    install(
                        CatalogKey::Handler {
                            app: app.into(),
                            workload: workload.into(),
                        },
                        CatalogBody::Json(entry.clone()),
                        uid,
                    )?;
                }
                "intent-routes" => {
                    let IntentRoutes {
                        app,
                        workload,
                        export,
                        filters,
                    } = artifact.json()?;
                    install(
                        CatalogKey::Filters {
                            app,
                            workload,
                            export,
                        },
                        CatalogBody::Json(json!({ "filters": filters })),
                        uid,
                    )?;
                }
                // Only a Compose project runs these, and `meshx run`'s
                // bundle leaves them out.
                "compose-service" => warn!(
                    uid = %subject.uid,
                    "ignoring a Compose service, which only the `compose` target runs"
                ),
                "served-content" => serve(
                    artifact.name.clone(),
                    Served::Content {
                        media_type: artifact.media_type.clone(),
                        content: Arc::new(artifact.content.clone()),
                    },
                    uid,
                )?,
                other => bail!(
                    "`meshx dev` can't apply the `{other}` artifact `{}` of `{uid}`, from driver `{}`",
                    artifact.name,
                    subject.driver
                ),
            }
        }
    }
    let workloads = specs
        .into_iter()
        .map(|spec| {
            let mut secrets = secrets.get(&spec.namespace).cloned().unwrap_or_default();
            secrets.sort_by(|a, b| a.uid.cmp(&b.uid));
            DevWorkload { spec, secrets }
        })
        .collect();
    Ok(Applied {
        workloads,
        served: served
            .into_iter()
            .map(|(at, (what, _))| (at, what))
            .collect(),
        catalog,
    })
}

/// Give each component the subjects its workload's `wasmcloud:messaging`
/// handler binding subscribes to. wash-runtime's in-memory messaging reads a
/// handler's subscriptions from its component's config only (its NATS
/// messaging reads them there first), so the binding's alone would subscribe
/// to nothing. A component's own `subscriptions` stay.
fn subscriptions_to_components(spec: &mut WorkloadSpec) {
    let Some(subscriptions) = spec
        .host_interfaces
        .iter()
        .filter(|i| i.namespace == "wasmcloud" && i.package == "messaging")
        .filter(|i| i.interfaces.iter().any(|name| name == "handler"))
        .find_map(|i| i.config.get("subscriptions"))
        .cloned()
    else {
        return;
    };
    for component in &mut spec.components {
        component
            .local_resources
            .config
            .entry("subscriptions".into())
            .or_insert_with(|| subscriptions.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handler_bindings_subjects_reach_its_components() {
        let mut spec: WorkloadSpec = serde_json::from_value(json!({
            "namespace": "shop",
            "name": "worker",
            "components": [
                {"name": "a", "image": "file:///a.wasm", "digest": "sha256:a"},
                {"name": "b", "image": "file:///b.wasm", "digest": "sha256:b",
                 "localResources": {"config": {"subscriptions": "own"}}},
            ],
            "hostInterfaces": [
                {"namespace": "wasmcloud", "package": "messaging",
                 "interfaces": ["handler", "types"],
                 "config": {"subscriptions": "orders.*,jobs"}},
            ],
        }))
        .unwrap();
        subscriptions_to_components(&mut spec);
        let subscriptions: Vec<&str> = spec
            .components
            .iter()
            .map(|c| c.local_resources.config["subscriptions"].as_str())
            .collect();
        assert_eq!(subscriptions, ["orders.*,jobs", "own"]);
    }
    use crate::render::world::tests::component;

    const WIT: &str = r#"
        package test:app;

        package wasi:http@0.2.0 {
            interface incoming-handler { handle: func(path: string) -> string; }
        }
        package example:shell@0.1.0 {
            interface app-component { mount: func(intent: string); }
        }
        package meshx:query@0.2.0 {
            interface store { open: func(name: string) -> string; }
        }

        world server {
            import meshx:query/store@0.2.0;
            export wasi:http/incoming-handler@0.2.0;
        }
        world ui { export example:shell/app-component@0.1.0; }
    "#;

    const MANIFEST: &str = r#"
apiVersion: meshx.co/v2
metadata:
  name: shop
  label: Shop
workloads:
  server:
    components:
      - name: server
        image: file://server.wasm
        localResources:
          environment:
            TOKEN: "${resources.token.placeholder}"
            URL: "${resources.api.url}"
    hostInterfaces: [ !ref api, !ref orders ]
  ui:
    components:
      - name: ui
        image: file://ui.wasm
resources:
  api: { type: http-server }
  orders: { type: records }
  token:
    type: egress-secret
    params: { fromFile: token, destinations: ["https://api.example.com"] }
"#;

    fn inputs(seed: &str) -> LocalInputs {
        LocalInputs {
            http: "0.0.0.0:8080".parse().unwrap(),
            tls: false,
            files: "0.0.0.0:8081".parse().unwrap(),
            blobstore_root: "/tmp/blobs".into(),
            records_root: "/tmp/records".into(),
            seed: seed.into(),
        }
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let wit = |world: &str| WIT.replace(&format!("world {world} {{"), "world component {");
        std::fs::write(dir.path().join("server.wasm"), component(&wit("server"))).unwrap();
        std::fs::write(dir.path().join("ui.wasm"), component(&wit("ui"))).unwrap();
        std::fs::write(dir.path().join("token"), "synthetic-value").unwrap();
        std::fs::create_dir_all(dir.path().join("assets/icons")).unwrap();
        std::fs::write(dir.path().join("meshx.yaml"), MANIFEST).unwrap();
        dir
    }

    #[test]
    fn inputs_name_what_a_browser_here_reaches() {
        let inputs = inputs("s").to_json();
        assert_eq!(inputs["address"], "localhost:8080");
        assert_eq!(inputs["filesUrl"], "http://localhost:8081");
        assert_eq!(inputs["scheme"], "http");
        assert_eq!(
            LocalInputs::default_files_address("127.0.0.1:9000".parse().unwrap()),
            "127.0.0.1:9001".parse().unwrap()
        );
    }

    #[tokio::test]
    async fn a_render_becomes_workloads_secrets_and_served_paths() {
        let dir = project();
        let state = dir.path().join("state.json");
        let mut session = Session::new(
            vec![dir.path().join("meshx.yaml")],
            &inputs("seed"),
            state.clone(),
        )
        .await
        .unwrap();
        let applied = session.render().await.unwrap();

        // The service runs on the host, with the app's secret; the app
        // doesn't, it's served.
        assert_eq!(applied.workloads.len(), 1);
        let server = &applied.workloads[0];
        assert_eq!(server.key(), ("shop".to_string(), "server".to_string()));
        assert_eq!(
            server.spec.host_interfaces[0].config["host"],
            "shop.localhost"
        );
        // `records` is a SQLite database under the records root.
        let orders = &server.spec.host_interfaces[1];
        assert_eq!(orders.package, "query");
        assert_eq!(orders.name.as_deref(), Some("orders"));
        assert_eq!(orders.config["engine"], "sqlite");
        assert_eq!(
            orders.config["database_url"],
            "sqlite:///tmp/records/shop_orders.db"
        );
        let env = &server.spec.components[0].local_resources.environment;
        assert_eq!(env["URL"], "http://shop.localhost:8080");
        assert_eq!(server.secrets.len(), 1);
        assert_eq!(env["TOKEN"], server.secrets[0].placeholder);

        let paths: Vec<&str> = applied.served.keys().map(String::as_str).collect();
        assert_eq!(paths, ["/apps/shop/files/", "/apps/shop/ui/ui.wasm"]);
        assert_eq!(
            applied.served["/apps/shop/files/"],
            Served::Dir(dir.path().join("assets"))
        );

        // The app's handler and files go into the catalog.
        let keys: Vec<&CatalogKey> = applied.catalog.keys().collect();
        let handler = CatalogKey::Handler {
            app: "shop".into(),
            workload: "ui".into(),
        };
        let assets = CatalogKey::Assets { app: "shop".into() };
        assert_eq!(keys, [&handler, &assets]);
        let CatalogBody::Json(entry) = &applied.catalog[&handler] else {
            panic!()
        };
        assert_eq!(
            entry["handler"]["renderer"]["ref"],
            "http://localhost:8081/apps/shop/ui/ui.wasm"
        );
        assert_eq!(
            applied.catalog[&assets],
            CatalogBody::Files {
                root: dir.path().to_path_buf(),
                dir: dir.path().join("assets"),
            }
        );

        // The seed and state are saved; the next session's placeholder is the same.
        assert_eq!(load_seed(&state), "seed");
        let mut again = Session::new(vec![dir.path().join("meshx.yaml")], &inputs("seed"), state)
            .await
            .unwrap();
        let second = again.render().await.unwrap();
        assert_eq!(second.workloads[0].secrets, server.secrets);
    }

    #[tokio::test]
    async fn a_bad_manifest_names_its_file_and_keeps_the_state() {
        let dir = project();
        let state = dir.path().join("state.json");
        let manifest = dir.path().join("meshx.yaml");
        let mut session = Session::new(vec![manifest.clone()], &inputs("seed"), state.clone())
            .await
            .unwrap();
        session.render().await.unwrap();
        let saved = std::fs::read_to_string(&state).unwrap();

        std::fs::write(&manifest, "apiVersion: v1\n").unwrap();
        let err = format!("{:#}", session.render().await.unwrap_err());
        assert!(err.contains("meshx.yaml"), "{err}");
        assert_eq!(std::fs::read_to_string(&state).unwrap(), saved);

        std::fs::write(
            &manifest,
            "apiVersion: meshx.co/v2\nmetadata: {name: theme}\n",
        )
        .unwrap();
        assert!(session.render().await.unwrap().workloads.is_empty());
    }

    // Both serve the package's files at the same path, which is one claim.
    #[tokio::test]
    async fn two_app_workloads_share_their_package_files() {
        let dir = project();
        let manifest = MANIFEST.replace(
            "resources:\n",
            "  settings:\n    components:\n      - name: settings\n        image: file://ui.wasm\nresources:\n",
        );
        std::fs::write(dir.path().join("meshx.yaml"), manifest).unwrap();
        let mut session = Session::new(
            vec![dir.path().join("meshx.yaml")],
            &inputs("seed"),
            dir.path().join("state.json"),
        )
        .await
        .unwrap();
        let applied = session.render().await.unwrap();
        assert_eq!(
            applied.served["/apps/shop/files/"],
            Served::Dir(dir.path().join("assets"))
        );
        assert!(
            applied
                .served
                .contains_key("/apps/shop/settings/settings.wasm"),
            "{:?}",
            applied.served.keys().collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn unknown_artifacts_are_refused() {
        let rendered = Rendered {
            subjects: vec![crate::render::pipeline::Subject {
                uid: "shop/db".into(),
                kind: Kind::Resource,
                names: vec!["shop/db".into()],
                applications: vec!["shop".into()],
                base_dir: "/".into(),
                driver: "custom".into(),
                outputs: BTreeMap::new(),
                artifacts: vec![crate::render::pipeline::Artifact {
                    kind: "kubernetes-manifest".into(),
                    name: "db".into(),
                    media_type: "application/yaml".into(),
                    content: vec![],
                }],
                secrets: vec![],
            }],
            ..Rendered::default()
        };
        let err = format!("{:#}", apply(&rendered).await.unwrap_err());
        assert!(
            err.contains("can't apply the `kubernetes-manifest`"),
            "{err}"
        );
    }

    #[test]
    fn each_project_has_its_own_state_file() {
        let data = Path::new("/data");
        let a = state_path(data, Path::new("/nonexistent/a"));
        assert_eq!(a, state_path(data, Path::new("/nonexistent/a")));
        assert_ne!(a, state_path(data, Path::new("/nonexistent/b")));
        assert!(a.starts_with("/data/dev_state"));
    }
}
