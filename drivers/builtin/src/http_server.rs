//! `http-server`: HTTP requests delivered to a workload's
//! `wasi:http/incoming-handler`.
//!
//! Locally a server is reached at `<app>.localhost`, or `<id>.localhost` when
//! packages share it, on `meshx dev`'s address; the host routes requests by
//! that name. A second server in one app needs `params.host` of its own.

use common::*;
use serde::Deserialize;
use serde_json::json;

pub struct HttpServer;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Params {
    paths: Vec<String>,
    methods: Vec<String>,
    host: Option<String>,
}

impl HttpServer {
    pub fn describe() -> TypeCapabilities {
        TypeCapabilities {
            name: "http-server".into(),
            kind: SubjectKind::Resource,
            accepts_exports: vec![
                "wasi:http/incoming-handler".into(),
                "wasi:http/handler".into(),
            ],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "paths": {"type": "array", "items": {"type": "string", "pattern": "^/"}},
                    "methods": {"type": "array", "items": {"type": "string"}},
                    "host": {"type": "string"},
                },
                "additionalProperties": false,
            })
            .to_string(),
            outputs: vec!["url".into(), "host".into()],
            ..type_capabilities()
        }
    }

    pub async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let inputs = inputs(&request)?;
        let address = required(&inputs.address, "address")?;
        let scheme = inputs.scheme.clone().unwrap_or_else(|| "http".into());
        let resource = resource(&request)?;
        let params: Params = parse(&resource.params, "").map_err(DriverError::InvalidParams)?;

        let host = params
            .host
            .clone()
            .unwrap_or_else(|| format!("{}.localhost", host_label(&resource.declaration.uid)));
        let port = address.rsplit_once(':').map(|(_, port)| port);
        let url = match port {
            Some(port) => format!("{scheme}://{host}:{port}"),
            None => format!("{scheme}://{host}"),
        };

        let bindings = resource
            .consumers
            .iter()
            .filter(|c| matches!(c.direction, Direction::Exported))
            .map(|c| {
                binding(
                    c,
                    "wasi:http",
                    &["incoming-handler"],
                    None,
                    vec![("host".into(), host.clone())],
                )
            })
            .collect();
        let mut messages = Vec::new();
        if !params.paths.is_empty() || !params.methods.is_empty() {
            messages.push(info(format!(
                "every path and method on {host} reaches the workload: `paths` and \
                 `methods` aren't enforced by meshx's runtime"
            )));
        }
        Ok(ProvisionResult {
            outputs: vec![
                Output {
                    name: "url".into(),
                    value: url,
                },
                Output {
                    name: "host".into(),
                    value: host,
                },
            ],
            bindings,
            messages,
            ..ready()
        })
    }
}

/// The DNS label a server is named by: its application (`<app>/<name>`), or
/// the `id` of a shared one (`shared/<type>/<class>/<id>`). It depends only
/// on the declaration, so it stays the same as consumers come and go.
fn host_label(uid: &str) -> String {
    let name = match uid.strip_prefix("shared/") {
        Some(rest) => rest.rsplit('/').next().unwrap_or(rest),
        None => uid.split('/').next().unwrap_or(uid),
    };
    let label: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let label = label.trim_matches('-');
    if label.is_empty() {
        "app".into()
    } else {
        label.chars().take(63).collect()
    }
}
