//! The drivers meshx ships for the `local` target: the one `meshx dev` runs.
//! Their sources are in `drivers/`; build.rs builds and embeds them.

/// Each built-in driver, by name, as a component.
pub const DRIVERS: &[(&str, &[u8])] = &[
    (
        "service",
        include_bytes!(concat!(env!("OUT_DIR"), "/service.wasm")),
    ),
    ("app", include_bytes!(concat!(env!("OUT_DIR"), "/app.wasm"))),
    (
        "intents",
        include_bytes!(concat!(env!("OUT_DIR"), "/intents.wasm")),
    ),
    (
        "http-server",
        include_bytes!(concat!(env!("OUT_DIR"), "/http-server.wasm")),
    ),
    (
        "http-client",
        include_bytes!(concat!(env!("OUT_DIR"), "/http-client.wasm")),
    ),
    (
        "blobstore",
        include_bytes!(concat!(env!("OUT_DIR"), "/blobstore.wasm")),
    ),
    (
        "messaging",
        include_bytes!(concat!(env!("OUT_DIR"), "/messaging.wasm")),
    ),
    (
        "egress-secret",
        include_bytes!(concat!(env!("OUT_DIR"), "/egress-secret.wasm")),
    ),
    (
        "records",
        include_bytes!(concat!(env!("OUT_DIR"), "/records.wasm")),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{DriverHost, Limits};

    #[tokio::test]
    async fn every_built_in_driver_loads_and_describes_itself() -> anyhow::Result<()> {
        let host = DriverHost::new(Limits::default())?;
        for (name, bytes) in DRIVERS {
            let driver = host.load(*name, bytes.to_vec()).await?;
            let capabilities = driver.describe().await?;
            assert_eq!(capabilities.targets, ["local"], "{name}");
            let types: Vec<&String> = capabilities
                .resource_types
                .iter()
                .chain(&capabilities.workload_types)
                .collect();
            assert_eq!(types, [name], "{name} serves its own type");
            serde_json::from_str::<serde_json::Value>(&capabilities.params_schema)?;
            serde_json::from_str::<serde_json::Value>(&capabilities.inputs_schema)?;
        }
        Ok(())
    }
}
