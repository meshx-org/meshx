//! The drivers meshx ships: one component per target. `local`, the one
//! `meshx dev` runs, serves every type meshx knows. Their sources are in
//! `drivers/`; build.rs builds and embeds them.

/// Each built-in driver, by name, as a component: one per target.
pub const DRIVERS: &[(&str, &[u8])] = &[(
    "local",
    include_bytes!(concat!(env!("OUT_DIR"), "/local.wasm")),
)];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{DriverHost, Limits};

    #[tokio::test]
    async fn every_built_in_driver_loads_and_describes_its_types() -> anyhow::Result<()> {
        let host = DriverHost::new(Limits::default())?;
        for (name, bytes) in DRIVERS {
            let driver = host.load(*name, bytes.to_vec()).await?;
            let capabilities = driver.describe().await?;
            assert_eq!(capabilities.targets, [*name], "{name}");
            serde_json::from_str::<serde_json::Value>(&capabilities.inputs_schema)?;
            let mut seen = std::collections::BTreeSet::new();
            for ty in &capabilities.types {
                assert!(
                    seen.insert((format!("{:?}", ty.kind), ty.name.clone())),
                    "{name} describes `{}` twice",
                    ty.name
                );
                serde_json::from_str::<serde_json::Value>(&ty.params_schema)?;
            }
        }
        let local = host.load("local", DRIVERS[0].1.to_vec()).await?;
        let types: Vec<String> = local
            .describe()
            .await?
            .types
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(
            types,
            [
                "service",
                "app",
                "intents",
                "http-server",
                "http-client",
                "blobstore",
                "messaging",
                "egress-secret",
                "records"
            ]
        );
        Ok(())
    }
}
