//! `blobstore`: `wasi:blobstore`, kept on disk under `meshx dev`'s blobstore
//! root, one directory per resource.

use common::*;
use serde_json::json;

struct Blobstore;

impl Guest for Blobstore {
    fn describe() -> Capabilities {
        Capabilities {
            resource_types: vec!["blobstore".into()],
            provides: vec!["wasi:blobstore/*".into()],
            params_schema: json!({"type": "object", "additionalProperties": false}).to_string(),
            ..capabilities()
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let inputs = inputs(&request)?;
        let root = required(&inputs.blobstore_root, "blobstoreRoot")?;
        let resource = resource(&request)?;
        let root = format!("{root}/{}", safe(&resource.declaration.uid));
        let bindings = resource
            .consumers
            .iter()
            .filter(|c| matches!(c.direction, Direction::Imported))
            .map(|c| {
                binding(
                    c,
                    "wasi:blobstore",
                    &["blobstore", "container", "types"],
                    Some(c.label.clone()),
                    vec![
                        ("backend".into(), "filesystem".into()),
                        ("root".into(), root.clone()),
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

common::export!(Blobstore with_types_in common);
