//! Echoes a resource's params back as its `params` output.
//!
//! Some params make it misbehave, for the runner's limits:
//! `"loop"` never returns, `"grow"` allocates without end, and `"chatty"`
//! logs more messages than the runner keeps.

wit_bindgen::generate!({
    path: "../../../../wit/driver",
    world: "meshx:driver/render-driver",
    generate_all,
});

use exports::meshx::driver::driver::Guest;
use meshx::driver::types::*;
use wasi::logging::logging::{Level, log};

struct Echo;

impl Guest for Echo {
    fn describe() -> Capabilities {
        Capabilities {
            types: vec![TypeCapabilities {
                name: "echo".into(),
                kind: SubjectKind::Resource,
                accepts_exports: vec![],
                provides: vec![],
                params_schema: "{}".into(),
                metadata_schema: None,
                binding_config_schema: None,
                outputs: vec!["params".into()],
                transactions: None,
            }],
            targets: vec!["local".into()],
            inputs_schema: "{}".into(),
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        let Subject::Resource(resource) = request.subject else {
            return Err(DriverError::Failed("echo provisions resources only".into()));
        };
        match resource.params.as_str() {
            "\"loop\"" => loop {
                core::hint::black_box(());
            },
            "\"grow\"" => {
                let mut hoard: Vec<Vec<u8>> = Vec::new();
                loop {
                    hoard.push(vec![1; 1 << 20]);
                    core::hint::black_box(&hoard);
                }
            }
            "\"chatty\"" => {
                for n in 0..2_000 {
                    log(Level::Debug, "echo", &format!("message {n}"));
                }
            }
            _ => {}
        }
        log(Level::Info, "echo", &format!("provisioning {}", resource.declaration.uid));
        Ok(ProvisionResult {
            status: Status::Ready,
            outputs: vec![Output {
                name: "params".into(),
                value: resource.params,
            }],
            bindings: vec![],
            artifacts: vec![],
            secrets: vec![],
            state: Some(format!("{{\"seen\":\"{}\"}}", resource.declaration.uid)),
            shared: vec![],
            messages: vec![],
        })
    }

    async fn deprovision(_: DeprovisionRequest) -> Result<DeprovisionResult, DriverError> {
        Ok(DeprovisionResult {
            status: Status::Ready,
            messages: vec![],
        })
    }

    async fn health(_: HealthRequest) -> Result<HealthState, DriverError> {
        Ok(HealthState::Unknown)
    }
}

export!(Echo);
