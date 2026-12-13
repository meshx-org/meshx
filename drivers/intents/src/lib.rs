//! `intents`: the shell's intent router. Filters are each binding's config;
//! the router delivers an intent to the export the binding names.
//!
//! Locally the routes are a catalog entry on `meshx dev`'s file server, at
//! `/catalog/intents/<resource>.json`.

use common::*;
use serde_json::json;

struct Intents;

impl Guest for Intents {
    fn describe() -> Capabilities {
        Capabilities {
            resource_types: vec!["intents".into()],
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
            ..capabilities()
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let resource = resource(&request)?;
        let handlers: Vec<_> = resource
            .consumers
            .iter()
            .filter(|c| matches!(c.direction, Direction::Exported))
            .map(|c| {
                json!({
                    "application": c.application,
                    "workload": c.workload,
                    "export": c.label,
                    "filters": config(c).get("filters").cloned().unwrap_or(json!([])),
                })
            })
            .collect();
        let at = format!("/catalog/intents/{}.json", safe(&resource.declaration.uid));
        Ok(ProvisionResult {
            artifacts: vec![Artifact {
                kind: "served-content".into(),
                name: at,
                media_type: "application/json".into(),
                content: json!({ "handlers": handlers }).to_string().into_bytes(),
            }],
            ..ready()
        })
    }

    render_only!();
}

common::export!(Intents with_types_in common);
