//! A workload in the form drivers receive as `workload-request.spec`, and
//! `meshx dev` starts from a `wash-workload` artifact: wash-runtime's
//! workload, with placeholders resolved, bindings turned into host interface
//! entries, and paths made absolute.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadSpec {
    /// The application: its manifest's `metadata.name`.
    pub namespace: String,
    pub name: String,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    #[serde(default)]
    pub components: Vec<ComponentSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceSpec>,
    #[serde(default)]
    pub host_interfaces: Vec<InterfaceSpec>,
    #[serde(default)]
    pub volumes: Vec<VolumeSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentSpec {
    pub name: String,
    /// `oci://…`, or `file://` with an absolute path.
    pub image: String,
    /// `sha256:<hex>` of the component's bytes.
    pub digest: String,
    #[serde(default)]
    pub local_resources: LocalResourcesSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_size: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_invocations: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaim_window_seconds: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaim_min_instances: Option<i32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSpec {
    pub image: String,
    pub digest: String,
    #[serde(default)]
    pub local_resources: LocalResourcesSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_restarts: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalResourcesSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mb: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit: Option<i32>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    /// Unset allows any host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_hosts: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_ip_name_lookups: Vec<String>,
    #[serde(default)]
    pub allowed_host_loopback_ports: Vec<String>,
    #[serde(default)]
    pub volume_mounts: Vec<VolumeMountSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMountSpec {
    pub name: String,
    pub mount_path: String,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceSpec {
    pub namespace: String,
    pub package: String,
    #[serde(default)]
    pub interfaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeSpec {
    pub name: String,
    /// An absolute host path; unset for an empty directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_path: Option<String>,
}

impl InterfaceSpec {
    /// The entry for a driver's binding: `wit_package` is
    /// `namespace:package` with an optional `@version`.
    pub fn from_binding(
        wit_package: &str,
        interfaces: Vec<String>,
        name: Option<String>,
        config: Vec<(String, String)>,
    ) -> anyhow::Result<Self> {
        let (package, version) = match wit_package.split_once('@') {
            Some((package, version)) => (package, Some(version.to_string())),
            None => (wit_package, None),
        };
        let (namespace, package) = package.split_once(':').ok_or_else(|| {
            anyhow::anyhow!("`{wit_package}` is not a WIT package (`namespace:package@version`)")
        })?;
        Ok(Self {
            namespace: namespace.into(),
            package: package.into(),
            interfaces,
            version,
            name,
            config: config.into_iter().collect(),
        })
    }
}
