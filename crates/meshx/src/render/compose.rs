//! The `compose` target: a render written out as a Docker Compose project.
//!
//! `meshx render --target compose --out-dir <dir>` writes:
//! - `compose.yaml`: a `meshx` service that runs the render with
//!   `meshx run /meshx`, and the backing services the drivers asked for
//!   (`compose-service` artifacts), such as Postgres for `records`;
//! - `meshx/render.json`: what `meshx run` applies, the same artifacts
//!   `meshx dev` applies;
//! - `meshx/components/` and `meshx/packages/`: copies of the `file://`
//!   components and the app files the render uses, so the project runs
//!   anywhere Docker does.
//!
//! The project is plain Compose: edit it, add services, or run it elsewhere.
//! Rendering again overwrites it. Secrets are never copied in: a
//! `fromEnv` egress secret passes the variable through from the shell that
//! runs `docker compose`, and a `fromFile` one is mounted read-only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::pipeline::{Artifact, Kind, Rendered, Subject};
use super::spec::WorkloadSpec;

/// The image the `meshx` service runs, unless `--image` names another.
pub const IMAGE: &str = "ghcr.io/meshx-org/meshx:canary-v2";

/// The project's directory for meshx, mounted at the same path in the
/// container.
const BUNDLE: &str = "meshx";
/// Where the `meshx` service keeps its data: blobs and the app catalog.
const DATA: &str = "/data";
/// The ports the `meshx` service listens on and publishes.
const HTTP_PORT: u16 = 8080;
const FILES_PORT: u16 = 8081;
/// The service that runs the render. Drivers can't name a service this.
const MESHX: &str = "meshx";

/// The inputs the built-in driver gets for `compose`: where the `meshx`
/// container listens and keeps blobs, as seen from inside it, and the
/// project's seed.
pub fn inputs(seed: String) -> Map<String, Value> {
    let Value::Object(inputs) = json!({
        "address": format!("0.0.0.0:{HTTP_PORT}"),
        "scheme": "http",
        "filesUrl": format!("http://localhost:{FILES_PORT}"),
        "blobstoreRoot": format!("{DATA}/blobstore"),
        "seed": seed,
    }) else {
        unreachable!("a JSON object literal");
    };
    inputs
}

/// The seed of the Compose project at `dir`: kept in `meshx/seed`, made on
/// the first render. Passwords derive from it, and the project's volumes keep
/// them, so every render of the project must use the same one.
pub async fn seed(dir: &Path) -> anyhow::Result<String> {
    let path = dir.join(BUNDLE).join("seed");
    match tokio::fs::read_to_string(&path).await {
        Ok(seed) if !seed.trim().is_empty() => return Ok(seed.trim().to_string()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("failed to read '{}'", path.display())),
    }
    let seed = uuid::Uuid::new_v4().simple().to_string();
    tokio::fs::create_dir_all(dir.join(BUNDLE)).await?;
    tokio::fs::write(&path, &seed)
        .await
        .with_context(|| format!("failed to write '{}'", path.display()))?;
    Ok(seed)
}

/// Write `rendered` to `dir` as a Compose project whose `meshx` service runs
/// `image`.
pub async fn write(dir: &Path, rendered: &Rendered, image: &str) -> anyhow::Result<()> {
    let bundle = dir.join(BUNDLE);
    // Last render's copies would otherwise stay, stale.
    for stale in ["components", "packages"] {
        let path = bundle.join(stale);
        if tokio::fs::try_exists(&path).await? {
            tokio::fs::remove_dir_all(&path).await?;
        }
    }
    tokio::fs::create_dir_all(&bundle).await?;

    let mut project = Project::default();
    let mut packages = Packages::default();
    let mut subjects = Vec::new();
    for subject in &rendered.subjects {
        let mut copy = subject.clone();
        copy.artifacts.clear();
        for artifact in &subject.artifacts {
            let content = match artifact.kind.as_str() {
                "compose-service" => {
                    project.merge(&subject.uid, &artifact.json()?)?;
                    continue;
                }
                "wash-workload" => {
                    let mut spec: WorkloadSpec = artifact.json()?;
                    for component in &mut spec.components {
                        component.image = copy_image(&bundle, &component.image).await?;
                    }
                    if let Some(service) = &mut spec.service {
                        service.image = copy_image(&bundle, &service.image).await?;
                    }
                    ensure!(
                        spec.volumes.iter().all(|v| v.host_path.is_none()),
                        "`{}` mounts a host path, which the `compose` target doesn't \
                         support yet",
                        subject.uid
                    );
                    serde_json::to_vec(&spec)?
                }
                "served-image" => {
                    let mut served: Value = artifact.json()?;
                    if let Some(Value::String(image)) = served.get_mut("image") {
                        *image = copy_image(&bundle, image).await?;
                    }
                    serde_json::to_vec(&served)?
                }
                "served-files" => {
                    copy.base_dir = packages.copy(&bundle, &subject.base_dir).await?;
                    artifact.content.clone()
                }
                "egress-secret" => {
                    let mut params: Value = artifact.json()?;
                    if let Some(var) = params.get("fromEnv").and_then(Value::as_str) {
                        project.environment.insert(var.to_string());
                    }
                    if let Some(Value::String(file)) = params.get_mut("fromFile") {
                        let host = std::path::absolute(subject.base_dir.join(&*file))?;
                        let at = format!("/run/secrets/meshx/{}", hex(&host.to_string_lossy()));
                        project.mounts.insert(format!("{}:{at}:ro", host.display()));
                        *file = at;
                    }
                    serde_json::to_vec(&params)?
                }
                _ => artifact.content.clone(),
            };
            copy.artifacts.push(Artifact {
                content,
                ..artifact.clone()
            });
        }
        subjects.push(BundleSubject::from(copy));
    }

    tokio::fs::write(
        bundle.join("render.json"),
        serde_json::to_vec_pretty(&Bundle { subjects })?,
    )
    .await?;
    let compose = project.compose(image);
    let text = format!(
        "# Written by `meshx render --target compose`; rendering again overwrites it.\n\
         # Start it with `docker compose up`.\n{}",
        serde_yaml_ng::to_string(&compose)?
    );
    tokio::fs::write(dir.join("compose.yaml"), text).await?;
    Ok(())
}

/// The services and volumes of the project, and what the `meshx` service
/// needs from the shell that runs it.
#[derive(Default)]
struct Project {
    services: Map<String, Value>,
    volumes: Map<String, Value>,
    /// Variables passed through to the `meshx` service.
    environment: BTreeSet<String>,
    /// Bind mounts for the `meshx` service, `host:container:ro`.
    mounts: BTreeSet<String>,
}

impl Project {
    /// Merge a driver's fragment. A service or volume two fragments name is
    /// one: they must define it the same.
    fn merge(&mut self, uid: &str, fragment: &Value) -> anyhow::Result<()> {
        for (section, into) in [
            ("services", &mut self.services),
            ("volumes", &mut self.volumes),
        ] {
            let Some(items) = fragment.get(section) else {
                continue;
            };
            let Value::Object(items) = items else {
                bail!("`{uid}`'s compose fragment has `{section}` that isn't a map");
            };
            for (name, definition) in items {
                ensure!(
                    !(section == "services" && name == MESHX),
                    "`{uid}` defines the `{MESHX}` service, which meshx writes itself"
                );
                match into.get(name) {
                    Some(existing) if existing != definition => bail!(
                        "`{uid}` defines the {section} `{name}` differently from another resource"
                    ),
                    _ => {
                        into.insert(name.clone(), definition.clone());
                    }
                }
            }
        }
        if let Value::Object(fragment) = fragment {
            for key in fragment.keys() {
                ensure!(
                    key == "services" || key == "volumes",
                    "`{uid}`'s compose fragment has `{key}`; fragments hold `services` and `volumes`"
                );
            }
        }
        Ok(())
    }

    /// The Compose file: the `meshx` service first, then the drivers'.
    fn compose(&self, image: &str) -> Value {
        // Wait for a service with a health check until it's healthy.
        let depends_on: Map<String, Value> = self
            .services
            .iter()
            .map(|(name, definition)| {
                let condition = if definition.get("healthcheck").is_some() {
                    "service_healthy"
                } else {
                    "service_started"
                };
                (name.clone(), json!({ "condition": condition }))
            })
            .collect();
        let mut volumes = vec![
            format!("./{BUNDLE}:/{BUNDLE}:ro"),
            format!("meshx-data:{DATA}"),
        ];
        volumes.extend(self.mounts.iter().cloned());
        let mut meshx = json!({
            "image": image,
            "command": ["run", format!("/{BUNDLE}")],
            "ports": [
                format!("{HTTP_PORT}:{HTTP_PORT}"),
                format!("{FILES_PORT}:{FILES_PORT}"),
            ],
            "volumes": volumes,
        });
        if !self.environment.is_empty() {
            meshx["environment"] = json!(self.environment);
        }
        if !depends_on.is_empty() {
            meshx["depends_on"] = Value::Object(depends_on);
        }
        let mut services = Map::new();
        services.insert(MESHX.into(), meshx);
        services.extend(self.services.clone());
        let mut volumes = Map::new();
        volumes.insert("meshx-data".into(), json!({}));
        volumes.extend(self.volumes.clone());
        json!({ "services": services, "volumes": volumes })
    }
}

/// The packages whose files the project serves, copied in once each.
#[derive(Default)]
struct Packages {
    /// Original directory → its path in the container.
    copied: BTreeMap<PathBuf, PathBuf>,
}

impl Packages {
    /// Copy a package's `assets/` into the bundle, and say where its
    /// directory is in the container.
    async fn copy(&mut self, bundle: &Path, base_dir: &Path) -> anyhow::Result<PathBuf> {
        if let Some(at) = self.copied.get(base_dir) {
            return Ok(at.clone());
        }
        let name = format!(
            "{}-{}",
            base_dir
                .file_name()
                .map_or_else(|| "package".into(), |n| n.to_string_lossy().into_owned()),
            &hex(&base_dir.to_string_lossy())[..8]
        );
        let relative = Path::new("packages").join(&name);
        let assets = base_dir.join("assets");
        if tokio::fs::try_exists(&assets).await? {
            copy_dir(&assets, &bundle.join(&relative).join("assets"))
                .with_context(|| format!("failed to copy '{}'", assets.display()))?;
        }
        let at = Path::new("/").join(BUNDLE).join(relative);
        self.copied.insert(base_dir.to_path_buf(), at.clone());
        Ok(at)
    }
}

/// Copy a `file://` component into the bundle and return its image in the
/// container; leave any other image as it is.
async fn copy_image(bundle: &Path, image: &str) -> anyhow::Result<String> {
    let Some(path) = image.strip_prefix("file://") else {
        return Ok(image.to_string());
    };
    let bytes = tokio::fs::read(path)
        .await
        .with_context(|| format!("failed to read '{path}'"))?;
    let name = format!("{:x}.wasm", Sha256::digest(&bytes));
    let dir = bundle.join("components");
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::write(dir.join(&name), &bytes).await?;
    Ok(format!("file:///{BUNDLE}/components/{name}"))
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
        // Symlinks stay behind: they would point outside the project.
    }
    Ok(())
}

/// A short stable name for `text`.
fn hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_string()
}

/// What `meshx run` applies: `meshx/render.json`.
#[derive(Serialize, Deserialize)]
pub struct Bundle {
    pub subjects: Vec<BundleSubject>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleSubject {
    uid: String,
    kind: Kind,
    applications: Vec<String>,
    /// In the container.
    base_dir: PathBuf,
    driver: String,
    artifacts: Vec<BundleArtifact>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BundleArtifact {
    kind: String,
    name: String,
    media_type: String,
    /// The content, base64: it may not be text.
    content: String,
}

impl From<Subject> for BundleSubject {
    fn from(subject: Subject) -> Self {
        Self {
            uid: subject.uid,
            kind: subject.kind,
            applications: subject.applications,
            base_dir: subject.base_dir,
            driver: subject.driver,
            artifacts: subject
                .artifacts
                .into_iter()
                .map(|a| BundleArtifact {
                    kind: a.kind,
                    name: a.name,
                    media_type: a.media_type,
                    content: base64::engine::general_purpose::STANDARD.encode(a.content),
                })
                .collect(),
        }
    }
}

impl Bundle {
    /// Read `meshx/render.json` from a project's bundle directory.
    pub async fn read(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("render.json");
        let text = tokio::fs::read(&path)
            .await
            .with_context(|| format!("failed to read '{}'", path.display()))?;
        serde_json::from_slice(&text)
            .with_context(|| format!("'{}' is not a meshx render", path.display()))
    }

    /// The render, as `meshx dev` would apply it.
    pub fn into_rendered(self) -> anyhow::Result<Rendered> {
        let subjects = self
            .subjects
            .into_iter()
            .map(|s| {
                let artifacts = s
                    .artifacts
                    .into_iter()
                    .map(|a| {
                        Ok(Artifact {
                            content: base64::engine::general_purpose::STANDARD
                                .decode(&a.content)
                                .with_context(|| format!("artifact `{}` isn't base64", a.name))?,
                            kind: a.kind,
                            name: a.name,
                            media_type: a.media_type,
                        })
                    })
                    .collect::<anyhow::Result<_>>()?;
                Ok(Subject {
                    names: vec![],
                    outputs: BTreeMap::new(),
                    secrets: vec![],
                    uid: s.uid,
                    kind: s.kind,
                    applications: s.applications,
                    base_dir: s.base_dir,
                    driver: s.driver,
                    artifacts,
                })
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(Rendered {
            subjects,
            ..Rendered::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_project_keeps_its_seed() {
        let dir = tempfile::tempdir().unwrap();
        let first = seed(dir.path()).await.unwrap();
        assert_eq!(seed(dir.path()).await.unwrap(), first);
        let other = tempfile::tempdir().unwrap();
        assert_ne!(seed(other.path()).await.unwrap(), first);
    }

    #[test]
    fn fragments_merge_and_must_agree() {
        let mut project = Project::default();
        let postgres = json!({
            "services": {"postgres": {"image": "postgres:17-alpine", "healthcheck": {}}},
            "volumes": {"postgres-data": {}},
        });
        project.merge("a/content", &postgres).unwrap();
        // A second records resource shares the container.
        project.merge("b/content", &postgres).unwrap();
        project
            .merge("c/bus", &json!({"services": {"nats": {"image": "nats"}}}))
            .unwrap();

        let err = project
            .merge(
                "d/content",
                &json!({"services": {"postgres": {"image": "other"}}}),
            )
            .unwrap_err();
        assert!(err.to_string().contains("differently"), "{err}");
        let err = project
            .merge("e/x", &json!({"services": {"meshx": {}}}))
            .unwrap_err();
        assert!(err.to_string().contains("meshx writes itself"), "{err}");
        let err = project.merge("f/x", &json!({"networks": {}})).unwrap_err();
        assert!(err.to_string().contains("`networks`"), "{err}");

        project.environment.insert("GITHUB_TOKEN".into());
        let compose = project.compose("meshx:test");
        let meshx = &compose["services"]["meshx"];
        assert_eq!(meshx["command"], json!(["run", "/meshx"]));
        assert_eq!(meshx["environment"], json!(["GITHUB_TOKEN"]));
        assert_eq!(
            meshx["depends_on"],
            json!({
                "nats": {"condition": "service_started"},
                "postgres": {"condition": "service_healthy"},
            })
        );
        assert_eq!(
            compose["volumes"],
            json!({"meshx-data": {}, "postgres-data": {}})
        );
    }
}
