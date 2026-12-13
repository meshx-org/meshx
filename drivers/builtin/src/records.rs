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
                    "test": ["CMD-SHELL", "pg_isready -h 127.0.0.1 -U meshx -d meshx"],
                    "interval": "2s",
                    "timeout": "5s",
                    "retries": 30,
                },
            },
        },
        "volumes": {"postgres-data": {}},
    })
}

/// A resource's schema, in what the query store accepts (a lowercase letter,
/// then lowercase letters, digits and `_`, at most 63 bytes). It is the uid
/// made readable, which isn't unique (`a-b/c` and `a/b-c` read alike), so a
/// hash of the uid ends it.
fn schema_name(uid: &str) -> String {
    const HASH: usize = 10;
    let mut name: String = uid
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9') => c,
            _ => '_',
        })
        .collect();
    // Postgres keeps `pg_` names for itself.
    if !name.starts_with(|c: char| c.is_ascii_lowercase()) || name.starts_with("pg_") {
        name.insert_str(0, "r_");
    }
    name.truncate(63 - 1 - HASH);
    name.push('_');
    name.push_str(&derived(&[uid], HASH).to_ascii_lowercase());
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_names_are_distinct_and_valid() {
        let a = schema_name("a-b/c");
        let b = schema_name("a/b-c");
        assert_ne!(a, b);
        assert!(a.starts_with("a_b_c_"), "{a}");
        for uid in ["a-b/c", "pg/x", "1app/x", &"long-".repeat(40)] {
            let name = schema_name(uid);
            assert!(name.len() <= 63, "{name}");
            assert!(!name.starts_with("pg_"), "{name}");
            assert!(name.starts_with(|c: char| c.is_ascii_lowercase()), "{name}");
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{name}"
            );
        }
    }
}
