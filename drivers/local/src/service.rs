//! `service` workloads, run on `meshx dev`'s host.
//!
//! The workload is handed to the host as written, with its bindings resolved:
//! a `wash-workload` artifact.

use common::*;

pub struct Service;

impl Service {
    pub fn describe() -> TypeCapabilities {
        TypeCapabilities {
            name: "service".into(),
            kind: SubjectKind::Workload,
            // The host serves WASI and its own plugins to every workload.
            provides: vec!["wasi:*".into(), "wasmcloud:*".into()],
            accepts_exports: vec![
                "wasi:http/incoming-handler".into(),
                "wasi:http/handler".into(),
                "wasi:cli/run".into(),
                "wasmcloud:messaging/handler".into(),
            ],
            ..type_capabilities()
        }
    }

    pub async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let workload = workload(&request)?;
        let spec: serde_json::Value =
            parse(&workload.spec, "").map_err(DriverError::InvalidParams)?;
        Ok(ProvisionResult {
            artifacts: vec![json_artifact(
                "wash-workload",
                workload.declaration.name.clone(),
                &spec,
            )],
            ..ready()
        })
    }
}
