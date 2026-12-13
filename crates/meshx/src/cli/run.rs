//! `meshx run`: run a render that `meshx render --target compose` wrote,
//! without drivers or manifests. It is what the Compose project's `meshx`
//! service runs: the same host, files listener and app catalog as
//! `meshx dev`, applying the render once. It listens and keeps its data where
//! the render says the `meshx` container does.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use clap::Args;
use tracing::info;

use crate::cli::dev::{Runtime, RuntimeOptions};
use crate::cli::{CliCommand, CliContext, CommandOutput};
use crate::render::compose::{Bundle, DATA, FILES_PORT, HTTP_PORT, NATS_URL};

#[derive(Debug, Clone, Args)]
pub struct RunCommand {
    /// The render's directory: the Compose project's `meshx/`.
    #[clap(value_name = "DIR")]
    pub dir: PathBuf,
}

impl CliCommand for RunCommand {
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        let shutdown = crate::cli::signal::arm()?;

        let rendered = Bundle::read(&self.dir).await?.into_rendered()?;
        let applied = crate::dev_render::apply(&rendered)
            .await
            .context("failed to apply the render")?;

        let http = SocketAddr::from(([0, 0, 0, 0], HTTP_PORT));
        let data_dir = Path::new(DATA);
        let mut runtime = Runtime::start(RuntimeOptions {
            http,
            files: Some(SocketAddr::from(([0, 0, 0, 0], FILES_PORT))),
            tls: None,
            keyvalue_path: None,
            blobstore_root: data_dir.join("blobstore"),
            wasi_otel: false,
            meters: ctx.meters(),
            data_dir: data_dir.to_path_buf(),
            project: "run".into(),
            nats_url: Some(NATS_URL.into()),
        })
        .await?;
        let failed = runtime.apply(applied).await;
        if !failed.is_empty() {
            // Up but without them, the project would look healthy.
            runtime.stop().await;
            bail!("these workloads failed to start: {}", failed.join(", "));
        }
        runtime.log_addresses(&http.to_string());
        info!("running (Ctrl+C or SIGTERM to stop)...");

        shutdown.ready().await;
        info!("stopping...");
        runtime.stop().await;
        Ok(CommandOutput::ok("stopped".to_string(), None))
    }
}
