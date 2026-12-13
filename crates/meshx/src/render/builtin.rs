//! The driver meshx ships: one component serving every type meshx knows, for
//! the `local` target that `meshx dev` runs and the `compose` target. Its
//! source is in `drivers/`; build.rs builds and embeds it.

/// Each built-in driver, by name, as a component.
pub const DRIVERS: &[(&str, &[u8])] = &[(
    "builtin",
    include_bytes!(concat!(env!("OUT_DIR"), "/builtin.wasm")),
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
            assert_eq!(capabilities.targets, ["local", "compose"], "{name}");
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
        let builtin = host.load("builtin", DRIVERS[0].1.to_vec()).await?;
        let types: Vec<String> = builtin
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
