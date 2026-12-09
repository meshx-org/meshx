use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use wash_runtime::host::HostApi;
use wash_runtime::host::allowed_hosts::AllowedHost;
use wash_runtime::oci;
use wash_runtime::types;
use wash_runtime::types::Component;
use wash_runtime::types::LocalResources;

use crate::dev_router::DevRouter;
use crate::dev_secrets;

pub(crate) type WorkloadKey = (String, String); // (namespace, name)

pub(crate) fn workload_key(workload: &crate::types::Workload) -> WorkloadKey {
    (workload.namespace.clone(), workload.name.clone())
}

pub(crate) fn workloads_equal(a: &crate::types::Workload, b: &crate::types::Workload) -> bool {
    a.name == b.name
        && a.namespace == b.namespace
        && a.annotations == b.annotations
        && a.service == b.service
        && a.components == b.components
        && a.host_interfaces == b.host_interfaces
        && a.volumes == b.volumes
        && a.environment == b.environment
        && a.config == b.config
        && a.allowed_hosts == b.allowed_hosts
        && a.secrets == b.secrets
}

async fn fetch_wasm_image(image_ref: &crate::types::ImageRef) -> anyhow::Result<(Vec<u8>, String)> {
    match image_ref {
        crate::types::ImageRef::Oci(value) => {
            let bytes = oci::pull_component(
                value,
                oci::OciConfig::default(),
                oci::OciPullPolicy::IfNotPresent,
            )
            .await?;
            Ok(bytes)
        }
        crate::types::ImageRef::Blob(value) => {
            // TODO: Implement KV blob storage fetch
            anyhow::bail!("blob:// KV blob storage is not yet implemented: {}", value)
        }
        crate::types::ImageRef::File(value) => {
            let bytes = tokio::fs::read(value).await?;
            Ok((bytes, "".to_string()))
        }
    }
}

/// Parse `allowedHosts`, defaulting to any host when unset.
fn allowed_hosts(hosts: Option<&Vec<String>>) -> anyhow::Result<Arc<[AllowedHost]>> {
    match hosts {
        None => Ok(Arc::from([AllowedHost::Any])),
        Some(hosts) => hosts
            .iter()
            .map(|h| {
                h.parse::<AllowedHost>()
                    .with_context(|| format!("`{h}` is not a valid allowedHosts entry"))
            })
            .collect(),
    }
}

/// The workload's values with `overrides` layered on top, key by key.
fn layered(
    base: &HashMap<String, String>,
    overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = base.clone();
    merged.extend(overrides.iter().map(|(k, v)| (k.clone(), v.clone())));
    merged
}

/// Start a manifest workload and return the host's id for it.
///
/// Its secrets are bound to that id on `router` before it starts, and every
/// component gets their placeholders in its environment. `base_dir` resolves
/// relative secret files (the manifest's directory).
pub(crate) async fn workload_start(
    host: &impl HostApi,
    router: &DevRouter,
    workload: crate::types::Workload,
    base_dir: &Path,
) -> anyhow::Result<String> {
    let crate::types::Workload {
        namespace,
        name,
        annotations,
        service,
        components: workload_components,
        host_interfaces: workload_host_interfaces,
        volumes: _,
        environment,
        config,
        allowed_hosts: workload_allowed_hosts,
        secrets,
    } = workload;

    let minted = dev_secrets::mint(&secrets, base_dir)?;
    let mut workload_environment = environment;
    dev_secrets::deliver(&minted, &mut workload_environment)?;

    let mut components = Vec::new();
    for component in workload_components.unwrap_or_default() {
        // A component may override other keys but not a secret's placeholder.
        if let Some(env) = minted
            .iter()
            .map(|m| &m.env)
            .find(|env| component.environment.contains_key(*env))
        {
            bail!(
                "component `{}` sets `{env}`, which the workload's `secrets` provides",
                component.name
            );
        }
        // TODO(lxf): Pull Secrets
        let (bytes, digest) = fetch_wasm_image(&component.image)
            .await
            .with_context(|| format!("failed to pull component image: {:?}", component.image))?;
        components.push(Component {
            bytes: bytes.into(),
            // Only OCI pulls report a digest; unset, the engine hashes the bytes.
            digest: (!digest.is_empty()).then_some(digest),
            local_resources: LocalResources {
                environment: layered(&workload_environment, &component.environment),
                config: layered(&config, &component.config),
                allowed_hosts: allowed_hosts(
                    component
                        .allowed_hosts
                        .as_ref()
                        .or(workload_allowed_hosts.as_ref()),
                )?,
                ..Default::default()
            },
            pool_size: component.pool_size,
            max_invocations: component.max_invocations,
            // The runtime identifies components by name (logs, per-component
            // interfaces), so each keeps its own rather than the workload's.
            name: component.name.clone(),
            // Instance concurrency and warm-pool reclaim keep upstream defaults.
            ..Default::default()
        });
    }
    let host_interfaces = workload_host_interfaces
        .unwrap_or_default()
        .into_iter()
        .map(Into::into)
        .collect();

    let service = match service {
        Some(service) => {
            let (bytes, digest) = fetch_wasm_image(&service.image)
                .await
                .with_context(|| format!("failed to pull service image: {:?}", service.image))?;
            Some(types::Service {
                bytes: bytes.into(),
                digest: (!digest.is_empty()).then_some(digest),
                local_resources: LocalResources {
                    environment: workload_environment.clone(),
                    config: config.clone(),
                    allowed_hosts: allowed_hosts(workload_allowed_hosts.as_ref())?,
                    ..Default::default()
                },
                max_restarts: service.max_restarts,
            })
        }
        None => None,
    };

    let workload_id = uuid::Uuid::new_v4().to_string();
    router.bind_secrets(&workload_id, minted.into_iter().map(|m| m.secret).collect());

    let request = types::WorkloadStartRequest {
        workload_id: workload_id.clone(),
        workload: types::Workload {
            namespace,
            name,
            annotations: annotations.unwrap_or_default(),
            service,
            components,
            host_interfaces,
            volumes: vec![],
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
        #[cfg(unix)]
        pub identity_issuer: bool,
        /// (workload id, identity ref) of each start that carried a grant.
        #[cfg(unix)]
        pub granted: Mutex<Vec<(String, Option<String>)>>,
        /// (workload id, identity ref) of each lease renewal.
        #[cfg(unix)]
        pub renewed: Mutex<Vec<(String, Option<String>)>>,
    }

    #[cfg(unix)]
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

    fn workload(dir: &Path, extra: &str) -> crate::types::Workload {
        let wasm = dir.join("c.wasm");
        let yaml = format!(
            "name: app\nnamespace: default\ncomponents:\n  - {{name: api, image: 'file://{w}', poolSize: 0, maxInvocations: 0, environment: {{ONLY_API: '1', SHARED: api}}, config: {{level: debug}}}}\n  - {{name: worker, image: 'file://{w}', poolSize: 0, maxInvocations: 0, allowedHosts: ['api.example.com']}}\nenvironment: {{SHARED: workload, BASE: '1'}}\nconfig: {{level: info, region: eu}}\n{extra}",
            w = wasm.display()
        );
        serde_yaml::from_str(&yaml).unwrap()
    }

    const SECRET: &str = "secrets:\n  - {env: API_TOKEN, fromFile: token, destinations: ['https://api.example.com']}\n";

    fn resources<'a>(req: &'a types::WorkloadStartRequest, name: &str) -> &'a LocalResources {
        &req.workload
            .components
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("component {name}"))
            .local_resources
    }

    #[test]
    fn workloads_equal_notices_every_field_a_reload_depends_on() {
        let dir = project();
        let base = workload(dir.path(), "");
        assert!(workloads_equal(&base, &workload(dir.path(), "")));
        for extra in [
            "annotations: {a: b}\n",
            "hostInterfaces: [{namespace: wasi, package: http, interfaces: [incoming-handler]}]\n",
            "allowedHosts: []\n",
            SECRET,
        ] {
            assert!(
                !workloads_equal(&base, &workload(dir.path(), extra)),
                "{extra}"
            );
        }
        let mut changed = base.clone();
        changed.environment.insert("BASE".into(), "2".into());
        assert!(!workloads_equal(&base, &changed), "environment");
        let mut changed = base.clone();
        changed.config.insert("region".into(), "us".into());
        assert!(!workloads_equal(&base, &changed), "config");
        let mut changed = base.clone();
        changed.components.as_mut().unwrap()[0].pool_size = 4;
        assert!(!workloads_equal(&base, &changed), "components");
        let mut changed = base.clone();
        changed.name = "other".into();
        assert!(!workloads_equal(&base, &changed), "name");
    }

    #[tokio::test]
    async fn components_layer_workload_values_and_keep_their_own_names() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let id = workload_start(&host, &router, workload(dir.path(), ""), dir.path())
            .await
            .unwrap();

        let req = host.last_start();
        assert_eq!(req.workload_id, id);
        let names: Vec<_> = req
            .workload
            .components
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["api", "worker"]);

        let api = resources(&req, "api");
        assert_eq!(api.environment["SHARED"], "api", "component env wins");
        assert_eq!(api.environment["BASE"], "1");
        assert_eq!(api.environment["ONLY_API"], "1");
        assert_eq!(api.config["level"], "debug", "component config wins");
        assert_eq!(api.config["region"], "eu");

        let worker = resources(&req, "worker");
        assert_eq!(worker.environment["SHARED"], "workload");
        assert!(
            !worker.environment.contains_key("ONLY_API"),
            "no leaks between components"
        );
        assert_eq!(worker.config["level"], "info");
    }

    #[tokio::test]
    async fn allowed_hosts_default_to_any_and_an_empty_list_denies_all() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();

        workload_start(&host, &router, workload(dir.path(), ""), dir.path())
            .await
            .unwrap();
        let req = host.last_start();
        assert_eq!(&*resources(&req, "api").allowed_hosts, [AllowedHost::Any]);
        let worker_hosts = &resources(&req, "worker").allowed_hosts;
        assert_eq!(worker_hosts.len(), 1, "component list replaces the default");
        assert_ne!(worker_hosts[0], AllowedHost::Any);

        workload_start(
            &host,
            &router,
            workload(dir.path(), "allowedHosts: []\n"),
            dir.path(),
        )
        .await
        .unwrap();
        assert!(
            resources(&host.last_start(), "api")
                .allowed_hosts
                .is_empty()
        );

        let bad = workload(dir.path(), "allowedHosts: ['http://']\n");
        let err = workload_start(&host, &router, bad, dir.path())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("allowedHosts"), "{err:#}");
    }

    #[tokio::test]
    async fn secrets_reach_every_component_as_a_placeholder_and_bind_to_the_workload() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let id = workload_start(&host, &router, workload(dir.path(), SECRET), dir.path())
            .await
            .unwrap();

        let req = host.last_start();
        let placeholder = &resources(&req, "api").environment["API_TOKEN"];
        assert_eq!(
            &resources(&req, "worker").environment["API_TOKEN"],
            placeholder
        );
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
    async fn a_component_cannot_override_a_secret_variable() {
        let dir = project();
        let host = FakeHost::default();
        let router = DevRouter::default();
        let mut w = workload(dir.path(), SECRET);
        w.components.as_mut().unwrap()[1]
            .environment
            .insert("API_TOKEN".into(), "plain".into());
        let err = workload_start(&host, &router, w, dir.path())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("API_TOKEN"), "{err}");
        assert!(
            host.started_names().is_empty(),
            "refused before the host is asked"
        );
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
                workload_start(&host, &router, workload(dir.path(), SECRET), dir.path())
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
    async fn a_missing_component_file_is_named() {
        let dir = project();
        let host = FakeHost::default();
        let mut w = workload(dir.path(), "");
        w.components.as_mut().unwrap()[0].image =
            crate::types::ImageRef::File(dir.path().join("gone.wasm").display().to_string());
        let err = workload_start(&host, &DevRouter::default(), w, dir.path())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("gone.wasm"), "{err:#}");
    }

    #[test]
    fn dev_router_clones_share_bindings_and_an_empty_bind_clears() {
        let dir = project();
        let minted = dev_secrets::mint(
            &serde_yaml::from_str::<Vec<dev_secrets::WorkloadSecret>>(
                "- {env: API_TOKEN, fromFile: token, destinations: ['https://api.example.com']}",
            )
            .unwrap(),
            dir.path(),
        )
        .unwrap();
        let router = DevRouter::default();
        let ingress_copy = router.clone();
        router.bind_secrets("w1", minted.into_iter().map(|m| m.secret).collect());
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
