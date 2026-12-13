//! `records`: tables a workload claims and queries through `meshx:query`.
//!
//! For `local`, each resource is a SQLite database under `meshx dev`'s
//! records root. For `compose`, every resource is a schema in one Postgres
//! container, whose data is kept in a volume. meshx's query store serves both,
//! and makes the tables a workload claims when it starts.

use common::*;
use serde_json::json;

pub struct Records;

impl Records {
    pub fn describe() -> TypeCapabilities {
        TypeCapabilities {
            name: "records".into(),
            kind: SubjectKind::Resource,
            provides: vec![
                "meshx:query/schema".into(),
                "meshx:query/store".into(),
                "meshx:query/requirements".into(),
            ],
            params_schema: json!({"type": "object", "additionalProperties": false}).to_string(),
            ..type_capabilities()
        }
    }

    pub async fn provision(request: ProvisionRequest) -> Result<ProvisionResult, DriverError> {
        let target = target(&request.context)?;
        let inputs = inputs(&request)?;
        let resource = resource(&request)?;
        let uid = &resource.declaration.uid;
        let (engine, database_url, schema, artifacts) = match target {
            Target::Local => {
                let root = required(&inputs.records_root, "recordsRoot")?;
                // A SQLite database has one schema.
                let url = format!("sqlite://{root}/{}.db", safe(uid));
                ("sqlite", url, "main".to_string(), vec![])
            }
            Target::Compose => {
                let seed = required(&inputs.seed, "seed")?;
                let password = derived(&[&seed, "postgres"], 24);
                let url = format!("postgres://meshx:{password}@{POSTGRES}:5432/meshx");
                let artifact = compose_artifact(POSTGRES, &postgres(&password));
                ("postgres", url, schema_name(uid), vec![artifact])
            }
        };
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
                        ("engine".into(), engine.into()),
                        ("database_url".into(), database_url.clone()),
                        ("schema".into(), schema.clone()),
                    ],
                )
            })
            .collect();
        Ok(ProvisionResult {
            bindings,
            artifacts,
            ..ready()
        })
    }
}

/// The Postgres service's name in the Compose project.
const POSTGRES: &str = "postgres";

/// The Postgres service every `records` resource of a Compose project shares.
fn postgres(password: &str) -> serde_json::Value {
    json!({
        "services": {
            POSTGRES: {
                "image": "docker.io/library/postgres:17-alpine",
                "environment": {
                    "POSTGRES_USER": "meshx",
                    "POSTGRES_PASSWORD": password,
                    "POSTGRES_DB": "meshx",
                },
                "volumes": ["postgres-data:/var/lib/postgresql/data"],
                "healthcheck": {
                    "test": ["CMD-SHELL", "pg_isready -U meshx -d meshx"],
                    "interval": "2s",
                    "timeout": "5s",
                    "retries": 30,
                },
            },
        },
        "volumes": {"postgres-data": {}},
    })
}

/// A resource's schema: its uid, readable, in what the query store accepts
/// (a lowercase letter, then lowercase letters, digits and `_`, at most 63).
fn schema_name(uid: &str) -> String {
    let mut name: String = uid
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9') => c,
            _ => '_',
        })
        .collect();
    if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        name.insert_str(0, "r_");
    }
    if name.len() > 63 {
        name.truncate(50);
        name.push('_');
        name.push_str(&derived(&[uid], 12).to_ascii_lowercase());
    }
    name
}
