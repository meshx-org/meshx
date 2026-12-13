//! `meshx dev` renders its manifests for the `local` target and applies the
//! result: it runs `wash-workload` artifacts on its host, binds
//! `egress-secret` artifacts to the workloads of the applications that
//! declare them, and serves `served-*` artifacts on its files listener.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tracing::{info, warn};

use crate::dev_files::Served;
use crate::dev_utils::{DevSecret, DevWorkload, fetch_wasm_image, image_ref};
use crate::driver::{DriverHost, Limits};
use crate::manifest::ImageRef;
use crate::render::pipeline::{Kind, Level, Rendered, deprovision_removed};
use crate::render::spec::WorkloadSpec;
use crate::render::{Drivers, Options, Package, State, render};

/// The meshx data directory's folder for dev state, one file per project.
/// `meshx config cleanup --dev-data` removes it.
pub(crate) const DEV_STATE_DIR: &str = "dev_state";

/// What the local drivers are told about this session.
#[derive(Clone, Debug)]
pub(crate) struct LocalInputs {
    /// Where HTTP ingress listens.
    pub http: SocketAddr,
    pub tls: bool,
    /// Where the files listener listens.
    pub files: SocketAddr,
    pub blobstore_root: PathBuf,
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

/// The state file for the project at `project_dir`.
pub(crate) fn state_path(data_dir: &Path, project_dir: &Path) -> PathBuf {
    let project = project_dir
        .canonicalize()
        .unwrap_or_else(|_| project_dir.to_path_buf());
    let digest = Sha256::digest(project.display().to_string().as_bytes());
    let name: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    data_dir.join(DEV_STATE_DIR).join(format!("{name}.json"))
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
}

/// A `meshx dev` session's manifests, drivers and state.
pub(crate) struct Session {
    manifests: Vec<PathBuf>,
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

    pub(crate) fn manifests(&self) -> &[PathBuf] {
        &self.manifests
    }

    /// Render the manifests as they are now and say what to run and serve.
    /// On an error nothing is kept, so the running session is left as is.
    pub(crate) async fn render(&mut self) -> anyhow::Result<Applied> {
        let mut packages = Vec::new();
        for path in &self.manifests {
            packages.push(
                Package::load(path)
                    .await
                    .with_context(|| format!("failed to read '{}'", path.display()))?,
            );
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

/// The workloads to run and the paths to serve, from a render's artifacts.
/// A kind `meshx dev` doesn't know is refused, never skipped.
pub(crate) async fn apply(rendered: &Rendered) -> anyhow::Result<Applied> {
    let mut specs: Vec<WorkloadSpec> = Vec::new();
    let mut secrets: BTreeMap<String, Vec<DevSecret>> = BTreeMap::new();
    let mut served: BTreeMap<String, (Served, String)> = BTreeMap::new();
    let mut serve = |at: String, what: Served, uid: &str| -> anyhow::Result<()> {
        ensure!(
            at.starts_with('/'),
            "`{uid}` serves `{at}`, which is not a URL path"
        );
        if let Some((_, other)) = served.get(&at) {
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
                    specs.push(artifact.json()?);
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
                    serve(at, Served::Dir(dir), uid)?;
                }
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::world::tests::component;

    const WIT: &str = r#"
        package test:app;

        package wasi:http@0.2.0 {
            interface incoming-handler { handle: func(path: string) -> string; }
        }
        package example:shell@0.1.0 {
            interface app-component { mount: func(intent: string); }
        }

        world server { export wasi:http/incoming-handler@0.2.0; }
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
    hostInterfaces: [ !ref api ]
  ui:
    components:
      - name: ui
        image: file://ui.wasm
resources:
  api: { type: http-server }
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
        let env = &server.spec.components[0].local_resources.environment;
        assert_eq!(env["URL"], "http://shop.localhost:8080");
        assert_eq!(server.secrets.len(), 1);
        assert_eq!(env["TOKEN"], server.secrets[0].placeholder);

        let paths: Vec<&str> = applied.served.keys().map(String::as_str).collect();
        assert_eq!(
            paths,
            [
                "/apps/shop/files/",
                "/apps/shop/ui/ui.wasm",
                "/catalog/shop/ui.json"
            ]
        );
        let Served::Content { content, .. } = &applied.served["/catalog/shop/ui.json"] else {
            panic!()
        };
        let entry: Value = serde_json::from_slice(content).unwrap();
        assert_eq!(
            entry["components"][0]["url"],
            "http://localhost:8081/apps/shop/ui/ui.wasm"
        );
        assert_eq!(
            applied.served["/apps/shop/files/"],
            Served::Dir(dir.path().join("assets"))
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
