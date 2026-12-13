//! What meshx's built-in drivers share: the `meshx:driver` bindings and helpers.

wit_bindgen::generate!({
    path: "../../wit/driver",
    world: "meshx:driver/render-driver",
    generate_all,
    pub_export_macro: true,
    default_bindings_module: "common",
});

pub use exports::meshx::driver::driver::Guest;
pub use meshx::driver::types::*;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The targets these drivers render for.
pub const TARGETS: &[&str] = &["local", "compose"];

/// A target these drivers render for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// What `meshx dev` runs: everything on its host and the local disk.
    Local,
    /// A Docker Compose project, which `meshx render --target compose`
    /// writes: the meshx container, and a container per backing service.
    Compose,
}

/// The inputs meshx gives the drivers: for `local`, about the `meshx dev`
/// session; for `compose`, about the `meshx` container.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Inputs {
    /// Where the runtime takes HTTP requests for workloads, as `host:port`.
    pub address: Option<String>,
    /// `http` or `https`.
    pub scheme: Option<String>,
    /// Where the runtime serves components and files, as a URL.
    pub files_url: Option<String>,
    /// The directory the runtime keeps blobs in.
    pub blobstore_root: Option<String>,
    /// The directory `meshx dev` keeps `records` databases in (`local` only).
    pub records_root: Option<String>,
    /// A random value meshx keeps for the environment, so placeholders
    /// are unguessable but stable.
    pub seed: Option<String>,
}

/// The JSON Schema of [`Inputs`].
pub fn inputs_schema() -> String {
    json!({
        "type": "object",
        "properties": {
            "address": {"type": "string"},
            "scheme": {"enum": ["http", "https"]},
            "filesUrl": {"type": "string"},
            "blobstoreRoot": {"type": "string"},
            "recordsRoot": {"type": "string"},
            "seed": {"type": "string"},
        },
    })
    .to_string()
}

/// The capabilities of a driver serving `types` for every target.
pub fn capabilities(types: Vec<TypeCapabilities>) -> Capabilities {
    Capabilities {
        types,
        targets: TARGETS.iter().map(|t| (*t).into()).collect(),
        inputs_schema: inputs_schema(),
    }
}

/// A type's capabilities with nothing declared, to fill in: set at least
/// `name` and `kind`.
pub fn type_capabilities() -> TypeCapabilities {
    TypeCapabilities {
        name: String::new(),
        kind: SubjectKind::Resource,
        accepts_exports: vec![],
        provides: vec![],
        params_schema: "{}".into(),
        metadata_schema: None,
        binding_config_schema: None,
        outputs: vec![],
        transactions: None,
    }
}

/// A result with nothing in it, to fill in.
pub fn ready() -> ProvisionResult {
    ProvisionResult {
        status: Status::Ready,
        outputs: vec![],
        bindings: vec![],
        artifacts: vec![],
        secrets: vec![],
        state: None,
        shared: vec![],
        messages: vec![],
    }
}

/// The request's target, refusing one these drivers don't render for.
pub fn target(context: &DeploymentContext) -> Result<Target, DriverError> {
    match context.target.as_str() {
        "local" => Ok(Target::Local),
        "compose" => Ok(Target::Compose),
        other => Err(DriverError::UnsupportedTarget(format!(
            "this driver renders for {}, not `{other}`",
            TARGETS
                .iter()
                .map(|t| format!("`{t}`"))
                .collect::<Vec<_>>()
                .join(" and ")
        ))),
    }
}

/// Refuse a target these drivers don't render for.
pub fn check_target(context: &DeploymentContext) -> Result<(), DriverError> {
    target(context).map(|_| ())
}

/// A `compose-service` artifact: a fragment of a Compose file, with
/// `services` and `volumes`, that the target merges into its own.
pub fn compose_artifact(name: &str, fragment: &Value) -> Artifact {
    json_artifact("compose-service", name, fragment)
}

/// Parse a JSON document a field at a time, as `invalid-*` problems.
pub fn parse<T: DeserializeOwned>(json: &str, field: &str) -> Result<T, Vec<Problem>> {
    serde_json::from_str(json).map_err(|e| {
        vec![Problem {
            field: field.into(),
            message: e.to_string(),
        }]
    })
}

/// The request's inputs.
pub fn inputs(request: &ProvisionRequest) -> Result<Inputs, DriverError> {
    parse(&request.inputs, "").map_err(DriverError::InvalidInputs)
}

/// An input the driver can't do without.
pub fn required(value: &Option<String>, name: &str) -> Result<String, DriverError> {
    value.clone().ok_or_else(|| {
        DriverError::InvalidInputs(vec![Problem {
            field: format!("/{name}"),
            message: "required".into(),
        }])
    })
}

/// A resource request, or `failed` for a workload.
pub fn resource(request: &ProvisionRequest) -> Result<&ResourceRequest, DriverError> {
    match &request.subject {
        Subject::Resource(resource) => Ok(resource),
        Subject::Workload(_) => Err(DriverError::Failed(
            "this driver provisions resources".into(),
        )),
    }
}

/// A workload request, or `failed` for a resource.
pub fn workload(request: &ProvisionRequest) -> Result<&WorkloadRequest, DriverError> {
    match &request.subject {
        Subject::Workload(workload) => Ok(workload),
        Subject::Resource(_) => Err(DriverError::Failed(
            "this driver provisions workloads".into(),
        )),
    }
}

/// An artifact whose content is JSON.
pub fn json_artifact(kind: &str, name: impl Into<String>, content: &Value) -> Artifact {
    Artifact {
        kind: kind.into(),
        name: name.into(),
        media_type: "application/json".into(),
        content: content.to_string().into_bytes(),
    }
}

/// A consumer's binding config as JSON.
pub fn config(consumer: &Consumer) -> Value {
    serde_json::from_str(&consumer.config).unwrap_or(Value::Object(Default::default()))
}

/// A binding for `consumer` to `wit_package`'s `interfaces`.
pub fn binding(
    consumer: &Consumer,
    wit_package: &str,
    interfaces: &[&str],
    name: Option<String>,
    config: Vec<(String, String)>,
) -> Binding {
    Binding {
        application: consumer.application.clone(),
        workload: consumer.workload.clone(),
        label: consumer.label.clone(),
        wit_package: wit_package.into(),
        interfaces: interfaces.iter().map(|i| (*i).into()).collect(),
        name,
        config,
    }
}

/// A message for whoever ran the render.
pub fn info(text: impl Into<String>) -> Message {
    Message {
        level: Level::Info,
        field: None,
        text: text.into(),
    }
}

/// A file-system-safe form of an opaque uid.
pub fn safe(uid: &str) -> String {
    uid.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `len` alphanumerics derived from `parts`.
pub fn derived(parts: &[&str], len: usize) -> String {
    use sha2::{Digest, Sha256};
    const ALPHANUMERIC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::new();
    let mut round = 0u32;
    while out.len() < len {
        let mut hasher = Sha256::new();
        hasher.update(round.to_le_bytes());
        for part in parts {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        out.extend(
            hasher
                .finalize()
                .iter()
                .filter(|b| **b < 248)
                .map(|b| char::from(ALPHANUMERIC[usize::from(b % 62)])),
        );
        round += 1;
    }
    out.truncate(len);
    out
}

/// What a driver that only renders answers to `deprovision`: it created
/// nothing.
pub fn deprovisioned() -> Result<DeprovisionResult, DriverError> {
    Ok(DeprovisionResult {
        status: Status::Ready,
        messages: vec![],
    })
}
