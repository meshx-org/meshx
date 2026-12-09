//! CLI command for creating new component projects from git repositories

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, bail};
use clap::Args;
use serde_json::json;
use tokio::process::Command;
use tracing::{info, instrument, warn};

use crate::{
    cli::{CliCommand, CliContext, CommandOutput},
    config::{find_project_config, load_config_from_file},
    new::{clone_template, copy_dir_recursive, extract_subfolder},
};

/// Create a new component project from a git repository
#[derive(Args, Debug, Clone)]
pub struct NewCommand {
    /// Git repository URL to use as project template
    git: String,

    /// Project name and local directory to create (defaults to repository/subfolder name)
    #[clap(long)]
    name: Option<String>,

    /// Subdirectory within the git repository to use
    #[clap(long)]
    subfolder: Option<String>,

    /// Git reference (branch, tag, or commit SHA) to check out
    #[clap(long, alias = "ref")]
    git_ref: Option<String>,

    /// Run the template's setup command (`new.command` in its config) without
    /// asking. Without this, `meshx new` asks first, and a non-interactive run
    /// skips it.
    #[clap(long)]
    run_setup: bool,
}

impl CliCommand for NewCommand {
    #[instrument(level = "debug", skip(self, ctx), name = "new")]
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        let project_name = self.get_project_name();
        // Relative to the project dir (`-C`), not whatever the cwd happens to be
        let output_dir = ctx.project_dir().join(&project_name);

        if output_dir.exists() {
            bail!("Output directory already exists: {}", output_dir.display());
        }

        info!(
            "Creating new project '{}' from git repository: {}",
            project_name, self.git
        );

        // Clone into a temporary directory, so a failed clone or a missing
        // subfolder leaves nothing behind.
        let tempdir = tempfile::tempdir().context("failed to create temp dir")?;
        clone_template(&self.git, tempdir.path(), self.git_ref.as_deref())
            .await
            .context("failed to clone git repository")?;

        // Copy rather than rename: the temp dir may be on another filesystem.
        if let Some(subfolder) = &self.subfolder {
            extract_subfolder(tempdir.path(), &output_dir, subfolder)
                .await
                .context("failed to extract subfolder")?;
        } else {
            copy_dir_recursive(tempdir.path(), &output_dir)
                .await
                .context("failed to copy cloned repository to output directory")?;
        }

        let setup =
            load_template_setup_command(&output_dir).context("couldn't load template config")?;
        let mut setup_ran = false;
        if let Some(setup_cmd) = &setup {
            let run = self.run_setup
                || ctx.request_confirmation(
                    format!(
                        "Run the template's setup command '{setup_cmd}' in {}?",
                        output_dir.display()
                    ),
                    false,
                )?;
            if run {
                run_setup_command(setup_cmd, &output_dir).await?;
                setup_ran = true;
            } else {
                warn!(
                    command = %setup_cmd,
                    "skipped the template's setup command; run it yourself, or pass --run-setup"
                );
            }
        }

        Ok(CommandOutput::ok(
            format!(
                "Project '{project_name}' created successfully at {}",
                output_dir.display()
            ),
            Some(json!({
                "name": project_name,
                "repository": self.git,
                "subfolder": self.subfolder,
                "git_ref": self.git_ref,
                "output_dir": output_dir,
                "setup_command": setup,
                "setup_ran": setup_ran,
            })),
        ))
    }
}

impl NewCommand {
    /// Get project name from CLI args or derive from repository/subfolder
    fn get_project_name(&self) -> String {
        if let Some(ref name) = self.name {
            return name.clone();
        }

        // Try to derive name from subfolder first, then from repository URL
        if let Some(subfolder) = &self.subfolder {
            last_non_empty_segment(subfolder)
                .unwrap_or("new-project")
                .to_string()
        } else {
            last_non_empty_segment(&self.git)
                .unwrap_or("new-project")
                .trim_end_matches(".git")
                .to_string()
        }
    }
}

/// The last path segment, ignoring trailing separators (`/` or `\`).
fn last_non_empty_segment(value: &str) -> Option<&str> {
    value
        .split(['/', '\\'])
        .rev()
        .find(|segment| !segment.is_empty())
}

/// The template's `new.command`, from the project config it ships (`.meshx`
/// or an upstream `.wash` one), if any.
fn load_template_setup_command(project_dir: &Path) -> anyhow::Result<Option<String>> {
    let Some(config_path) = find_project_config(project_dir) else {
        return Ok(None);
    };
    Ok(load_config_from_file(&config_path)?
        .new
        .and_then(|new| new.command))
}

/// Run a template's setup command through the shell in `working_dir`.
async fn run_setup_command(setup_cmd: &str, working_dir: &Path) -> anyhow::Result<()> {
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/c")
    } else {
        ("sh", "-c")
    };

    info!(command = setup_cmd, "running template setup command");
    let status = Command::new(shell)
        .args([flag, setup_cmd])
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .current_dir(working_dir)
        .status()
        .await
        .context("failed to run the template setup command")?;

    if !status.success() {
        bail!("template setup command '{setup_cmd}' failed ({status})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(git: &str, subfolder: Option<&str>) -> NewCommand {
        NewCommand {
            git: git.to_string(),
            name: None,
            subfolder: subfolder.map(str::to_string),
            git_ref: None,
            run_setup: false,
        }
    }

    #[test]
    fn project_name_ignores_trailing_separators() {
        assert_eq!(
            cmd("https://github.com/org/repo.git/", None).get_project_name(),
            "repo"
        );
        assert_eq!(
            cmd("https://github.com/org/repo", Some("templates/http-hello/")).get_project_name(),
            "http-hello"
        );
        assert_eq!(
            cmd(r"C:\src\templates\hello.git", None).get_project_name(),
            "hello"
        );
    }

    #[tokio::test]
    async fn setup_command_exit_status_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        run_setup_command("exit 0", dir.path()).await.unwrap();
        let err = run_setup_command("exit 3", dir.path()).await.unwrap_err();
        assert!(err.to_string().contains("exit 3"), "{err}");
    }

    #[test]
    fn setup_command_comes_from_the_template_config() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_template_setup_command(dir.path()).unwrap(), None);

        let config_dir = dir.path().join(crate::cli::CONFIG_DIR_NAME);
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.yaml"),
            "new:\n  command: cargo update\nsomething_meshx_does_not_know: 1\n",
        )
        .unwrap();
        assert_eq!(
            load_template_setup_command(dir.path()).unwrap().as_deref(),
            Some("cargo update")
        );
    }
}
