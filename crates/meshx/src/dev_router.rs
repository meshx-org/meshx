//! The `meshx dev` HTTP router: upstream's Host-header [`DynamicRouter`], plus
//! the egress secrets each dev workload may send.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use wash_runtime::engine::workload::ResolvedWorkload;
use wash_runtime::host::allowed_hosts::AllowedHost;
use wash_runtime::host::egress_credential::{EgressCaller, EgressSecret, SecretUse};
use wash_runtime::host::egress_sigv4::SigV4Secret;
use wash_runtime::host::http::{BrokeredCall, DynamicRouter, IngressRoute, RouteError, Router};
use wasmtime_wasi_http::{RequestOptions, WasiBody};

/// Routes like [`DynamicRouter`] and answers [`Router::egress_secrets`] from
/// the secrets bound to each workload. Clones share state, so `meshx dev`
/// keeps one to bind secrets while the ingress owns another.
#[derive(Clone, Default)]
pub(crate) struct DevRouter {
    inner: Arc<DynamicRouter>,
    secrets: Arc<RwLock<HashMap<String, Arc<[EgressSecret]>>>>,
}

impl DevRouter {
    /// Bind `secrets` to `workload_id` before it starts. They are dropped when
    /// the workload unbinds.
    pub(crate) fn bind_secrets(&self, workload_id: &str, secrets: Vec<EgressSecret>) {
        let mut lock = self.secrets.write().unwrap_or_else(PoisonError::into_inner);
        if secrets.is_empty() {
            lock.remove(workload_id);
        } else {
            lock.insert(workload_id.to_string(), secrets.into());
        }
    }

    /// Drop a workload's secrets, e.g. when its start failed.
    pub(crate) fn unbind_secrets(&self, workload_id: &str) {
        self.secrets
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(workload_id);
    }
}

#[async_trait::async_trait]
impl Router for DevRouter {
    async fn on_workload_resolved(
        &self,
        resolved_handle: &ResolvedWorkload,
        component_id: &str,
    ) -> anyhow::Result<()> {
        self.inner
            .on_workload_resolved(resolved_handle, component_id)
            .await
    }

    async fn on_workload_unbind(&self, workload_id: &str) -> anyhow::Result<()> {
        self.unbind_secrets(workload_id);
        self.inner.on_workload_unbind(workload_id).await
    }

    async fn on_service_http_resolved(
        &self,
        workload_id: &str,
        routes: &[IngressRoute],
    ) -> anyhow::Result<()> {
        self.inner
            .on_service_http_resolved(workload_id, routes)
            .await
    }

    fn allow_outgoing_request(
        &self,
        workload_id: &str,
        request: &hyper::Request<WasiBody>,
        options: Option<RequestOptions>,
        allowed_hosts: &[AllowedHost],
    ) -> anyhow::Result<()> {
        self.inner
            .allow_outgoing_request(workload_id, request, options, allowed_hosts)
    }

    fn allow_brokered_request(
        &self,
        caller: EgressCaller<'_>,
        call: BrokeredCall<'_>,
        request: &hyper::Request<WasiBody>,
    ) -> anyhow::Result<()> {
        self.inner.allow_brokered_request(caller, call, request)
    }

    /// Every component of a dev workload may send its workload's secrets: they
    /// are scoped by destination and route, not by component.
    fn egress_secrets(
        &self,
        workload_id: &str,
        _component_id: Option<&str>,
    ) -> anyhow::Result<Arc<[EgressSecret]>> {
        Ok(self
            .secrets
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(workload_id)
            .cloned()
            .unwrap_or_else(|| Arc::from([])))
    }

    fn egress_signers(
        &self,
        workload_id: &str,
        component_id: Option<&str>,
    ) -> anyhow::Result<Arc<[SigV4Secret]>> {
        self.inner.egress_signers(workload_id, component_id)
    }

    fn on_secret_use(&self, event: &SecretUse<'_>) {
        self.inner.on_secret_use(event)
    }

    fn route_incoming_request(
        &self,
        req: &hyper::Request<hyper::body::Incoming>,
    ) -> Result<String, RouteError> {
        self.inner.route_incoming_request(req)
    }

    fn route_local_egress(
        &self,
        uri: &hyper::Uri,
        can_serve: &mut dyn FnMut(&str) -> bool,
    ) -> Option<String> {
        self.inner.route_local_egress(uri, can_serve)
    }
}
