//! `meshx run`: run a render that `meshx render --target compose` wrote,
//! without drivers or manifests. It is what the Compose project's `meshx`
//! service runs: the same host, files listener and app catalog as
//! `meshx dev`, applying the render once.

use std::path::PathBuf;

use anyhow::Context as _;
use clap::Args;
use tracing::info;

use crate::cli::dev::{Runtime, RuntimeOptions};
use crate::cli::{CliCommand, CliContext, CommandOutput};
use crate::render::compose::Bundle;

#[derive(Debug, Clone, Args)]
pub struct RunCommand {
    /// The render's directory: the Compose project's `meshx/`, which holds
    /// `render.json`.
    #[clap(value_name = "DIR")]
    pub dir: PathBuf,

    /// The address on which the HTTP server listens.
    #[clap(long, default_value = "0.0.0.0:8080")]
    pub address: String,

    /// The address on which apps' components and files are served.
    #[clap(long, default_value = "0.0.0.0:8081")]
    pub files_address: String,

    /// Where blobs and the app catalog's data are kept.
    #[clap(long, default_value = "/data")]
    pub data_dir: PathBuf,
}

impl CliCommand for RunCommand {
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        let shutdown = crate::cli::signal::arm()?;

        let rendered = Bundle::read(&self.dir).await?.into_rendered()?;
        let applied = crate::dev_render::apply(&rendered)
            .await
            .context("failed to apply the render")?;

        let http = self
            .address
            .parse()
            .with_context(|| format!("invalid address '{}'", self.address))?;
        let files = self
            .files_address
            .parse()
            .with_context(|| format!("invalid files address '{}'", self.files_address))?;
        let mut runtime = Runtime::start(RuntimeOptions {
            http,
            files: Some(files),
            tls: None,
            keyvalue_path: None,
            blobstore_root: self.data_dir.join("blobstore"),
            wasi_otel: false,
            meters: ctx.meters(),
            data_dir: self.data_dir.clone(),
            project: "run".into(),
        })
        .await?;
        runtime.apply(applied).await;
        runtime.log_addresses(&self.address);
        info!("running (Ctrl+C or SIGTERM to stop)...");

        shutdown.ready().await;
        info!("stopping...");
        runtime.stop().await;
        Ok(CommandOutput::ok("stopped".to_string(), None))
    }
}
