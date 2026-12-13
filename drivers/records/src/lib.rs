//! `records`: tables a workload claims and queries through `meshx:query`.
//!
//! Locally each resource is a SQLite database under `meshx dev`'s records
//! root, which meshx's query store serves. The tables a workload claims are
//! made when it starts; the data stays between sessions.

use common::*;
use serde_json::json;

struct Records;

impl Guest for Records {
    fn describe() -> Capabilities {
        Capabilities {
            resource_types: vec!["records".into()],
            provides: vec![
                "meshx:query/schema".into(),
                "meshx:query/store".into(),
                "meshx:query/requirements".into(),
            ],
            params_schema: json!({"type": "object", "additionalProperties": false}).to_string(),
            ..capabilities()
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let inputs = inputs(&request)?;
        let root = required(&inputs.records_root, "recordsRoot")?;
        let resource = resource(&request)?;
        let database_url = format!("sqlite://{root}/{}.db", safe(&resource.declaration.uid));
        let bindings = resource
            .consumers
            .iter()
            .map(|c| {
                binding(
                    c,
                    "meshx:query@0.2.0",
                    &["schema", "store", "requirements"],
                    Some(c.label.clone()),
                    vec![
                        ("engine".into(), "sqlite".into()),
                        ("database_url".into(), database_url.clone()),
                        // A SQLite database has one schema.
                        ("schema".into(), "main".into()),
                    ],
                )
            })
            .collect();
        Ok(ProvisionResult {
            bindings,
            ..ready()
        })
    }

    render_only!();
}

common::export!(Records with_types_in common);
