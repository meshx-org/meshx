//! Rendering: drivers turn packages into what a target applies.
//!
//! 1. Every component is loaded, so its imports and exports are known.
//! 2. Each resource and workload gets a driver by type and target. A workload
//!    without `type` gets the one driver that accepts its components' exports.
//! 3. Bindings are resolved, which makes each workload a consumer of the
//!    resources it binds. Resources that share an `id` are one resource.
//! 4. Resources are provisioned in the order their placeholders need, then
//!    workloads, with the bindings the resource drivers returned.
//!
//! Params, metadata and binding config are checked against the schemas their
//! drivers declare before anything is provisioned.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use super::bindings::{self, Direction, Serves};
use super::spec::{
    ComponentSpec, InterfaceSpec, LocalResourcesSpec, ServiceSpec, VolumeMountSpec, VolumeSpec,
    WorkloadSpec,
};
use super::world::{ComponentWorld, component_world, interface_matches};
use crate::driver::{Driver, DriverHost, types};
use crate::manifest::{self, HostInterface, ImageRef, Manifest, Placeholder};

/// The most times a `pending` subject is asked again.
const MAX_PENDING_CALLS: usize = 30;

/// A manifest and the directory it was read from.
#[derive(Clone, Debug)]
pub struct Package {
    pub path: PathBuf,
    /// The manifest's directory, absolute. `file://` images, `hostPath`
    /// volumes and the package's `assets/` are relative to it.
    pub base_dir: PathBuf,
    pub manifest: Manifest,
}

impl Package {
    /// Read and check the manifest at `path`.
    pub async fn load(path: &Path) -> anyhow::Result<Self> {
        let manifest = manifest::load(path).await?;
        let absolute = std::path::absolute(path)
            .with_context(|| format!("failed to resolve '{}'", path.display()))?;
        let base_dir = absolute
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        Ok(Self {
            path: path.to_path_buf(),
            base_dir,
            manifest,
        })
    }

    fn name(&self) -> &str {
        &self.manifest.metadata.name
    }
}

/// The drivers a render can use: meshx's built-in ones, and any given.
pub struct Drivers {
    entries: Vec<Entry>,
}

struct Entry {
    name: String,
    driver: Driver,
    capabilities: types::Capabilities,
    builtin: bool,
}

impl Drivers {
    /// meshx's built-in drivers, then the components at `extra`. A given
    /// driver takes precedence over a built-in one for the same type.
    pub async fn load(host: &DriverHost, extra: &[PathBuf]) -> anyhow::Result<Self> {
        let mut entries = Vec::new();
        for (name, bytes) in super::builtin::DRIVERS {
            let driver = host.load(*name, bytes.to_vec()).await?;
            entries.push(Entry::new(driver, true).await?);
        }
        for path in extra {
            let driver = host.load_file(path).await?;
            entries.push(Entry::new(driver, false).await?);
        }
        Ok(Self { entries })
    }

    /// One driver per (type, target): a given one before a built-in one.
    fn find(
        &self,
        target: &str,
        what: &str,
        matches: impl Fn(&types::Capabilities) -> bool,
    ) -> anyhow::Result<usize> {
        let candidates: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.serves_target(target) && matches(&e.capabilities))
            .map(|(i, _)| i)
            .collect();
        let given: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|i| !self.entries[*i].builtin)
            .collect();
        let pick = if given.is_empty() { candidates } else { given };
        match pick.as_slice() {
            [one] => Ok(*one),
            [] => bail!("no driver renders {what} for target `{target}`"),
            several => bail!(
                "several drivers render {what} for target `{target}`: {}",
                several
                    .iter()
                    .map(|i| format!("`{}`", self.entries[*i].name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl Entry {
    async fn new(driver: Driver, builtin: bool) -> anyhow::Result<Self> {
        let capabilities = driver.describe().await?;
        Ok(Self {
            name: driver.name().to_string(),
            driver,
            capabilities,
            builtin,
        })
    }

    fn serves_target(&self, target: &str) -> bool {
        self.capabilities
            .targets
            .iter()
            .any(|t| t == target || t == "*")
    }

    fn inputs(&self, options: &Options) -> String {
        options
            .driver_inputs
            .get(&self.name)
            .unwrap_or(&options.inputs)
            .to_string()
    }
}

/// What a render is for.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub target: String,
    pub environment: Option<String>,
    pub labels: Vec<(String, String)>,
    /// The inputs every driver gets, unless `driver_inputs` names it.
    pub inputs: Value,
    /// Inputs for one driver, by its name.
    pub driver_inputs: BTreeMap<String, Value>,
}

impl Options {
    fn context(&self) -> types::DeploymentContext {
        types::DeploymentContext {
            target: self.target.clone(),
            organization: None,
            environment: self.environment.clone(),
            environment_type: None,
            labels: self.labels.clone(),
        }
    }
}

/// What a render keeps for the next one: each subject's state and the shared
/// items each driver keeps, with the subjects that use them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub subjects: BTreeMap<String, SubjectState>,
    /// Shared items by driver, then key.
    #[serde(default)]
    pub shared: BTreeMap<String, BTreeMap<String, SharedState>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubjectState {
    pub driver: String,
    /// The subject as `deprovision` takes it.
    pub identity: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The keys of the shared items it uses.
    #[serde(default)]
    pub shared: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SharedState {
    pub state: String,
    /// The subjects that use it.
    pub users: BTreeSet<String>,
}

/// A subject, as `deprovision` names it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Identity {
    Resource {
        uid: String,
        #[serde(rename = "type")]
        resource_type: String,
        class: String,
        id: Option<String>,
    },
    Workload {
        uid: String,
        application: String,
        name: String,
        #[serde(rename = "type")]
        workload_type: String,
        class: String,
    },
}

impl Identity {
    fn to_wit(&self) -> types::Identity {
        match self.clone() {
            Identity::Resource {
                uid,
                resource_type,
                class,
                id,
            } => types::Identity::Resource(types::ResourceDeclaration {
                uid,
                type_: resource_type,
                class,
                id,
            }),
            Identity::Workload {
                uid,
                application,
                name,
                workload_type,
                class,
            } => types::Identity::Workload(types::WorkloadDeclaration {
                uid,
                application,
                name,
                type_: workload_type,
                class,
            }),
        }
    }
}

/// The result of a render.
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    /// Resources in the order they were provisioned, then workloads.
    pub subjects: Vec<Subject>,
    /// Findings from drivers and from the render itself.
    pub findings: Vec<Finding>,
    pub state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Resource,
    Workload,
}

/// One rendered resource or workload.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    pub uid: String,
    pub kind: Kind,
    /// `<application>/<name>` for each manifest that declares it.
    pub names: Vec<String>,
    /// The applications that declare it.
    pub applications: Vec<String>,
    /// The directory of the first package that declares it, for artifacts
    /// that name files.
    pub base_dir: PathBuf,
    pub driver: String,
    pub outputs: BTreeMap<String, String>,
    pub artifacts: Vec<Artifact>,
    /// The names of the secrets the driver returned (never their values).
    pub secrets: Vec<String>,
}

/// Something for the target to apply.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub kind: String,
    pub name: String,
    pub media_type: String,
    #[serde(skip)]
    pub content: Vec<u8>,
}

impl Artifact {
    /// The content as JSON.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> anyhow::Result<T> {
        serde_json::from_slice(&self.content)
            .with_context(|| format!("`{}` artifact `{}` is not valid JSON", self.kind, self.name))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    Info,
    Warn,
}

/// A finding for whoever ran the render.
#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    pub level: Level,
    /// The subject it is about, as `<application>/<name>`, if any.
    pub subject: Option<String>,
    pub text: String,
}

/// A component loaded for the render.
struct Loaded {
    name: Option<String>,
    image: String,
    digest: String,
    world: ComponentWorld,
}

/// A resource: one per manifest, or one per `id` across manifests.
struct Instance {
    uid: String,
    resource_type: String,
    class: String,
    id: Option<String>,
    /// (package, name) of each declaration.
    declarations: Vec<(usize, String)>,
    params: Map<String, Value>,
    driver: usize,
    consumers: Vec<ConsumerDraft>,
    outputs: BTreeMap<String, String>,
}

struct ConsumerDraft {
    package: usize,
    workload: String,
    name: String,
    label: String,
    direction: Direction,
    config: Map<String, Value>,
}

struct WorkloadPlan {
    package: usize,
    name: String,
    uid: String,
    workload_type: String,
    class: String,
    driver: usize,
    components: Vec<Loaded>,
    service: Option<Loaded>,
}

/// Render `packages` for `options.target`, continuing from `previous`.
pub async fn render(
    packages: &[Package],
    drivers: &Drivers,
    options: &Options,
    previous: &State,
) -> anyhow::Result<Rendered> {
    let mut findings = Vec::new();
    let mut names = BTreeSet::new();
    for package in packages {
        ensure!(
            names.insert(package.name()),
            "two manifests are both named `{}`; each package needs its own name",
            package.name()
        );
    }

    // Resources, with shared ones merged by (type, class, id).
    let mut instances: Vec<Instance> = Vec::new();
    let mut by_name: BTreeMap<(usize, String), usize> = BTreeMap::new();
    let mut by_id: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for (p, package) in packages.iter().enumerate() {
        for (name, resource) in &package.manifest.resources {
            let class = resource.class.clone().unwrap_or_else(|| "default".into());
            let shared = resource
                .id
                .as_ref()
                .map(|id| (resource.resource_type.clone(), class.clone(), id.clone()));
            if let Some(key) = &shared
                && let Some(&existing) = by_id.get(key)
            {
                let instance = &mut instances[existing];
                ensure!(
                    instance.params == resource.params,
                    "resource `{}` in `{}` shares id `{}` with `{}`, but its params differ",
                    name,
                    package.name(),
                    key.2,
                    describe_declaration(packages, &instance.declarations[0]),
                );
                instance.declarations.push((p, name.clone()));
                by_name.insert((p, name.clone()), existing);
                continue;
            }
            let what = format!("`{}` resources", resource.resource_type);
            let driver = drivers
                .find(&options.target, &what, |c| {
                    c.resource_types.contains(&resource.resource_type)
                })
                .with_context(|| format!("resource `{name}` in `{}`", package.name()))?;
            check_schema(
                &drivers.entries[driver].capabilities.params_schema,
                &Value::Object(resource.params.clone()),
            )
            .with_context(|| {
                format!(
                    "invalid params for resource `{name}` in `{}`",
                    package.name()
                )
            })?;
            let uid = match &shared {
                Some((resource_type, class, id)) => format!("shared/{resource_type}/{class}/{id}"),
                None => format!("{}/{name}", package.name()),
            };
            instances.push(Instance {
                uid,
                resource_type: resource.resource_type.clone(),
                class,
                id: resource.id.clone(),
                declarations: vec![(p, name.clone())],
                params: resource.params.clone(),
                driver,
                consumers: Vec::new(),
                outputs: BTreeMap::new(),
            });
            let at = instances.len() - 1;
            by_name.insert((p, name.clone()), at);
            if let Some(key) = shared {
                by_id.insert(key, at);
            }
        }
    }

    // Workloads: their components, driver and bindings.
    let mut plans = Vec::new();
    let mut declared_metadata: BTreeSet<String> = BTreeSet::new();
    for (p, package) in packages.iter().enumerate() {
        for (name, workload) in &package.manifest.workloads {
            let context = || format!("workload `{name}` in `{}`", package.name());
            let mut components = Vec::new();
            for component in workload.components() {
                components.push(
                    load(Some(&component.name), &component.image, &package.base_dir)
                        .await
                        .with_context(|| format!("component `{}`", component.name))
                        .with_context(context)?,
                );
            }
            let service = match &workload.service {
                Some(service) => Some(
                    load(None, &service.image, &package.base_dir)
                        .await
                        .context("the service")
                        .with_context(context)?,
                ),
                None => None,
            };
            let worlds: Vec<ComponentWorld> = components
                .iter()
                .chain(&service)
                .map(|c| c.world.clone())
                .collect();

            let driver = match &workload.workload_type {
                Some(workload_type) => drivers.find(
                    &options.target,
                    &format!("`{workload_type}` workloads"),
                    |c| c.workload_types.contains(workload_type),
                ),
                None => {
                    let exports: Vec<&str> = worlds
                        .iter()
                        .flat_map(|w| &w.exports)
                        .map(|e| e.interface.as_str())
                        .collect();
                    drivers
                        .find(
                            &options.target,
                            "a workload with these exports (set `type`)",
                            |c| {
                                !c.workload_types.is_empty()
                                    && exports.iter().any(|e| {
                                        c.accepts_exports.iter().any(|p| interface_matches(p, e))
                                    })
                            },
                        )
                        .map_err(|e| anyhow!("{e}; exports: {}", exports.join(", ")))
                }
            }
            .with_context(context)?;
            let capabilities = &drivers.entries[driver].capabilities;
            let workload_type = match &workload.workload_type {
                Some(t) => t.clone(),
                None => capabilities.workload_types[0].clone(),
            };
            if let Some(schema) = &capabilities.metadata_schema {
                declared_metadata.extend(schema_properties(schema));
                check_schema(schema, &metadata_json(&package.manifest))
                    .with_context(|| format!("invalid metadata in `{}`", package.name()))?;
            }

            let serves: BTreeMap<String, Serves> = package
                .manifest
                .resources
                .keys()
                .map(|r| {
                    let instance = &instances[by_name[&(p, r.clone())]];
                    let caps = &drivers.entries[instance.driver].capabilities;
                    (
                        r.clone(),
                        Serves {
                            provides: caps.provides.clone(),
                            accepts_exports: caps.accepts_exports.clone(),
                        },
                    )
                })
                .collect();
            let resolution =
                bindings::resolve(name, workload, &worlds, &serves, &capabilities.provides)
                    .with_context(|| format!("in `{}`", package.name()))?;
            for warning in resolution.warnings {
                findings.push(Finding {
                    level: Level::Warn,
                    subject: Some(format!("{}/{name}", package.name())),
                    text: warning,
                });
            }
            for bound in &resolution.bound {
                let at = by_name[&(p, bound.resource.clone())];
                let instance = &mut instances[at];
                if let Some(schema) = &drivers.entries[instance.driver]
                    .capabilities
                    .binding_config_schema
                {
                    check_schema(schema, &Value::Object(bound.config.clone())).with_context(
                        || {
                            format!(
                                "invalid binding config for `{}` in workload `{name}` of `{}`",
                                bound.resource,
                                package.name()
                            )
                        },
                    )?;
                }
                instance.consumers.push(ConsumerDraft {
                    package: p,
                    workload: name.clone(),
                    name: bound.resource.clone(),
                    label: bound.label.clone(),
                    direction: bound.direction,
                    config: bound.config.clone(),
                });
            }
            plans.push(WorkloadPlan {
                package: p,
                name: name.clone(),
                uid: format!("{}/workloads/{name}", package.name()),
                workload_type,
                class: workload.class.clone().unwrap_or_else(|| "default".into()),
                driver,
                components,
                service,
            });
        }
    }
    for package in packages {
        for field in package.manifest.metadata.extra.keys() {
            if !declared_metadata.contains(field) {
                findings.push(Finding {
                    level: Level::Warn,
                    subject: Some(package.name().to_string()),
                    text: format!("no driver in this render reads `metadata.{field}`"),
                });
            }
        }
    }

    // Resources, each after those its placeholders read.
    let order = order(&instances, packages, &by_name)?;
    let context = options.context();
    let mut subjects = Vec::new();
    let mut state = State::default();
    // (application, workload) -> host interface entries from bindings
    let mut entries: BTreeMap<(String, String), Vec<InterfaceSpec>> = BTreeMap::new();
    for at in order {
        let (package, _) = instances[at].declarations[0].clone();
        let params = resolve_value(
            &Value::Object(instances[at].params.clone()),
            package,
            &instances,
            &by_name,
        )?;
        let mut consumers = Vec::new();
        for c in &instances[at].consumers {
            let config = resolve_value(
                &Value::Object(c.config.clone()),
                c.package,
                &instances,
                &by_name,
            )?;
            consumers.push(types::Consumer {
                application: packages[c.package].name().to_string(),
                workload: c.workload.clone(),
                name: c.name.clone(),
                label: c.label.clone(),
                direction: match c.direction {
                    Direction::Imported => types::Direction::Imported,
                    Direction::Exported => types::Direction::Exported,
                },
                config: config.to_string(),
            });
        }
        let instance = &instances[at];
        let entry = &drivers.entries[instance.driver];
        let identity = Identity::Resource {
            uid: instance.uid.clone(),
            resource_type: instance.resource_type.clone(),
            class: instance.class.clone(),
            id: instance.id.clone(),
        };
        let request = types::ProvisionRequest {
            subject: types::Subject::Resource(types::ResourceRequest {
                declaration: types::ResourceDeclaration {
                    uid: instance.uid.clone(),
                    type_: instance.resource_type.clone(),
                    class: instance.class.clone(),
                    id: instance.id.clone(),
                },
                consumers,
                params: params.to_string(),
            }),
            context: context.clone(),
            inputs: entry.inputs(options),
            state: previous
                .subjects
                .get(&instance.uid)
                .and_then(|s| s.state.clone()),
            shared: shared_items(previous, &entry.name),
        };
        let names: Vec<String> = instance
            .declarations
            .iter()
            .map(|d| describe_declaration(packages, d))
            .collect();
        let result = provision(entry, request, &names[0]).await?;
        record_findings(&mut findings, &names[0], &result.messages);
        for output in &entry.capabilities.outputs {
            ensure!(
                result.outputs.iter().any(|o| &o.name == output),
                "driver `{}` declares output `{output}` but didn't return it for {}",
                entry.name,
                names[0]
            );
        }
        for binding in &result.bindings {
            ensure!(
                instance.consumers.iter().any(|c| {
                    packages[c.package].name() == binding.application
                        && c.workload == binding.workload
                        && c.label == binding.label
                }),
                "driver `{}` returned a binding for `{}/{}` ({}), which doesn't consume {}",
                entry.name,
                binding.application,
                binding.workload,
                binding.label,
                names[0]
            );
            entries
                .entry((binding.application.clone(), binding.workload.clone()))
                .or_default()
                .push(InterfaceSpec::from_binding(
                    &binding.wit_package,
                    binding.interfaces.clone(),
                    binding.name.clone(),
                    binding.config.clone(),
                )?);
        }
        let outputs: BTreeMap<String, String> = result
            .outputs
            .iter()
            .map(|o| (o.name.clone(), o.value.clone()))
            .collect();
        record_state(&mut state, &instance.uid, entry, identity, &result);
        subjects.push(Subject {
            uid: instance.uid.clone(),
            kind: Kind::Resource,
            applications: instance
                .declarations
                .iter()
                .map(|(p, _)| packages[*p].name().to_string())
                .collect(),
            names,
            base_dir: packages[package].base_dir.clone(),
            driver: entry.name.clone(),
            outputs: outputs.clone(),
            artifacts: artifacts(&result),
            secrets: result
                .secrets
                .iter()
                .map(|s| format!("{}/{}", s.name, s.key))
                .collect(),
        });
        instances[at].outputs = outputs;
    }

    // Workloads, with the bindings above.
    for plan in plans {
        let package = &packages[plan.package];
        let workload = &package.manifest.workloads[&plan.name];
        let subject = format!("{}/{}", package.name(), plan.name);
        let entry = &drivers.entries[plan.driver];
        let resolve = |value: &str| resolve_string(value, plan.package, &instances, &by_name);
        let mut host_interfaces: Vec<InterfaceSpec> = workload
            .host_interfaces
            .iter()
            .filter_map(|e| match e {
                HostInterface::Wit(wit) => Some(InterfaceSpec {
                    namespace: wit.namespace.clone(),
                    package: wit.package.clone(),
                    interfaces: wit.interfaces.clone(),
                    version: wit.version.clone(),
                    name: wit.name.clone(),
                    config: wit.config.clone(),
                }),
                HostInterface::Binding(_) => None,
            })
            .collect();
        host_interfaces.extend(
            entries
                .remove(&(package.name().to_string(), plan.name.clone()))
                .unwrap_or_default(),
        );
        let spec = workload_spec(package, &plan, workload, host_interfaces, &resolve)
            .with_context(|| format!("workload `{subject}`"))?;
        let assets = package.base_dir.join("assets");
        let mut bound_resources = Vec::new();
        for instance in &instances {
            for c in instance
                .consumers
                .iter()
                .filter(|c| c.package == plan.package && c.workload == plan.name)
            {
                let config = resolve_value(
                    &Value::Object(c.config.clone()),
                    c.package,
                    &instances,
                    &by_name,
                )?;
                bound_resources.push(types::BoundResource {
                    name: c.name.clone(),
                    type_: instance.resource_type.clone(),
                    label: c.label.clone(),
                    direction: match c.direction {
                        Direction::Imported => types::Direction::Imported,
                        Direction::Exported => types::Direction::Exported,
                    },
                    config: config.to_string(),
                    outputs: instance
                        .outputs
                        .iter()
                        .map(|(name, value)| types::Output {
                            name: name.clone(),
                            value: value.clone(),
                        })
                        .collect(),
                });
            }
        }
        let request = types::ProvisionRequest {
            subject: types::Subject::Workload(types::WorkloadRequest {
                declaration: types::WorkloadDeclaration {
                    uid: plan.uid.clone(),
                    application: package.name().to_string(),
                    name: plan.name.clone(),
                    type_: plan.workload_type.clone(),
                    class: plan.class.clone(),
                },
                metadata: metadata_json(&package.manifest).to_string(),
                spec: serde_json::to_string(&spec)?,
                components: plan.components.iter().map(component_info).collect(),
                service: plan.service.as_ref().map(component_info),
                files: assets
                    .is_dir()
                    .then(|| format!("file://{}", assets.display())),
                bound_resources,
            }),
            context: context.clone(),
            inputs: entry.inputs(options),
            state: previous
                .subjects
                .get(&plan.uid)
                .and_then(|s| s.state.clone()),
            shared: shared_items(previous, &entry.name),
        };
        let result = provision(entry, request, &subject).await?;
        record_findings(&mut findings, &subject, &result.messages);
        if !result.bindings.is_empty() || !result.outputs.is_empty() {
            findings.push(Finding {
                level: Level::Warn,
                subject: Some(subject.clone()),
                text: format!(
                    "driver `{}` returned outputs or bindings for a workload; they are ignored",
                    entry.name
                ),
            });
        }
        record_state(
            &mut state,
            &plan.uid,
            entry,
            Identity::Workload {
                uid: plan.uid.clone(),
                application: package.name().to_string(),
                name: plan.name.clone(),
                workload_type: plan.workload_type.clone(),
                class: plan.class.clone(),
            },
            &result,
        );
        subjects.push(Subject {
            uid: plan.uid.clone(),
            kind: Kind::Workload,
            names: vec![subject],
            applications: vec![package.name().to_string()],
            base_dir: package.base_dir.clone(),
            driver: entry.name.clone(),
            outputs: BTreeMap::new(),
            artifacts: artifacts(&result),
            secrets: result
                .secrets
                .iter()
                .map(|s| format!("{}/{}", s.name, s.key))
                .collect(),
        });
    }

    Ok(Rendered {
        subjects,
        findings,
        state,
    })
}

/// Deprovision what `previous` has and `current` doesn't: subjects no render
/// produced any more, then shared items nothing uses.
pub async fn deprovision_removed(
    drivers: &Drivers,
    options: &Options,
    previous: &State,
    current: &State,
) -> anyhow::Result<Vec<Finding>> {
    let mut findings = Vec::new();
    let context = options.context();
    let entry_named = |name: &str| drivers.entries.iter().find(|e| e.name == name);
    for (uid, subject) in &previous.subjects {
        if current.subjects.contains_key(uid) {
            continue;
        }
        let Some(entry) = entry_named(&subject.driver) else {
            findings.push(Finding {
                level: Level::Warn,
                subject: Some(uid.clone()),
                text: format!(
                    "driver `{}` is gone, so `{uid}` can't be deprovisioned",
                    subject.driver
                ),
            });
            continue;
        };
        let shared = previous
            .shared
            .get(&subject.driver)
            .map(|items| {
                subject
                    .shared
                    .iter()
                    .filter_map(|k| {
                        items.get(k).map(|s| types::SharedItem {
                            key: k.clone(),
                            state: s.state.clone(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let request = types::DeprovisionRequest {
            subject: subject.identity.to_wit(),
            context: context.clone(),
            inputs: entry.inputs(options),
            state: subject.state.clone(),
            shared,
        };
        deprovision(entry, request, uid).await?;
    }
    for (driver, items) in &previous.shared {
        for (key, item) in items {
            let still_used = current
                .shared
                .get(driver)
                .and_then(|items| items.get(key))
                .is_some_and(|s| !s.users.is_empty());
            if still_used {
                continue;
            }
            let Some(entry) = entry_named(driver) else {
                continue;
            };
            let request = types::DeprovisionRequest {
                subject: types::Identity::Shared(types::SharedItem {
                    key: key.clone(),
                    state: item.state.clone(),
                }),
                context: context.clone(),
                inputs: entry.inputs(options),
                state: None,
                shared: vec![],
            };
            deprovision(entry, request, &format!("{driver}/{key}")).await?;
        }
    }
    Ok(findings)
}

async fn provision(
    entry: &Entry,
    request: types::ProvisionRequest,
    subject: &str,
) -> anyhow::Result<types::ProvisionResult> {
    for _ in 0..MAX_PENDING_CALLS {
        let result = entry
            .driver
            .provision(request.clone())
            .await?
            .map_err(|e| driver_error(&e))
            .with_context(|| format!("driver `{}` refused {subject}", entry.name))?;
        match result.status {
            types::Status::Ready => return Ok(result),
            types::Status::Pending(ms) => {
                tokio::time::sleep(Duration::from_millis(u64::from(ms).min(5_000))).await;
            }
        }
    }
    bail!(
        "{subject} was still pending after {MAX_PENDING_CALLS} calls to driver `{}`",
        entry.name
    )
}

async fn deprovision(
    entry: &Entry,
    request: types::DeprovisionRequest,
    subject: &str,
) -> anyhow::Result<()> {
    for _ in 0..MAX_PENDING_CALLS {
        let result = entry
            .driver
            .deprovision(request.clone())
            .await?
            .map_err(|e| driver_error(&e))
            .with_context(|| format!("driver `{}` couldn't deprovision {subject}", entry.name))?;
        match result.status {
            types::Status::Ready => return Ok(()),
            types::Status::Pending(ms) => {
                tokio::time::sleep(Duration::from_millis(u64::from(ms).min(5_000))).await;
            }
        }
    }
    bail!("deprovisioning {subject} was still pending after {MAX_PENDING_CALLS} calls")
}

fn driver_error(error: &types::DriverError) -> anyhow::Error {
    use types::DriverError::*;
    let problems = |problems: &[types::Problem]| {
        problems
            .iter()
            .map(|p| {
                if p.field.is_empty() {
                    p.message.clone()
                } else {
                    format!("{}: {}", p.field, p.message)
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    match error {
        UnsupportedTarget(m) => anyhow!("unsupported target: {m}"),
        InvalidParams(p) => anyhow!("invalid params: {}", problems(p)),
        InvalidInputs(p) => anyhow!("invalid inputs: {}", problems(p)),
        UnsupportedComponent(m) => anyhow!("unsupported component: {m}"),
        Conflict(m) => anyhow!("conflict: {m}"),
        Denied(m) => anyhow!("denied: {m}"),
        Unavailable(m) => anyhow!("unavailable: {m}"),
        Throttled(m) => anyhow!("throttled: {m}"),
        Failed(m) => anyhow!("{m}"),
    }
}

fn record_findings(findings: &mut Vec<Finding>, subject: &str, messages: &[types::Message]) {
    for message in messages {
        findings.push(Finding {
            level: match message.level {
                types::Level::Info => Level::Info,
                types::Level::Warn => Level::Warn,
            },
            subject: Some(subject.to_string()),
            text: match &message.field {
                Some(field) => format!("{field}: {}", message.text),
                None => message.text.clone(),
            },
        });
    }
}

fn record_state(
    state: &mut State,
    uid: &str,
    entry: &Entry,
    identity: Identity,
    result: &types::ProvisionResult,
) {
    let items = state.shared.entry(entry.name.clone()).or_default();
    for item in &result.shared {
        let shared = items
            .entry(item.key.clone())
            .or_insert_with(|| SharedState {
                state: item.state.clone(),
                users: BTreeSet::new(),
            });
        shared.state = item.state.clone();
        shared.users.insert(uid.to_string());
    }
    state.subjects.insert(
        uid.to_string(),
        SubjectState {
            driver: entry.name.clone(),
            identity,
            state: result.state.clone(),
            shared: result.shared.iter().map(|s| s.key.clone()).collect(),
        },
    );
}

fn shared_items(previous: &State, driver: &str) -> Vec<types::SharedItem> {
    previous
        .shared
        .get(driver)
        .map(|items| {
            items
                .iter()
                .map(|(key, item)| types::SharedItem {
                    key: key.clone(),
                    state: item.state.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn artifacts(result: &types::ProvisionResult) -> Vec<Artifact> {
    result
        .artifacts
        .iter()
        .map(|a| Artifact {
            kind: a.kind.clone(),
            name: a.name.clone(),
            media_type: a.media_type.clone(),
            content: a.content.clone(),
        })
        .collect()
}

fn describe_declaration(packages: &[Package], (p, name): &(usize, String)) -> String {
    format!("{}/{name}", packages[*p].name())
}

/// The manifest's whole `metadata` as JSON.
fn metadata_json(manifest: &Manifest) -> Value {
    let mut metadata = manifest.metadata.extra.clone();
    metadata.insert("name".into(), Value::String(manifest.metadata.name.clone()));
    if !manifest.metadata.annotations.is_empty() {
        metadata.insert(
            "annotations".into(),
            serde_json::to_value(&manifest.metadata.annotations).unwrap_or_default(),
        );
    }
    Value::Object(metadata)
}

/// The top-level properties a schema declares.
fn schema_properties(schema: &str) -> Vec<String> {
    serde_json::from_str::<Value>(schema)
        .ok()
        .and_then(|s| s.get("properties").and_then(Value::as_object).cloned())
        .map(|p| p.keys().cloned().collect())
        .unwrap_or_default()
}

/// Check `instance` against a driver's JSON Schema.
fn check_schema(schema: &str, instance: &Value) -> anyhow::Result<()> {
    let schema: Value = serde_json::from_str(schema).context("the driver's schema is not JSON")?;
    let validator = jsonschema::draft202012::new(&schema)
        .map_err(|e| anyhow!("the driver's schema doesn't compile: {e}"))?;
    let problems: Vec<String> = validator
        .iter_errors(instance)
        .map(|e| {
            let at = e.instance_path().to_string();
            if at.is_empty() {
                e.to_string()
            } else {
                format!("{at}: {e}")
            }
        })
        .collect();
    if problems.is_empty() {
        Ok(())
    } else {
        bail!("{}", problems.join("; "))
    }
}

/// Resources in an order where each comes after those its params and its
/// consumers' configs read.
fn order(
    instances: &[Instance],
    packages: &[Package],
    by_name: &BTreeMap<(usize, String), usize>,
) -> anyhow::Result<Vec<usize>> {
    let mut needs: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); instances.len()];
    for (at, instance) in instances.iter().enumerate() {
        let (package, _) = &instance.declarations[0];
        let mut read = |value: &Value, package: usize| -> anyhow::Result<()> {
            for placeholder in value_placeholders(value)? {
                let Some(&other) = by_name.get(&(package, placeholder.resource.clone())) else {
                    bail!(
                        "`${{resources.{}.{}}}` in `{}` names no resource",
                        placeholder.resource,
                        placeholder.output,
                        packages[package].name()
                    );
                };
                ensure!(
                    other != at,
                    "resource `{}` reads its own output `{}`",
                    instance.uid,
                    placeholder.output
                );
                needs[at].insert(other);
            }
            Ok(())
        };
        read(&Value::Object(instance.params.clone()), *package)?;
        for consumer in &instance.consumers {
            read(&Value::Object(consumer.config.clone()), consumer.package)?;
        }
    }
    let mut done: Vec<usize> = Vec::new();
    let mut placed = vec![false; instances.len()];
    while done.len() < instances.len() {
        let ready: Vec<usize> = (0..instances.len())
            .filter(|i| !placed[*i] && needs[*i].iter().all(|n| placed[*n]))
            .collect();
        if ready.is_empty() {
            let stuck: Vec<String> = (0..instances.len())
                .filter(|i| !placed[*i])
                .map(|i| format!("`{}`", instances[i].uid))
                .collect();
            bail!(
                "these resources read each other's outputs in a cycle: {}",
                stuck.join(", ")
            );
        }
        for i in ready {
            placed[i] = true;
            done.push(i);
        }
    }
    Ok(done)
}

fn value_placeholders(value: &Value) -> anyhow::Result<Vec<Placeholder>> {
    let mut found = Vec::new();
    walk_strings(value, &mut |s| {
        found.extend(manifest::placeholders(s)?);
        Ok(())
    })?;
    Ok(found)
}

fn walk_strings(
    value: &Value,
    f: &mut impl FnMut(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    match value {
        Value::String(s) => f(s),
        Value::Array(items) => items.iter().try_for_each(|v| walk_strings(v, f)),
        Value::Object(map) => map.values().try_for_each(|v| walk_strings(v, f)),
        _ => Ok(()),
    }
}

/// `value` with every placeholder in its strings replaced by the output it
/// names.
fn resolve_value(
    value: &Value,
    package: usize,
    instances: &[Instance],
    by_name: &BTreeMap<(usize, String), usize>,
) -> anyhow::Result<Value> {
    Ok(match value {
        Value::String(s) => Value::String(resolve_string(s, package, instances, by_name)?),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| resolve_value(v, package, instances, by_name))
                .collect::<anyhow::Result<_>>()?,
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| Ok((k.clone(), resolve_value(v, package, instances, by_name)?)))
                .collect::<anyhow::Result<_>>()?,
        ),
        other => other.clone(),
    })
}

fn resolve_string(
    value: &str,
    package: usize,
    instances: &[Instance],
    by_name: &BTreeMap<(usize, String), usize>,
) -> anyhow::Result<String> {
    manifest::substitute(value, |p| {
        let at = by_name
            .get(&(package, p.resource.clone()))
            .with_context(|| format!("`{}` names no resource", p.resource))?;
        let instance = &instances[*at];
        instance.outputs.get(&p.output).cloned().with_context(|| {
            let known: Vec<&String> = instance.outputs.keys().collect();
            format!(
                "resource `{}` has no output `{}`; its driver returned {:?}",
                p.resource, p.output, known
            )
        })
    })
}

/// Load a component's bytes and read its world.
async fn load(name: Option<&str>, image: &ImageRef, base_dir: &Path) -> anyhow::Result<Loaded> {
    let (bytes, _) = crate::dev_utils::fetch_wasm_image(image, base_dir).await?;
    let world = component_world(&bytes)?;
    let digest = format!("sha256:{:x}", Sha256::digest(&bytes));
    let image = match image {
        ImageRef::File(path) => {
            let absolute = std::path::absolute(base_dir.join(path))?;
            format!("file://{}", absolute.display())
        }
        other => other.to_string(),
    };
    Ok(Loaded {
        name: name.map(str::to_string),
        image,
        digest,
        world,
    })
}

fn component_info(loaded: &Loaded) -> types::ComponentInfo {
    let items = |items: &[super::world::WorldItem]| {
        items
            .iter()
            .map(|i| types::WorldItem {
                interface: i.interface.clone(),
                label: i.label.clone(),
            })
            .collect()
    };
    types::ComponentInfo {
        name: loaded.name.clone(),
        image: loaded.image.clone(),
        digest: loaded.digest.clone(),
        imports: items(&loaded.world.imports),
        exports: items(&loaded.world.exports),
    }
}

fn workload_spec(
    package: &Package,
    plan: &WorkloadPlan,
    workload: &manifest::Workload,
    host_interfaces: Vec<InterfaceSpec>,
    resolve: &impl Fn(&str) -> anyhow::Result<String>,
) -> anyhow::Result<WorkloadSpec> {
    let local = |local: &manifest::LocalResources| -> anyhow::Result<LocalResourcesSpec> {
        let map = |values: &BTreeMap<String, String>, field: &str| {
            values
                .iter()
                .map(|(k, v)| {
                    Ok((
                        k.clone(),
                        resolve(v).with_context(|| format!("in `{field}.{k}`"))?,
                    ))
                })
                .collect::<anyhow::Result<BTreeMap<_, _>>>()
        };
        Ok(LocalResourcesSpec {
            memory_limit_mb: local.memory_limit_mb,
            cpu_limit: local.cpu_limit,
            environment: map(&local.environment, "environment")?,
            config: map(&local.config, "config")?,
            allowed_hosts: local.allowed_hosts.clone(),
            allowed_ip_name_lookups: local.allowed_ip_name_lookups.clone(),
            allowed_host_loopback_ports: local.allowed_host_loopback_ports.clone(),
            volume_mounts: local
                .volume_mounts
                .iter()
                .map(|m| VolumeMountSpec {
                    name: m.name.clone(),
                    mount_path: m.mount_path.clone(),
                    read_only: m.read_only,
                })
                .collect(),
        })
    };
    let mut components = Vec::new();
    for (component, loaded) in workload.components().iter().zip(&plan.components) {
        components.push(ComponentSpec {
            name: component.name.clone(),
            image: loaded.image.clone(),
            digest: loaded.digest.clone(),
            local_resources: local(&component.local_resources)
                .with_context(|| format!("in component `{}`", component.name))?,
            pool_size: component.pool_size,
            max_invocations: component.max_invocations,
            max_concurrency: component.max_concurrency,
            reclaim_window_seconds: component.reclaim_window_seconds,
            reclaim_min_instances: component.reclaim_min_instances,
        });
    }
    let service = match (&workload.service, &plan.service) {
        (Some(service), Some(loaded)) => Some(ServiceSpec {
            image: loaded.image.clone(),
            digest: loaded.digest.clone(),
            local_resources: local(&service.local_resources).context("in `service`")?,
            max_restarts: service.max_restarts,
        }),
        _ => None,
    };
    let volumes = workload
        .volumes
        .iter()
        .map(|v| {
            Ok(VolumeSpec {
                name: v.name.clone(),
                host_path: match &v.host_path {
                    Some(host_path) => Some(
                        std::path::absolute(package.base_dir.join(&host_path.local_path))?
                            .display()
                            .to_string(),
                    ),
                    None => None,
                },
            })
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(WorkloadSpec {
        namespace: package.name().to_string(),
        name: plan.name.clone(),
        annotations: workload.annotations.clone(),
        components,
        service,
        host_interfaces,
        volumes,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::driver::Limits;
    use crate::render::world::tests::component;

    const WIT: &str = r#"
        package test:app;

        package wasi:http@0.2.0 {
            interface incoming-handler { handle: func(path: string) -> string; }
            interface outgoing-handler { fetch: func(url: string) -> string; }
        }
        package wasi:logging@0.1.0-draft {
            interface logging { log: func(message: string); }
        }
        package example:shell@0.1.0 {
            interface app-component { mount: func(intent: string); }
            interface dom { render: func(html: string); }
        }

        world server {
            import wasi:logging/logging@0.1.0-draft;
            export wasi:http/incoming-handler@0.2.0;
        }
        world ui {
            import example:shell/dom@0.1.0;
            import wasi:http/outgoing-handler@0.2.0;
            export example:shell/app-component@0.1.0;
        }
    "#;

    fn built(world: &str) -> Vec<u8> {
        component(&WIT.replace(&format!("world {world} {{"), "world component {"))
    }

    const MANIFEST: &str = r#"
apiVersion: meshx.co/v2
metadata:
  name: shop
  label: Shop
  accent: rose
workloads:
  server:
    type: service
    components:
      - name: server
        image: file://server.wasm
        localResources:
          environment:
            PUBLIC_URL: "${resources.api.url}"
            TOKEN: "${resources.token.placeholder}"
    hostInterfaces: [ !ref api ]
  ui:
    type: app
    components:
      - name: ui
        image: file://ui.wasm
    hostInterfaces:
      - ref: links
        name: app-component
        config:
          filters: [ { action: VIEW, uri: "meshx://shop", categories: [launcher] } ]
      - ref: backend
        config: { paths: ["/v1/"] }
resources:
  api: { type: http-server }
  backend: { type: http-client, params: { url: "${resources.api.url}/" } }
  links: { type: intents }
  token:
    type: egress-secret
    params: { fromEnv: SHOP_TOKEN, destinations: ["https://api.example.com"] }
"#;

    async fn setup(manifest: &str) -> anyhow::Result<(tempfile::TempDir, Package)> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("server.wasm"), built("server"))?;
        std::fs::write(dir.path().join("ui.wasm"), built("ui"))?;
        let path = dir.path().join("meshx.yaml");
        std::fs::write(&path, manifest)?;
        let package = Package::load(&path).await?;
        Ok((dir, package))
    }

    fn options() -> Options {
        Options {
            target: "local".into(),
            inputs: json!({
                "address": "localhost:8000",
                "filesUrl": "http://localhost:8001",
                "blobstoreRoot": "/tmp/blobs",
                "seed": "test",
            }),
            ..Options::default()
        }
    }

    async fn drivers() -> anyhow::Result<Drivers> {
        let host = DriverHost::new(Limits::default())?;
        Drivers::load(&host, &[]).await
    }

    // `localhost:8000@evil.example` is evil.example, whatever it starts with.
    #[tokio::test]
    async fn an_origin_with_userinfo_gets_no_session() -> anyhow::Result<()> {
        let manifest = MANIFEST.replace(
            r#"params: { url: "${resources.api.url}/" }"#,
            r#"params: { url: "http://localhost:8000@evil.example/" }"#,
        );
        let (_dir, package) = setup(&manifest).await?;
        let rendered = render(&[package], &drivers().await?, &options(), &State::default()).await?;
        let ui = rendered
            .subjects
            .iter()
            .find(|s| s.uid == "shop/workloads/ui")
            .unwrap();
        let entry: Value = ui.artifacts[1].json()?;
        assert_eq!(
            entry["endpoints"][0]["origin"],
            "http://localhost:8000@evil.example"
        );
        assert_eq!(entry["endpoints"][0]["auth"], "none");
        Ok(())
    }

    #[tokio::test]
    async fn renders_resources_then_workloads_with_their_bindings() -> anyhow::Result<()> {
        let (_dir, package) = setup(MANIFEST).await?;
        let rendered = render(&[package], &drivers().await?, &options(), &State::default()).await?;

        let order: Vec<&str> = rendered.subjects.iter().map(|s| s.uid.as_str()).collect();
        // `backend` reads `api`'s output, so it comes after it.
        let at = |uid: &str| order.iter().position(|u| *u == uid).unwrap();
        assert!(at("shop/api") < at("shop/backend"));
        assert_eq!(order[4..], ["shop/workloads/server", "shop/workloads/ui"]);
        let api = rendered
            .subjects
            .iter()
            .find(|s| s.uid == "shop/api")
            .unwrap();
        assert_eq!(api.outputs["url"], "http://shop.localhost:8000");

        let server = &rendered.subjects[4];
        assert_eq!(server.artifacts.len(), 1);
        assert_eq!(server.artifacts[0].kind, "wash-workload");
        let spec: WorkloadSpec = server.artifacts[0].json()?;
        let env = &spec.components[0].local_resources.environment;
        assert_eq!(env["PUBLIC_URL"], "http://shop.localhost:8000");
        assert!(env["TOKEN"].starts_with("wash_ph_"), "{}", env["TOKEN"]);
        assert_eq!(spec.host_interfaces.len(), 1);
        assert_eq!(spec.host_interfaces[0].package, "http");
        assert_eq!(spec.host_interfaces[0].config["host"], "shop.localhost");
        assert!(spec.components[0].digest.starts_with("sha256:"));

        let ui = rendered
            .subjects
            .iter()
            .find(|s| s.uid == "shop/workloads/ui")
            .unwrap();
        let kinds: Vec<&str> = ui.artifacts.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(kinds, ["served-image", "catalog-entry"]);
        let entry: Value = ui.artifacts[1].json()?;
        assert_eq!(
            entry["app"],
            json!({"name": "shop", "label": "Shop", "accent": "rose", "icon": {"type": "icon", "value": "app-window"}})
        );
        assert_eq!(entry["handler"]["kind"], "activity");
        assert_eq!(
            entry["handler"]["renderer"]["ref"],
            "http://localhost:8001/apps/shop/ui/ui.wasm"
        );
        assert_eq!(entry["imports"][0]["interface"], "example:shell/dom@0.1.0");
        // The workload's http-client, which `meshx dev` serves: first-party.
        assert_eq!(
            entry["endpoints"],
            json!([{
                "endpoint": "backend",
                "origin": "http://shop.localhost:8000",
                "auth": "session",
                "paths": ["/v1/"],
            }])
        );

        let links = rendered
            .subjects
            .iter()
            .find(|s| s.uid == "shop/links")
            .unwrap();
        assert_eq!(links.artifacts[0].kind, "intent-routes");
        assert_eq!(links.artifacts[0].name, "shop/ui/app-component");
        let routes: Value = links.artifacts[0].json()?;
        assert_eq!(routes["app"], "shop");
        assert_eq!(routes["export"], "app-component");
        assert_eq!(routes["filters"][0]["uri"], "meshx://shop");

        // The placeholder is the same on the next render.
        let (_dir2, again) = setup(MANIFEST).await?;
        let second = render(&[again], &drivers().await?, &options(), &rendered.state).await?;
        let token = |r: &Rendered| {
            r.subjects
                .iter()
                .find(|s| s.uid == "shop/token")
                .unwrap()
                .outputs["placeholder"]
                .clone()
        };
        assert_eq!(token(&rendered), token(&second));
        Ok(())
    }

    #[tokio::test]
    async fn refuses_params_the_driver_doesnt_accept() -> anyhow::Result<()> {
        let manifest = MANIFEST.replace(
            "api: { type: http-server }",
            "api: { type: http-server, params: { port: 80 } }",
        );
        let (_dir, package) = setup(&manifest).await?;
        let error = render(&[package], &drivers().await?, &options(), &State::default())
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("invalid params for resource `api` in `shop`"),
            "{message}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn refuses_a_type_no_driver_renders() -> anyhow::Result<()> {
        let manifest = MANIFEST.replace(
            "links: { type: intents }",
            "links: { type: intents }\n  nightly: { type: schedule }",
        );
        let (_dir, package) = setup(&manifest).await?;
        let error = render(&[package], &drivers().await?, &options(), &State::default())
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("no driver renders `schedule` resources for target `local`"),
            "{message}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn refuses_an_import_nothing_binds() -> anyhow::Result<()> {
        // The ui component imports example:shell/dom. An app serves any
        // import, so that's fine; a service doesn't serve it.
        let manifest = MANIFEST.replace("image: file://server.wasm", "image: file://ui.wasm");
        let (_dir, package) = setup(&manifest).await?;
        let error = render(&[package], &drivers().await?, &options(), &State::default())
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("example:shell/dom"), "{message}");
        Ok(())
    }

    #[tokio::test]
    async fn shares_a_resource_by_id_across_packages() -> anyhow::Result<()> {
        let (_dir, shop) = setup(&MANIFEST.replace(
            "links: { type: intents }",
            "links: { type: intents, id: workspace-links }",
        ))
        .await?;
        let (_dir2, mut other) = setup(&MANIFEST.replace(
            "links: { type: intents }",
            "links: { type: intents, id: workspace-links }",
        ))
        .await?;
        other.manifest.metadata.name = "other".into();
        let rendered = render(
            &[shop, other],
            &drivers().await?,
            &options(),
            &State::default(),
        )
        .await?;
        let links: Vec<&Subject> = rendered
            .subjects
            .iter()
            .filter(|s| s.uid.contains("workspace-links"))
            .collect();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].applications, ["shop", "other"]);
        let routes: Vec<&str> = links[0].artifacts.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(routes, ["shop/ui/app-component", "other/ui/app-component"]);
        Ok(())
    }
}
