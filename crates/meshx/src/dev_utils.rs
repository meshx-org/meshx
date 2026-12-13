use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use wash_runtime::host::HostApi;
use wash_runtime::host::allowed_hosts::AllowedHost;
use wash_runtime::host::egress_credential::EgressSecret;
use wash_runtime::oci;
use wash_runtime::types;

use crate::dev_router::DevRouter;
use crate::dev_secrets;
use crate::manifest::{self, HostInterface, ImageRef, Manifest, Placeholder};

pub(crate) type WorkloadKey = (String, String); // (namespace, name)

/// A workload as `meshx dev` runs it: the manifest's workload and every
/// resource it reads, so a change to either restarts it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DevWorkload {
    /// The manifest's `metadata.name`.
    pub namespace: String,
    pub name: String,
    pub workload: manifest::Workload,
    /// The resources the workload's placeholders and bindings name.
    pub resources: BTreeMap<String, manifest::Resource>,
}

impl DevWorkload {
    pub(crate) fn key(&self) -> WorkloadKey {
        (self.namespace.clone(), self.name.clone())
    }
}

/// The manifest's workloads, each with the resources it reads.
pub(crate) fn dev_workloads(manifest: &Manifest) -> Vec<DevWorkload> {
    manifest
        .workloads
        .iter()
        .map(|(name, workload)| {
            let mut used: Vec<String> = workload
                .host_interfaces
                .iter()
                .filter_map(|entry| match entry {
                    HostInterface::Binding(binding) => Some(binding.resource.clone()),
                    HostInterface::Wit(_) => None,
                })
                .collect();
            for local in workload.local_resources() {
                for value in local.environment.values().chain(local.config.values()) {
                    // The manifest was checked, so placeholders parse.
                    used.extend(
                        manifest::placeholders(value)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|p| p.resource),
                    );
                }
            }
            let resources = used
                .into_iter()
                .filter_map(|r| Some((r.clone(), manifest.resources.get(&r)?.clone())))
                .collect();
            DevWorkload {
                namespace: manifest.metadata.name.clone(),
                name: name.clone(),
                workload: workload.clone(),
                resources,
            }
        })
        .collect()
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

/// wash's local resources from the manifest's, with placeholders already
/// replaced. `allowedHosts` unset allows any host, as upstream `wash dev`.
fn local_resources(
    local: &manifest::LocalResources,
    resolve: &mut impl FnMut(&Placeholder) -> anyhow::Result<String>,
) -> anyhow::Result<types::LocalResources> {
    let substituted = |values: &BTreeMap<String, String>,
                       field: &str,
                       resolve: &mut dyn FnMut(&Placeholder) -> anyhow::Result<String>|
     -> anyhow::Result<HashMap<String, String>> {
        values
            .iter()
            .map(|(key, value)| {
                let value = manifest::substitute(value, &mut *resolve)
                    .with_context(|| format!("in `{field}.{key}`"))?;
                Ok((key.clone(), value))
            })
            .collect()
    };
    let defaults = types::LocalResources::default();
    Ok(types::LocalResources {
        memory_limit_mb: local.memory_limit_mb.unwrap_or(defaults.memory_limit_mb),
        cpu_limit: local.cpu_limit.unwrap_or(defaults.cpu_limit),
        environment: substituted(&local.environment, "environment", resolve)?,
        config: substituted(&local.config, "config", resolve)?,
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

/// The egress secrets the workload's placeholders name, minted for this
/// start. `meshx dev` provisions no other resource type yet.
fn mint_secrets(
    dev: &DevWorkload,
    base_dir: &Path,
) -> anyhow::Result<BTreeMap<String, EgressSecret>> {
    for entry in &dev.workload.host_interfaces {
        if let HostInterface::Binding(binding) = entry {
            bail!(
                "`meshx dev` can't bind `ref: {}` yet: binding a resource needs its driver",
                binding.resource
            );
        }
    }
    dev.resources
        .iter()
        .map(|(name, resource)| {
            ensure!(
                resource.resource_type == dev_secrets::RESOURCE_TYPE,
                "`meshx dev` can't provision resource `{name}` yet: it only provisions \
                 `{}` resources, and `{name}` is a `{}`",
                dev_secrets::RESOURCE_TYPE,
                resource.resource_type
            );
            let params: dev_secrets::SecretParams =
                serde_json::from_value(serde_json::Value::Object(resource.params.clone()))
                    .with_context(|| format!("invalid `params` for resource `{name}`"))?;
            let secret = params
                .mint(base_dir)
                .with_context(|| format!("invalid `params` for resource `{name}`"))?;
            Ok((name.clone(), secret))
        })
        .collect()
}

/// Start a manifest workload and return the host's id for it.
///
/// The egress secrets it reads are minted and bound to that id on `router`
/// before it starts; each `${resources.<secret>.placeholder}` gets the
/// placeholder. `base_dir` (the manifest's directory) resolves relative
/// `file://` images, `hostPath` volumes and secret files.
pub(crate) async fn workload_start(
    host: &impl HostApi,
    router: &DevRouter,
    dev: DevWorkload,
    base_dir: &Path,
) -> anyhow::Result<String> {
    let secrets = mint_secrets(&dev, base_dir)?;
    let mut resolve = |p: &Placeholder| -> anyhow::Result<String> {
        let secret = secrets
            .get(&p.resource)
            .with_context(|| format!("resource `{}` is not provisioned", p.resource))?;
        ensure!(
            p.output == dev_secrets::OUTPUT,
            "`{}` is an `{}`, whose only output is `{}`, not `{}`",
            p.resource,
            dev_secrets::RESOURCE_TYPE,
            dev_secrets::OUTPUT,
            p.output
        );
        Ok(secret.placeholder().to_string())
    };

    let DevWorkload {
        namespace,
        name,
        workload,
        resources: _,
    } = dev;

    let mut components = Vec::new();
    for component in workload.components() {
        let (bytes, digest) = fetch_wasm_image(&component.image, base_dir)
            .await
            .with_context(|| format!("failed to load component `{}`", component.name))?;
        let local_resources = local_resources(&component.local_resources, &mut resolve)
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

    let service = match &workload.service {
        Some(service) => {
            let (bytes, digest) = fetch_wasm_image(&service.image, base_dir)
                .await
                .context("failed to load the service")?;
            Some(types::Service {
                bytes: bytes.into(),
                digest: (!digest.is_empty()).then_some(digest),
                local_resources: local_resources(&service.local_resources, &mut resolve)
                    .context("in `service`")?,
                max_restarts: service.max_restarts.unwrap_or(0),
            })
        }
        None => None,
    };

    let host_interfaces = workload
        .host_interfaces
        .iter()
        .filter_map(|entry| match entry {
            HostInterface::Wit(wit) => Some(wit),
            // Refused by `mint_secrets` above.
            HostInterface::Binding(_) => None,
        })
        .map(|wit| {
            Ok(wash_runtime::wit::WitInterface {
                namespace: wit.namespace.clone(),
                package: wit.package.clone(),
                interfaces: wit.interfaces.iter().cloned().collect(),
                version: wit
                    .version
                    .as_deref()
                    .map(semver::Version::parse)
                    .transpose()?,
                config: HashMap::from_iter(wit.config.clone()).into(),
                name: wit.name.clone(),
            })
        })
        .collect::<anyhow::Result<_>>()?;

    let volumes = workload
        .volumes
        .iter()
        .map(|volume| types::Volume {
            name: volume.name.clone(),
            volume_type: match (&volume.host_path, &volume.empty_dir) {
                (Some(host_path), _) => types::VolumeType::HostPath(types::HostPathVolume {
                    local_path: base_dir.join(&host_path.local_path).display().to_string(),
                }),
                _ => types::VolumeType::EmptyDir(types::EmptyDirVolume {}),
            },
        })
        .collect();

    let workload_id = uuid::Uuid::new_v4().to_string();
    router.bind_secrets(&workload_id, secrets.into_values().collect());

    let request = types::WorkloadStartRequest {
        workload_id: workload_id.clone(),
        workload: types::Workload {
            namespace,
            name,
            annotations: workload.annotations.into_iter().collect(),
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
    use wash_runtime::host::http::Router as _;

    use super::fake_host::FakeHost;
    use super::*;

    const TOKEN: &str = "synthetic-credential-0123456789";

    /// A temp dir holding a stand-in component file and a secret token file.
    /// The fake host never compiles the bytes.
    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("c.wasm"), b"\0asm").unwrap();
        std::fs::write(dir.path().join("token"), TOKEN).unwrap();
        dir
    }

    /// The `app` workload of a manifest with two components; `api` reads
    /// the `api-token` egress secret. `extra` is appended to the workload.
    fn manifest(extra: &str) -> Manifest {
        manifest::parse(&format!(
            r#"apiVersion: meshx.co/v2
metadata: {{name: shop}}
workloads:
  app:
    components:
      - name: api
        image: file://c.wasm
        localResources:
          environment: {{API_TOKEN: "${{resources.api-token.placeholder}}", ONLY_API: "1"}}
          config: {{level: debug}}
      - name: worker
        image: file://./c.wasm
        localResources: {{allowedHosts: [api.example.com]}}
{extra}
resources:
  api-token:
    type: egress-secret
    params: {{fromFile: token, destinations: ['https://api.example.com']}}
  orders: {{type: records}}
"#
        ))
        .unwrap()
    }

    fn workload(extra: &str) -> DevWorkload {
        dev_workloads(&manifest(extra)).remove(0)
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
    fn a_workload_carries_the_resources_it_reads_and_no_others() {
        let dev = workload("");
        assert_eq!(dev.key(), ("shop".to_string(), "app".to_string()));
        assert_eq!(dev.resources.keys().collect::<Vec<_>>(), ["api-token"]);
    }

    #[test]
    fn a_change_to_the_workload_or_a_resource_it_reads_is_a_change() {
        let base = workload("");
        assert_eq!(base, workload(""));
        for extra in [
            "    annotations: {meshx.co/note: b}",
            "    hostInterfaces: [{namespace: wasi, package: http, interfaces: [incoming-handler]}]",
            "    volumes: [{name: v, emptyDir: {}}]",
        ] {
            assert_ne!(base, workload(extra), "{extra}");
        }
        let mut changed = base.clone();
        changed
            .resources
            .get_mut("api-token")
            .unwrap()
            .params
            .insert("routes".into(), serde_json::json!(["/v1"]));
        assert_ne!(base, changed, "a resource it reads");

        // A resource nothing in the workload reads changes nothing
        let mut unrelated = manifest("");
        unrelated
            .resources
            .get_mut("orders")
            .unwrap()
            .params
            .insert("x".into(), serde_json::json!(1));
        assert_eq!(base, dev_workloads(&unrelated).remove(0));
    }

    #[tokio::test]
    async fn components_keep_their_own_names_and_values() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let id = workload_start(&host, &router, workload(""), dir.path())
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

        workload_start(&host, &router, workload(""), dir.path())
            .await
            .unwrap();
        let req = host.last_start();
        assert_eq!(&*resources(&req, "api").allowed_hosts, [AllowedHost::Any]);
        let worker_hosts = &resources(&req, "worker").allowed_hosts;
        assert_eq!(worker_hosts.len(), 1);
        assert_ne!(worker_hosts[0], AllowedHost::Any);

        let mut dev = workload("");
        dev.workload.components.as_mut().unwrap()[1]
            .local_resources
            .allowed_hosts = Some(vec![]);
        workload_start(&host, &router, dev, dir.path())
            .await
            .unwrap();
        assert!(
            resources(&host.last_start(), "worker")
                .allowed_hosts
                .is_empty()
        );

        let mut bad = workload("");
        bad.workload.components.as_mut().unwrap()[1]
            .local_resources
            .allowed_hosts = Some(vec!["http://".into()]);
        let err = workload_start(&host, &router, bad, dir.path())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("allowedHosts"), "{err:#}");
    }

    #[tokio::test]
    async fn a_secret_reaches_its_reader_as_a_placeholder_and_binds_to_the_workload() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let id = workload_start(&host, &router, workload(""), dir.path())
            .await
            .unwrap();

        let req = host.last_start();
        let placeholder = &resources(&req, "api").environment["API_TOKEN"];
        assert!(
            !placeholder.contains(TOKEN),
            "the value never reaches a component"
        );

        let bound = router.egress_secrets(&id, None).unwrap();
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0].placeholder(), placeholder);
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
    async fn resources_meshx_dev_cannot_provision_are_refused_before_the_host_is_asked() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        for (extra, expected) in [
            (
                "    hostInterfaces: [!ref orders]",
                "can't bind `ref: orders`",
            ),
            (
                "    service: {image: file://c.wasm, localResources: {environment: {DB: \"${resources.orders.url}\"}}}",
                "`orders` is a `records`",
            ),
            (
                "    service: {image: file://c.wasm, localResources: {environment: {T: \"${resources.api-token.value}\"}}}",
                "not `value`",
            ),
        ] {
            let err = workload_start(&host, &router, workload(extra), dir.path())
                .await
                .unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{extra}: {err:#}");
        }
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
                workload_start(&host, &router, workload(""), dir.path())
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
    async fn files_are_relative_to_the_manifest_and_a_missing_one_is_named() {
        let dir = project();
        let host = FakeHost::default();
        let mut dev = workload("    volumes: [{name: data, hostPath: {localPath: data}}]");
        workload_start(&host, &DevRouter::default(), dev.clone(), dir.path())
            .await
            .unwrap();
        let req = host.last_start();
        let types::VolumeType::HostPath(path) = &req.workload.volumes[0].volume_type else {
            panic!("{:?}", req.workload.volumes);
        };
        assert_eq!(Path::new(&path.local_path), dir.path().join("data"));

        dev.workload.components.as_mut().unwrap()[0].image = ImageRef::File("gone.wasm".into());
        let err = workload_start(&host, &DevRouter::default(), dev, dir.path())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("gone.wasm"), "{err:#}");
    }

    #[test]
    fn dev_router_clones_share_bindings_and_an_empty_bind_clears() {
        let dir = project();
        let secret = dev_secrets::SecretParams {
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
