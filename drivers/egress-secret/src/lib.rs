//! `egress-secret`: a value a workload sends to an API without ever seeing
//! it. The workload reads a placeholder (`${resources.<name>.placeholder}`);
//! `meshx dev` reads the value from its environment or a file, and its host
//! writes it into requests to the listed destinations only.
//!
//! The placeholder derives from the environment's seed and the resource, so it
//! is unguessable and stays the same across renders.

use common::*;
use serde::Deserialize;
use serde_json::{Value, json};

struct EgressSecret;

// Parsed to check the params; `meshx dev` reads them from the artifact.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Params {
    from_env: Option<String>,
    from_file: Option<String>,
    destinations: Vec<String>,
    #[serde(default)]
    header: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    routes: Vec<String>,
    #[serde(default)]
    placeholder_prefix: Option<String>,
}

impl Guest for EgressSecret {
    fn describe() -> Capabilities {
        Capabilities {
            resource_types: vec!["egress-secret".into()],
            params_schema: json!({
                "type": "object",
                "required": ["destinations"],
                "properties": {
                    "fromEnv": {"type": "string", "minLength": 1},
                    "fromFile": {"type": "string", "minLength": 1},
                    "destinations": {"type": "array", "minItems": 1, "items": {"type": "string"}},
                    "header": {"type": "string"},
                    "query": {"type": "string"},
                    "routes": {"type": "array", "items": {"type": "string"}},
                    "placeholderPrefix": {"type": "string", "pattern": "^[A-Za-z0-9_-]*$"},
                },
                "oneOf": [{"required": ["fromEnv"]}, {"required": ["fromFile"]}],
                "additionalProperties": false,
            })
            .to_string(),
            outputs: vec!["placeholder".into()],
            ..capabilities()
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let inputs = inputs(&request)?;
        let seed = required(&inputs.seed, "seed")?;
        let resource = resource(&request)?;
        let params: Params = parse(&resource.params, "").map_err(DriverError::InvalidParams)?;
        if params.from_env.is_some() == params.from_file.is_some() {
            return Err(DriverError::InvalidParams(vec![Problem {
                field: "".into(),
                message: "give exactly one of `fromEnv` and `fromFile`".into(),
            }]));
        }
        let placeholder = format!(
            "{}wash_ph_{}",
            params.placeholder_prefix.as_deref().unwrap_or(""),
            derived(&[&seed, &resource.declaration.uid], 40)
        );
        let mut content: Value = serde_json::from_str(&resource.params)
            .map_err(|e| DriverError::Failed(e.to_string()))?;
        content["placeholder"] = json!(placeholder);
        Ok(ProvisionResult {
            outputs: vec![Output {
                name: "placeholder".into(),
                value: placeholder,
            }],
            artifacts: vec![json_artifact(
                "egress-secret",
                resource.declaration.uid.clone(),
                &content,
            )],
            ..ready()
        })
    }

    render_only!();
}

common::export!(EgressSecret with_types_in common);
