use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::Subcommand;
use tracing::instrument;

use crate::{
    cli::{CliCommand, CliContext, CommandOutput},
    config::{Config, generate_config, load_config, validate_config_file},
};

/// File format for a generated configuration file
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ConfigFormat {
    /// YAML
    #[value(alias = "yml")]
    Yaml,
    /// JSON
    Json,
    /// TOML
    Toml,
}

impl ConfigFormat {
    fn extension(self) -> &'static str {
        match self {
            ConfigFormat::Yaml => "yaml",
            ConfigFormat::Json => "json",
            ConfigFormat::Toml => "toml",
        }
    }
}

/// View and manage meshx configuration
#[derive(Subcommand, Debug, Clone)]
pub enum ConfigCommand {
    /// Initialize a new configuration file for meshx
    Init {
        #[clap(long)]
        /// Overwrite existing configuration
        force: bool,
        #[clap(long)]
        /// Write the user (global) configuration instead of the project configuration
        global: bool,
        /// File format to write (default: yaml, or the format of an existing user config
        /// with --global)
        #[clap(long, value_enum)]
        format: Option<ConfigFormat>,
        /// Populate every supported field with example values (commented, for YAML)
        #[clap(long)]
        example: bool,
    },
    /// Print the current version and local directories used by meshx
    Info {},
    /// Print the current configuration file for meshx
    Show {},
    /// Validate a configuration file: syntax, unknown keys and values.
    ///
    /// Without PATH, validates the project config if there is one, otherwise the user
    /// config and the merged effective configuration.
    Validate {
        /// Config file to validate
        path: Option<PathBuf>,
    },
    /// Free space by removing files meshx can recreate.
    ///
    /// Each option removes one known location and nothing else. Your sign-in
    /// (see `meshx auth`) and config are never touched.
    Cleanup {
        /// Remove the cache directory: WIT packages, pulled OCI components and
        /// update downloads, all fetched again when needed
        #[clap(long)]
        cache: bool,
        /// Remove the default `meshx dev` blobstore folder. A blobstore set with
        /// `dev.wasi_blobstore_path` or `--blobstore-root` lives in your project
        /// and is left alone.
        #[clap(long = "dev-data")]
        dev_data: bool,
        /// Remove both
        #[clap(long)]
        all: bool,
        /// Show what would be removed without deleting anything
        #[clap(long = "dry-run")]
        dry_run: bool,
    },
}

/// Where `config init` writes: the project or user config path (an existing file, or
/// `config.yaml`), with its extension swapped for the requested format.
fn init_target_path(
    project_config_path: PathBuf,
    user_config_path: PathBuf,
    global: bool,
    format: Option<ConfigFormat>,
) -> PathBuf {
    let path = if global {
        user_config_path
    } else {
        project_config_path
    };
    match format {
        Some(format) => path.with_extension(format.extension()),
        None => path,
    }
}

async fn cmd_init(
    ctx: &CliContext,
    force: bool,
    global: bool,
    format: Option<ConfigFormat>,
    example: bool,
) -> anyhow::Result<CommandOutput> {
    let config_path = init_target_path(
        ctx.project_config_path(),
        ctx.user_config_path(),
        global,
        format,
    );

    generate_config(&config_path, force, example)
        .await
        .context("failed to initialize config")?;

    let message = format!(
        "Configuration initialized at {}{}",
        config_path.display(),
        if example { " (example values)" } else { "" }
    );
    Ok(CommandOutput::ok(
        &message,
        Some(serde_json::json!({
            "message": message,
            "config_path": config_path.display().to_string(),
            "scope": if global { "user" } else { "project" },
            "example": example,
            "success": true,
        })),
    ))
}

/// Validate one file, or the effective configuration when `path` is `None` and the project
/// has no config file.
fn cmd_validate(
    path: Option<&Path>,
    project_dir: &Path,
    project_config_path: &Path,
    user_config_path: &Path,
) -> CommandOutput {
    let (source, result) = match path {
        Some(path) => (path.display().to_string(), validate_config_file(path)),
        None if project_config_path.exists() => (
            project_config_path.display().to_string(),
            validate_config_file(project_config_path),
        ),
        None => {
            let result = if user_config_path.exists() {
                validate_config_file(user_config_path).map(|_| ())
            } else {
                Ok(())
            }
            .and_then(|()| {
                load_config(user_config_path, Some(project_dir), None::<Config>)
                    .context("failed to load merged configuration")
            })
            .and_then(|config| config.validate(project_dir).map(|()| config));
            (
                format!(
                    "effective configuration (user config: {}{})",
                    user_config_path.display(),
                    if user_config_path.exists() {
                        ""
                    } else {
                        ", not found"
                    }
                ),
                result,
            )
        }
    };

    match result {
        Ok(config) => {
            let sections: Vec<&str> = [
                ("build", config.build.is_some()),
                ("dev", config.dev.is_some()),
                ("wit", config.wit.is_some()),
            ]
            .into_iter()
            .filter_map(|(name, present)| present.then_some(name))
            .collect();
            let message = format!(
                "Configuration is valid: {source}\nSections: {}",
                if sections.is_empty() {
                    "none (defaults only)".to_string()
                } else {
                    sections.join(", ")
                }
            );
            CommandOutput::ok(
                message,
                Some(serde_json::json!({
                    "source": source,
                    "valid": true,
                    "sections": sections,
                })),
            )
        }
        Err(e) => {
            let errors: Vec<String> = format!("{e:#}").lines().map(str::to_string).collect();
            CommandOutput::error(
                format!("Configuration is invalid: {source}\n{}", errors.join("\n")),
                Some(serde_json::json!({
                    "source": source,
                    "valid": false,
                    "errors": errors,
                })),
            )
        }
    }
}

impl CliCommand for ConfigCommand {
    #[instrument(level = "debug", skip_all, name = "config")]
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        match self {
            ConfigCommand::Init {
                force,
                global,
                format,
                example,
            } => cmd_init(ctx, *force, *global, *format, *example).await,
            ConfigCommand::Info {} => {
                let version = env!("CARGO_PKG_VERSION");
                let data_dir = ctx.data_dir().display().to_string();
                let cache_dir = ctx.cache_dir().display().to_string();
                let user_config_dir = ctx.config_dir().display().to_string();
                let user_config_path = ctx.user_config_path().display().to_string();
                let project_path = ctx.project_dir();
                let project_config_path = ctx.project_config_path().display().to_string();

                Ok(CommandOutput::ok(
                    format!(
                        r"
meshx version: {version}
Data directory: {data_dir}
Cache directory: {cache_dir}
User Config directory: {user_config_dir}
User Config path: {user_config_path}
Project Config path: {project_config_path}
                        "
                    ),
                    Some(serde_json::json!({
                        "version": version,
                        "data_dir": data_dir,
                        "cache_dir": cache_dir,
                        "user_config_dir": user_config_dir,
                        "user_config_path": user_config_path,
                        "project_path": project_path,
                        "project_config_path": project_config_path,
                    })),
                ))
            }
            ConfigCommand::Show {} => {
                let config = load_config(
                    &ctx.user_config_path(),
                    Some(ctx.project_dir()),
                    None::<Config>,
                )?;
                Ok(CommandOutput::ok(
                    serde_yaml_ng::to_string(&config).context("failed to serialize config")?,
                    Some(serde_json::to_value(&config).context("failed to serialize config")?),
                ))
            }
            ConfigCommand::Cleanup {
                cache,
                dev_data,
                all,
                dry_run,
            } => cmd_cleanup(ctx, *cache || *all, *dev_data || *all, *dry_run).await,
            ConfigCommand::Validate { path } => Ok(cmd_validate(
                path.as_deref(),
                ctx.project_dir(),
                &ctx.project_config_path(),
                &ctx.user_config_path(),
            )),
        }
    }
}

/// Remove each location meshx can recreate that the caller asked for. Only
/// these exact paths are removed, so nothing stored elsewhere in the meshx
/// directories (sign-in, an installed binary, future files) is at risk.
async fn cmd_cleanup(
    ctx: &CliContext,
    cache: bool,
    dev_data: bool,
    dry_run: bool,
) -> anyhow::Result<CommandOutput> {
    anyhow::ensure!(
        cache || dev_data,
        "specify at least one of --cache, --dev-data, or --all"
    );

    let mut targets = Vec::new();
    if cache {
        targets.push(("cache", ctx.cache_dir()));
    }
    if dev_data {
        targets.push((
            "dev blobstore",
            ctx.data_dir().join(crate::cli::dev::DEV_BLOBSTORE_DIR),
        ));
        targets.push((
            "dev state",
            ctx.data_dir().join(crate::dev_render::DEV_STATE_DIR),
        ));
        targets.push((
            "dev records",
            ctx.data_dir().join(crate::dev_render::DEV_RECORDS_DIR),
        ));
        targets.push((
            "dev catalog",
            ctx.data_dir().join(crate::dev_catalog::DEV_CATALOG_DIR),
        ));
    }

    let mut lines = Vec::new();
    let mut entries = Vec::new();
    let mut total_bytes: u64 = 0;
    for (kind, path) in &targets {
        let exists = tokio::fs::symlink_metadata(path).await.is_ok();
        let size_bytes = if exists {
            dir_size(path).await.ok()
        } else {
            None
        };
        total_bytes = total_bytes.saturating_add(size_bytes.unwrap_or(0));

        let action = match (dry_run, exists) {
            (true, true) => "would remove",
            (true, false) => "would skip (missing)",
            (false, true) => {
                tokio::fs::remove_dir_all(path)
                    .await
                    .with_context(|| format!("failed to remove {kind} at {}", path.display()))?;
                "removed"
            }
            (false, false) => "skipped (missing)",
        };
        let size_label = match size_bytes {
            Some(bytes) => format!(" ({})", format_size(bytes)),
            None if exists => " (size unknown)".to_string(),
            None => String::new(),
        };
        lines.push(format!("{action} {kind}: {}{size_label}", path.display()));
        entries.push(serde_json::json!({
            "kind": kind,
            "path": path.display().to_string(),
            "existed": exists,
            "action": action,
            "size_bytes": size_bytes,
        }));
    }
    lines.push(format!(
        "total{}: {}",
        if dry_run { " (would free)" } else { " freed" },
        format_size(total_bytes)
    ));

    Ok(CommandOutput::ok(
        lines.join("\n"),
        Some(serde_json::json!({
            "dry_run": dry_run,
            "entries": entries,
            "total_bytes": total_bytes,
        })),
    ))
}

/// Total size of the files under `path`, not following symlinks.
async fn dir_size(path: &Path) -> anyhow::Result<u64> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut total = 0u64;
        let mut stack = vec![owned];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir)
                .with_context(|| format!("failed to read directory {}", dir.display()))?
            {
                let entry = entry?;
                let meta = entry.metadata()?;
                if meta.is_dir() && !meta.is_symlink() {
                    stack.push(entry.path());
                } else {
                    total = total.saturating_add(meta.len());
                }
            }
        }
        Ok(total)
    })
    .await
    .context("directory size task panicked")?
}

/// `1536` → `1.5 KiB`
fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::{
        cli::{CONFIG_DIR_NAME, CONFIG_FILE_NAME},
        config::{generate_config, locate_project_config},
    };

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: ConfigCommand,
    }

    fn parse(args: &[&str]) -> ConfigCommand {
        TestCli::try_parse_from(std::iter::once("meshx").chain(args.iter().copied()))
            .expect("arguments should parse")
            .command
    }

    #[test]
    fn config_cli_parses_init_and_validate_flags() {
        match parse(&[
            "init",
            "--format",
            "yml",
            "--example",
            "--force",
            "--global",
        ]) {
            ConfigCommand::Init {
                force: true,
                global: true,
                format: Some(ConfigFormat::Yaml),
                example: true,
            } => {}
            other => panic!("unexpected parse: {other:?}"),
        }
        match parse(&["validate", "some/config.toml"]) {
            ConfigCommand::Validate { path: Some(path) } => {
                assert_eq!(path, PathBuf::from("some/config.toml"))
            }
            other => panic!("unexpected parse: {other:?}"),
        }
        assert!(matches!(
            parse(&["validate"]),
            ConfigCommand::Validate { path: None }
        ));
    }

    #[test]
    fn config_init_target_path_follows_scope_and_format() {
        let project = PathBuf::from("/p/.meshx/config.yaml");
        let user = PathBuf::from("/u/meshx/config.toml");
        assert_eq!(
            init_target_path(project.clone(), user.clone(), false, None),
            project
        );
        assert_eq!(
            init_target_path(
                project.clone(),
                user.clone(),
                false,
                Some(ConfigFormat::Json)
            ),
            PathBuf::from("/p/.meshx/config.json")
        );
        assert_eq!(
            init_target_path(project.clone(), user.clone(), true, None),
            user
        );
        assert_eq!(
            init_target_path(project, user, true, Some(ConfigFormat::Yaml)),
            PathBuf::from("/u/meshx/config.yaml")
        );
    }

    #[tokio::test]
    async fn config_validate_command_reports_success_and_failure() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let project_dir = dir.path().join("project");
        let user_config = dir.path().join("user").join(CONFIG_FILE_NAME);

        // Nothing on disk: the merged defaults are valid.
        let output = cmd_validate(
            None,
            &project_dir,
            &locate_project_config(&project_dir),
            &user_config,
        );
        assert!(output.is_success(), "{}", output.text());
        assert!(output.text().contains("effective configuration"));

        // A project config is preferred over the merged configuration.
        let project_config = project_dir.join(CONFIG_DIR_NAME).join("config.json");
        generate_config(&project_config, false, true).await?;
        let output = cmd_validate(
            None,
            &project_dir,
            &locate_project_config(&project_dir),
            &user_config,
        );
        assert!(output.is_success(), "{}", output.text());
        assert!(output.text().contains("config.json"));
        assert_eq!(output.json().unwrap()["valid"], serde_json::json!(true));

        // An explicit path with an unknown key fails with structured errors.
        let bad = dir.path().join("bad.toml");
        tokio::fs::write(&bad, "[dev]\nadress = \"0.0.0.0:80\"\n").await?;
        let output = cmd_validate(
            Some(&bad),
            &project_dir,
            &locate_project_config(&project_dir),
            &user_config,
        );
        assert!(!output.is_success());
        let json = output.json().unwrap();
        assert_eq!(json["valid"], serde_json::json!(false));
        assert!(
            json["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e.as_str().unwrap().contains("unknown key 'dev.adress'")),
            "{json}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn cleanup_removes_only_the_named_locations() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = crate::cli::test_support::context(temp.path());
        assert!(cmd_cleanup(&ctx, false, false, false).await.is_err());

        let blobstore = ctx.data_dir().join(crate::cli::dev::DEV_BLOBSTORE_DIR);
        tokio::fs::create_dir_all(ctx.cache_dir().join("nested")).await?;
        tokio::fs::create_dir_all(&blobstore).await?;
        tokio::fs::write(ctx.cache_dir().join("nested/file"), b"abc").await?;
        tokio::fs::write(blobstore.join("blob"), b"12345").await?;
        // Things in the data directory that no option names
        let token = ctx.data_dir().join("auth_token.json");
        let binary = ctx.data_dir().join("meshx_linux_x86_64");
        let unknown = ctx.data_dir().join("something-added-later");
        for path in [&token, &binary, &unknown] {
            tokio::fs::write(path, b"keep").await?;
        }

        let dry = cmd_cleanup(&ctx, true, true, true).await?;
        assert_eq!(dry.json().unwrap()["total_bytes"], 8, "{}", dry.text());
        assert!(dry.text().contains("would remove cache"), "{}", dry.text());
        assert!(blobstore.join("blob").exists() && ctx.cache_dir().exists());

        cmd_cleanup(&ctx, true, false, false).await?;
        assert!(!ctx.cache_dir().exists());
        assert!(blobstore.exists(), "only the cache was asked for");

        let out = cmd_cleanup(&ctx, true, true, false).await?;
        assert!(
            out.text().contains("skipped (missing) cache"),
            "{}",
            out.text()
        );
        assert!(
            out.text().contains("removed dev blobstore"),
            "{}",
            out.text()
        );
        assert!(!blobstore.exists());
        for path in [&token, &binary, &unknown] {
            assert!(path.exists(), "{} must survive", path.display());
        }
        Ok(())
    }

    #[test]
    fn cleanup_flags_parse() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            command: ConfigCommand,
        }
        use clap::Parser as _;
        let parsed = Cli::try_parse_from(["config", "cleanup", "--dev-data", "--dry-run"]).unwrap();
        assert!(matches!(
            parsed.command,
            ConfigCommand::Cleanup {
                cache: false,
                dev_data: true,
                all: false,
                dry_run: true
            }
        ));
        assert!(
            Cli::try_parse_from(["config", "cleanup", "--data"]).is_err(),
            "--data is gone"
        );
    }

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MiB");
    }
}
