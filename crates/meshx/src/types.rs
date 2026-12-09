use serde::Deserialize;
use serde::de::Deserializer;
use std::collections::{HashMap, HashSet};
use wash_runtime::wit::WitInterface;

pub(crate) type WorkloadKey = (String, String); // (namespace, name)

#[derive(Debug, Deserialize)]
#[allow(
    dead_code,
    reason = "parsed so a manifest must carry it; nothing reads it yet"
)]
pub struct ConfigFile {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub metadata: Option<Metadata>,
    pub workloads: Vec<Workload>,
    pub resources: Option<HashMap<String, Resource>>,
}

#[derive(Debug, Deserialize)]
#[allow(
    dead_code,
    reason = "parsed so a manifest must carry it; nothing reads it yet"
)]
pub struct Metadata {
    pub name: String,
    pub annotations: Option<HashMap<String, String>>,
}

#[derive(Debug, Deserialize)]
#[allow(
    dead_code,
    reason = "parsed so a manifest must carry it; nothing reads it yet"
)]
pub struct Resource {
    #[serde(rename = "type")]
    pub resource_type: String,
}

/// The type of volume - either host path or empty directory.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub enum VolumeType {
    HostPath(HostPathVolume),
    EmptyDir(EmptyDirVolume),
}

/// An ephemeral empty directory volume that exists for the lifetime of the workload.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct EmptyDirVolume {}

/// A volume that mounts a directory from the host filesystem.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct HostPathVolume {
    pub local_path: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Volume {
    pub name: String,
    pub volume_type: VolumeType,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Workload {
    pub name: String,
    pub namespace: String,
    pub annotations: Option<HashMap<String, String>>,
    pub service: Option<Service>,
    pub components: Option<Vec<Component>>,
    #[serde(rename = "hostInterfaces")]
    pub host_interfaces: Option<Vec<HostInterface>>,
    pub volumes: Option<Vec<Volume>>,
    /// Environment variables for every component and the service. A
    /// component's own `environment` overrides individual keys.
    #[serde(default)]
    pub environment: HashMap<String, String>,
    /// `wasi:config` values for every component and the service. A
    /// component's own `config` overrides individual keys.
    #[serde(default)]
    pub config: HashMap<String, String>,
    /// Hosts outgoing HTTP may reach, e.g. `api.example.com` or
    /// `https://api.example.com:443`. Unset allows any host (`*`), as
    /// upstream `wash dev` does; `[]` denies all.
    #[serde(default, rename = "allowedHosts")]
    pub allowed_hosts: Option<Vec<String>>,
    /// Secrets the workload sends by placeholder (see [`crate::dev_secrets`]).
    #[serde(default)]
    pub secrets: Vec<crate::dev_secrets::WorkloadSecret>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImageRef {
    Oci(String),
    Blob(String),
    File(String),
}

impl<'de> Deserialize<'de> for ImageRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;

        if let Some(rest) = s.strip_prefix("oci://") {
            Ok(ImageRef::Oci(rest.to_string()))
        } else if let Some(rest) = s.strip_prefix("blob://") {
            Ok(ImageRef::Blob(rest.to_string()))
        } else if let Some(rest) = s.strip_prefix("file://") {
            Ok(ImageRef::File(rest.to_string()))
        } else {
            // default to OCI if no prefix is given
            Ok(ImageRef::Oci(s))
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Service {
    pub name: String,
    pub image: ImageRef,
    #[serde(rename = "maxRestarts")]
    pub max_restarts: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Component {
    pub name: String,
    pub image: ImageRef, // e.g. oci://ghcr.io/...
    #[serde(rename = "poolSize")]
    pub pool_size: i32,
    #[serde(rename = "maxInvocations")]
    pub max_invocations: i32,
    /// Overrides keys of the workload's `environment` for this component.
    #[serde(default)]
    pub environment: HashMap<String, String>,
    /// Overrides keys of the workload's `config` for this component.
    #[serde(default)]
    pub config: HashMap<String, String>,
    /// Replaces the workload's `allowedHosts` for this component.
    #[serde(default, rename = "allowedHosts")]
    pub allowed_hosts: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct HostInterface {
    pub namespace: String,
    pub package: String,
    pub interfaces: HashSet<String>,
    #[serde(default)]
    pub config: HashMap<String, String>,
    /// Names this instance of the interface, for components that import it
    /// more than once via `(implements ..)`. Each named instance can pick its
    /// own backend through `config` (e.g. `backend: redis`, `url: ...`).
    #[serde(default)]
    pub name: Option<String>,
}

impl From<&HostInterface> for WitInterface {
    fn from(hi: &HostInterface) -> Self {
        WitInterface {
            namespace: hi.namespace.clone(),
            package: hi.package.clone(),
            interfaces: hi.interfaces.iter().cloned().collect(),
            config: hi.config.clone().into(),
            version: None,
            name: hi.name.clone(),
        }
    }
}

impl From<HostInterface> for WitInterface {
    fn from(hi: HostInterface) -> Self {
        WitInterface {
            namespace: hi.namespace,
            package: hi.package,
            interfaces: hi.interfaces.into_iter().collect(),
            config: hi.config.into(),
            version: None,
            name: hi.name,
        }
    }
}
