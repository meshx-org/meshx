use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail};
use serde_json::Value;
use wash_runtime::host::HostApi;
use wash_runtime::host::allowed_hosts::AllowedHost;
use wash_runtime::host::egress_credential::EgressSecret;
use wash_runtime::oci;
use wash_runtime::types;

use crate::dev_router::DevRouter;
use crate::dev_secrets::SecretParams;
use crate::manifest::ImageRef;
use crate::render::spec::{LocalResourcesSpec, WorkloadSpec};

pub(crate) type WorkloadKey = (String, String); // (namespace, name)

/// A workload as `meshx dev` runs it: the spec its driver rendered, and the
/// egress secrets of its application. A change to either restarts it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DevWorkload {
    pub spec: WorkloadSpec,
    pub secrets: Vec<DevSecret>,
}

/// An `egress-secret` artifact: the resource's params, the placeholder the
/// render gave it, and the directory a relative `fromFile` is in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DevSecret {
    pub uid: String,
    pub params: SecretParams,
    pub placeholder: String,
    pub base_dir: PathBuf,
}

impl DevSecret {
    /// Read an `egress-secret` artifact's content.
    pub(crate) fn from_artifact(
        uid: &str,
        content: &[u8],
        base_dir: &Path,
    ) -> anyhow::Result<Self> {
        let mut content: serde_json::Map<String, Value> = serde_json::from_slice(content)
            .with_context(|| {
                format!("the `egress-secret` artifact of `{uid}` is not a JSON object")
            })?;
        let placeholder = match content.remove("placeholder") {
            Some(Value::String(placeholder)) => placeholder,
            _ => bail!("the `egress-secret` artifact of `{uid}` has no `placeholder`"),
        };
        let params = serde_json::from_value(Value::Object(content))
            .with_context(|| format!("invalid `params` for resource `{uid}`"))?;
        Ok(Self {
            uid: uid.to_string(),
            params,
            placeholder,
            base_dir: base_dir.to_path_buf(),
        })
    }

    fn mint(&self) -> anyhow::Result<EgressSecret> {
        self.params
            .mint_as(&self.base_dir, Some(&self.placeholder))
            .with_context(|| format!("invalid `params` for resource `{}`", self.uid))
    }
}

impl DevWorkload {
    pub(crate) fn key(&self) -> WorkloadKey {
        (self.spec.namespace.clone(), self.spec.name.clone())
    }
}

/// Load a component's bytes. `file://` paths are relative to `base_dir`, the
/// manifest's directory.
pub(crate) async fn fetch_wasm_image(
    image_ref: &ImageRef,
    base_dir: &Path,
) -> anyhow::Result<(Vec<u8>, String)> {
    match image_ref {
        ImageRef::Oci(value) => {
            let bytes = oci::pull_component(
                value,
                oci::OciConfig::default(),
                oci::OciPullPolicy::IfNotPresent,
            )
            .await?;
            Ok(bytes)
        }
        ImageRef::Blob(value) => {
            // TODO: Implement KV blob storage fetch
            anyhow::bail!("blob:// KV blob storage is not yet implemented: {}", value)
        }
        ImageRef::File(value) => {
            let path = base_dir.join(value);
            let bytes = tokio::fs::read(&path)
                .await
                .with_context(|| format!("failed to read '{}'", path.display()))?;
            Ok((bytes, "".to_string()))
        }
    }
}

/// An image as a rendered spec writes it: `oci://…` or `file://<absolute>`.
pub(crate) fn image_ref(image: &str) -> anyhow::Result<ImageRef> {
    serde_json::from_value(Value::String(image.to_string())).map_err(|e| anyhow::anyhow!("{e}"))
}

/// Parse one policy list, naming the field and the entry that is wrong.
fn policy<T>(entries: &[String], field: &str) -> anyhow::Result<Arc<[T]>>
where
    T: std::str::FromStr<Err = anyhow::Error>,
{
    entries
        .iter()
        .map(|e| {
            e.parse::<T>()
                .with_context(|| format!("`{e}` is not a valid {field} entry"))
        })
        .collect()
}

/// wash's local resources from a rendered spec's, whose placeholders the
/// render already replaced. `allowedHosts` unset allows any host, as
/// upstream `wash dev`.
fn local_resources(local: &LocalResourcesSpec) -> anyhow::Result<types::LocalResources> {
    let defaults = types::LocalResources::default();
    Ok(types::LocalResources {
        memory_limit_mb: local.memory_limit_mb.unwrap_or(defaults.memory_limit_mb),
        cpu_limit: local.cpu_limit.unwrap_or(defaults.cpu_limit),
        environment: local.environment.clone().into_iter().collect(),
        config: local.config.clone().into_iter().collect(),
        volume_mounts: local
            .volume_mounts
            .iter()
            .map(|m| types::VolumeMount {
                name: m.name.clone(),
                mount_path: m.mount_path.clone(),
                read_only: m.read_only,
            })
            .collect(),
        allowed_hosts: match &local.allowed_hosts {
            None => Arc::from([AllowedHost::Any]),
            Some(hosts) => policy(hosts, "allowedHosts")?,
        },
        allowed_ip_name_lookups: policy(&local.allowed_ip_name_lookups, "allowedIpNameLookups")?,
        allowed_host_loopback_ports: policy(
            &local.allowed_host_loopback_ports,
            "allowedHostLoopbackPorts",
        )?,
    })
}

/// Start a rendered workload and return the host's id for it.
///
/// Its application's egress secrets are minted and bound to that id on
/// `router` before it starts; the render already put their placeholders where
/// the manifest read them. The spec's paths are absolute.
pub(crate) async fn workload_start(
    host: &impl HostApi,
    router: &DevRouter,
    dev: DevWorkload,
) -> anyhow::Result<String> {
    let secrets = dev
        .secrets
        .iter()
        .map(DevSecret::mint)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let spec = dev.spec;

    let mut components = Vec::new();
    for component in &spec.components {
        let image = image_ref(&component.image)?;
        let (bytes, digest) = fetch_wasm_image(&image, Path::new("/"))
            .await
            .with_context(|| format!("failed to load component `{}`", component.name))?;
        let local_resources = local_resources(&component.local_resources)
            .with_context(|| format!("in component `{}`", component.name))?;
        components.push(types::Component {
            // The runtime identifies components by name (logs, per-component
            // interfaces), so each keeps its own rather than the workload's.
            name: component.name.clone(),
            bytes: bytes.into(),
            // Only OCI pulls report a digest; unset, the engine hashes the bytes.
            digest: (!digest.is_empty()).then_some(digest),
            local_resources,
            // Unset is non-positive on the wire: the runtime's defaults.
            pool_size: component.pool_size.unwrap_or(0),
            max_invocations: component.max_invocations.unwrap_or(0),
            max_concurrency: component.max_concurrency.unwrap_or(0),
            reclaim_window_seconds: component.reclaim_window_seconds.unwrap_or(0),
            reclaim_min_instances: component.reclaim_min_instances.unwrap_or(0),
        });
    }

    let service = match &spec.service {
        Some(service) => {
            let (bytes, digest) = fetch_wasm_image(&image_ref(&service.image)?, Path::new("/"))
                .await
                .context("failed to load the service")?;
            Some(types::Service {
                bytes: bytes.into(),
                digest: (!digest.is_empty()).then_some(digest),
                local_resources: local_resources(&service.local_resources)
                    .context("in `service`")?,
                max_restarts: service.max_restarts.unwrap_or(0),
            })
        }
        None => None,
    };

    let host_interfaces = spec
        .host_interfaces
        .iter()
        .map(|entry| {
            Ok(wash_runtime::wit::WitInterface {
                namespace: entry.namespace.clone(),
                package: entry.package.clone(),
                interfaces: entry.interfaces.iter().cloned().collect(),
                version: entry
                    .version
                    .as_deref()
                    .map(semver::Version::parse)
                    .transpose()
                    .with_context(|| {
                        format!(
                            "`{}:{}` has an invalid version",
                            entry.namespace, entry.package
                        )
                    })?,
                config: HashMap::from_iter(entry.config.clone()).into(),
                name: entry.name.clone(),
            })
        })
        .collect::<anyhow::Result<_>>()?;

    let volumes = spec
        .volumes
        .iter()
        .map(|volume| types::Volume {
            name: volume.name.clone(),
            volume_type: match &volume.host_path {
                Some(local_path) => types::VolumeType::HostPath(types::HostPathVolume {
                    local_path: local_path.clone(),
                }),
                None => types::VolumeType::EmptyDir(types::EmptyDirVolume {}),
            },
        })
        .collect();

    let workload_id = uuid::Uuid::new_v4().to_string();
    router.bind_secrets(&workload_id, secrets);

    let request = types::WorkloadStartRequest {
        workload_id: workload_id.clone(),
        workload: types::Workload {
            namespace: spec.namespace,
            name: spec.name,
            annotations: spec.annotations.into_iter().collect(),
            service,
            components,
            host_interfaces,
            volumes,
            owner: None,
        },
    };

    let response = match host.workload_start(request).await {
        Ok(response) => response,
        Err(e) => {
            router.unbind_secrets(&workload_id);
            return Err(e);
        }
    };
    let status = response.workload_status;
    if status.workload_state == types::WorkloadState::Error {
        router.unbind_secrets(&workload_id);
        bail!("workload failed to start: {}", status.message);
    }
    Ok(status.workload_id)
}

/// A [`HostApi`] that records what it is asked to do, for reload tests.
#[cfg(test)]
pub(crate) mod fake_host {
    use std::collections::HashSet;
    use std::sync::Mutex;

    use wash_runtime::host::HostApi;
    use wash_runtime::types::*;

    #[derive(Default)]
    pub(crate) struct FakeHost {
        pub started: Mutex<Vec<WorkloadStartRequest>>,
        pub stopped: Mutex<Vec<String>>,
        /// Workload names whose start returns an error
        pub fail_with_err: Mutex<HashSet<String>>,
        /// Workload names whose start reports the Error state
        pub fail_with_state: Mutex<HashSet<String>>,
        /// Whether the host was built with an identity issuer.
        pub identity_issuer: bool,
        /// (workload id, identity ref) of each start that carried a grant.
        pub granted: Mutex<Vec<(String, Option<String>)>>,
        /// (workload id, identity ref) of each lease renewal.
        pub renewed: Mutex<Vec<(String, Option<String>)>>,
    }

    impl crate::host_control::identity::IdentityHost for FakeHost {
        fn has_identity_issuer(&self) -> bool {
            self.identity_issuer
        }

        async fn workload_start_with_identity(
            &self,
            request: WorkloadStartRequest,
            grant: wash_runtime::host::workload_identity::IdentityGrant,
        ) -> anyhow::Result<WorkloadStartResponse> {
            self.granted.lock().unwrap().push((
                request.workload_id.clone(),
                grant.identity_ref().map(str::to_string),
            ));
            self.workload_start(request).await
        }

        fn renew_lease(
            &self,
            workload_id: &str,
            identity_ref: Option<&str>,
            _lease: wash_runtime::host::workload_identity::SchedulingLease,
        ) -> anyhow::Result<()> {
            anyhow::ensure!(
                self.identity_issuer,
                crate::host_control::identity::NO_ISSUER_TO_RENEW
            );
            self.renewed
                .lock()
                .unwrap()
                .push((workload_id.to_string(), identity_ref.map(str::to_string)));
            Ok(())
        }
    }

    impl FakeHost {
        pub fn started_names(&self) -> Vec<String> {
            self.started
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.workload.name.clone())
                .collect()
        }
        pub fn last_start(&self) -> WorkloadStartRequest {
            self.started
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("a start")
        }
        pub fn stopped(&self) -> Vec<String> {
            self.stopped.lock().unwrap().clone()
        }
    }

    fn status(workload_id: String, workload_state: WorkloadState, message: &str) -> WorkloadStatus {
        WorkloadStatus {
            workload_id,
            workload_state,
            message: message.to_string(),
        }
    }

    impl HostApi for FakeHost {
        async fn heartbeat(&self) -> anyhow::Result<HostHeartbeat> {
            anyhow::bail!("not used in tests")
        }

        async fn workload_start(
            &self,
            request: WorkloadStartRequest,
        ) -> anyhow::Result<WorkloadStartResponse> {
            let name = request.workload.name.clone();
            let id = request.workload_id.clone();
            self.started.lock().unwrap().push(request);
            if self.fail_with_err.lock().unwrap().contains(&name) {
                anyhow::bail!("fake start failure for {name}");
            }
            let state = if self.fail_with_state.lock().unwrap().contains(&name) {
                WorkloadState::Error
            } else {
                WorkloadState::Running
            };
            Ok(WorkloadStartResponse {
                workload_status: status(id, state, "fake"),
            })
        }

        async fn workload_status(
            &self,
            request: WorkloadStatusRequest,
        ) -> anyhow::Result<WorkloadStatusResponse> {
            let running = self
                .started
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.workload_id == request.workload_id)
                && !self.stopped().contains(&request.workload_id);
            let state = if running {
                WorkloadState::Running
            } else {
                WorkloadState::NotFound
            };
            Ok(WorkloadStatusResponse {
                workload_status: status(request.workload_id, state, "fake"),
            })
        }

        async fn workload_stop(
            &self,
            request: WorkloadStopRequest,
        ) -> anyhow::Result<WorkloadStopResponse> {
            self.stopped
                .lock()
                .unwrap()
                .push(request.workload_id.clone());
            Ok(WorkloadStopResponse {
                workload_status: status(request.workload_id, WorkloadState::Completed, "stopped"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use wash_runtime::host::http::Router as _;

    use super::fake_host::FakeHost;
    use super::*;
    use crate::render::spec::{ComponentSpec, VolumeSpec};

    const TOKEN: &str = "synthetic-credential-0123456789";

    /// A temp dir holding a stand-in component file and a secret token file.
    /// The fake host never compiles the bytes.
    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("c.wasm"), b"\0asm").unwrap();
        std::fs::write(dir.path().join("token"), TOKEN).unwrap();
        dir
    }

    fn placeholder() -> String {
        format!("wash_ph_{}", "x7".repeat(20))
    }

    /// The rendered `app` workload of `shop`, with two components; `api`
    /// reads the `api-token` egress secret.
    fn workload(dir: &Path) -> DevWorkload {
        let image = format!("file://{}", dir.join("c.wasm").display());
        let component = |name: &str, local: LocalResourcesSpec| ComponentSpec {
            name: name.into(),
            image: image.clone(),
            digest: "sha256:00".into(),
            local_resources: local,
            ..ComponentSpec::default()
        };
        DevWorkload {
            spec: WorkloadSpec {
                namespace: "shop".into(),
                name: "app".into(),
                components: vec![
                    component(
                        "api",
                        LocalResourcesSpec {
                            environment: BTreeMap::from([
                                ("API_TOKEN".into(), placeholder()),
                                ("ONLY_API".into(), "1".into()),
                            ]),
                            config: BTreeMap::from([("level".into(), "debug".into())]),
                            ..LocalResourcesSpec::default()
                        },
                    ),
                    component(
                        "worker",
                        LocalResourcesSpec {
                            allowed_hosts: Some(vec!["api.example.com".into()]),
                            ..LocalResourcesSpec::default()
                        },
                    ),
                ],
                ..WorkloadSpec::default()
            },
            secrets: vec![DevSecret {
                uid: "shop/api-token".into(),
                params: SecretParams {
                    from_file: Some("token".into()),
                    destinations: vec!["https://api.example.com".into()],
                    ..SecretParams::default()
                },
                placeholder: placeholder(),
                base_dir: dir.to_path_buf(),
            }],
        }
    }

    fn resources<'a>(
        req: &'a types::WorkloadStartRequest,
        name: &str,
    ) -> &'a types::LocalResources {
        &req.workload
            .components
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("component {name}"))
            .local_resources
    }

    #[test]
    fn a_secret_artifact_is_its_params_and_placeholder() {
        let dir = project();
        let content = serde_json::json!({
            "fromFile": "token",
            "destinations": ["https://api.example.com"],
            "placeholder": placeholder(),
        });
        let secret =
            DevSecret::from_artifact("shop/t", content.to_string().as_bytes(), dir.path()).unwrap();
        assert_eq!(secret.placeholder, placeholder());
        assert_eq!(secret.params.from_file.as_deref(), Some(Path::new("token")));

        let err = DevSecret::from_artifact("shop/t", b"{\"fromFile\": \"token\"}", dir.path())
            .unwrap_err();
        assert!(format!("{err:#}").contains("no `placeholder`"), "{err:#}");
    }

    #[tokio::test]
    async fn components_keep_their_own_names_and_values() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let id = workload_start(&host, &router, workload(dir.path()))
            .await
            .unwrap();

        let req = host.last_start();
        assert_eq!(req.workload_id, id);
        assert_eq!(req.workload.namespace, "shop");
        assert_eq!(req.workload.name, "app");
        let names: Vec<_> = req
            .workload
            .components
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["api", "worker"]);

        let api = resources(&req, "api");
        assert_eq!(api.environment["ONLY_API"], "1");
        assert_eq!(api.config["level"], "debug");
        let worker = resources(&req, "worker");
        assert!(worker.environment.is_empty(), "no leaks between components");
    }

    #[tokio::test]
    async fn allowed_hosts_default_to_any_and_an_empty_list_denies_all() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();

        workload_start(&host, &router, workload(dir.path()))
            .await
            .unwrap();
        let req = host.last_start();
        assert_eq!(&*resources(&req, "api").allowed_hosts, [AllowedHost::Any]);
        let worker_hosts = &resources(&req, "worker").allowed_hosts;
        assert_eq!(worker_hosts.len(), 1);
        assert_ne!(worker_hosts[0], AllowedHost::Any);

        let mut dev = workload(dir.path());
        dev.spec.components[1].local_resources.allowed_hosts = Some(vec![]);
        workload_start(&host, &router, dev).await.unwrap();
        assert!(
            resources(&host.last_start(), "worker")
                .allowed_hosts
                .is_empty()
        );

        let mut bad = workload(dir.path());
        bad.spec.components[1].local_resources.allowed_hosts = Some(vec!["http://".into()]);
        let err = workload_start(&host, &router, bad).await.unwrap_err();
        assert!(format!("{err:#}").contains("allowedHosts"), "{err:#}");
    }

    #[tokio::test]
    async fn a_secret_binds_to_the_workload_under_its_rendered_placeholder() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let id = workload_start(&host, &router, workload(dir.path()))
            .await
            .unwrap();

        let req = host.last_start();
        let sent = &resources(&req, "api").environment["API_TOKEN"];
        assert!(!sent.contains(TOKEN), "the value never reaches a component");

        let bound = router.egress_secrets(&id, None).unwrap();
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0].placeholder(), sent);
        assert!(
            router
                .egress_secrets("some-other-id", None)
                .unwrap()
                .is_empty()
        );

        router.on_workload_unbind(&id).await.unwrap();
        assert!(
            router.egress_secrets(&id, None).unwrap().is_empty(),
            "dropped on unbind"
        );
    }

    #[tokio::test]
    async fn a_secret_that_cant_be_read_stops_the_start_before_the_host_is_asked() {
        let dir = project();
        let host = FakeHost::default();
        let mut dev = workload(dir.path());
        dev.secrets[0].params.from_file = Some("missing".into());
        let err = workload_start(&host, &DevRouter::default(), dev)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("shop/api-token"), "{err:#}");
        assert!(host.started_names().is_empty());
    }

    #[tokio::test]
    async fn a_failed_start_releases_the_workload_secrets() {
        for fail_with_state in [false, true] {
            let dir = project();
            let host = FakeHost::default();
            if fail_with_state {
                host.fail_with_state.lock().unwrap().insert("app".into());
            } else {
                host.fail_with_err.lock().unwrap().insert("app".into());
            }
            let router = DevRouter::default();
            assert!(
                workload_start(&host, &router, workload(dir.path()))
                    .await
                    .is_err()
            );
            let attempted = host.last_start().workload_id;
            assert!(
                router.egress_secrets(&attempted, None).unwrap().is_empty(),
                "fail_with_state={fail_with_state}"
            );
        }
    }

    #[tokio::test]
    async fn volumes_keep_their_paths_and_a_missing_image_is_named() {
        let dir = project();
        let host = FakeHost::default();
        let mut dev = workload(dir.path());
        let data = dir.path().join("data").display().to_string();
        dev.spec.volumes = vec![
            VolumeSpec {
                name: "data".into(),
                host_path: Some(data.clone()),
            },
            VolumeSpec {
                name: "scratch".into(),
                host_path: None,
            },
        ];
        workload_start(&host, &DevRouter::default(), dev.clone())
            .await
            .unwrap();
        let req = host.last_start();
        let types::VolumeType::HostPath(path) = &req.workload.volumes[0].volume_type else {
            panic!("{:?}", req.workload.volumes);
        };
        assert_eq!(path.local_path, data);
        assert!(matches!(
            req.workload.volumes[1].volume_type,
            types::VolumeType::EmptyDir(_)
        ));

        dev.spec.components[0].image = format!("file://{}", dir.path().join("gone.wasm").display());
        let err = workload_start(&host, &DevRouter::default(), dev)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("gone.wasm"), "{err:#}");
    }

    #[test]
    fn dev_router_clones_share_bindings_and_an_empty_bind_clears() {
        let dir = project();
        let secret = SecretParams {
            from_file: Some("token".into()),
            destinations: vec!["https://api.example.com".into()],
            ..Default::default()
        }
        .mint(dir.path())
        .unwrap();
        let router = DevRouter::default();
        let ingress_copy = router.clone();
        router.bind_secrets("w1", vec![secret]);
        assert_eq!(
            ingress_copy
                .egress_secrets("w1", Some("api"))
                .unwrap()
                .len(),
            1
        );
        router.bind_secrets("w1", vec![]);
        assert!(ingress_copy.egress_secrets("w1", None).unwrap().is_empty());
        router.unbind_secrets("never-bound");
    }
}
