//! `http-client`: something a workload calls over HTTP, at `params.url`.
//!
//! Locally the host serves `wasi:http` to every workload, so there is nothing
//! to bind; the driver passes the URL on as its output. A binding may narrow
//! what an app reaches with `paths` and `methods`, which the app's catalog
//! entry carries to the shell.

use common::*;
use serde::Deserialize;
use serde_json::json;

pub struct HttpClient;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    url: String,
}

impl HttpClient {
    pub fn describe() -> TypeCapabilities {
        TypeCapabilities {
            name: "http-client".into(),
            kind: SubjectKind::Resource,
            provides: vec![
                "wasi:http/outgoing-handler".into(),
                "wasi:http/client".into(),
                "wasi:http/types".into(),
            ],
            params_schema: json!({
                "type": "object",
                "required": ["url"],
                "properties": {"url": {"type": "string", "minLength": 1}},
                "additionalProperties": false,
            })
            .to_string(),
            binding_config_schema: Some(
                json!({
                    "type": "object",
                    "properties": {
                        "paths": {"type": "array", "items": {"type": "string", "minLength": 1}},
                        "methods": {"type": "array", "items": {"type": "string", "minLength": 1}},
                    },
                    "additionalProperties": false,
                })
                .to_string(),
            ),
            outputs: vec!["url".into()],
            ..type_capabilities()
        }
    }

    pub async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let resource = resource(&request)?;
        let params: Params = parse(&resource.params, "").map_err(DriverError::InvalidParams)?;
        Ok(ProvisionResult {
            outputs: vec![Output {
                name: "url".into(),
                value: params.url,
            }],
            ..ready()
        })
    }
}
