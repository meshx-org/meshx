//! `app` workloads: components a shell runs.
//!
//! Locally the driver publishes, on `meshx dev`'s file server:
//!
//! - each component, at `/apps/<app>/<workload>/<component>.wasm`;
//! - the package's files, at `/apps/<app>/files/`;
//! - a catalog entry, at `/catalog/<app>/<workload>.json`, with the app's
//!   identity, its components and what they import, for a shell to check.

use common::*;
use serde_json::{Value, json};

struct App;

impl Guest for App {
    fn describe() -> Capabilities {
        Capabilities {
            workload_types: vec!["app".into()],
            // A shell mounts an app through its app-component export, so a
            // workload that exports one is an app without saying so.
            accepts_exports: vec!["*/app-component".into()],
            // What a UI may import is its shell's to decide, at install and
            // launch.
            provides: vec!["*".into()],
            metadata_schema: Some(include_str!("../../../schemas/app-metadata.schema.json").into()),
            ..capabilities()
        }
    }

    async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        check_target(&request.context)?;
        let inputs = inputs(&request)?;
        let files_url = required(&inputs.files_url, "filesUrl")?;
        let workload = workload(&request)?;
        let app = &workload.declaration.application;
        let name = &workload.declaration.name;
        let metadata: Value = parse(&workload.metadata, "").map_err(DriverError::InvalidParams)?;
        let spec: Value = parse(&workload.spec, "").map_err(DriverError::InvalidParams)?;

        let mut artifacts = Vec::new();
        let mut components = Vec::new();
        for component in &workload.components {
            let component_name = component.name.clone().unwrap_or_else(|| "service".into());
            let at = format!("/apps/{app}/{name}/{component_name}.wasm");
            artifacts.push(json_artifact(
                "served-image",
                at.clone(),
                &json!({ "image": component.image, "at": at }),
            ));
            components.push(json!({
                "name": component_name,
                "url": format!("{files_url}{at}"),
                "digest": component.digest,
                "imports": component.imports.iter().map(|i| &i.interface).collect::<Vec<_>>(),
                "exports": component.exports.iter().map(|i| &i.interface).collect::<Vec<_>>(),
            }));
        }
        let files = workload.files.as_ref().map(|_| {
            let at = format!("/apps/{app}/files/");
            artifacts.push(json_artifact(
                "served-files",
                at.clone(),
                &json!({ "source": "", "at": at }),
            ));
            format!("{files_url}{at}")
        });
        let entry = json!({
            "application": app,
            "workload": name,
            "label": metadata.get("label"),
            "icon": metadata.get("icon"),
            "accent": metadata.get("accent"),
            "requires": metadata.get("requires"),
            "annotations": spec.get("annotations"),
            "components": components,
            "files": files,
        });
        let at = format!("/catalog/{app}/{name}.json");
        artifacts.push(Artifact {
            kind: "served-content".into(),
            name: at,
            media_type: "application/json".into(),
            content: entry.to_string().into_bytes(),
        });
        Ok(ProvisionResult {
            artifacts,
            ..ready()
        })
    }

    render_only!();
}

common::export!(App with_types_in common);
