//! The adapter side of a **component** exporting
//! `meshx:query/provider` is how an external system joins the store.
//!
//! An adapter is a guest like any other — sandboxed, reaching its upstream
//! through the egress broker, holding the upstream's credentials in its own
//! binding config — so the platform never learns the upstream's protocol and a
//! tenant can write one. It is instantiated **per call**, exactly as the
//! messaging plugin instantiates a handler per message: `describe` once at
//! `on_workload_resolved`, `query` once per guest query (virtual mode) or per
//! page of a sync pass (stored mode).
//!
//! Stored mode is not the host's business: a syncer *service* in the adapter's
//! workload calls the same export and writes with `upsert`; a webhook the
//! adapter receives is published on `wasmcloud:messaging` for that service.

use std::sync::Arc;

use anyhow::anyhow;
use wash_runtime::engine::ctx::SharedCtx;
use wash_runtime::engine::workload::ResolvedWorkload;

use super::backend::provider::{Provided, Provider};
use super::bindings::meshx::query::store::{Query, QueryResult, StoreError};

pub mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: ["../../wit/query", "../../wit/query-host"],
        world: "meshx:query-host/adapter",
        imports: { default: async | trappable },
        exports: { default: async },
        with: {
            "meshx:query/schema": crate::bindings::meshx::query::schema,
            "meshx:query/store": crate::bindings::meshx::query::store,
        },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

/// A provider backed by a component's `meshx:query/provider` export.
pub struct ComponentProvider {
    label: String,
    workload: ResolvedWorkload,
    component_id: String,
    pre: bindings::AdapterPre<SharedCtx>,
}

impl ComponentProvider {
    /// Prepare the adapter for per-call instantiation. Fails if the component
    /// does not export `meshx:query/provider` — which is also how the plugin
    /// tells an adapter from a consumer, since a workload's host interfaces
    /// apply to every item in it.
    pub async fn new(
        label: &str,
        workload: &ResolvedWorkload,
        component_id: &str,
    ) -> anyhow::Result<Self> {
        let pre = bindings::AdapterPre::new(workload.instantiate_pre(component_id).await?)
            .map_err(|e| anyhow!("component does not export meshx:query/provider: {e}"))?;
        Ok(Self {
            label: label.to_string(),
            workload: workload.clone(),
            component_id: component_id.to_string(),
            pre,
        })
    }

    async fn instantiate(
        &self,
    ) -> anyhow::Result<(wash_runtime::wasmtime::Store<SharedCtx>, bindings::Adapter)> {
        let mut store = self.workload.new_store(&self.component_id).await?;
        let instance = self
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| anyhow!("instantiate adapter: {e}"))?;
        Ok((store, instance))
    }
}

fn unavailable(e: anyhow::Error) -> StoreError {
    // The adapter's failure is reported as the source's, never with the
    // component's name: a guest cannot tell an adapter from an engine.
    StoreError::Unavailable(format!("source unavailable: {e:#}"))
}

#[async_trait::async_trait]
impl Provider for ComponentProvider {
    fn label(&self) -> &str {
        &self.label
    }

    // The provider's exports are async: the adapter awaits
    // its upstream inside them, so they are called under `run_concurrent`.
    async fn describe(&self) -> anyhow::Result<Vec<Provided>> {
        let (mut store, instance) = self.instantiate().await?;
        store
            .run_concurrent(async |accessor| {
                instance
                    .meshx_query_provider()
                    .call_describe(accessor)
                    .await
            })
            .await
            .and_then(|r| r)
            .map_err(|e| anyhow!("provider.describe() trapped: {e}"))
    }

    async fn query(&self, q: &Query) -> Result<QueryResult, StoreError> {
        let (mut store, instance) = self.instantiate().await.map_err(unavailable)?;
        let q = q.clone();
        store
            .run_concurrent(async |accessor| {
                instance
                    .meshx_query_provider()
                    .call_query(accessor, q)
                    .await
            })
            .await
            .and_then(|r| r)
            .map_err(|e| unavailable(anyhow!("provider.query() trapped: {e}")))?
    }
}

/// Keep the trait object shape one place.
pub type SharedProvider = Arc<dyn Provider>;
