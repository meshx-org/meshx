//! `messaging` (at most once): `wasmcloud:messaging`, in memory on
//! `meshx dev`'s host. A handler's subjects are its binding's config.

use common::*;
use serde_json::json;

struct Messaging;

impl Guest for Messaging {
    fn describe() -> Capabilities {
        Capabilities {
            resource_types: vec!["messaging".into()],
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
            ..capabilities()
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let resource = resource(&request)?;
        let bindings = resource
            .consumers
            .iter()
            .map(|c| match c.direction {
                Direction::Imported => binding(
                    c,
                    "wasmcloud:messaging",
                    &["consumer", "types"],
                    Some(c.label.clone()),
                    vec![("backend".into(), "in-memory".into())],
                ),
                Direction::Exported => {
                    let subjects: Vec<String> = config(c)
                        .get("subjects")
                        .and_then(|s| serde_json::from_value(s.clone()).ok())
                        .unwrap_or_default();
                    binding(
                        c,
                        "wasmcloud:messaging",
                        &["handler", "types"],
                        Some(c.label.clone()),
                        vec![
                            ("backend".into(), "in-memory".into()),
                            ("subscriptions".into(), subjects.join(",")),
                        ],
                    )
                }
            })
            .collect();
        Ok(ProvisionResult {
            bindings,
            ..ready()
        })
    }

    render_only!();
}

common::export!(Messaging with_types_in common);
