//! The app catalog `meshx dev` keeps: the app registry component meshx embeds
//! (`components/app-registry`), run on the dev host at
//! [`REGISTRY_HOST`] over a SQLite database of its own, and kept in step with
//! the render. A shell reads it as it reads the platform's.
//!
//! A render's `catalog-entry` and `intent-routes` artifacts, and the files of
//! its `served-files` ones, become the registry's install calls; what a later
//! render drops is deleted. The database is rebuilt each session, since the
//! manifests are its whole source.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tracing::{debug, info, warn};

use crate::dev_utils::DevWorkload;
use crate::render::spec::{ComponentSpec, InterfaceSpec, LocalResourcesSpec, WorkloadSpec};

/// The registry component, built by build.rs.
const APP_REGISTRY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app-registry.wasm"));

/// The host name the registry answers on, on `meshx dev`'s address.
pub(crate) const REGISTRY_HOST: &str = "registry.localhost";

/// The meshx data directory's folder for the registry: its component, and
/// one database per project. `meshx config cleanup --dev-data` removes it.
pub(crate) const DEV_CATALOG_DIR: &str = "dev_catalog";

/// The source the registry opens (its `meshx:query` binding name).
const SOURCE: &str = "content";

/// At most this many bytes of an app's files go into the catalog, as on the
/// platform.
const MAX_FILES_BYTES: u64 = 16 * 1024 * 1024;
/// At most this many files: the registry's limit.
const MAX_FILES: usize = 1000;
/// JSON, SVG and text files up to this size are stored inline as well.
const MAX_INLINE_BYTES: usize = 64 * 1024;

/// One install a render asks for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CatalogKey {
    /// An app's handler: `PUT /v1/install/apps/{app}/handlers/{workload}`.
    Handler { app: String, workload: String },
    /// The intents one export handles.
    Filters {
        app: String,
        workload: String,
        export: String,
    },
    /// An app's files.
    Assets { app: String },
}

/// What a key is installed with.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CatalogBody {
    Json(Value),
    /// The files under `dir`, named by their path from `root` (the package's).
    Files {
        root: PathBuf,
        dir: PathBuf,
    },
}

/// The catalog a render describes.
pub(crate) type Catalog = BTreeMap<CatalogKey, CatalogBody>;

impl CatalogKey {
    fn path(&self) -> String {
        let e = |s: &str| encode(s);
        match self {
            Self::Handler { app, workload } => {
                format!("/v1/install/apps/{}/handlers/{}", e(app), e(workload))
            }
            Self::Filters {
                app,
                workload,
                export,
            } => format!(
                "/v1/install/apps/{}/handlers/{}/filters/{}",
                e(app),
                e(workload),
                e(export)
            ),
            Self::Assets { app } => format!("/v1/install/apps/{}/assets", e(app)),
        }
    }
}

/// Percent-encode a path segment.
fn encode(segment: &str) -> String {
    segment
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The registry's workload for the project whose key is `project`. Its
/// database starts empty.
/// The variable that gives the registry the token its install routes take.
const INSTALL_TOKEN_ENV: &str = "MESHX_REGISTRY_INSTALL_TOKEN";

/// A token for this session's install requests: the registry is reachable
/// wherever the ingress is, and only this process may write to it.
pub(crate) fn install_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(crate) fn workload(
    data_dir: &Path,
    project: &str,
    install_token: &str,
) -> anyhow::Result<DevWorkload> {
    let dir = data_dir.join(DEV_CATALOG_DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;

    // Named by digest, so sessions of several projects share one file and a
    // new meshx writes its own.
    let digest = Sha256::digest(APP_REGISTRY);
    let short: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    let image = dir.join(format!("app-registry-{short}.wasm"));
    if !image.is_file() {
        let partial = dir.join(format!(".app-registry-{short}.{}", std::process::id()));
        std::fs::write(&partial, APP_REGISTRY)
            .and_then(|()| std::fs::rename(&partial, &image))
            .with_context(|| format!("failed to write {}", image.display()))?;
    }

    let database = dir.join(format!("{project}.db"));
    for suffix in ["", "-wal", "-shm"] {
        let path = PathBuf::from(format!("{}{suffix}", database.display()));
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => bail!("failed to reset {}: {e}", path.display()),
        }
    }

    let config = |pairs: &[(&str, String)]| {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect()
    };
    Ok(DevWorkload {
        spec: WorkloadSpec {
            namespace: "meshx".into(),
            name: "app-registry".into(),
            components: vec![ComponentSpec {
                name: "registry".into(),
                image: format!("file://{}", image.display()),
                local_resources: LocalResourcesSpec {
                    environment: BTreeMap::from([(
                        INSTALL_TOKEN_ENV.to_string(),
                        install_token.to_string(),
                    )]),
                    ..LocalResourcesSpec::default()
                },
                ..ComponentSpec::default()
            }],
            host_interfaces: vec![
                InterfaceSpec {
                    namespace: "meshx".into(),
                    package: "query".into(),
                    interfaces: vec!["schema".into(), "store".into(), "requirements".into()],
                    version: Some("0.2.0".into()),
                    name: Some(SOURCE.into()),
                    config: config(&[
                        ("engine", "sqlite".into()),
                        ("database_url", format!("sqlite://{}", database.display())),
                        ("schema", "main".into()),
                    ]),
                },
                InterfaceSpec {
                    namespace: "wasi".into(),
                    package: "http".into(),
                    interfaces: vec!["incoming-handler".into()],
                    version: Some("0.2.2".into()),
                    name: None,
                    config: config(&[("host", REGISTRY_HOST.into())]),
                },
            ],
            ..WorkloadSpec::default()
        },
        secrets: vec![],
    })
}

/// Installs a render's catalog in the running registry.
pub(crate) struct Installer {
    client: reqwest::Client,
    base: String,
    /// What the registry's install routes take, from [`install_token`].
    token: String,
    /// What is installed, by the digest of its body.
    installed: BTreeMap<CatalogKey, String>,
}

impl Installer {
    /// An installer for the registry behind `meshx dev`'s ingress at `http`.
    pub(crate) fn new(http: SocketAddr, tls: bool, token: String) -> anyhow::Result<Self> {
        // Reach the ingress on loopback whatever address it listens on.
        let ip = if http.ip().is_unspecified() {
            match http {
                SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            }
        } else {
            http.ip()
        };
        let client = reqwest::Client::builder()
            .resolve(REGISTRY_HOST, SocketAddr::new(ip, http.port()))
            // A dev certificate is rarely one this client trusts; the peer is
            // this process's own ingress.
            .danger_accept_invalid_certs(tls)
            // The registry is on this machine; a proxy would get every file.
            .no_proxy()
            .build()?;
        let scheme = if tls { "https" } else { "http" };
        Ok(Self {
            client,
            base: format!("{scheme}://{REGISTRY_HOST}:{}", http.port()),
            token,
            installed: BTreeMap::new(),
        })
    }

    /// The URL a shell reads the catalog from.
    pub(crate) fn url(&self) -> &str {
        &self.base
    }

    /// Bring the registry in line with `catalog`: delete what it no longer
    /// has, then put what changed. A call that fails is logged and retried on
    /// the next render.
    pub(crate) async fn apply(&mut self, catalog: &Catalog) {
        let removed: Vec<CatalogKey> = self
            .installed
            .keys()
            .filter(|key| !catalog.contains_key(key))
            .cloned()
            .collect();
        // Filters before their handler, handlers before their app's files.
        for key in removed.into_iter().rev() {
            match self.send(reqwest::Method::DELETE, &key, None).await {
                Ok(()) => {
                    self.installed.remove(&key);
                }
                Err(e) => warn!(path = %key.path(), "failed to remove from the catalog: {e:#}"),
            }
        }
        for (key, body) in catalog {
            let body = match body {
                CatalogBody::Json(value) => value.clone(),
                CatalogBody::Files { root, dir } => match assets(root, dir) {
                    Ok(assets) => json!({ "assets": assets }),
                    Err(e) => {
                        warn!(path = %key.path(), "failed to read the app's files: {e:#}");
                        continue;
                    }
                },
            };
            let digest = format!("{:x}", Sha256::digest(body.to_string().as_bytes()));
            if self.installed.get(key) == Some(&digest) {
                continue;
            }
            match self.send(reqwest::Method::PUT, key, Some(&body)).await {
                Ok(()) => {
                    debug!(path = %key.path(), "installed in the catalog");
                    self.installed.insert(key.clone(), digest);
                }
                Err(e) => warn!(path = %key.path(), "failed to install in the catalog: {e:#}"),
            }
        }
        info!(entries = self.installed.len(), "app catalog up to date");
    }

    async fn send(
        &self,
        method: reqwest::Method,
        key: &CatalogKey,
        body: Option<&Value>,
    ) -> anyhow::Result<()> {
        let mut request = self
            .client
            .request(method, format!("{}{}", self.base, key.path()))
            .bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await?;
        let status = response.status();
        // Deleting what is already gone is done.
        if status.is_success() || status == reqwest::StatusCode::NOT_FOUND && body.is_none() {
            return Ok(());
        }
        let text = response.text().await.unwrap_or_default();
        bail!("the registry answered {status}: {text}")
    }
}

/// The files under `dir`, as `PUT …/assets` takes them.
fn assets(root: &Path, dir: &Path) -> anyhow::Result<Vec<Value>> {
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    files.sort();
    ensure!(
        files.len() <= MAX_FILES,
        "{} holds {} files; the catalog takes at most {MAX_FILES}",
        dir.display(),
        files.len()
    );
    let mut total = 0;
    let mut assets = Vec::new();
    for file in files {
        let bytes =
            std::fs::read(&file).with_context(|| format!("failed to read {}", file.display()))?;
        total += bytes.len() as u64;
        ensure!(
            total <= MAX_FILES_BYTES,
            "the files under {} exceed {} MiB",
            dir.display(),
            MAX_FILES_BYTES / 1024 / 1024
        );
        let path = file
            .strip_prefix(root)
            .with_context(|| format!("{} is outside its package", file.display()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let content_type = content_type(&file);
        let value = (bytes.len() <= MAX_INLINE_BYTES)
            .then(|| {
                if content_type == "application/json" {
                    serde_json::from_slice::<Value>(&bytes).ok()
                } else if content_type == "image/svg+xml" || content_type.starts_with("text/") {
                    String::from_utf8(bytes.clone()).ok().map(Value::String)
                } else {
                    None
                }
            })
            .flatten();
        assets.push(json!({
            "path": path,
            "content_type": content_type,
            "value": value,
            "content": base64::engine::general_purpose::STANDARD.encode(&bytes),
            "size": bytes.len(),
            "hash": format!("{:x}", Sha256::digest(&bytes)),
        }));
    }
    Ok(assets)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("failed to list {}", dir.display())),
    };
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&entry.path(), out)?;
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
    Ok(())
}

fn content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "html" => "text/html",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_name_the_install_routes() {
        let handler = CatalogKey::Handler {
            app: "shop".into(),
            workload: "ui".into(),
        };
        assert_eq!(handler.path(), "/v1/install/apps/shop/handlers/ui");
        let filters = CatalogKey::Filters {
            app: "shop".into(),
            workload: "ui".into(),
            export: "share target".into(),
        };
        assert_eq!(
            filters.path(),
            "/v1/install/apps/shop/handlers/ui/filters/share%20target"
        );
        // Removal runs in reverse: filters, then handlers, then files.
        let assets = CatalogKey::Assets { app: "shop".into() };
        assert!(handler < filters && filters < assets);
    }

    #[test]
    fn files_are_read_relative_to_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let icons = dir.path().join("assets/icons");
        std::fs::create_dir_all(&icons).unwrap();
        std::fs::write(icons.join("app.svg"), "<svg/>").unwrap();
        std::fs::write(dir.path().join("assets/theme.json"), r#"{"a": 1}"#).unwrap();
        std::fs::write(dir.path().join("assets/logo.png"), [0x89, b'P']).unwrap();

        let assets = assets(dir.path(), &dir.path().join("assets")).unwrap();
        let paths: Vec<&str> = assets.iter().map(|a| a["path"].as_str().unwrap()).collect();
        assert_eq!(
            paths,
            [
                "assets/icons/app.svg",
                "assets/logo.png",
                "assets/theme.json"
            ]
        );
        assert_eq!(assets[0]["value"], "<svg/>");
        assert_eq!(assets[1]["value"], Value::Null);
        assert_eq!(assets[1]["content_type"], "image/png");
        assert_eq!(assets[2]["value"], json!({"a": 1}));
        assert_eq!(assets[2]["size"], 8);
    }

    #[test]
    fn the_registry_workload_starts_from_an_empty_database() {
        let data = tempfile::tempdir().unwrap();
        let first = workload(data.path(), "p", "t0k3n").unwrap();
        let db = data.path().join(DEV_CATALOG_DIR).join("p.db");
        std::fs::write(&db, "old").unwrap();
        let second = workload(data.path(), "p", "t0k3n").unwrap();
        assert!(!db.exists());
        assert_eq!(first, second);
        let image = second.spec.components[0]
            .image
            .strip_prefix("file://")
            .unwrap();
        assert_eq!(std::fs::read(image).unwrap(), APP_REGISTRY);
        assert_eq!(
            second.spec.components[0].local_resources.environment[INSTALL_TOKEN_ENV],
            "t0k3n"
        );
        let query = &second.spec.host_interfaces[0];
        assert_eq!(query.name.as_deref(), Some(SOURCE));
        assert_eq!(
            query.config["database_url"],
            format!("sqlite://{}", db.display())
        );
    }
}
