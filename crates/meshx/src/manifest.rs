//! The `meshx.co/v2` manifest: one app, rendered into each target by drivers.
//!
//! Workloads are wash-runtime workloads as they are; resources are
//! Score-style (`type`, `class`, `id`, `params`), and a workload reads a
//! resource's outputs through `${resources.<name>.<output>}` placeholders.
//!
//! `schemas/manifest-v2.schema.json` publishes the same format. [`parse`]
//! accepts exactly what the schema accepts, then refuses what the schema
//! cannot see: a binding to a resource the manifest doesn't declare, a
//! placeholder naming one, two components with one name, a volume mount with
//! no volume, and the reserved `transactions` section. The tests keep the
//! two in step over `tests/fixtures/manifest-v2`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, bail, ensure};
use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, Error as _};
use serde_json::{Map, Value};

/// The only `apiVersion` this module reads.
pub const API_VERSION: &str = "meshx.co/v2";

/// A parsed and checked manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub metadata: Metadata,
    /// Workloads by name.
    pub workloads: BTreeMap<String, Workload>,
    /// Resources by name: the label components import or export them under.
    pub resources: BTreeMap<String, Resource>,
}

/// Score's metadata.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Metadata {
    /// The package's name, unique per publisher.
    pub name: String,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    /// Every other field (an app's `label`, `icon`, `accent`), passed to
    /// drivers unread.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A wash-runtime workload. Nothing in it says UI, HTTP or where it runs.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workload {
    /// Picks the workload driver. Opaque to core.
    #[serde(rename = "type")]
    pub workload_type: Option<String>,
    pub class: Option<String>,
    /// Driver settings, each driver reading its own prefix.
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    pub components: Option<Vec<Component>>,
    pub service: Option<Service>,
    /// Bindings a label can't say, and host interfaces no resource stands for.
    #[serde(default)]
    pub host_interfaces: Vec<HostInterface>,
    #[serde(default)]
    pub volumes: Vec<Volume>,
}

impl Workload {
    /// The workload's components, empty for a service-only workload.
    pub fn components(&self) -> &[Component] {
        self.components.as_deref().unwrap_or_default()
    }

    /// The local resources of every component and of the service.
    pub fn local_resources(&self) -> impl Iterator<Item = &LocalResources> {
        self.components()
            .iter()
            .map(|c| &c.local_resources)
            .chain(self.service.iter().map(|s| &s.local_resources))
    }
}

/// Where a component's wasm comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageRef {
    /// An OCI reference, the default when no scheme is given.
    Oci(String),
    /// A path relative to the manifest's directory.
    File(String),
    Blob(String),
}

impl std::fmt::Display for ImageRef {
    /// The reference with its scheme, as a manifest writes it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImageRef::Oci(r) => write!(f, "oci://{r}"),
            ImageRef::File(r) => write!(f, "file://{r}"),
            ImageRef::Blob(r) => write!(f, "blob://{r}"),
        }
    }
}

impl<'de> Deserialize<'de> for ImageRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        if s.is_empty() || s.chars().any(char::is_whitespace) {
            return Err(D::Error::custom(format!(
                "`{s}` is not an image reference: it is empty or has whitespace"
            )));
        }
        Ok(if let Some(rest) = s.strip_prefix("oci://") {
            ImageRef::Oci(rest.to_string())
        } else if let Some(rest) = s.strip_prefix("file://") {
            ImageRef::File(rest.to_string())
        } else if let Some(rest) = s.strip_prefix("blob://") {
            ImageRef::Blob(rest.to_string())
        } else {
            ImageRef::Oci(s)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Component {
    /// Unique in its workload.
    pub name: String,
    pub image: ImageRef,
    pub pool_size: Option<i32>,
    pub max_invocations: Option<i32>,
    pub max_concurrency: Option<i32>,
    pub reclaim_window_seconds: Option<i32>,
    pub reclaim_min_instances: Option<i32>,
    #[serde(default)]
    pub local_resources: LocalResources,
}

/// A long-running `wasi:cli/run` component, restarted when it exits.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Service {
    pub image: ImageRef,
    pub max_restarts: Option<u64>,
    #[serde(default)]
    pub local_resources: LocalResources,
}

/// wash-runtime's local resources for a component or the service.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalResources {
    pub memory_limit_mb: Option<i32>,
    pub cpu_limit: Option<i32>,
    /// `wasi:cli/environment` variables. Values may hold placeholders.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    /// The app's own `wasi:config/store` values. Values may hold placeholders.
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    /// Hosts outgoing HTTP may reach. Unset allows any host; `[]` denies all.
    pub allowed_hosts: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_ip_name_lookups: Vec<String>,
    #[serde(default)]
    pub allowed_host_loopback_ports: Vec<String>,
    #[serde(default)]
    pub volume_mounts: Vec<VolumeMount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeMount {
    pub name: String,
    /// Absolute path the guest sees the volume at.
    pub mount_path: String,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Volume {
    pub name: String,
    pub host_path: Option<HostPathVolume>,
    pub empty_dir: Option<EmptyDirVolume>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostPathVolume {
    pub local_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyDirVolume {}

/// One `hostInterfaces` entry.
#[derive(Debug, Clone, PartialEq)]
pub enum HostInterface {
    /// Binds a resource where a label can't (`!ref <name>` or `ref:`).
    Binding(Binding),
    /// A host interface no resource stands for, passed to wash as written.
    Wit(WitInterface),
}

impl<'de> Deserialize<'de> for HostInterface {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // An entry with `ref` is a binding; anything else names a WIT
        // package. Deciding on the key gives that variant's own error rather
        // than "matched no variant".
        let value = Value::deserialize(deserializer)?;
        let is_binding = value.as_object().is_some_and(|o| o.contains_key("ref"));
        if is_binding {
            serde_json::from_value(value).map(HostInterface::Binding)
        } else {
            serde_json::from_value(value).map(HostInterface::Wit)
        }
        .map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// The resource bound.
    #[serde(rename = "ref")]
    pub resource: String,
    /// The import or export label it is bound to; the resource's name when
    /// unset.
    pub name: Option<String>,
    /// What the WIT leaves to the binding. The resource's driver checks it.
    pub config: Option<Map<String, Value>>,
}

impl Binding {
    /// The label this binding names: `name`, else the resource's name.
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.resource)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WitInterface {
    pub namespace: String,
    pub package: String,
    #[serde(default)]
    pub interfaces: Vec<String>,
    pub version: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
}

/// A Score-style resource.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    /// Picks the resource driver. Opaque to core.
    #[serde(rename = "type")]
    pub resource_type: String,
    pub class: Option<String>,
    /// Shares the resource with every manifest naming the same `id`.
    pub id: Option<String>,
    /// Free-form; the driver declares its schema.
    #[serde(default)]
    pub params: Map<String, Value>,
}

/// Read and check the manifest at `path`.
pub async fn load(path: &Path) -> anyhow::Result<Manifest> {
    let text = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("failed to read manifest '{}'", path.display()))?;
    parse(&text).with_context(|| format!("invalid manifest '{}'", path.display()))
}

/// Parse and check a manifest.
pub fn parse(text: &str) -> anyhow::Result<Manifest> {
    from_document(to_json(text)?)
}

/// Check a manifest already read by [`to_json`], with any overrides merged in.
pub fn from_document(document: Value) -> anyhow::Result<Manifest> {
    let Value::Object(mut top) = document else {
        bail!("a manifest is a mapping with `apiVersion`, `metadata` and `workloads`");
    };

    match top.remove("apiVersion") {
        Some(Value::String(v)) if v == API_VERSION => {}
        Some(Value::String(v)) => bail!(
            "`apiVersion` is `{v}`; meshx reads `{API_VERSION}` manifests only \
             (schemas/manifest-v2.schema.json describes the format)"
        ),
        Some(_) => bail!("`apiVersion` must be the string `{API_VERSION}`"),
        None => {
            bail!("`apiVersion` is missing; a manifest starts with `apiVersion: {API_VERSION}`")
        }
    }
    let metadata = top
        .remove("metadata")
        .context("`metadata` is missing; it needs at least a `name`")?;
    let workloads = top.remove("workloads");
    let resources = top.remove("resources");
    if let Some(transactions) = top.remove("transactions") {
        // Shape first, so a typo is reported as such and not as "unsupported".
        entries::<Transaction>(Some(transactions), "transaction")?;
        bail!(
            "`transactions` is not supported yet: no target can check a group's \
             resources against its rules"
        );
    }
    if let Some(key) = top.keys().next() {
        bail!(
            "unknown field `{key}`; a manifest has `apiVersion`, `metadata`, `workloads`, \
             `resources` and `transactions`"
        );
    }

    let metadata: Metadata = from_value(metadata).context("in `metadata`")?;
    let manifest = Manifest {
        metadata,
        workloads: entries(workloads, "workload")?,
        resources: entries(resources, "resource")?,
    };
    check(&manifest)?;
    Ok(manifest)
}

/// Only the shape is read: the section itself is refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "read for its shape only")]
struct Transaction {
    resources: BTreeSet<String>,
    isolation: Option<String>,
}

/// A `name: entry` section, each entry parsed with its name in the error.
fn entries<T: DeserializeOwned>(
    section: Option<Value>,
    what: &str,
) -> anyhow::Result<BTreeMap<String, T>> {
    match section {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(entries)) => entries
            .into_iter()
            .map(|(name, entry)| {
                let parsed = from_value(entry).with_context(|| format!("in {what} `{name}`"))?;
                Ok((name, parsed))
            })
            .collect(),
        Some(_) => bail!("{what}s are a mapping from name to {what}"),
    }
}

fn from_value<T: DeserializeOwned>(value: Value) -> anyhow::Result<T> {
    Ok(serde_json::from_value(value)?)
}

/// The YAML document as JSON, with each `!ref <name>` expanded to
/// `{ ref: <name> }`: the form the JSON Schema validates.
pub(crate) fn to_json(text: &str) -> anyhow::Result<Value> {
    let yaml: serde_yaml::Value = serde_yaml::from_str(text).context("not valid YAML")?;
    yaml_to_json(yaml, "")
}

fn yaml_to_json(yaml: serde_yaml::Value, at: &str) -> anyhow::Result<Value> {
    use serde_yaml::Value as Y;
    let here = || {
        if at.is_empty() {
            "the document".to_string()
        } else {
            format!("`{at}`")
        }
    };
    Ok(match yaml {
        Y::Null => Value::Null,
        Y::Bool(b) => Value::Bool(b),
        Y::Number(n) => serde_json::to_value(&n)?,
        Y::String(s) => Value::String(s),
        Y::Sequence(items) => Value::Array(
            items
                .into_iter()
                .enumerate()
                .map(|(i, item)| yaml_to_json(item, &format!("{at}[{i}]")))
                .collect::<anyhow::Result<_>>()?,
        ),
        Y::Mapping(mapping) => {
            let mut object = Map::new();
            for (key, value) in mapping {
                let Y::String(key) = key else {
                    bail!("{} has a key that is not a string", here());
                };
                let path = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                let value = yaml_to_json(value, &path)?;
                object.insert(key, value);
            }
            Value::Object(object)
        }
        Y::Tagged(tagged) => {
            ensure!(
                tagged.tag == "ref",
                "{} has the tag `{}`; the only tag a manifest uses is `!ref <resource>`",
                here(),
                tagged.tag
            );
            let Y::String(resource) = tagged.value else {
                bail!("{}: `!ref` takes a resource name", here());
            };
            Value::Object(Map::from_iter([(
                "ref".to_string(),
                Value::String(resource),
            )]))
        }
    })
}

/// What the types can't say: name rules, references, uniqueness.
fn check(manifest: &Manifest) -> anyhow::Result<()> {
    let Manifest {
        metadata,
        workloads,
        resources,
    } = manifest;

    ensure!(
        is_dns_label(&metadata.name),
        "`metadata.name` `{}` must be an RFC 1123 label: 2 to 63 lowercase letters, \
         digits and '-', not starting or ending with '-'",
        metadata.name
    );
    check_annotations(&metadata.annotations).context("in `metadata.annotations`")?;

    for name in resources.keys() {
        ensure!(
            is_wit_label(name),
            "resource name `{name}` must be a kebab-case WIT label (`orders`, `deliver-mail`)"
        );
    }
    for (name, resource) in resources {
        check_resource(resource, resources).with_context(|| format!("in resource `{name}`"))?;
    }
    for (name, workload) in workloads {
        ensure!(
            is_dns_label(name),
            "workload name `{name}` must be an RFC 1123 label: 2 to 63 lowercase letters, \
             digits and '-', not starting or ending with '-'"
        );
        check_workload(workload, resources).with_context(|| format!("in workload `{name}`"))?;
    }
    Ok(())
}

fn check_resource(
    resource: &Resource,
    resources: &BTreeMap<String, Resource>,
) -> anyhow::Result<()> {
    ensure!(!resource.resource_type.is_empty(), "`type` is empty");
    ensure!(resource.class.as_deref() != Some(""), "`class` is empty");
    ensure!(resource.id.as_deref() != Some(""), "`id` is empty");
    for value in resource.params.values().flat_map(strings_in) {
        check_placeholders(&value, resources).context("in `params`")?;
    }
    Ok(())
}

fn check_workload(
    workload: &Workload,
    resources: &BTreeMap<String, Resource>,
) -> anyhow::Result<()> {
    ensure!(
        workload.components.is_some() || workload.service.is_some(),
        "a workload needs `components`, a `service`, or both"
    );
    ensure!(
        workload.components.as_ref().is_none_or(|c| !c.is_empty()),
        "`components` is empty; leave it out for a service-only workload"
    );
    ensure!(
        workload.workload_type.as_deref() != Some(""),
        "`type` is empty"
    );
    ensure!(workload.class.as_deref() != Some(""), "`class` is empty");
    check_annotations(&workload.annotations).context("in `annotations`")?;

    let mut volumes = BTreeSet::new();
    for volume in &workload.volumes {
        ensure!(!volume.name.is_empty(), "a volume has an empty name");
        ensure!(
            volumes.insert(&volume.name),
            "volume `{}` is declared twice",
            volume.name
        );
        ensure!(
            volume.host_path.is_some() != volume.empty_dir.is_some(),
            "volume `{}` needs exactly one of `hostPath` and `emptyDir`",
            volume.name
        );
        if let Some(host_path) = &volume.host_path {
            ensure!(
                !host_path.local_path.is_empty(),
                "volume `{}` has an empty `localPath`",
                volume.name
            );
        }
    }

    let mut names = BTreeSet::new();
    for component in workload.components() {
        ensure!(!component.name.is_empty(), "a component has an empty name");
        ensure!(
            names.insert(&component.name),
            "two components are named `{}`",
            component.name
        );
    }
    for component in workload.components() {
        check_local_resources(&component.local_resources, &volumes, resources)
            .with_context(|| format!("in component `{}`", component.name))?;
    }
    if let Some(service) = &workload.service {
        check_local_resources(&service.local_resources, &volumes, resources)
            .context("in `service`")?;
    }

    for entry in &workload.host_interfaces {
        match entry {
            HostInterface::Binding(binding) => {
                ensure!(
                    is_wit_label(&binding.resource),
                    "`ref: {}` must name a resource by its kebab-case label",
                    binding.resource
                );
                ensure!(
                    resources.contains_key(&binding.resource),
                    "`ref: {}` names no resource of this manifest",
                    binding.resource
                );
                if let Some(name) = &binding.name {
                    ensure!(
                        is_wit_label(name),
                        "the binding of `{}` has `name: {name}`, which is not a kebab-case WIT \
                         label",
                        binding.resource
                    );
                }
            }
            HostInterface::Wit(wit) => check_wit_interface(wit)?,
        }
    }
    Ok(())
}

fn check_local_resources(
    local: &LocalResources,
    volumes: &BTreeSet<&String>,
    resources: &BTreeMap<String, Resource>,
) -> anyhow::Result<()> {
    for (key, value) in &local.environment {
        check_placeholders(value, resources).with_context(|| format!("in `environment.{key}`"))?;
    }
    for (key, value) in &local.config {
        check_placeholders(value, resources).with_context(|| format!("in `config.{key}`"))?;
    }
    for mount in &local.volume_mounts {
        ensure!(
            volumes.contains(&mount.name),
            "`volumeMounts` names `{}`, which is not one of the workload's `volumes`",
            mount.name
        );
        ensure!(
            mount.mount_path.starts_with('/'),
            "`mountPath` `{}` must be absolute",
            mount.mount_path
        );
    }
    Ok(())
}

fn check_wit_interface(wit: &WitInterface) -> anyhow::Result<()> {
    let what = format!("{}:{}", wit.namespace, wit.package);
    ensure!(
        is_wit_label(&wit.namespace) && is_wit_label(&wit.package),
        "host interface `{what}`: `namespace` and `package` must be kebab-case WIT labels"
    );
    let mut seen = BTreeSet::new();
    for interface in &wit.interfaces {
        ensure!(
            is_wit_label(interface),
            "host interface `{what}`: `{interface}` is not a kebab-case WIT label"
        );
        ensure!(
            seen.insert(interface),
            "host interface `{what}` lists `{interface}` twice"
        );
    }
    if let Some(version) = &wit.version {
        semver::Version::parse(version)
            .with_context(|| format!("host interface `{what}`: `{version}` is not a version"))?;
    }
    ensure!(
        wit.name.as_deref() != Some(""),
        "host interface `{what}` has an empty `name`"
    );
    Ok(())
}

fn check_annotations(annotations: &BTreeMap<String, String>) -> anyhow::Result<()> {
    for key in annotations.keys() {
        ensure!(
            is_annotation_key(key),
            "`{key}` is not an annotation key: an optional DNS-name prefix and '/', then a name \
             of letters, digits, '-', '_' and '.'"
        );
    }
    Ok(())
}

fn check_placeholders(value: &str, resources: &BTreeMap<String, Resource>) -> anyhow::Result<()> {
    for placeholder in placeholders(value)? {
        ensure!(
            resources.contains_key(&placeholder.resource),
            "`${{resources.{}.{}}}` names no resource of this manifest",
            placeholder.resource,
            placeholder.output
        );
    }
    Ok(())
}

/// Every string anywhere in `value`.
fn strings_in(value: &Value) -> Vec<String> {
    match value {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items.iter().flat_map(strings_in).collect(),
        Value::Object(object) => object.values().flat_map(strings_in).collect(),
        _ => vec![],
    }
}

/// A `${resources.<resource>.<output>}` reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub resource: String,
    pub output: String,
}

/// The placeholders in `value`. `$${` is a literal `${`, as in Score; any
/// other `${…}` is left as written.
pub fn placeholders(value: &str) -> anyhow::Result<Vec<Placeholder>> {
    let mut found = Vec::new();
    substitute(value, |p| {
        found.push(p.clone());
        Ok(String::new())
    })?;
    Ok(found)
}

/// `value` with each placeholder replaced by what `resolve` returns for it.
pub fn substitute(
    value: &str,
    mut resolve: impl FnMut(&Placeholder) -> anyhow::Result<String>,
) -> anyhow::Result<String> {
    const PREFIX: &str = "${resources.";
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find("${") {
        if rest[..at].ends_with('$') {
            // `$${` escapes the placeholder: keep one `$` and the text.
            out.push_str(&rest[..at]);
            out.push('{');
            rest = &rest[at + 2..];
            continue;
        }
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if !rest.starts_with(PREFIX) {
            out.push_str("${");
            rest = &rest[2..];
            continue;
        }
        let end = rest
            .find('}')
            .with_context(|| format!("`{value}` has an unclosed `${{resources.`"))?;
        let reference = &rest[PREFIX.len()..end];
        let (resource, output) = reference.split_once('.').with_context(|| {
            format!("`${{resources.{reference}}}` needs a resource and an output")
        })?;
        ensure!(
            !resource.is_empty() && !output.is_empty() && !output.split('.').any(str::is_empty),
            "`${{resources.{reference}}}` needs a resource and an output"
        );
        out.push_str(&resolve(&Placeholder {
            resource: resource.to_string(),
            output: output.to_string(),
        })?);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// RFC 1123 label, as the schema's `dnsLabel`: 2 to 63 characters.
fn is_dns_label(s: &str) -> bool {
    let bytes = s.as_bytes();
    (2..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// A kebab-case WIT label of at most 63 characters, as the schema's `witLabel`.
fn is_wit_label(s: &str) -> bool {
    s.len() <= 63
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// A Kubernetes-style annotation key, as the schema's `annotations`.
fn is_annotation_key(key: &str) -> bool {
    let (prefix, name) = match key.split_once('/') {
        Some((prefix, name)) => (Some(prefix), name),
        None => (None, key),
    };
    let prefix_ok = prefix.is_none_or(|p| p.split('.').all(is_dns_label));
    let bytes = name.as_bytes();
    let name_ok = (2..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric();
    key.len() <= 316 && prefix_ok && name_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixtures(kind: &str) -> Vec<(String, String)> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/manifest-v2")
            .join(kind);
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
            .map(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                (name, std::fs::read_to_string(&p).unwrap())
            })
            .collect();
        files.sort();
        assert!(!files.is_empty(), "no fixtures in {}", dir.display());
        files
    }

    fn schema() -> jsonschema::Validator {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("schemas/manifest-v2.schema.json");
        let schema: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        jsonschema::draft202012::new(&schema).expect("the schema compiles")
    }

    /// `valid/`, and the repository's sample `meshx.yaml`: both the schema
    /// and the parser accept it.
    #[test]
    fn valid_fixtures_pass_the_schema_and_the_parser() {
        let schema = schema();
        let sample = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("meshx.yaml");
        let sample = (
            "meshx.yaml".to_string(),
            std::fs::read_to_string(sample).unwrap(),
        );
        for (name, text) in fixtures("valid").into_iter().chain([sample]) {
            let json = to_json(&text).unwrap();
            let errors: Vec<_> = schema.iter_errors(&json).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "{name}: schema refuses it: {errors:?}");
            parse(&text).unwrap_or_else(|e| panic!("{name}: parser refuses it: {e:#}"));
        }
    }

    /// `invalid/`: both refuse it. The first line of each fixture is a
    /// comment holding a fragment of the parser's error.
    #[test]
    fn invalid_fixtures_fail_the_schema_and_the_parser() {
        let schema = schema();
        for (name, text) in fixtures("invalid") {
            if let Ok(json) = to_json(&text) {
                assert!(!schema.is_valid(&json), "{name}: schema accepts it");
            }
            let err = format!("{:#}", parse(&text).expect_err(&name));
            assert!(err.contains(expected(&name, &text)), "{name}: {err}");
        }
    }

    /// `refused/`: the schema accepts it, the parser refuses it. These are
    /// the checks the schema's description leaves to the CLI.
    #[test]
    fn refused_fixtures_pass_the_schema_but_not_the_parser() {
        let schema = schema();
        for (name, text) in fixtures("refused") {
            let json = to_json(&text).unwrap();
            let errors: Vec<_> = schema.iter_errors(&json).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "{name}: schema refuses it: {errors:?}");
            let err = format!("{:#}", parse(&text).expect_err(&name));
            assert!(err.contains(expected(&name, &text)), "{name}: {err}");
        }
    }

    fn expected<'a>(name: &str, text: &'a str) -> &'a str {
        text.lines()
            .next()
            .and_then(|line| line.strip_prefix("# expect: "))
            .unwrap_or_else(|| panic!("{name}: first line must be `# expect: <error fragment>`"))
    }

    #[test]
    fn ref_tags_expand_to_bindings() {
        let manifest = parse(
            "apiVersion: meshx.co/v2\nmetadata: {name: shop}\nworkloads:\n  api:\n    \
             components: [{name: api, image: file://api.wasm}]\n    hostInterfaces:\n      \
             - !ref orders\n      - {ref: orders, name: orders-changes, config: {a: 1}}\n      \
             - {namespace: wasi, package: logging, interfaces: [logging]}\n\
             resources:\n  orders: {type: records}\n",
        )
        .unwrap();
        let entries = &manifest.workloads["api"].host_interfaces;
        let HostInterface::Binding(plain) = &entries[0] else {
            panic!("{entries:?}")
        };
        assert_eq!(
            (plain.resource.as_str(), plain.label()),
            ("orders", "orders")
        );
        let HostInterface::Binding(named) = &entries[1] else {
            panic!("{entries:?}")
        };
        assert_eq!(named.label(), "orders-changes");
        assert!(matches!(&entries[2], HostInterface::Wit(w) if w.package == "logging"));
    }

    #[test]
    fn placeholders_are_found_substituted_and_escaped() {
        let value = "url=${resources.api.url} lit=$${resources.api.url} other=${HOME}";
        assert_eq!(
            placeholders(value).unwrap(),
            [Placeholder {
                resource: "api".into(),
                output: "url".into()
            }]
        );
        let out = substitute(value, |p| Ok(format!("<{}.{}>", p.resource, p.output))).unwrap();
        assert_eq!(out, "url=<api.url> lit=${resources.api.url} other=${HOME}");
        assert_eq!(
            placeholders("${resources.db.tls.ca}").unwrap()[0].output,
            "tls.ca",
            "an output may be nested"
        );
        for bad in [
            "${resources.api}",
            "${resources.api.url",
            "${resources..url}",
        ] {
            assert!(placeholders(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn older_api_versions_are_named_in_the_error() {
        for version in ["meshx.co/v0", "v1"] {
            let err = parse(&format!("apiVersion: {version}\nmetadata: {{name: x}}\n"))
                .unwrap_err()
                .to_string();
            assert!(err.contains(version) && err.contains(API_VERSION), "{err}");
        }
    }

    #[test]
    fn label_rules_match_the_schema() {
        for ok in ["ab", "a1", "mail-ui", "0x"] {
            assert!(is_dns_label(ok), "{ok}");
        }
        for bad in ["a", "-ab", "ab-", "Ab", "a.b", &"a".repeat(64)] {
            assert!(!is_dns_label(bad), "{bad}");
        }
        for ok in ["orders", "deliver-mail", "a", "v2-api"] {
            assert!(is_wit_label(ok), "{ok}");
        }
        for bad in ["Orders", "deliver--mail", "-a", "a-", "2fa", "a_b"] {
            assert!(!is_wit_label(bad), "{bad}");
        }
        for ok in [
            "meshx.co/replicas",
            "nomad.meshx.co/constraint",
            "owner",
            "a.b_c",
        ] {
            assert!(is_annotation_key(ok), "{ok}");
        }
        for bad in ["/x", "meshx.co/", "x", "Meshx.co/x", "a/b/c", "-x"] {
            assert!(!is_annotation_key(bad), "{bad}");
        }
    }
}
