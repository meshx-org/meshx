//! meshx's built-in driver: one component for every type meshx ships, for the
//! `local` target that `meshx dev` runs and the `compose` target. Each type is
//! a module; this dispatches on the subject's type, and a module branches on
//! the target only where the targets differ.

use common::*;

mod app;
mod blobstore;
mod egress_secret;
mod http_client;
mod http_server;
mod intents;
mod messaging;
mod records;
mod service;

struct Local;

impl Guest for Local {
    fn describe() -> Capabilities {
        capabilities(vec![
            service::Service::describe(),
            app::App::describe(),
            intents::Intents::describe(),
            http_server::HttpServer::describe(),
            http_client::HttpClient::describe(),
            blobstore::Blobstore::describe(),
            messaging::Messaging::describe(),
            egress_secret::EgressSecret::describe(),
            records::Records::describe(),
        ])
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        let (kind, name) = match &request.subject {
            Subject::Resource(r) => (SubjectKind::Resource, r.declaration.type_.clone()),
            Subject::Workload(w) => (SubjectKind::Workload, w.declaration.type_.clone()),
        };
        match (kind, name.as_str()) {
            (SubjectKind::Workload, "service") => service::Service::provision(request).await,
            (SubjectKind::Workload, "app") => app::App::provision(request).await,
            (SubjectKind::Resource, "intents") => intents::Intents::provision(request).await,
            (SubjectKind::Resource, "http-server") => {
                http_server::HttpServer::provision(request).await
            }
            (SubjectKind::Resource, "http-client") => {
                http_client::HttpClient::provision(request).await
            }
            (SubjectKind::Resource, "blobstore") => blobstore::Blobstore::provision(request).await,
            (SubjectKind::Resource, "messaging") => messaging::Messaging::provision(request).await,
            (SubjectKind::Resource, "egress-secret") => {
                egress_secret::EgressSecret::provision(request).await
            }
            (SubjectKind::Resource, "records") => records::Records::provision(request).await,
            _ => Err(DriverError::Failed(format!(
                "this driver doesn't provision {kind:?} type `{name}`"
            ))),
        }
    }

    // Local drivers only render: they create nothing to remove or check.
    async fn deprovision(_: DeprovisionRequest) -> Result<DeprovisionResult, DriverError> {
        deprovisioned()
    }

    async fn health(_: HealthRequest) -> Result<HealthState, DriverError> {
        Ok(HealthState::Unknown)
    }
}

common::export!(Local with_types_in common);
