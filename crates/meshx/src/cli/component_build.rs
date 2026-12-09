//! CLI command for building components

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    vec,
};

use anyhow::{Context as _, anyhow, bail};
use clap::Args;
use serde::Serialize;
use tokio::process::Command;
use tracing::{debug, error, info, instrument, trace};
use wasi_preview1_component_adapter_provider::WASI_SNAPSHOT_PREVIEW1_REACTOR_ADAPTER;

use crate::wit::WitConfig;
use crate::{
    cli::{CliCommand, CliContext, CommandOutput},
    config::Config,
    wit::{WkgFetcher, load_lock_file},
};

/// CLI command for building components
#[derive(Debug, Clone, Args, Serialize)]
pub struct ComponentBuildCommand {
    /// Skip fetching WIT dependencies, useful for offline builds
    #[clap(long = "skip-fetch")]
    skip_fetch: bool,
}

impl CliCommand for ComponentBuildCommand {
    #[instrument(level = "debug", skip(self, ctx), name = "component_build")]
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        let mut config = ctx.load_config(None::<Config>)?;
        apply_skip_fetch_flag(&mut config, self.skip_fetch);

        let result = build_component(ctx, &config).await?;

        Ok(CommandOutput::ok(
            format!(
                "Successfully built component at: {}",
                result.component_path.display()
            ),
            Some(serde_json::json!({
                "component_path": result.component_path,
                "project_path": result.project_path,
            })),
        ))
    }
}

/// Layer the `--skip-fetch` flag over `wit.skip_fetch` from the loaded config.
///
/// The flag can only turn fetching off. Leaving out a plain switch can't be
/// told apart from asking for a fetch, so treating its absence as "fetch"
/// would throw away a `wit.skip_fetch: true` from the project or user config.
fn apply_skip_fetch_flag(config: &mut Config, skip_fetch: bool) {
    if skip_fetch {
        config.wit.get_or_insert_with(WitConfig::default).skip_fetch = true;
    }
}

/// Result of a component build operation
#[derive(Debug, Clone)]
pub struct ComponentBuildResult {
    /// Path to the built component artifact
    pub component_path: PathBuf,
    /// Original project path
    pub project_path: PathBuf,
}

/// Build a component at the specified project path
///
/// This is the main public interface for building components that can be reused
/// throughout the project. It handles project detection, tool validation, and
/// the actual build process.
pub async fn build_component(
    ctx: &CliContext,
    config: &Config,
) -> anyhow::Result<ComponentBuildResult> {
    let command = &config
        .build()
        .command
        .ok_or(anyhow!("build.command is required in meshx config"))?;
    perform_component_build(ctx, config, command).await
}

/// Build a component at the specified project path
///
/// This is the main public interface for building components that can be reused
/// throughout the project. It handles project detection, tool validation, and
/// the actual build process.
#[instrument(level = "debug", skip(ctx, config), name = "perform_component_build")]
pub async fn perform_component_build(
    ctx: &CliContext,
    config: &Config,
    command: &String,
) -> anyhow::Result<ComponentBuildResult> {
    let skip_fetch = config.wit.as_ref().map(|w| w.skip_fetch).unwrap_or(false);
    let wit_dir = config.wit.as_ref().and_then(|w| w.wit_dir.clone());
    debug!(
        project_path = ?ctx.project_dir().display(),
        wit_dir = ?wit_dir.as_ref().map(|p| p.display()),
        command = %command,
        "building component at specified project path",
    );

    let builder = ComponentBuilder::new(ctx.project_dir().into(), command, wit_dir, skip_fetch);
    builder.build(ctx, config).await
}

/// Component builder that handles the actual build process
#[derive(Debug, Clone)]
pub struct ComponentBuilder {
    project_path: PathBuf,
    wit_dir: Option<PathBuf>,
    skip_wit_fetch: bool,
    command: String,
}

impl ComponentBuilder {
    /// Create a new component builder for the specified project path
    pub fn new(
        project_path: PathBuf,
        command: &str,
        wit_dir: Option<PathBuf>,
        skip_wit_fetch: bool,
    ) -> Self {
        Self {
            project_path,
            wit_dir,
            skip_wit_fetch,
            command: command.to_owned(),
        }
    }

    /// Get the WIT directory, defaulting to project_path/wit if not specified
    fn get_wit_dir(&self) -> PathBuf {
        match &self.wit_dir {
            Some(wit_dir) if wit_dir.is_absolute() => wit_dir.clone(),
            Some(wit_dir) => self.project_path.join(wit_dir),
            None => self.project_path.join("wit"),
        }
    }

    /// Build the component
    #[instrument(level = "debug", skip(self, ctx, config))]
    pub async fn build(
        &self,
        ctx: &CliContext,
        config: &Config,
    ) -> anyhow::Result<ComponentBuildResult> {
        debug!(
            path = ?self.project_path.display(),
            "building component",
        );

        // Validate project path exists
        if !self.project_path.exists() {
            bail!(
                "project path does not exist: {}",
                self.project_path.display()
            );
        }

        // Fetch WIT dependencies if needed
        if !self.skip_wit_fetch {
            debug!("fetching WIT dependencies for project");
            if let Err(e) = self.fetch_wit_dependencies(ctx, config).await {
                error!(err = ?e, "unable to fetch WIT dependencies. If dependencies are already present locally, you can skip this step with --skip-fetch");
                bail!(e);
            }
        } else {
            debug!("skipping WIT dependency fetching as per configuration");
        }

        // Run pre-build hook
        self.run_pre_build_hook().await?;

        info!(path = ?self.project_path.display(), "building component");
        // Build the component using the language toolchain
        let component_path = self.build_component(config).await?;

        // Run post-build hook
        self.run_post_build_hook().await?;

        debug!(
            component_path = ?component_path.display(),
            "component build completed successfully",
        );

        Ok(ComponentBuildResult {
            component_path,
            project_path: self.project_path.clone(),
        })
    }

    /// Fetch WIT dependencies if the project has any
    #[instrument(
        level = "debug",
        skip(self, ctx, config),
        name = "fetch_wit_dependencies"
    )]
    async fn fetch_wit_dependencies(
        &self,
        ctx: &CliContext,
        config: &Config,
    ) -> anyhow::Result<()> {
        let wit_dir = self.get_wit_dir();

        // Check if WIT directory exists - if not, skip dependency fetching
        if !wit_dir.exists() {
            debug!(
                "WIT directory does not exist, skipping dependency fetching: {}",
                wit_dir.display()
            );
            return Ok(());
        }

        debug!(path = ?wit_dir.display(), "fetching WIT dependencies");

        // Create WIT fetcher from configuration
        let mut lock_file = load_lock_file(&self.project_path).await?;
        // The project's wkg.toml, then the `wit` config (registry auth, sources)
        let mut fetcher =
            WkgFetcher::for_project(ctx.cache_dir().join("package_cache"), &self.project_path)
                .await?;
        if let Some(wit_config) = &config.wit {
            fetcher
                .apply_wit_config(wit_config, &self.project_path)
                .await?;
        }

        // Fetch dependencies
        fetcher
            .fetch_wit_dependencies(&wit_dir, &mut lock_file)
            .await?;

        lock_file
            .write()
            .await
            .context("failed to write lock file")?;

        debug!("WIT dependencies fetched successfully");
        Ok(())
    }

    async fn build_component(&self, config: &Config) -> anyhow::Result<PathBuf> {
        let build_config = config.build.clone().unwrap_or_default();

        let project_dir_name = self
            .project_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("component");

        let component_path = build_config
            .component_path
            .clone()
            .unwrap_or(format!("{}.wasm", project_dir_name).into());

        let (cmd_bin, first_arg) = {
            #[cfg(not(windows))]
            {
                ("sh".to_string(), "-c".to_string())
            }

            #[cfg(windows)]
            {
                ("cmd".to_string(), "/c".to_string())
            }
        };

        let cmd_args = vec![first_arg, self.command.clone()];

        info!(command = self.command,  component_path = ?component_path, "executing build command");
        let mut cmd = Command::new(cmd_bin)
            .envs(&build_config.env)
            .env("MESHX_COMPONENT_PATH", &component_path)
            .args(cmd_args)
            .stderr(Stdio::inherit())
            .stdout(Stdio::inherit())
            .current_dir(&self.project_path)
            .spawn()
            .context("failed to execute build command")?;

        let exit_status = cmd
            .wait()
            .await
            .context("failed to wait for build command to complete")?;

        if !exit_status.success() {
            bail!("build command '{}' failed", self.command);
        }

        // Attempt to canonicalize the component path
        let component_path = component_path.canonicalize().unwrap_or(component_path);

        match std::fs::exists(&component_path) {
            Ok(true) => {
                wrap_p1_core_module_if_needed(&component_path)?;
                Ok(component_path)
            }
            Ok(false) => {
                anyhow::bail!(
                    "build command completed successfully but component not found at expected path: {}",
                    component_path.display()
                )
            }
            Err(e) => {
                anyhow::bail!(
                    "failed to check if component exists at expected path {}: {}",
                    component_path.display(),
                    e
                )
            }
        }
    }

    /// Placeholder for pre-build hook
    async fn run_pre_build_hook(&self) -> anyhow::Result<()> {
        trace!("running pre-build hook (placeholder)");
        Ok(())
    }

    /// Placeholder for post-build hook  
    async fn run_post_build_hook(&self) -> anyhow::Result<()> {
        trace!("running post-build hook (placeholder)");
        Ok(())
    }
}

/// If a build produced a `wasm32-wasip1` core module rather than a component,
/// wrap it with the WASI reactor adapter to make it a component. A P3 (async)
/// Rust build targets wasip1 and emits a core module; a wasip2 build emits a
/// component directly and is left untouched.
fn wrap_p1_core_module_if_needed(path: &Path) -> anyhow::Result<()> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("failed to read build output {}", path.display()))?;
    if !is_core_wasm_module(&bytes) {
        return Ok(());
    }
    let component = wit_component::ComponentEncoder::default()
        .validate(true)
        .module(&bytes)
        .context("failed to load the core module for adapter wrapping")?
        .adapter(
            "wasi_snapshot_preview1",
            WASI_SNAPSHOT_PREVIEW1_REACTOR_ADAPTER,
        )
        .context("failed to set the WASI reactor adapter")?
        .encode()
        .context("failed to wrap the core module with the WASI reactor adapter")?;
    std::fs::write(path, component)
        .with_context(|| format!("failed to write component to {}", path.display()))?;
    info!(path = %path.display(), "wrapped wasip1 core module into a component");
    Ok(())
}

/// Both a core module and a component start with `\0asm`; the high half of the
/// version field (bytes 6..8) is the layer: `00 00` for a core module, `01 00`
/// for a component.
fn is_core_wasm_module(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(..8),
        Some(&[0x00, 0x61, 0x73, 0x6d, _, _, 0x00, 0x00])
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{apply_skip_fetch_flag, is_core_wasm_module};
    use crate::{config::Config, wit::WitConfig};

    fn config_with_wit(skip_fetch: bool) -> Config {
        Config {
            wit: Some(WitConfig {
                skip_fetch,
                sources: HashMap::from([("example:dep".to_string(), "./wit-deps".to_string())]),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn skip_fetch(config: &Config) -> bool {
        config.wit.as_ref().is_some_and(|w| w.skip_fetch)
    }

    #[test]
    fn config_skip_fetch_survives_absent_flag() {
        let mut config = config_with_wit(true);
        apply_skip_fetch_flag(&mut config, false);
        assert!(skip_fetch(&config));
    }

    #[test]
    fn flag_skips_fetch_and_keeps_the_rest_of_the_wit_section() {
        let mut config = config_with_wit(false);
        apply_skip_fetch_flag(&mut config, true);
        assert!(skip_fetch(&config));
        assert!(config.wit.unwrap().sources.contains_key("example:dep"));

        let mut config = Config::default();
        apply_skip_fetch_flag(&mut config, true);
        assert!(skip_fetch(&config));
    }

    #[test]
    fn fetch_stays_on_by_default() {
        let mut config = Config::default();
        apply_skip_fetch_flag(&mut config, false);
        assert!(config.wit.is_none());
    }

    #[test]
    fn distinguishes_core_module_from_component() {
        assert!(is_core_wasm_module(&[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00
        ]));
        assert!(!is_core_wasm_module(&[
            0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00
        ]));
        assert!(!is_core_wasm_module(b"not wasm"));
        assert!(!is_core_wasm_module(&[0x00, 0x61, 0x73, 0x6d]));
    }
}
