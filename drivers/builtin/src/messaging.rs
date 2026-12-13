//! `messaging` (at most once per workload): `wasmcloud:messaging`. For
//! `local`, in memory on `meshx dev`'s host, where a message reaches the
//! handlers of the workload that sent it; for `compose`, through a NATS
//! container, across workloads. A handler's subjects are its binding's
//! config.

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
        let artifacts = match target {
            Target::Local => vec![],
            Target::Compose => vec![compose_artifact(NATS, &nats())],
        };
        let bindings = resource
            .consumers
            .iter()
            .map(|c| match c.direction {
                Direction::Imported => binding(c, PACKAGE, &["consumer", "types"], None, vec![]),
                Direction::Exported => {
                    let subjects: Vec<String> = config(c)
                        .get("subjects")
                        .and_then(|s| serde_json::from_value(s.clone()).ok())
                        .unwrap_or_default();
                    binding(
                        c,
                        PACKAGE,
                        &["handler", "types"],
                        None,
                        handler_config(&subjects),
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

/// The package bound. Its bindings are unnamed: wash-runtime serves a
/// handler's subscriptions only through its plain messaging plugin, which
/// takes one unnamed entry, so a workload binds one `messaging` resource. The
/// host picks the backend; a binding can't name its server.
const PACKAGE: &str = "wasmcloud:messaging";

/// A handler binding's config: the subjects it subscribes to.
fn handler_config(subjects: &[String]) -> Vec<(String, String)> {
    vec![("subscriptions".into(), subjects.join(","))]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handler_subscribes_to_its_subjects_and_names_no_backend() {
        let config = handler_config(&["orders.*".into(), "jobs".into()]);
        assert_eq!(config, [("subscriptions".into(), "orders.*,jobs".into())]);
    }
}
