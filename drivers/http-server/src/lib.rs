//! `http-server`: HTTP requests delivered to a workload's
//! `wasi:http/incoming-handler`.
//!
//! Locally each server gets its own host name, `<app>.localhost`, on
//! `meshx dev`'s address; the host routes requests by it.

use common::*;
use serde::Deserialize;
use serde_json::json;

struct HttpServer;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Params {
    paths: Vec<String>,
    methods: Vec<String>,
    host: Option<String>,
}

impl Guest for HttpServer {
    fn describe() -> Capabilities {
        Capabilities {
            resource_types: vec!["http-server".into()],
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
            ..capabilities()
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let inputs = inputs(&request)?;
        let address = required(&inputs.address, "address")?;
        let scheme = inputs.scheme.clone().unwrap_or_else(|| "http".into());
        let resource = resource(&request)?;
        let params: Params = parse(&resource.params, "").map_err(DriverError::InvalidParams)?;

        let mut applications: Vec<&str> = resource
            .consumers
            .iter()
            .map(|c| c.application.as_str())
            .collect();
        applications.sort_unstable();
        let host = params
            .host
            .clone()
            .unwrap_or_else(|| match applications.first() {
                Some(app) => format!("{app}.localhost"),
                None => format!("{}.localhost", safe(&resource.declaration.uid)),
            });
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
                "locally every path and method on {host} reaches the workload"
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

    render_only!();
}

common::export!(HttpServer with_types_in common);
