//! `messaging` (at most once): `wasmcloud:messaging`. For `local`, in memory
//! on `meshx dev`'s host; for `compose`, through a NATS container. A
//! handler's subjects are its binding's config.

use common::*;
use serde_json::json;

pub struct Messaging;

impl Messaging {
    pub fn describe() -> TypeCapabilities {
        TypeCapabilities {
            name: "messaging".into(),
            kind: SubjectKind::Resource,
            provides: vec!["wasmcloud:messaging/*".into()],
            accepts_exports: vec!["wasmcloud:messaging/handler".into()],
            params_schema: json!({"type": "object", "additionalProperties": false}).to_string(),
            binding_config_schema: Some(
                json!({
                    "type": "object",
                    "properties": {
                        "subjects": {"type": "array", "items": {"type": "string", "minLength": 1}},
                    },
                    "additionalProperties": false,
                })
                .to_string(),
            ),
            ..type_capabilities()
        }
    }

    pub async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        let target = target(&request.context)?;
        let resource = resource(&request)?;
        let (backend, artifacts): (Vec<(String, String)>, _) = match target {
            Target::Local => (vec![("backend".into(), "in-memory".into())], vec![]),
            Target::Compose => (
                vec![
                    ("backend".into(), "nats".into()),
                    ("servers".into(), format!("nats://{NATS}:4222")),
                ],
                vec![compose_artifact(NATS, &nats())],
            ),
        };
        let bindings = resource
            .consumers
            .iter()
            .map(|c| match c.direction {
                Direction::Imported => binding(
                    c,
                    "wasmcloud:messaging",
                    &["consumer", "types"],
                    Some(c.label.clone()),
                    backend.clone(),
                ),
                Direction::Exported => {
                    let subjects: Vec<String> = config(c)
                        .get("subjects")
                        .and_then(|s| serde_json::from_value(s.clone()).ok())
                        .unwrap_or_default();
                    let mut config = backend.clone();
                    config.push(("subscriptions".into(), subjects.join(",")));
                    binding(
                        c,
                        "wasmcloud:messaging",
                        &["handler", "types"],
                        Some(c.label.clone()),
                        config,
                    )
                }
            })
            .collect();
        Ok(ProvisionResult {
            bindings,
            artifacts,
            ..ready()
        })
    }
}

/// The NATS service's name in the Compose project.
const NATS: &str = "nats";

/// The NATS service every `messaging` resource of a Compose project shares.
fn nats() -> serde_json::Value {
    json!({
        "services": {
            NATS: {
                "image": "docker.io/library/nats:2-alpine",
                "command": ["-m", "8222"],
                "healthcheck": {
                    "test": ["CMD", "wget", "-q", "--spider", "http://localhost:8222/healthz"],
                    "interval": "2s",
                    "timeout": "5s",
                    "retries": 30,
                },
            },
        },
    })
}
