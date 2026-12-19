//! The control core: the one place that touches the host. It drains the
//! [command bus](super::bus), and for each [`ControlRequest`] makes the host
//! call it asks for and answers with a [`ControlResponse`].
//!
//! The translation from the wire to the runtime follows wash-runtime's own
//! washlet (`washlet::workload_start`, `workload_stop`, `workload_status`)
//! field for field, so a workload means the same thing here as it does to
//! `wash host`. Images are OCI references, pulled with the request's pull
//! secret and pull policy; `local_resources` and host interfaces come from the
//! request as sent. Generic over
//! [`HostApi`](wash_runtime::host::HostApi), so tests drive it with a fake.

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use opentelemetry::propagation::Extractor;
use tracing::{Instrument as _, debug, error, info, info_span, warn};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use wash_runtime::component_source::ComponentSource;
use wash_runtime::host::workload_identity::IdentityGrant;
use wash_runtime::oci::OciConfig;
use wash_runtime::washlet::types::v2;

use super::bus::{Command, CommandReceiver};
use super::envelope::{ControlRequest, ControlResponse, control_request, control_response};
use super::identity::{self, IdentityHost, NO_IDENTITY_ISSUER};

/// Status lookups in flight across every batch, as in wash-runtime's washlet:
/// it matches its query admission limit, so a batch never has less lookup
/// parallelism than the same lookups sent one at a time.
const STATUS_BATCH_CONCURRENCY: usize = 64;

/// The most workloads one status batch may name, and the longest id in one.
const STATUS_BATCH_MAX: usize = 128;

/// Longest status message a batch entry carries.
const STATUS_BATCH_MESSAGE_MAX: usize = 1024;

/// Carries out control requests against one host.
pub struct ControlCore<'h, H> {
    host: &'h H,
    /// What every pull starts from: the host's cache and limits. A request's
    /// pull secret is added per pull.
    oci: OciConfig,
    /// Starts allowed to pull and compile at once.
    starts: tokio::sync::Semaphore,
    /// Status lookups in flight across every batch.
    batch_lookups: tokio::sync::Semaphore,
}

/// The most starts a host runs at once unless told otherwise, as in
/// wash-runtime's washlet.
const MAX_CONCURRENT_STARTS: usize = 4;

/// Each start ends in a compile that spreads over every core, so a permit is
/// a floor on the cores it takes. One core is left out of the count so the
/// host can still serve HTTP and its control channel while it compiles.
pub fn default_max_concurrent_starts() -> usize {
    std::thread::available_parallelism().map_or(1, |cores| starts_for_cores(cores.get()))
}

fn starts_for_cores(cores: usize) -> usize {
    cores.saturating_sub(1).clamp(1, MAX_CONCURRENT_STARTS)
}

impl<'h, H: IdentityHost> ControlCore<'h, H> {
    pub fn new(host: &'h H, oci: OciConfig) -> Self {
        Self {
            host,
            oci,
            starts: tokio::sync::Semaphore::new(default_max_concurrent_starts()),
            batch_lookups: tokio::sync::Semaphore::new(STATUS_BATCH_CONCURRENCY),
        }
    }

    /// Let at most `starts` workloads pull and compile at once (at least 1).
    /// Stops and status queries never wait for a start's permit.
    pub fn with_max_concurrent_starts(mut self, starts: usize) -> Self {
        self.starts = tokio::sync::Semaphore::new(starts.max(1));
        self
    }

    /// Answer commands from the bus until every [`CommandBus`] is dropped,
    /// then finish the ones already taken.
    ///
    /// Commands run concurrently, but all on this one task, the way Cloud
    /// Hypervisor's control loop is the only owner of its VMM. Unlike that
    /// loop it does not run them one at a time: a start can spend a minute
    /// pulling images, and a status query should not wait behind it. Each
    /// transport connection still waits for an answer before reading its
    /// next request, so a controller's own commands stay in order.
    ///
    /// [`CommandBus`]: super::bus::CommandBus
    pub async fn run(&self, mut commands: CommandReceiver) {
        let mut running = FuturesUnordered::new();
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(Command { request, reply }) => running.push(async move {
                        // The sender may have hung up meanwhile; nothing to do.
                        let _ = reply.send(self.handle(request).await);
                    }),
                    None => break,
                },
                Some(()) = running.next() => {}
            }
        }
        while running.next().await.is_some() {}
    }

    /// Run one request, continuing the sender's trace when it sent one.
    pub async fn handle(&self, request: ControlRequest) -> ControlResponse {
        let span = info_span!(
            "host.control",
            otel.kind = "server",
            request.id = %request.id,
            command = command_name(&request),
        );
        if let Some(traceparent) = Some(request.traceparent.as_str()).filter(|t| !t.is_empty()) {
            let parent = opentelemetry::global::get_text_map_propagator(|propagator| {
                propagator.extract(&TraceparentExtractor(traceparent))
            });
            let _ = span.set_parent(parent);
        }
        self.dispatch(request).instrument(span).await
    }

    async fn dispatch(&self, request: ControlRequest) -> ControlResponse {
        let body = match request.body {
            Some(control_request::Body::Start(start)) => {
                Some(control_response::Body::Start(self.start(start).await))
            }
            Some(control_request::Body::Stop(stop)) => {
                Some(control_response::Body::Stop(self.stop(stop).await))
            }
            Some(control_request::Body::Status(status)) => {
                Some(control_response::Body::Status(self.status(status).await))
            }
            Some(control_request::Body::StatusBatch(batch)) => match self.status_batch(batch).await
            {
                Ok(batch) => Some(control_response::Body::StatusBatch(batch)),
                Err(error) => return refused(request.id, error),
            },
            Some(control_request::Body::IdentityRenew(renew)) => {
                info!(
                    workload_id = renew.workload_id,
                    "Renewing workload identity"
                );
                Some(control_response::Body::IdentityRenew(identity::renew(
                    self.host, renew,
                )))
            }
            // The transport hands these to the host request waiting on them.
            Some(control_request::Body::Issued(_)) => {
                return refused(request.id, "an issuance answer is not a command".into());
            }
            None => return refused(request.id, "control request has no body".into()),
        };
        ControlResponse {
            id: request.id,
            body,
            error: String::new(),
        }
    }

    /// Every named workload's status, in the order named. Mirrors the
    /// washlet's `workload.status.batch`: one failing lookup is reported in
    /// its own entry rather than costing the whole batch its answer.
    async fn status_batch(
        &self,
        request: v2::WorkloadStatusBatchRequest,
    ) -> Result<v2::WorkloadStatusBatchResponse, String> {
        let ids = request.workload_ids;
        if ids.is_empty()
            || ids.len() > STATUS_BATCH_MAX
            || ids
                .iter()
                .any(|id| id.is_empty() || id.len() > STATUS_BATCH_MAX)
        {
            return Err(format!(
                "status batch requires 1..{STATUS_BATCH_MAX} workload IDs of at most \
                 {STATUS_BATCH_MAX} bytes"
            ));
        }
        let workloads = futures::stream::iter(ids)
            .map(|workload_id| async move {
                // The semaphore is never closed, so a permit always arrives.
                let _lookup = self.batch_lookups.acquire().await;
                let response = self
                    .status(v2::WorkloadStatusRequest {
                        workload_id: workload_id.clone(),
                    })
                    .await;
                let mut status = response.workload_status.unwrap_or_else(|| {
                    error_status(&workload_id, "missing workload status".into())
                });
                // Entries answer by position, whatever id the host reported.
                status.workload_id = workload_id;
                if status.message.len() > STATUS_BATCH_MESSAGE_MAX {
                    let mut end = STATUS_BATCH_MESSAGE_MAX;
                    while !status.message.is_char_boundary(end) {
                        end -= 1;
                    }
                    status.message.truncate(end);
                }
                status
            })
            .buffered(STATUS_BATCH_CONCURRENCY)
            .collect()
            .await;
        Ok(v2::WorkloadStatusBatchResponse { workloads })
    }

    async fn start(&self, request: v2::WorkloadStartRequest) -> v2::WorkloadStartResponse {
        let workload_id = request.workload_id.clone();
        // The semaphore is never closed, so acquiring cannot fail.
        let Ok(_permit) = self.starts.acquire().await else {
            return start_error(&workload_id, "host is no longer accepting starts".into());
        };
        let (request, grant) = match self.prepare_start(request).await {
            Ok(prepared) => prepared,
            Err(message) => return start_error(&workload_id, message),
        };
        info!(
            workload_id,
            namespace = request.workload.namespace,
            name = request.workload.name,
            identity = grant.is_some(),
            "Starting workload"
        );
        let started = match grant {
            Some(grant) => self.host.workload_start_with_identity(request, grant).await,
            None => self.host.workload_start(request).await,
        };
        match started {
            Ok(response) => response.into(),
            Err(e) => start_error(&workload_id, format!("{e:#}")),
        }
    }

    /// The runtime's start request for the wire's: every image pulled, every
    /// field carried over. Mirrors `washlet::workload_start`.
    async fn prepare_start(
        &self,
        request: v2::WorkloadStartRequest,
    ) -> Result<
        (
            wash_runtime::types::WorkloadStartRequest,
            Option<IdentityGrant>,
        ),
        String,
    > {
        let Some(v2::Workload {
            namespace,
            name,
            annotations,
            service,
            wit_world,
            volumes,
            identity,
            owner,
            plugin_secrets,
        }) = request.workload
        else {
            return Err("workload is required".into());
        };
        let workload_id = request.workload_id;
        if workload_id.is_empty() {
            return Err("workload_id is required".into());
        }
        // Checked before any image is pulled: a host without an issuer can
        // never start this workload, and running it without the identity it
        // was granted would give it less than the controller believes.
        let grant = match identity {
            Some(_) if !self.host.has_identity_issuer() => {
                return Err(NO_IDENTITY_ISSUER.into());
            }
            Some(identity) => Some(identity::grant_from_wire(&namespace, identity)?),
            None => None,
        };
        let owner = owner
            .map(|o| wash_runtime::types::WorkloadOwner::new(&o.kind, &o.name, &o.uid))
            .transpose()
            .map_err(|e| format!("{e:#}"))?;

        let (components, host_interfaces) = match wit_world {
            Some(wit_world) => {
                let mut components = Vec::with_capacity(wit_world.components.len());
                for component in &wit_world.components {
                    let loaded = self
                        .pull(
                            &component.image,
                            component.image_pull_policy(),
                            &component.image_pull_secret,
                        )
                        .await
                        .map_err(|e| {
                            format!(
                                "failed to pull image for component '{}': {e:#}",
                                component.name
                            )
                        })?;
                    let local_resources = local_resources(component.local_resources.clone())
                        .map_err(|e| {
                            format!(
                                "invalid local_resources for component {}: {e:#}",
                                component.name
                            )
                        })?;
                    components.push(wash_runtime::types::Component {
                        name: component.name.clone(),
                        bytes: loaded.bytes,
                        digest: loaded.digest,
                        local_resources,
                        pool_size: component.pool_size,
                        max_invocations: component.max_invocations,
                        max_concurrency: component.max_concurrency,
                        reclaim_window_seconds: component.reclaim_window_seconds,
                        reclaim_min_instances: component.reclaim_min_instances,
                    });
                }
                let host_interfaces = wit_world
                    .host_interfaces
                    .into_iter()
                    .map(Into::into)
                    .collect();
                (components, host_interfaces)
            }
            None => (vec![], vec![]),
        };

        let service = match service {
            Some(service) => {
                // This host doesn't publish ports yet. Refuse them rather
                // than start a service without the ports it declared.
                if !service.ports.is_empty() {
                    return Err("this host does not support service ports".into());
                }
                let loaded = self
                    .pull(
                        &service.image,
                        service.image_pull_policy(),
                        &service.image_pull_secret,
                    )
                    .await
                    .map_err(|e| format!("failed to pull image for the workload service: {e:#}"))?;
                let local_resources = local_resources(service.local_resources.clone())
                    .map_err(|e| format!("invalid local_resources for service: {e:#}"))?;
                Some(wash_runtime::types::Service {
                    bytes: loaded.bytes,
                    digest: loaded.digest,
                    local_resources,
                    max_restarts: service.max_restarts,
                    ports: Vec::new(),
                })
            }
            None => None,
        };

        let request = wash_runtime::types::WorkloadStartRequest {
            workload_id,
            workload: wash_runtime::types::Workload {
                namespace,
                name,
                annotations,
                service,
                components,
                host_interfaces,
                volumes: volumes.into_iter().map(Into::into).collect(),
                owner,
                plugin_secrets: plugin_secrets.into_iter().map(Into::into).collect(),
            },
        };
        Ok((request, grant))
    }

    /// Pull one image with the request's secret, as
    /// `washlet::image_pull_secret_to_oci_config` does.
    async fn pull(
        &self,
        image: &str,
        policy: v2::ImagePullPolicy,
        secret: &Option<v2::ImagePullSecret>,
    ) -> anyhow::Result<wash_runtime::component_source::LoadedComponent> {
        let mut oci = self.oci.clone();
        if let Some(secret) = secret {
            oci.credentials = Some((secret.username.clone(), secret.password.clone()));
        }
        ComponentSource::Oci {
            image: image.to_string(),
            pull_policy: policy.into(),
        }
        .load(oci)
        .await
    }

    async fn stop(&self, request: v2::WorkloadStopRequest) -> v2::WorkloadStopResponse {
        let workload_id = request.workload_id.clone();
        info!(workload_id, "Stopping workload");
        match self.host.workload_stop(request.into()).await {
            Ok(response) => response.into(),
            Err(e) => {
                error!(workload_id, "failed to stop workload: {e:#}");
                v2::WorkloadStopResponse {
                    workload_status: Some(error_status(&workload_id, format!("{e:#}"))),
                }
            }
        }
    }

    async fn status(&self, request: v2::WorkloadStatusRequest) -> v2::WorkloadStatusResponse {
        let workload_id = request.workload_id.clone();
        debug!(workload_id, "Fetching workload status");
        match self.host.workload_status(request.into()).await {
            Ok(response) => response.into(),
            Err(e) => v2::WorkloadStatusResponse {
                workload_status: Some(error_status(&workload_id, format!("{e:#}"))),
            },
        }
    }
}

fn local_resources(
    wire: Option<v2::LocalResources>,
) -> anyhow::Result<wash_runtime::types::LocalResources> {
    wire.map(TryInto::try_into)
        .transpose()
        .map(Option::unwrap_or_default)
}

/// The answer to a request that could not be carried out at all.
fn refused(id: String, error: String) -> ControlResponse {
    warn!(request.id = id, "refused a control request: {error}");
    ControlResponse {
        id,
        body: None,
        error,
    }
}

fn command_name(request: &ControlRequest) -> &'static str {
    match request.body {
        Some(control_request::Body::Start(_)) => "start",
        Some(control_request::Body::Stop(_)) => "stop",
        Some(control_request::Body::Status(_)) => "status",
        Some(control_request::Body::StatusBatch(_)) => "status_batch",
        Some(control_request::Body::IdentityRenew(_)) => "identity_renew",
        Some(control_request::Body::Issued(_)) => "issued",
        None => "none",
    }
}

fn error_status(workload_id: &str, message: String) -> v2::WorkloadStatus {
    v2::WorkloadStatus {
        workload_id: workload_id.to_string(),
        workload_state: v2::WorkloadState::Error.into(),
        message,
    }
}

/// A start that failed, logged here too: the controller is the only other
/// party that would know why.
fn start_error(workload_id: &str, message: String) -> v2::WorkloadStartResponse {
    error!(workload_id, reason = message, "failed to start workload");
    v2::WorkloadStartResponse {
        workload_status: Some(error_status(workload_id, message)),
    }
}

/// Reads the one W3C header the envelope carries.
struct TraceparentExtractor<'a>(&'a str);

impl Extractor for TraceparentExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        (key == "traceparent").then_some(self.0)
    }

    fn keys(&self) -> Vec<&str> {
        vec!["traceparent"]
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::dev_utils::fake_host::FakeHost;
    use prost::Message as _;

    pub(crate) fn core(host: &FakeHost) -> ControlCore<'_, FakeHost> {
        ControlCore::new(
            host,
            OciConfig {
                insecure: true,
                timeout: Some(std::time::Duration::from_secs(5)),
                ..Default::default()
            },
        )
    }

    pub(crate) fn start_request(id: &str, workload: v2::Workload) -> ControlRequest {
        ControlRequest {
            traceparent: String::new(),
            id: id.into(),
            body: Some(control_request::Body::Start(v2::WorkloadStartRequest {
                workload_id: format!("w-{id}"),
                workload: Some(workload),
            })),
        }
    }

    pub(crate) fn workload(name: &str) -> v2::Workload {
        v2::Workload {
            namespace: "default".into(),
            name: name.into(),
            wit_world: Some(v2::WitWorld {
                components: vec![],
                host_interfaces: vec![v2::WitInterface {
                    namespace: "wasi".into(),
                    package: "http".into(),
                    interfaces: vec!["incoming-handler".into()],
                    version: "0.2.2".into(),
                    config: [("host".to_string(), "app.local".to_string())].into(),
                    name: String::new(),
                }],
            }),
            annotations: [("team".to_string(), "core".to_string())].into(),
            owner: Some(v2::WorkloadOwner {
                kind: "Deployment".into(),
                name: "app".into(),
                uid: "u-1".into(),
            }),
            ..Default::default()
        }
    }

    pub(crate) fn start_status(response: &ControlResponse) -> &v2::WorkloadStatus {
        match &response.body {
            Some(control_response::Body::Start(start)) => start.workload_status.as_ref().unwrap(),
            other => panic!("expected a start response, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn start_carries_every_field_to_the_host_and_echoes_the_id() {
        let host = FakeHost::default();
        let response = core(&host)
            .handle(start_request("r1", workload("app")))
            .await;

        assert_eq!(response.id, "r1");
        let status = start_status(&response);
        assert_eq!(status.workload_id, "w-r1");
        assert_eq!(status.workload_state(), v2::WorkloadState::Running);

        let started = host.last_start();
        assert_eq!(started.workload_id, "w-r1");
        assert_eq!(started.workload.name, "app");
        assert_eq!(started.workload.annotations["team"], "core");
        let interface = &started.workload.host_interfaces[0];
        assert_eq!(interface.package, "http");
        assert_eq!(interface.config.get("host"), Some("app.local"));
        assert_eq!(started.workload.owner.as_ref().unwrap().name(), "app");
    }

    #[tokio::test]
    async fn starts_the_host_refuses_are_reported_not_dropped() {
        let host = FakeHost::default();
        host.fail_with_err.lock().unwrap().insert("bad".into());
        let response = core(&host)
            .handle(start_request("r2", workload("bad")))
            .await;
        let status = start_status(&response);
        assert_eq!(status.workload_state(), v2::WorkloadState::Error);
        assert!(
            status.message.contains("fake start failure"),
            "{}",
            status.message
        );
    }

    #[tokio::test]
    async fn malformed_starts_never_reach_the_host() {
        let host = FakeHost::default();
        let core = core(&host);

        let mut no_workload = start_request("a", workload("x"));
        if let Some(control_request::Body::Start(start)) = &mut no_workload.body {
            start.workload = None;
        }
        let mut no_id = start_request("b", workload("x"));
        if let Some(control_request::Body::Start(start)) = &mut no_id.body {
            start.workload_id.clear();
        }
        let mut with_identity = workload("x");
        with_identity.identity = Some(v2::WorkloadIdentity::default());

        for (request, expected) in [
            (no_workload, "workload is required"),
            (no_id, "workload_id is required"),
            (start_request("c", with_identity), "identity issuer"),
        ] {
            let response = core.handle(request).await;
            let status = start_status(&response);
            assert_eq!(status.workload_state(), v2::WorkloadState::Error);
            assert!(status.message.contains(expected), "{}", status.message);
        }
        assert!(host.started_names().is_empty());
    }

    #[tokio::test]
    async fn an_image_that_cannot_be_pulled_names_its_component() {
        let host = FakeHost::default();
        let mut workload = workload("app");
        workload
            .wit_world
            .as_mut()
            .unwrap()
            .components
            .push(v2::Component {
                name: "api".into(),
                // Nothing listens on port 1, so the pull fails at once.
                image: "127.0.0.1:1/meshx/none:1".into(),
                ..Default::default()
            });
        let response = core(&host).handle(start_request("r3", workload)).await;
        let status = start_status(&response);
        assert_eq!(status.workload_state(), v2::WorkloadState::Error);
        assert!(
            status.message.contains("component 'api'"),
            "{}",
            status.message
        );
        assert!(host.started_names().is_empty());
    }

    #[tokio::test]
    async fn stop_and_status_pass_through() {
        let host = FakeHost::default();
        let core = core(&host);
        let stop = core
            .handle(ControlRequest {
                id: "s".into(),
                body: Some(control_request::Body::Stop(v2::WorkloadStopRequest {
                    workload_id: "w-1".into(),
                })),
                ..Default::default()
            })
            .await;
        assert!(matches!(stop.body, Some(control_response::Body::Stop(_))));
        assert_eq!(host.stopped(), ["w-1"]);

        let status = core
            .handle(ControlRequest {
                id: "q".into(),
                body: Some(control_request::Body::Status(v2::WorkloadStatusRequest {
                    workload_id: "w-404".into(),
                })),
                ..Default::default()
            })
            .await;
        let Some(control_response::Body::Status(status)) = status.body else {
            panic!("expected a status response");
        };
        let status = status.workload_status.unwrap();
        assert_eq!(status.workload_id, "w-404");
        assert_eq!(status.workload_state(), v2::WorkloadState::NotFound);
    }

    #[tokio::test]
    async fn a_request_without_a_body_gets_an_empty_answer() {
        let host = FakeHost::default();
        let response = core(&host)
            .handle(ControlRequest {
                id: "e".into(),
                ..Default::default()
            })
            .await;
        assert_eq!(response.id, "e");
        assert!(response.body.is_none());
        assert_eq!(response.error, "control request has no body");
    }

    /// The bytes a controller generated from the schema puts on the wire:
    /// written out by hand from the field numbers, independent of the structs
    /// above.
    #[test]
    fn envelope_matches_the_cloud_wire_format() {
        let request = ControlRequest {
            traceparent: "tp".into(),
            id: "i".into(),
            body: Some(control_request::Body::Stop(v2::WorkloadStopRequest {
                workload_id: "w".into(),
            })),
        };
        let stop_tag = 4 << 3 | 2;
        // WorkloadStopRequest.workload_id is field 1 in workload_service.proto.
        let expected = [
            0x0a, 2, b't', b'p', // traceparent = 1
            0x12, 1, b'i', // id = 2
            stop_tag, 3, 0x0a, 1, b'w', // stop = 4 { workload_id = 1 }
        ];
        assert_eq!(request.encode_to_vec(), expected);
        assert_eq!(ControlRequest::decode(&expected[..]).unwrap(), request);

        let response = ControlResponse {
            id: "i".into(),
            body: Some(control_response::Body::Stop(
                v2::WorkloadStopResponse::default(),
            )),
            ..Default::default()
        };
        // id = 1, then stop = 3 as an empty message.
        assert_eq!(response.encode_to_vec(), [0x0a, 1, b'i', 3 << 3 | 2, 0]);
    }

    #[test]
    fn concurrent_starts_leave_a_core_free_and_stay_bounded() {
        assert_eq!(starts_for_cores(1), 1);
        assert_eq!(starts_for_cores(2), 1);
        assert_eq!(starts_for_cores(3), 2);
        assert_eq!(starts_for_cores(64), MAX_CONCURRENT_STARTS);
    }

    #[tokio::test]
    async fn starts_queue_behind_the_limit_while_stops_do_not() {
        let host = FakeHost::default();
        let core = core(&host).with_max_concurrent_starts(1);
        let held = core.starts.acquire().await.unwrap();
        // A start waits for the permit...
        let start = core.handle(start_request("q", workload("queued")));
        tokio::pin!(start);
        assert!(futures::poll!(&mut start).is_pending());
        // ...a stop does not.
        core.handle(ControlRequest {
            id: "s".into(),
            body: Some(control_request::Body::Stop(v2::WorkloadStopRequest {
                workload_id: "w-x".into(),
            })),
            ..Default::default()
        })
        .await;
        drop(held);
        assert_eq!(
            start_status(&start.await).workload_state(),
            v2::WorkloadState::Running
        );
    }

    fn request(id: &str, body: control_request::Body) -> ControlRequest {
        ControlRequest {
            id: id.into(),
            body: Some(body),
            ..Default::default()
        }
    }

    fn identity_workload(name: &str) -> v2::Workload {
        let mut workload = workload(name);
        workload.identity = Some(v2::WorkloadIdentity {
            identity_ref: "api".into(),
            scheduling_lease: b"lease".to_vec(),
            scheduling_lease_expires_at: 4_000_000_000,
            ..Default::default()
        });
        workload
    }

    #[tokio::test]
    async fn a_status_batch_answers_in_the_order_asked() {
        let host = FakeHost::default();
        let core = core(&host);
        core.handle(start_request("1", workload("app"))).await;
        let response = core
            .handle(request(
                "b",
                control_request::Body::StatusBatch(v2::WorkloadStatusBatchRequest {
                    workload_ids: vec!["w-404".into(), "w-1".into()],
                }),
            ))
            .await;
        let Some(control_response::Body::StatusBatch(batch)) = response.body else {
            panic!("expected a batch, got {response:?}");
        };
        let entries: Vec<_> = batch
            .workloads
            .iter()
            .map(|s| (s.workload_id.as_str(), s.workload_state()))
            .collect();
        assert_eq!(
            entries,
            [
                ("w-404", v2::WorkloadState::NotFound),
                ("w-1", v2::WorkloadState::Running)
            ]
        );
    }

    #[tokio::test]
    async fn a_malformed_status_batch_is_refused_with_an_error() {
        let host = FakeHost::default();
        let core = core(&host);
        for ids in [
            vec![],
            vec![String::new()],
            vec!["x".repeat(129)],
            (0..129).map(|i| i.to_string()).collect(),
        ] {
            let response = core
                .handle(request(
                    "b",
                    control_request::Body::StatusBatch(v2::WorkloadStatusBatchRequest {
                        workload_ids: ids,
                    }),
                ))
                .await;
            assert!(response.body.is_none());
            assert!(
                response.error.contains("status batch requires"),
                "{}",
                response.error
            );
        }
    }

    fn renew(workload_id: &str) -> control_request::Body {
        control_request::Body::IdentityRenew(v2::WorkloadIdentityRenewRequest {
            workload_id: workload_id.into(),
            scheduling_lease: b"next".to_vec(),
            scheduling_lease_expires_at: 4_000_000_000,
            identity_ref: "api".into(),
            ..Default::default()
        })
    }

    fn renew_error(response: ControlResponse) -> String {
        match response.body {
            Some(control_response::Body::IdentityRenew(renewed)) => renewed.error,
            other => panic!("expected a renewal answer, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn renewal_needs_an_issuer() {
        let host = FakeHost::default();
        let error = renew_error(core(&host).handle(request("r", renew("w-1"))).await);
        assert_eq!(error, identity::NO_ISSUER_TO_RENEW);
    }

    #[tokio::test]
    async fn renewal_replaces_the_lease_on_a_host_with_an_issuer() {
        let host = FakeHost {
            identity_issuer: true,
            ..Default::default()
        };
        let error = renew_error(core(&host).handle(request("r", renew("w-1"))).await);
        assert_eq!(error, "");
        assert_eq!(
            *host.renewed.lock().unwrap(),
            [("w-1".to_string(), Some("api".to_string()))]
        );

        // An expiry that is not a time is refused before the host is asked.
        let mut bad = renew("w-2");
        if let control_request::Body::IdentityRenew(r) = &mut bad {
            r.scheduling_lease_expires_at = -5;
        }
        let error = renew_error(core(&host).handle(request("r", bad)).await);
        assert!(error.contains("out of range"), "{error}");
        assert_eq!(host.renewed.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_granted_identity_reaches_the_host_with_the_start() {
        let host = FakeHost {
            identity_issuer: true,
            ..Default::default()
        };
        let response = core(&host)
            .handle(start_request("i", identity_workload("app")))
            .await;
        assert_eq!(
            start_status(&response).workload_state(),
            v2::WorkloadState::Running
        );
        assert_eq!(
            *host.granted.lock().unwrap(),
            [("w-i".to_string(), Some("api".to_string()))]
        );
    }

    #[tokio::test]
    async fn without_an_issuer_a_grant_is_refused_before_any_pull() {
        let host = FakeHost::default();
        let mut workload = identity_workload("app");
        // An image that could never be pulled: the refusal must come first.
        workload
            .wit_world
            .as_mut()
            .unwrap()
            .components
            .push(v2::Component {
                name: "api".into(),
                image: "127.0.0.1:1/meshx/none:1".into(),
                ..Default::default()
            });
        let response = core(&host).handle(start_request("n", workload)).await;
        let status = start_status(&response);
        assert_eq!(status.workload_state(), v2::WorkloadState::Error);
        assert_eq!(status.message, identity::NO_IDENTITY_ISSUER);
        assert!(host.started_names().is_empty());
    }

    #[test]
    fn new_request_kinds_use_new_field_numbers() {
        let encoded = request(
            "i",
            control_request::Body::StatusBatch(v2::WorkloadStatusBatchRequest {
                workload_ids: vec!["w".into()],
            }),
        )
        .encode_to_vec();
        // id = 2, then status_batch = 6 { workload_ids = 1 }
        assert_eq!(encoded, [0x12, 1, b'i', 6 << 3 | 2, 3, 0x0a, 1, b'w']);

        let refused = ControlResponse {
            id: "i".into(),
            error: "no".into(),
            ..Default::default()
        };
        assert_eq!(
            refused.encode_to_vec(),
            [0x0a, 1, b'i', 15 << 3 | 2, 2, b'n', b'o']
        );
    }
}
