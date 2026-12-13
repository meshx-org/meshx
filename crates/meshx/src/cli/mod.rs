pub mod auth;
pub mod completion;
pub mod component_build;
pub mod config;
pub mod deploy;
pub mod dev;
pub mod doctor;
pub mod host;
pub mod inspect;
pub mod new;
pub mod oci;
pub mod render;
pub mod run;
pub mod signal;
pub mod update;
pub mod wit;

use etcetera::{
    AppStrategy, AppStrategyArgs,
    app_strategy::{Windows, Xdg},
    choose_app_strategy,
};
use std::{
    ops::Deref,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    CARGO_PKG_VERSION,
    cli::update::fetch_latest_release_public,
    config::{
        Config, generate_default_config, load_config, locate_project_config, locate_user_config,
    },
};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{debug, instrument, trace};

pub const CONFIG_FILE_NAME: &str = "config.yaml";
pub const CONFIG_DIR_NAME: &str = ".meshx";
/// Where upstream `wash` projects and templates keep their config. meshx reads
/// it when a project has no `.meshx` config, but never writes there.
pub const WASH_CONFIG_DIR_NAME: &str = ".wash";

pub const VALID_CONFIG_FILES: [&str; 4] =
    ["config.yaml", "config.yml", "config.json", "config.toml"];

/// A trait that defines the interface for all CLI commands
pub trait CliCommand {
    /// Execute the command with the provided context, returning a structured output
    fn handle(&self, ctx: &CliContext) -> impl Future<Output = anyhow::Result<CommandOutput>>;

    /// Enable pre-hook execution for this command
    fn enable_pre_hook(&self) -> Option<()> {
        None
    }

    /// Enable post-hook execution for this command
    fn enable_post_hook(&self) -> Option<()> {
        None
    }
}

impl<T: CliCommand + ?Sized> CliCommandExt for T {}

/// Extension trait to provide implementations for pre_hook and post_hook.
pub trait CliCommandExt: CliCommand {
    /// Execute pre-hook logic before the command runs. By default, if [`CliCommand::enable_pre_hook`]
    /// returns a hook type, it will execute all components registered with the pre-hook for that type.
    fn pre_hook(&self, _ctx: &CliContext) -> impl Future<Output = anyhow::Result<()>> {
        async {
            if let Some(hook_type) = self.enable_pre_hook() {
                trace!(?hook_type, "executing pre-hooks for command");
            }
            Ok(())
        }
    }

    /// Execute post-hook logic after the command runs. By default, if [`CliCommand::enable_post_hook`]
    /// returns a hook type, it will execute all components registered with the post-hook for that type.
    fn post_hook(&self, _ctx: &CliContext) -> impl Future<Output = anyhow::Result<()>> {
        async {
            if let Some(hook_type) = self.enable_post_hook() {
                trace!(?hook_type, "executing post-hooks for command");
            }
            Ok(())
        }
    }
}

/// Used for displaying human-readable output vs JSON format
#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum OutputKind {
    Text,
    Json,
}

impl std::str::FromStr for OutputKind {
    type Err = OutputParseErr;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "json" => Ok(Self::Json),
            "plain" | "text" => Ok(Self::Text),
            _ => Err(OutputParseErr),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputParseErr;

impl std::error::Error for OutputParseErr {}

impl std::fmt::Display for OutputParseErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "error parsing output type, see help for the list of accepted outputs"
        )
    }
}

/// The final output for a meshx CLI command
#[derive(Debug, Clone, Serialize)]
pub struct CommandOutput {
    /// The message to display to the user
    message: String,
    /// Whether or not the command was successful
    success: bool,
    /// Additional data that can be included in JSON output
    data: Option<serde_json::Value>,
    /// The kind of output requested (text or JSON)
    #[serde(skip_serializing)]
    output_kind: OutputKind,
}

impl CommandOutput {
    pub fn ok(message: impl ToString, data: Option<serde_json::Value>) -> Self {
        Self {
            message: message.to_string(),
            success: true,
            data,
            output_kind: OutputKind::Text, // Default to Text, can be overridden later
        }
    }

    pub fn error(message: impl ToString, data: Option<serde_json::Value>) -> Self {
        Self {
            message: message.to_string(),
            success: false,
            data,
            output_kind: OutputKind::Text, // Default to Text, can be overridden later
        }
    }

    pub fn with_output_kind(self, output_kind: OutputKind) -> Self {
        Self {
            output_kind,
            ..self
        }
    }

    /// Check if the command was successful
    pub fn is_success(&self) -> bool {
        self.success
    }

    /// Get the text message from the output
    pub fn text(&self) -> &str {
        &self.message
    }

    /// Get the JSON data from the output
    pub fn json(&self) -> Option<&serde_json::Value> {
        self.data.as_ref()
    }

    /// Render the output as a string, returning the CLI message and whether it was successful
    pub fn render(self) -> (String, bool) {
        (
            match self.output_kind {
                OutputKind::Json => serde_json::to_string_pretty(&self).unwrap_or_else(|e| {
                    // Note that this matches the same structure as the CommandOutput
                    json!({
                        "message": "failed to serialize output",
                        "success": false,
                        "data": {
                            "error": e.to_string(),
                        }
                    })
                    .to_string()
                }),
                OutputKind::Text => self.message,
            },
            self.success,
        )
    }
}

/// Non-generic copy of etcetera::AppStrategy trait to make it dyn-compatible
pub trait DirectoryStrategy: std::fmt::Debug + Send + Sync {
    fn home_dir(&self) -> &Path;
    fn config_dir(&self) -> PathBuf;
    fn data_dir(&self) -> PathBuf;
    fn cache_dir(&self) -> PathBuf;
    fn state_dir(&self) -> Option<PathBuf>;
    fn runtime_dir(&self) -> Option<PathBuf>;
    fn in_config_dir(&self, path: &str) -> PathBuf {
        let mut p = self.config_dir();
        p.push(Path::new(&path));
        p
    }
    fn in_data_dir(&self, path: &str) -> PathBuf {
        let mut p = self.data_dir();
        p.push(Path::new(&path));
        p
    }
    fn in_cache_dir(&self, path: &str) -> PathBuf {
        let mut p = self.cache_dir();
        p.push(Path::new(&path));
        p
    }
    fn in_state_dir(&self, path: &str) -> Option<PathBuf> {
        let mut p = self.state_dir()?;
        p.push(Path::new(&path));
        Some(p)
    }
    fn in_runtime_dir(&self, path: &str) -> Option<PathBuf> {
        let mut p = self.runtime_dir()?;
        p.push(Path::new(&path));
        Some(p)
    }
}

impl DirectoryStrategy for Xdg {
    fn home_dir(&self) -> &Path {
        <Xdg as AppStrategy>::home_dir(self)
    }
    fn config_dir(&self) -> PathBuf {
        <Xdg as AppStrategy>::config_dir(self)
    }
    fn data_dir(&self) -> PathBuf {
        <Xdg as AppStrategy>::data_dir(self)
    }
    fn cache_dir(&self) -> PathBuf {
        <Xdg as AppStrategy>::cache_dir(self)
    }
    fn state_dir(&self) -> Option<PathBuf> {
        <Xdg as AppStrategy>::state_dir(self)
    }
    fn runtime_dir(&self) -> Option<PathBuf> {
        <Xdg as AppStrategy>::runtime_dir(self)
    }
}

impl DirectoryStrategy for Windows {
    fn home_dir(&self) -> &Path {
        <Windows as AppStrategy>::home_dir(self)
    }
    fn config_dir(&self) -> PathBuf {
        <Windows as AppStrategy>::config_dir(self)
    }
    fn data_dir(&self) -> PathBuf {
        <Windows as AppStrategy>::data_dir(self)
    }
    fn cache_dir(&self) -> PathBuf {
        <Windows as AppStrategy>::cache_dir(self)
    }
    fn state_dir(&self) -> Option<PathBuf> {
        <Windows as AppStrategy>::state_dir(self)
    }
    fn runtime_dir(&self) -> Option<PathBuf> {
        <Windows as AppStrategy>::runtime_dir(self)
    }
}

/// CliContext holds the global context for the meshx CLI, including output kind and directories
///
/// It is used to manage configuration, data, and cache directories based on the XDG Base Directory Specification,
/// or a custom configuration if needed.
#[derive(Debug, Clone)]
pub struct CliContext {
    /// Application strategy to access configuration directories.
    app_strategy: Arc<dyn DirectoryStrategy>,
    // path to global config. Usually inside XDG config dir
    config: Option<PathBuf>,
    // path to project dir. Usually current working dir
    project_dir: PathBuf,
    // never prompt: set by --non-interactive or when stdin is not a terminal
    non_interactive: bool,
    // what `--meters` asked to measure about guests
    meters: wash_runtime::observability::MeterKind,
    // where meshx was started, before it moved into the project dir; paths
    // the user typed (e.g. an output file) are relative to this
    original_working_dir: PathBuf,
}

impl Deref for CliContext {
    type Target = Arc<dyn DirectoryStrategy>;

    fn deref(&self) -> &Arc<dyn DirectoryStrategy> {
        &self.app_strategy
    }
}

/// Builder for constructing a CliContext
#[derive(Default)]
pub struct CliContextBuilder {
    non_interactive: bool,
    meters: wash_runtime::observability::MeterKind,
    config: Option<PathBuf>,
    project_dir: Option<PathBuf>,
}

impl CliContextBuilder {
    pub fn non_interactive(mut self, non_interactive: bool) -> Self {
        self.non_interactive = non_interactive;
        self
    }

    /// What hosts this process runs measure about their guests (`--meters`).
    pub fn meters(mut self, meters: wash_runtime::observability::MeterKind) -> Self {
        self.meters = meters;
        self
    }

    pub fn config(mut self, config: PathBuf) -> Self {
        self.config = Some(config);
        self
    }

    pub fn project_dir(mut self, project_dir: PathBuf) -> Self {
        self.project_dir = Some(project_dir);
        self
    }

    /// Build the CliContext
    pub async fn build(self) -> anyhow::Result<CliContext> {
        let app_strategy: Arc<dyn DirectoryStrategy> = Arc::new(
            choose_app_strategy(AppStrategyArgs {
                top_level_domain: "com.meshx".to_string(),
                author: "MeshX Team".to_string(),
                app_name: "meshx".to_string(),
            })
            .context("failed to to determine file system strategy")?,
        );

        if app_strategy.data_dir().exists() {
            trace!(
                dir = ?app_strategy.data_dir(),
                "data directory already exists, skipping creation"
            );
        } else {
            debug!(
                dir = ?app_strategy.data_dir(),
                "creating data directory for meshx CLI"
            );
            tokio::fs::create_dir_all(app_strategy.data_dir())
                .await
                .context("failed to create data directory")?;
        }

        if app_strategy.cache_dir().exists() {
            trace!(
                dir = ?app_strategy.cache_dir(),
                "cache directory already exists, skipping creation"
            );
        } else {
            debug!(
                dir = ?app_strategy.cache_dir(),
                "creating cache directory for meshx CLI"
            );
            tokio::fs::create_dir_all(app_strategy.cache_dir())
                .await
                .context("failed to create cache directory")?;
        }

        if app_strategy.config_dir().exists() {
            trace!(
                dir = ?app_strategy.config_dir(),
                "config directory already exists, skipping creation"
            );
        } else {
            debug!(
                dir = ?app_strategy.config_dir(),
                "creating config directory for meshx CLI"
            );
            tokio::fs::create_dir_all(app_strategy.config_dir())
                .await
                .context("failed to create config directory")?;
        }

        let project_dir = match &self.project_dir {
            Some(dir) => dir.clone(),
            None => std::env::current_dir()?,
        };

        let original_working_dir = std::env::current_dir().unwrap_or_else(|_| project_dir.clone());
        // Change working directory to project path
        std::env::set_current_dir(&project_dir).context("failed to open project directory")?;

        let ctx = CliContext {
            app_strategy,
            project_dir,
            config: self.config,
            non_interactive: self.non_interactive,
            meters: self.meters,
            original_working_dir,
        };

        Ok(ctx)
    }
}

impl CliContext {
    /// Creates a new CliContext builder with default settings
    pub fn builder() -> CliContextBuilder {
        CliContextBuilder::default()
    }

    /// The directory meshx was started in, before it moved into the project
    /// directory. Resolve relative paths the user typed against this.
    pub fn original_working_dir(&self) -> &PathBuf {
        &self.original_working_dir
    }

    /// What hosts this process runs measure about their guests (`--meters`).
    pub fn meters(&self) -> wash_runtime::observability::MeterKind {
        self.meters
    }

    /// Whether prompts are disabled (`--non-interactive`, or stdin is not a terminal)
    pub fn is_non_interactive(&self) -> bool {
        self.non_interactive
    }

    /// Ask a yes/no question. Returns `default` without asking when
    /// non-interactive, so a caller decides what an unattended run means.
    pub fn request_confirmation(
        &self,
        prompt: impl Into<String>,
        default: bool,
    ) -> anyhow::Result<bool> {
        if self.non_interactive {
            return Ok(default);
        }
        restore_cursor_on_interrupt();
        dialoguer::Confirm::new()
            .with_prompt(prompt)
            .default(default)
            .interact()
            .context("failed to read confirmation")
    }

    #[instrument(level = "debug", skip(self))]
    pub async fn check_new_version(&self) -> anyhow::Result<bool> {
        debug!("checking for new version of meshx");

        let new_version_available = self.app_strategy.in_cache_dir("new_version_available.txt");
        if new_version_available.exists() {
            trace!(
                ?new_version_available,
                "found new_version_available.txt in cache directory"
            );
            let contents = tokio::fs::read_to_string(&new_version_available)
                .await
                .context("failed to read new_version_available.txt")?;
            if let (Ok(new_ver), Ok(cur_ver)) = (
                semver::Version::parse(contents.trim()),
                semver::Version::parse(CARGO_PKG_VERSION),
            ) && new_ver > cur_ver
            {
                return Ok(true);
            }
        }

        if let Ok(release) = fetch_latest_release_public().await {
            trace!(?release, "fetched latest release from GitHub");
            let tagged_version = release
                .tag_name
                .strip_prefix("meshx-v")
                .unwrap_or(&release.tag_name);

            debug!(ver = ?tagged_version, "determined tagged version");
            if let Ok(new_ver) = semver::Version::parse(tagged_version)
                && let Ok(cur_ver) = semver::Version::parse(CARGO_PKG_VERSION)
            {
                debug!(cur_ver = ?cur_ver, new_ver = ?new_ver, "comparing versions");
                if new_ver > cur_ver {
                    // Write the new version to the cache file
                    tokio::fs::write(&new_version_available, tagged_version)
                        .await
                        .context("failed to write new version to cache file")?;
                    return Ok(true);
                }
            }
        } else {
            debug!("failed to check for latest release, continuing without update check");
        }

        Ok(false)
    }

    pub fn user_config_path(&self) -> std::path::PathBuf {
        if let Some(config) = &self.config {
            return config.clone();
        }

        locate_user_config(&self.config_dir())
    }

    pub fn project_dir(&self) -> &PathBuf {
        &self.project_dir
    }

    pub fn project_config_path(&self) -> PathBuf {
        locate_project_config(self.project_dir())
    }

    pub fn load_config<T>(&self, overrides: Option<T>) -> anyhow::Result<Config>
    where
        T: Serialize + Into<Config>,
    {
        load_config(
            &self.user_config_path(),
            Some(self.project_dir()),
            overrides,
        )
    }

    /// Fetches the meshx configuration from the config file located in the XDG config directory,
    /// creating it with default values if it does not exist.
    pub async fn ensure_config(&self, project_dir: Option<&Path>) -> anyhow::Result<Config> {
        let config_path = self.user_config_path();

        // Check if the config file exists, if not create it with defaults
        if !config_path.exists() {
            debug!(
                ?config_path,
                "config file not found, creating with defaults"
            );
            generate_default_config(&config_path, false).await?;
        }

        // Load the configuration using the hierarchical configuration system
        load_config(&self.user_config_path(), project_dir, None::<Config>)
    }
}

/// Leaves a terminal usable when a prompt is interrupted: dialoguer hides the
/// cursor while it reads, and the default disposition for `SIGINT` would end
/// the process with it still hidden.
///
/// Installed only around prompts, not at startup: it exits, which is right for
/// a command sitting on a prompt but would cut short a command that runs its
/// own shutdown (see [`signal::arm`]).
fn restore_cursor_on_interrupt() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        if let Err(e) = ctrlc::set_handler(|| {
            let _ = dialoguer::console::Term::stdout().show_cursor();
            // Exit with standard SIGINT code (128 + 2)
            std::process::exit(130);
        }) {
            tracing::warn!(err = ?e, "failed to set ctrl_c handler, an interrupted prompt may leave the cursor hidden");
        }
    });
}

/// Test helpers: a [CliContext] rooted in a temp dir, built without touching
/// the real config dirs or the process cwd (which [CliContextBuilder::build] changes).
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    #[derive(Debug)]
    struct TempDirs(PathBuf);

    impl DirectoryStrategy for TempDirs {
        fn home_dir(&self) -> &Path {
            &self.0
        }
        fn config_dir(&self) -> PathBuf {
            self.0.join("config")
        }
        fn data_dir(&self) -> PathBuf {
            self.0.join("data")
        }
        fn cache_dir(&self) -> PathBuf {
            self.0.join("cache")
        }
        fn state_dir(&self) -> Option<PathBuf> {
            None
        }
        fn runtime_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    use std::{net::SocketAddr, time::Duration};

    use anyhow::{Result, ensure};
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpListener,
        task::JoinHandle,
        time::timeout,
    };

    const WAIT: Duration = Duration::from_secs(10);

    /// One canned HTTP response. `content_length` may disagree with `body` to
    /// simulate a truncated transfer.
    pub(crate) struct Response {
        pub status: u16,
        pub body: Vec<u8>,
        pub content_length: usize,
    }

    impl Response {
        pub(crate) fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
            let body = body.into();
            Self {
                status,
                content_length: body.len(),
                body,
            }
        }
    }

    /// The request line of one request the fixture answered.
    pub(crate) struct Request {
        pub target: String,
        pub headers: http::HeaderMap,
    }

    /// A loopback HTTP/1.1 server that answers one connection per response, in
    /// order, and records what it was asked.
    pub(crate) struct HttpFixture {
        pub address: SocketAddr,
        task: Option<JoinHandle<Result<Vec<Request>>>>,
    }

    impl HttpFixture {
        pub(crate) async fn start(responses: Vec<Response>) -> Result<Self> {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            let task = tokio::spawn(async move {
                let mut requests = Vec::new();
                for response in responses {
                    let (mut socket, _) = timeout(WAIT, listener.accept()).await??;
                    // Drain the request headers before closing to avoid a TCP reset.
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        ensure!(request.len() < 64 * 1024, "request headers too large");
                        request.push(timeout(WAIT, socket.read_u8()).await??);
                    }
                    let request = String::from_utf8(request)?;
                    let mut lines = request.lines();
                    let target = lines.next().context("missing request line")?.to_owned();
                    let mut headers = http::HeaderMap::new();
                    for line in lines.filter(|line| !line.is_empty()) {
                        let (name, value) = line
                            .split_once(':')
                            .with_context(|| format!("invalid header: {line}"))?;
                        headers.append(
                            http::HeaderName::from_bytes(name.trim().as_bytes())?,
                            http::HeaderValue::from_str(value.trim())?,
                        );
                    }
                    requests.push(Request { target, headers });
                    let Response {
                        status,
                        body,
                        content_length,
                    } = response;
                    socket
                        .write_all(
                            format!(
                                "HTTP/1.1 {status} Test\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n"
                            )
                            .as_bytes(),
                        )
                        .await?;
                    socket.write_all(&body).await?;
                }
                Ok(requests)
            });
            Ok(Self {
                address,
                task: Some(task),
            })
        }

        /// Waits for every response to be served and returns the requests.
        pub(crate) async fn finish(&mut self) -> Result<Vec<Request>> {
            let task = self.task.take().context("fixture already finished")?;
            timeout(WAIT, task).await??
        }
    }

    impl Drop for HttpFixture {
        fn drop(&mut self) {
            if let Some(task) = &self.task {
                task.abort();
            }
        }
    }

    /// A non-interactive context whose dirs and project live under `root`.
    pub(crate) fn context(root: &Path) -> CliContext {
        CliContext {
            app_strategy: Arc::new(TempDirs(root.join(".meshx-test-dirs"))),
            project_dir: root.to_path_buf(),
            config: None,
            non_interactive: true,
            meters: wash_runtime::observability::MeterKind::Off,
            original_working_dir: root.to_path_buf(),
        }
    }

    #[test]
    fn request_confirmation_returns_the_default_when_non_interactive() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = context(temp.path());
        assert!(ctx.is_non_interactive());
        assert!(ctx.request_confirmation("proceed?", true).unwrap());
        assert!(
            !ctx.request_confirmation("run untrusted setup?", false)
                .unwrap()
        );
    }
}
