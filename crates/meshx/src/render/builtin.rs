//! The driver meshx ships: one component serving every type meshx knows, for
//! the `local` target that `meshx dev` runs and the `compose` target. Its
//! source is in `drivers/`; build.rs builds and embeds it.

/// The built-in driver's name, as errors and messages show it.
pub const NAME: &str = "builtin";

/// The built-in driver, as a component.
pub const WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/builtin.wasm"));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{DriverHost, Limits};

    #[tokio::test]
    async fn the_built_in_driver_loads_and_describes_its_types() -> anyhow::Result<()> {
        let host = DriverHost::new(Limits::default())?;
        let capabilities = host.load(NAME, WASM.to_vec()).await?.describe().await?;
        assert_eq!(capabilities.targets, ["local", "compose"]);
        serde_json::from_str::<serde_json::Value>(&capabilities.inputs_schema)?;
        for ty in &capabilities.types {
            serde_json::from_str::<serde_json::Value>(&ty.params_schema)?;
        }
        let types: Vec<&str> = capabilities.types.iter().map(|t| t.name.as_str()).collect();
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
