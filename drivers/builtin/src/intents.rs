//! `intents`: the shell's intent router. Filters are each binding's config;
//! the router delivers an intent to the export the binding names.
//!
//! Each export that binds the resource is an `intent-routes` artifact, which
//! `meshx dev` installs in its app registry.

use common::*;
use serde_json::json;

pub struct Intents;

impl Intents {
    pub fn describe() -> TypeCapabilities {
        TypeCapabilities {
            name: "intents".into(),
            kind: SubjectKind::Resource,
            accepts_exports: vec!["*/app-component".into()],
            binding_config_schema: Some(
                json!({
                    "type": "object",
                    "properties": {
                        "filters": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["action"],
                                "properties": {
                                    "action": {"type": "string"},
                                    "uri": {"type": "string"},
                                    "mimeType": {"type": "string"},
                                    "categories": {"type": "array", "items": {"type": "string"}},
                                },
                                "additionalProperties": false,
                            },
                        },
                    },
                    "additionalProperties": false,
                })
                .to_string(),
            ),
            ..type_capabilities()
        }
    }

    pub async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let resource = resource(&request)?;
        let artifacts = resource
            .consumers
            .iter()
            .filter(|c| matches!(c.direction, Direction::Exported))
            .map(|c| {
                json_artifact(
                    "intent-routes",
                    format!("{}/{}/{}", c.application, c.workload, c.label),
                    &json!({
                        "app": c.application,
                        "workload": c.workload,
                        "export": c.label,
                        "filters": config(c).get("filters").cloned().unwrap_or(json!([])),
                    }),
                )
            })
            .collect();
        Ok(ProvisionResult {
            artifacts,
            ..ready()
        })
    }
}
