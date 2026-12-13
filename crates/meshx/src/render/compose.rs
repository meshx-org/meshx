//! The `compose` target: a render written out as a Docker Compose project.
//!
//! `meshx render --target compose --out-dir <dir>` writes:
//! - `compose.yaml`: a `meshx` service that runs the render with
//!   `meshx run /meshx`, and the backing services the drivers asked for
//!   (`compose-service` artifacts), such as Postgres for `records`;
//! - `meshx/bundle.json`: what `meshx run` applies, the same artifacts
//!   `meshx dev` applies;
//! - `meshx/components/` and `meshx/packages/`: copies of the `file://`
//!   components and the app files the render uses;
//! - `meshx/seed`: the project's seed, which its services' passwords derive
//!   from.
//!
//! The project is plain Compose: edit it, add services, or run it elsewhere.
//! Rendering again replaces `compose.yaml` and `meshx/`, keeping the seed;
//! other files, such as a `compose.override.yaml`, stay. A render that fails
//! changes nothing.
//!
//! Egress secrets are never copied in: a `fromEnv` one passes the variable
//! through from the shell that runs `docker compose`, and a `fromFile` one is
//! mounted read-only from where it is, which ties the project to this
//! machine. The passwords of the services the project starts are in it
//! (`compose.yaml`, `meshx/bundle.json`), as is the seed: keep the project as
//! private as those services' data.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use tracing::warn;

use super::pipeline::{Artifact, Kind, Rendered, Subject};
use super::spec::WorkloadSpec;

/// The image the `meshx` service runs, unless `--image` names another.
pub const IMAGE: &str = "ghcr.io/meshx-org/meshx:canary-v2";

/// The project's directory for meshx, mounted at the same path in the
/// container.
const BUNDLE: &str = "meshx";
/// The render in `BUNDLE`, which `meshx run` reads.
pub const BUNDLE_FILE: &str = "bundle.json";
/// The project's seed in `BUNDLE`.
const SEED: &str = "seed";
/// Where the `meshx` service keeps its data: blobs and the app catalog.
pub const DATA: &str = "/data";
/// The volume holding `DATA`. Drivers can't name a volume this.
const DATA_VOLUME: &str = "meshx-data";
/// The ports the `meshx` service listens on and publishes.
pub const HTTP_PORT: u16 = 8080;
pub const FILES_PORT: u16 = 8081;
/// The NATS server of the project, which the built-in driver's `messaging`
/// adds. `meshx run` serves `wasmcloud:messaging` through it: a binding
/// can't name its own server.
pub const NATS_URL: &str = "nats://nats:4222";
/// The service that runs the render. Drivers can't name a service this.
const MESHX: &str = "meshx";

/// A directory to write a Compose project to, and the project's seed.
pub struct Output {
    dir: PathBuf,
    seed: String,
}

impl Output {
    /// The project at `dir`, with the seed an earlier render kept, else a
    /// new one. Passwords derive from the seed, and the project's volumes
    /// keep them, so every render of a project uses the same one. Refuses a
    /// `meshx/` directory no render wrote, which rendering would replace.
    pub async fn open(dir: &Path) -> anyhow::Result<Self> {
        let bundle = dir.join(BUNDLE);
        let path = bundle.join(SEED);
        let seed = match tokio::fs::read_to_string(&path).await {
            Ok(seed) => {
                let seed = seed.trim().to_string();
                ensure!(!seed.is_empty(), "'{}' is empty", path.display());
                seed
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ensure!(
                    !tokio::fs::try_exists(&bundle).await?,
                    "'{}' exists, and no render wrote it: render to another directory",
                    bundle.display()
                );
                uuid::Uuid::new_v4().simple().to_string()
            }
            Err(e) => {
                return Err(e).with_context(|| format!("failed to read '{}'", path.display()));
            }
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            seed,
        })
    }

    /// The inputs the built-in driver gets for `compose`: where the `meshx`
    /// container listens and keeps blobs, as seen from inside it, and the
    /// project's seed.
    pub fn inputs(&self) -> Map<String, Value> {
        let Value::Object(inputs) = json!({
            "address": format!("0.0.0.0:{HTTP_PORT}"),
            "scheme": "http",
            "filesUrl": format!("http://localhost:{FILES_PORT}"),
            "blobstoreRoot": format!("{DATA}/blobstore"),
            "seed": self.seed,
        }) else {
            unreachable!("a JSON object literal");
        };
        inputs
    }

    /// Write `rendered` as the project, whose `meshx` service runs `image`.
    /// Everything is checked and read first, then written beside the project
    /// and swapped in.
    pub async fn write(&self, rendered: &Rendered, image: &str) -> anyhow::Result<()> {
        let plan = Plan::new(rendered).await?;
        tokio::fs::create_dir_all(&self.dir).await?;

        let staging = tempfile::Builder::new()
            .prefix(".meshx-")
            .tempdir_in(&self.dir)?;
        let bundle = staging.path();
        let components = bundle.join("components");
        tokio::fs::create_dir_all(&components).await?;
        for (name, bytes) in &plan.components {
            tokio::fs::write(components.join(name), bytes).await?;
        }
        for (from, name) in &plan.packages {
            let assets = from.join("assets");
            let to = bundle.join("packages").join(name).join("assets");
            tokio::task::spawn_blocking(move || {
                copy_dir(&assets, &to)
                    .with_context(|| format!("failed to copy '{}'", assets.display()))
            })
            .await??;
        }
        tokio::fs::write(
            bundle.join(BUNDLE_FILE),
            serde_json::to_vec_pretty(&Bundle {
                subjects: plan.subjects,
            })?,
        )
        .await?;
        tokio::fs::write(bundle.join(SEED), &self.seed).await?;
        let compose = staging.path().join("compose.yaml");
        tokio::fs::write(
            &compose,
            format!(
                "# Written by `meshx render --target compose`; rendering again \
                 replaces it.\n# Start it with `docker compose up`.\n{}",
                serde_yaml_ng::to_string(&plan.services.compose(image))?
            ),
        )
        .await?;

        // Swap: the old bundle aside, the new one in, then the Compose file.
        let staged = staging.keep();
        let old = self.dir.join(format!(".{BUNDLE}-old"));
        if tokio::fs::try_exists(&old).await? {
            tokio::fs::remove_dir_all(&old).await?;
        }
        let current = self.dir.join(BUNDLE);
        if tokio::fs::try_exists(&current).await? {
            tokio::fs::rename(&current, &old).await?;
        }
        tokio::fs::rename(&staged, &current).await?;
        tokio::fs::rename(current.join("compose.yaml"), self.dir.join("compose.yaml")).await?;
        if tokio::fs::try_exists(&old).await? {
            tokio::fs::remove_dir_all(&old).await?;
        }
        Ok(())
    }
}

/// What a project holds, gathered and checked before anything is written.
#[derive(Default)]
struct Plan {
    services: Services,
    /// The `file://` components, by their file name under `components/`.
    components: BTreeMap<String, Vec<u8>>,
    /// The packages whose files are served: their directory → their name
    /// under `packages/`.
    packages: BTreeMap<PathBuf, String>,
    subjects: Vec<BundleSubject>,
}

impl Plan {
    async fn new(rendered: &Rendered) -> anyhow::Result<Self> {
        let mut plan = Self::default();
        for subject in &rendered.subjects {
            let mut copy = subject.clone();
            // Nothing in the container reads the host's directories: a
            // package's files are copied in, and others are left out.
            copy.base_dir = Path::new("/").join(BUNDLE);
            copy.artifacts.clear();
            for artifact in &subject.artifacts {
                match artifact.kind.as_str() {
                    "compose-service" => plan.services.merge(&subject.uid, &artifact.json()?)?,
                    "served-files" => {
                        copy.base_dir = plan.package(&subject.base_dir);
                        copy.artifacts.push(artifact.clone());
                    }
                    _ => copy.artifacts.push(Artifact {
                        content: plan.rewrite(subject, artifact).await?,
                        ..artifact.clone()
                    }),
                }
            }
            plan.subjects.push(BundleSubject::from(copy));
        }
        Ok(plan)
    }

    /// An artifact's content as the container sees it: its components and
    /// secrets at their paths there.
    async fn rewrite(&mut self, subject: &Subject, artifact: &Artifact) -> anyhow::Result<Vec<u8>> {
        let uid = &subject.uid;
        Ok(match artifact.kind.as_str() {
            "wash-workload" => {
                let mut spec: WorkloadSpec = artifact.json()?;
                ensure!(
                    spec.volumes.iter().all(|v| v.host_path.is_none()),
                    "`{uid}` mounts a host path, which the `compose` target doesn't support yet"
                );
                for component in &mut spec.components {
                    component.image = self.component(&component.image).await?;
                }
                if let Some(service) = &mut spec.service {
                    service.image = self.component(&service.image).await?;
                }
                serde_json::to_vec(&spec)?
            }
            "served-image" => {
                let mut served: Value = artifact.json()?;
                if let Some(Value::String(image)) = served.get_mut("image") {
                    *image = self.component(image).await?;
                }
                serde_json::to_vec(&served)?
            }
            "egress-secret" => {
                let mut params: Value = artifact.json()?;
                if let Some(var) = params.get("fromEnv").and_then(Value::as_str) {
                    self.services.environment.insert(var.to_string());
                }
                if let Some(Value::String(file)) = params.get_mut("fromFile") {
                    let host = std::path::absolute(subject.base_dir.join(&*file))?;
                    ensure!(
                        tokio::fs::metadata(&host).await.is_ok_and(|m| m.is_file()),
                        "`{uid}` reads its secret from '{}', which isn't a file",
                        host.display()
                    );
                    let at = format!("/run/secrets/meshx/{}", hex(&host.to_string_lossy(), 16));
                    self.services.mounts.insert(host, at.clone());
                    *file = at;
                }
                serde_json::to_vec(&params)?
            }
            _ => artifact.content.clone(),
        })
    }

    /// Take a `file://` component into the project, and say where it is in
    /// the container; any other image stays as it is.
    async fn component(&mut self, image: &str) -> anyhow::Result<String> {
        let Some(path) = image.strip_prefix("file://") else {
            return Ok(image.to_string());
        };
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("failed to read '{path}'"))?;
        let name = format!("{:x}.wasm", Sha256::digest(&bytes));
        let at = format!("file:///{BUNDLE}/components/{name}");
        self.components.insert(name, bytes);
        Ok(at)
    }

    /// Take a package's `assets/` into the project, and say where the
    /// package's directory is in the container.
    fn package(&mut self, base_dir: &Path) -> PathBuf {
        let name = self
            .packages
            .entry(base_dir.to_path_buf())
            .or_insert_with(|| {
                let stem = base_dir
                    .file_name()
                    .map_or_else(|| "package".into(), |n| n.to_string_lossy().into_owned());
                format!("{stem}-{}", hex(&base_dir.to_string_lossy(), 8))
            });
        Path::new("/").join(BUNDLE).join("packages").join(name)
    }
}

/// The services and volumes of the project, and what the `meshx` service
/// needs from the machine that runs it.
#[derive(Default)]
struct Services {
    services: Map<String, Value>,
    volumes: Map<String, Value>,
    /// Variables passed through to the `meshx` service.
    environment: BTreeSet<String>,
    /// Files bind-mounted read-only into the `meshx` service: host path →
    /// path in the container.
    mounts: BTreeMap<PathBuf, String>,
}

impl Services {
    /// Merge a driver's fragment. A service or volume two fragments name is
    /// one: they must define it the same.
    fn merge(&mut self, uid: &str, fragment: &Value) -> anyhow::Result<()> {
        let Value::Object(fragment) = fragment else {
            bail!("`{uid}`'s compose fragment isn't a map");
        };
        for key in fragment.keys() {
            ensure!(
                key == "services" || key == "volumes",
                "`{uid}`'s compose fragment has `{key}`; fragments hold `services` and `volumes`"
            );
        }
        for (section, into, reserved) in [
            ("services", &mut self.services, MESHX),
            ("volumes", &mut self.volumes, DATA_VOLUME),
        ] {
            let Some(items) = fragment.get(section) else {
                continue;
            };
            let Value::Object(items) = items else {
                bail!("`{uid}`'s compose fragment has `{section}` that isn't a map");
            };
            for (name, definition) in items {
                ensure!(
                    name != reserved,
                    "`{uid}` defines the {section} `{name}`, which meshx writes itself"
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
            json!(format!("./{BUNDLE}:/{BUNDLE}:ro")),
            json!(format!("{DATA_VOLUME}:{DATA}")),
        ];
        // The long form: a host path may hold `:`, and Compose reads `$`
        // as a variable unless doubled.
        volumes.extend(self.mounts.iter().map(|(host, at)| {
            json!({
                "type": "bind",
                "source": host.to_string_lossy().replace('$', "$$"),
                "target": at,
                "read_only": true,
            })
        }));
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
        volumes.insert(DATA_VOLUME.into(), json!({}));
        volumes.extend(self.volumes.clone());
        json!({ "services": services, "volumes": volumes })
    }
}

/// Copy a directory. A link to a file is copied as the file; a link to a
/// directory is left out, with a warning, since it may lead anywhere.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    let entries = match std::fs::read_dir(from) {
        Ok(entries) => entries,
        // A package without `assets/` serves nothing yet.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            copy_dir(&path, &target)?;
        } else if std::fs::metadata(&path)?.is_file() {
            std::fs::copy(&path, target)?;
        } else {
            warn!(path = %path.display(), "not copying a link to a directory into the project");
        }
    }
    Ok(())
}

/// A short stable name for `text`, `len` hex digits.
fn hex(text: &str, len: usize) -> String {
    let mut hex = format!("{:x}", Sha256::digest(text.as_bytes()));
    hex.truncate(len);
    hex
}

/// What `meshx run` applies: `meshx/bundle.json`.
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
    /// Read `bundle.json` from a project's bundle directory.
    pub async fn read(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(BUNDLE_FILE);
        let bytes = tokio::fs::read(&path)
            .await
            .with_context(|| format!("failed to read '{}'", path.display()))?;
        serde_json::from_slice(&bytes)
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
    async fn a_project_keeps_its_seed_and_refuses_a_foreign_bundle() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let first = Output::open(dir.path()).await?;
        // The seed is kept by a render, not by opening.
        first.write(&Rendered::default(), "meshx:test").await?;
        assert_eq!(Output::open(dir.path()).await?.seed, first.seed);
        assert_ne!(
            Output::open(tempfile::tempdir()?.path()).await?.seed,
            first.seed
        );

        let foreign = tempfile::tempdir()?;
        std::fs::create_dir_all(foreign.path().join("meshx/packages"))?;
        let err = Output::open(foreign.path()).await.err().unwrap();
        assert!(err.to_string().contains("no render wrote it"), "{err}");
        Ok(())
    }

    #[test]
    fn fragments_merge_and_must_agree() {
        let mut services = Services::default();
        let postgres = json!({
            "services": {"postgres": {"image": "postgres:17-alpine", "healthcheck": {}}},
            "volumes": {"postgres-data": {}},
        });
        services.merge("a/content", &postgres).unwrap();
        // A second records resource shares the container.
        services.merge("b/content", &postgres).unwrap();
        services
            .merge("c/bus", &json!({"services": {"nats": {"image": "nats"}}}))
            .unwrap();

        for (fragment, error) in [
            (
                json!({"services": {"postgres": {"image": "other"}}}),
                "differently",
            ),
            (json!({"services": {"meshx": {}}}), "meshx writes itself"),
            (
                json!({"volumes": {"meshx-data": {}}}),
                "meshx writes itself",
            ),
            (json!({"networks": {}}), "`networks`"),
            (json!([]), "isn't a map"),
        ] {
            let err = services.merge("d/x", &fragment).unwrap_err();
            assert!(err.to_string().contains(error), "{fragment}: {err}");
        }

        services.environment.insert("GITHUB_TOKEN".into());
        services
            .mounts
            .insert("/home/a:b/$token".into(), "/run/secrets/meshx/x".into());
        let compose = services.compose("meshx:test");
        let meshx = &compose["services"]["meshx"];
        assert_eq!(meshx["command"], json!(["run", "/meshx"]));
        assert_eq!(meshx["environment"], json!(["GITHUB_TOKEN"]));
        assert_eq!(
            meshx["volumes"][2],
            json!({
                "type": "bind",
                "source": "/home/a:b/$$token",
                "target": "/run/secrets/meshx/x",
                "read_only": true,
            })
        );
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
