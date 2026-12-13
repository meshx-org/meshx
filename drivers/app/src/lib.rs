//! `app` workloads: components a shell runs.
//!
//! Locally the driver publishes, on `meshx dev`'s file server:
//!
//! - each component, at `/apps/<app>/<workload>/<component>.wasm`;
//! - the package's files, at `/apps/<app>/files/`;
//!
//! and returns the workload's `catalog-entry`, which `meshx dev` installs in
//! its app registry: the app's identity, the handler with its renderer (the
//! first component's URL), what its components import, and the endpoints its
//! `http-client` resources grant.

use common::*;
use serde_json::{Map, Value, json};

/// The workload annotation that names the handler's layout.
const LAYOUT: &str = "app.meshx.co/layout";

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
        let mut renderer = None;
        let mut imports = Vec::new();
        for component in &workload.components {
            let component_name = component.name.clone().unwrap_or_else(|| name.clone());
            let at = format!("/apps/{app}/{name}/{component_name}.wasm");
            artifacts.push(json_artifact(
                "served-image",
                at.clone(),
                &json!({ "image": component.image, "at": at }),
            ));
            renderer.get_or_insert_with(|| format!("{files_url}{at}"));
            for import in &component.imports {
                let mut entry = Map::new();
                entry.insert("component".into(), json!(component_name));
                entry.insert("interface".into(), json!(import.interface));
                if let Some(label) = &import.label {
                    entry.insert("label".into(), json!(label));
                }
                imports.push(Value::Object(entry));
            }
        }
        let Some(renderer) = renderer else {
            return Err(DriverError::UnsupportedComponent(format!(
                "app workload `{name}` has no component to render"
            )));
        };
        if workload.files.is_some() {
            let at = format!("/apps/{app}/files/");
            artifacts.push(json_artifact(
                "served-files",
                at.clone(),
                &json!({ "source": "", "at": at }),
            ));
        }

        let mut handler = Map::new();
        handler.insert("workload".into(), json!(name));
        handler.insert("kind".into(), json!(handler_kind(workload)));
        if let Some(layout) = spec.pointer("/annotations").and_then(|a| a.get(LAYOUT)) {
            handler.insert("layout".into(), layout.clone());
        }
        handler.insert(
            "renderer".into(),
            json!({ "type": "wasm", "ref": renderer }),
        );
        artifacts.push(json_artifact(
            "catalog-entry",
            "catalog-entry",
            &json!({
                "app": app_entry(app, &metadata),
                "handler": handler,
                "imports": imports,
                "endpoints": endpoints(workload),
            }),
        ));
        Ok(ProvisionResult {
            artifacts,
            ..ready()
        })
    }

    render_only!();
}

/// The `app` object of the catalog entry. The metadata schema has already
/// checked the fields.
fn app_entry(app: &str, metadata: &Value) -> Value {
    let field = |name: &str| metadata.get(name).and_then(Value::as_str);
    let mut entry = Map::new();
    entry.insert("name".into(), json!(app));
    entry.insert("label".into(), json!(field("label").unwrap_or(app)));
    let icon = field("icon").unwrap_or("app-window");
    // A path into the package's files, or an icon name.
    let kind = if icon.starts_with("assets/") {
        "asset"
    } else {
        "icon"
    };
    entry.insert("icon".into(), json!({ "type": kind, "value": icon }));
    if let Some(accent) = field("accent") {
        entry.insert("accent".into(), json!(accent));
    }
    if let Some(version) = field("version") {
        entry.insert("version".into(), json!(version));
    }
    Value::Object(entry)
}

/// `activity` for an `app-component` export, else `provider` for a
/// `provider` export, else `service`.
fn handler_kind(workload: &WorkloadRequest) -> &'static str {
    let exports = || {
        workload
            .components
            .iter()
            .flat_map(|c| &c.exports)
            .map(|e| interface_name(&e.interface))
    };
    if exports().any(|name| name == "app-component") {
        "activity"
    } else if exports().any(|name| name == "provider") {
        "provider"
    } else {
        "service"
    }
}

/// `app-component` from `meshx:app/app-component@0.1.0`.
fn interface_name(interface: &str) -> &str {
    let path = interface.split_once('/').map_or(interface, |(_, p)| p);
    path.split_once('@').map_or(path, |(p, _)| p)
}

/// What the workload's `http-client` resources grant: their origin, and the
/// paths and methods the binding narrows them to. An origin `meshx dev`
/// serves is first-party, so a shell attaches the user's session to it.
fn endpoints(workload: &WorkloadRequest) -> Vec<Value> {
    workload
        .bound_resources
        .iter()
        .filter(|used| used.type_ == "http-client")
        .filter_map(|used| {
            let url = &used.outputs.iter().find(|o| o.name == "url")?.value;
            let origin = url.trim_end_matches('/');
            let config: Value = serde_json::from_str(&used.config).unwrap_or_default();
            let mut entry = Map::new();
            entry.insert("endpoint".into(), json!(used.name));
            entry.insert("origin".into(), json!(origin));
            let auth = if first_party(origin) {
                "session"
            } else {
                "none"
            };
            entry.insert("auth".into(), json!(auth));
            for key in ["paths", "methods"] {
                if let Some(value) = config.get(key) {
                    entry.insert(key.into(), value.clone());
                }
            }
            Some(Value::Object(entry))
        })
        .collect()
}

/// Whether `origin` is served on this machine: `localhost`, a name under it,
/// or a loopback address. An origin with userinfo (`user@host`) never is:
/// `http://localhost@evil.example` is evil.example to every URL parser.
fn first_party(origin: &str) -> bool {
    let rest = origin.split_once("://").map_or(origin, |(_, r)| r);
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "::1"
}

common::export!(App with_types_in common);
