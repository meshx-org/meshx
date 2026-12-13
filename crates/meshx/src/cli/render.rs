//! `meshx render`: run drivers over manifests and write what a target would
//! apply, without applying it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use clap::Args;
use serde_json::{Map, Value, json};

use crate::dev_render::{LocalInputs, load_seed, state_path};
use tracing::instrument;

use crate::cli::{CliCommand, CliContext, CommandOutput};
use crate::driver::{DriverHost, Limits};
use crate::render::pipeline::{Level, Rendered};
use crate::render::{Drivers, Options, Package, State, compose, render};

#[derive(Args, Debug, Clone)]
pub struct RenderCommand {
    /// The manifests to render together. Resources they declare with the
    /// same `id` are one resource.
    #[arg(value_name = "MANIFEST", default_value = "./meshx.yaml")]
    pub manifests: Vec<PathBuf>,
    /// An overrides file: a partial manifest merged into the manifest of the
    /// app its `metadata.name` names, after that manifest's own
    /// `<name>.overrides.yaml`. May be given more than once.
    #[arg(long = "overrides", value_name = "FILE")]
    pub overrides: Vec<PathBuf>,
    /// The target to render for. `local` is what `meshx dev` runs;
    /// `compose` writes a Docker Compose project to `--out-dir`.
    #[arg(long, default_value = "local")]
    pub target: String,
    /// For `compose`, the meshx image the project runs [default:
    /// `ghcr.io/meshx-org/meshx:canary-v2`].
    #[arg(long, value_name = "IMAGE")]
    pub image: Option<String>,
    /// A driver component to use as well as the built-in ones. It takes
    /// precedence over a built-in driver for the same type.
    #[arg(long = "driver", value_name = "PATH")]
    pub drivers: Vec<PathBuf>,
    /// A driver input, as `key=value`; the value is JSON if it parses as
    /// JSON. For `local`, inputs default to what `meshx dev` passes.
    #[arg(long = "input", value_name = "KEY=VALUE")]
    pub inputs: Vec<String>,
    /// The environment the render is for, which drivers may use in names.
    #[arg(long)]
    pub environment: Option<String>,
    /// Read the previous render's state from this file and write the new
    /// one to it. Drivers keep what they need across renders there.
    #[arg(long, value_name = "FILE")]
    pub state: Option<PathBuf>,
    /// Write each artifact, and `render.json` describing the render, under
    /// this directory.
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,
}

impl CliCommand for RenderCommand {
    #[instrument(level = "debug", skip_all, name = "render")]
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        let packages = Package::load_all(&self.manifests, &self.overrides).await?;
        let previous = match &self.state {
            Some(path) if path.exists() => {
                let text = tokio::fs::read_to_string(path)
                    .await
                    .with_context(|| format!("failed to read '{}'", path.display()))?;
                serde_json::from_str(&text)
                    .with_context(|| format!("'{}' is not a render state", path.display()))?
            }
            _ => State::default(),
        };
        let compose = match (self.target.as_str(), &self.out_dir) {
            ("compose", Some(dir)) => Some(compose::Output::open(dir).await?),
            ("compose", None) => bail!(
                "`--target compose` writes a Compose project: give it a directory with `--out-dir`"
            ),
            _ => None,
        };
        ensure!(
            compose.is_some() || self.image.is_none(),
            "`--image` is for `--target compose`"
        );
        let mut inputs = match (&compose, self.target.as_str()) {
            (Some(project), _) => project.inputs(),
            (None, "local") => local_inputs(ctx),
            (None, _) => Map::new(),
        };
        for input in &self.inputs {
            let (key, value) = input
                .split_once('=')
                .with_context(|| format!("`{input}` is not `key=value`"))?;
            let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.into()));
            inputs.insert(key.to_string(), value);
        }
        let options = Options {
            target: self.target.clone(),
            environment: self.environment.clone(),
            inputs: Value::Object(inputs),
            ..Options::default()
        };

        let host = DriverHost::new(Limits::default())?;
        let drivers = Drivers::load(&host, &self.drivers).await?;
        let rendered = render(&packages, &drivers, &options, &previous).await?;

        if let Some(path) = &self.state {
            tokio::fs::write(path, serde_json::to_vec_pretty(&rendered.state)?)
                .await
                .with_context(|| format!("failed to write '{}'", path.display()))?;
        }
        match (&compose, &self.out_dir) {
            (Some(project), _) => {
                let image = self.image.as_deref().unwrap_or(compose::IMAGE);
                project.write(&rendered, image).await?;
            }
            (None, Some(dir)) => write_output(dir, &rendered).await?,
            (None, None) => {}
        }
        let mut lines: Vec<String> = packages
            .iter()
            .flat_map(|p| &p.overrides)
            .map(|o| format!("applied overrides {}", o.display()))
            .collect();
        lines.push(text(&rendered, self.out_dir.as_deref()));
        Ok(CommandOutput::ok(
            lines.join("\n"),
            Some(summary(&rendered)),
        ))
    }
}

/// The inputs `meshx dev` passes the local drivers, with its default
/// addresses and the project's seed, so placeholders match a dev session's.
fn local_inputs(ctx: &CliContext) -> Map<String, Value> {
    let http: std::net::SocketAddr = ([0, 0, 0, 0], 8080).into();
    let inputs = LocalInputs {
        http,
        tls: false,
        files: LocalInputs::default_files_address(http),
        blobstore_root: ctx.data_dir().join(super::dev::DEV_BLOBSTORE_DIR),
        records_root: ctx
            .data_dir()
            .join(crate::dev_render::DEV_RECORDS_DIR)
            .join(crate::dev_render::project_key(ctx.project_dir())),
        seed: load_seed(&state_path(&ctx.data_dir(), ctx.project_dir())),
    };
    match inputs.to_json() {
        Value::Object(inputs) => inputs,
        _ => Map::new(),
    }
}

fn summary(rendered: &Rendered) -> Value {
    json!({
        "subjects": rendered.subjects,
        "findings": rendered.findings,
    })
}

fn text(rendered: &Rendered, output: Option<&Path>) -> String {
    let mut lines = Vec::new();
    for subject in &rendered.subjects {
        let artifacts: Vec<String> = subject
            .artifacts
            .iter()
            .map(|a| format!("{} {}", a.kind, a.name))
            .collect();
        lines.push(format!(
            "{} ({}){}",
            subject.names.join(", "),
            subject.driver,
            if artifacts.is_empty() {
                String::new()
            } else {
                format!(": {}", artifacts.join("; "))
            }
        ));
        for (name, value) in &subject.outputs {
            lines.push(format!("  {name} = {value}"));
        }
    }
    for finding in &rendered.findings {
        let level = match finding.level {
            Level::Info => "info",
            Level::Warn => "warning",
        };
        match &finding.subject {
            Some(subject) => lines.push(format!("{level}: {subject}: {}", finding.text)),
            None => lines.push(format!("{level}: {}", finding.text)),
        }
    }
    if let Some(dir) = output {
        lines.push(format!("wrote the artifacts to {}", dir.display()));
    }
    lines.join("\n")
}

/// `<dir>/<uid>/<artifact>` for each artifact, and `<dir>/render.json`.
async fn write_output(dir: &Path, rendered: &Rendered) -> anyhow::Result<()> {
    let mut written: BTreeMap<PathBuf, ()> = BTreeMap::new();
    for subject in &rendered.subjects {
        let subject_dir = subject
            .uid
            .split('/')
            .fold(dir.to_path_buf(), |path, part| path.join(file_name(part)));
        for artifact in &subject.artifacts {
            let path = subject_dir.join(format!(
                "{}.{}",
                file_name(&artifact.name),
                file_name(&artifact.kind)
            ));
            ensure!(
                written.insert(path.clone(), ()).is_none(),
                "two artifacts of `{}` would both be written to '{}'",
                subject.uid,
                path.display()
            );
            tokio::fs::create_dir_all(&subject_dir).await?;
            tokio::fs::write(&path, &artifact.content)
                .await
                .with_context(|| format!("failed to write '{}'", path.display()))?;
        }
    }
    tokio::fs::create_dir_all(dir).await?;
    tokio::fs::write(
        dir.join("render.json"),
        serde_json::to_vec_pretty(&summary(rendered))?,
    )
    .await?;
    Ok(())
}

/// `name` with anything but letters, digits, `.`, `-` and `_` replaced, and
/// no leading dot, so it stays one file in its directory.
fn file_name(name: &str) -> String {
    let safe: String = name
        .trim_matches('/')
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    match safe.strip_prefix('.') {
        Some(rest) => format!("_{rest}"),
        None if safe.is_empty() => "_".into(),
        None => safe,
    }
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn file_names_stay_in_their_directory() {
        assert_eq!(file_name("/apps/shop/ui/ui.wasm"), "apps_shop_ui_ui.wasm");
        assert_eq!(file_name(".."), "_.");
        assert_eq!(file_name(""), "_");
        assert_eq!(file_name("wash-workload"), "wash-workload");
    }
}
