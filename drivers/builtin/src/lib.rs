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

/// Every type this driver serves, by its module's type: `describe` lists
/// them and `provision` dispatches on them, so a type is added in one place.
macro_rules! types {
    ($($ty:path),* $(,)?) => {
        fn describe_types() -> Vec<TypeCapabilities> {
            vec![$(<$ty>::describe()),*]
        }

        async fn provision_type(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
            let (kind, name) = match &request.subject {
                Subject::Resource(r) => (SubjectKind::Resource, r.declaration.type_.clone()),
                Subject::Workload(w) => (SubjectKind::Workload, w.declaration.type_.clone()),
            };
            $(
                let ty = <$ty>::describe();
                if ty.kind == kind && ty.name == name {
                    return <$ty>::provision(request).await;
                }
            )*
            Err(DriverError::Failed(format!(
                "this driver doesn't provision {kind:?} type `{name}`"
            )))
        }
    };
}

types![
    service::Service,
    app::App,
    intents::Intents,
    http_server::HttpServer,
    http_client::HttpClient,
    blobstore::Blobstore,
    messaging::Messaging,
    egress_secret::EgressSecret,
    records::Records,
];

struct Builtin;

impl Guest for Builtin {
    fn describe() -> Capabilities {
        capabilities(describe_types())
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        provision_type(request).await
    }

    // It only renders: it creates nothing to remove or check.
    async fn deprovision(_: DeprovisionRequest) -> Result<DeprovisionResult, DriverError> {
        deprovisioned()
    }

    async fn health(_: HealthRequest) -> Result<HealthState, DriverError> {
        Ok(HealthState::Unknown)
    }
}

common::export!(Builtin with_types_in common);
