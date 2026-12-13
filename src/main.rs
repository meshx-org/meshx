use std::io::{BufWriter, IsTerminal};
use std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use clap_complete::generate;
use tracing::{Level, error, info, instrument, trace};

use meshx::cli::{
    CONFIG_DIR_NAME, CliCommand, CliCommandExt, CliContext, CommandOutput, OutputKind,
    WASH_CONFIG_DIR_NAME,
};

#[derive(Debug, Clone, Parser)]
#[clap(
    name = "meshx",
    about,
    version,
    arg_required_else_help = true,
    disable_help_subcommand = true,
    subcommand_required = true,
    subcommand_value_name = "COMMAND|PLUGIN",
    color = clap::ColorChoice::Auto
)]
struct Cli {
    #[clap(
        short = 'o',
        long = "output",
        default_value = "text",
        help = "Specify output format (text or json)",
        global = true
    )]
    pub(crate) output: OutputKind,

    #[clap(
        long = "help-markdown",
        help = "Print help in markdown format (conflicts with --help and --output json)",
        hide = true,
        global = true
    )]
    help_markdown: bool,

    #[clap(
        short = 'l',
        long = "log-level",
        default_value = "info",
        help = "Set the log level, for the console and for OpenTelemetry export (trace, debug, info, warn, error)",
        global = true
    )]
    log_level: Level,

    #[clap(long = "verbose", help = "Enable verbose output", global = true)]
    verbose: bool,

    #[clap(
        long = "non-interactive",
        help = "Run in non-interactive mode (skip terminal checks for host exec). Automatically enabled when stdin is not a TTY",
        global = true
    )]
    non_interactive: bool,

    #[clap(
        long = "user-config",
        help = "Path to user configuration file.",
        global = true
    )]
    user_config: Option<PathBuf>,

    /// What to measure about guests run by `meshx dev` and `meshx host`:
    /// `off`, `duration`, or `fuel`.
    ///
    /// `duration` counts invocations and failures and times them, for two
    /// clock reads a call. `fuel` adds an exact count of the operations a guest
    /// executed, at the price of a counter compiled into every block of its
    /// code. Exported as OpenTelemetry metrics when `OTEL_*` export is set up.
    #[clap(long = "meters", global = true, default_value = "duration")]
    meters: wash_runtime::observability::MeterKind,

    /// Path to the project directory
    #[clap(short = 'C', default_value = find_project_root().into_os_string())]
    project_path: PathBuf,

    #[clap(subcommand)]
    command: Option<MeshXCliCommand>,
}

/// The main CLI commands for MeshX
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Subcommand)]
enum MeshXCliCommand {
    /// Authenticate with MeshX ID
    #[clap(name = "auth")]
    Auth(meshx::cli::auth::AuthCommand),
    /// Build a Wasm component
    #[clap(name = "build")]
    Build(meshx::cli::component_build::ComponentBuildCommand),
    /// Generate shell completions
    #[clap(name = "completion")]
    Completion(meshx::cli::completion::CompletionCommand),
    /// View configuration for meshx
    #[clap(name = "config", subcommand)]
    Config(meshx::cli::config::ConfigCommand),
    /// Start a development server for a Wasm component
    #[clap(name = "dev")]
    Dev(meshx::cli::dev::DevCommand),
    /// Run a host that takes workloads from a controller over vsock or a Unix socket
    #[clap(name = "host")]
    Host(meshx::cli::host::HostCommand),
    /// Deploy a manifest to MeshX Cloud
    #[clap(name = "deploy")]
    Deploy(meshx::cli::deploy::DeployCommand),
    /// Check the health of your meshx installation and environment
    #[clap(name = "doctor")]
    Doctor(meshx::cli::doctor::DoctorCommand),
    /// Show the WIT (imports and exports) of a component, from a file or an OCI reference
    #[clap(name = "inspect")]
    Inspect(meshx::cli::inspect::InspectCommand),
    /// Render manifests with their drivers and show or write what a target would apply
    #[clap(name = "render")]
    Render(meshx::cli::render::RenderCommand),
    /// Run a render that `meshx render --target compose` wrote (what its container runs)
    #[clap(name = "run")]
    Run(meshx::cli::run::RunCommand),
    /// Create a new project from a template or git repository
    #[clap(name = "new")]
    New(meshx::cli::new::NewCommand),
    /// Push or pull Wasm components to or from an OCI registry
    #[clap(name = "oci")]
    Oci(meshx::cli::oci::OciArgs),
    /// Update MeshX to the latest version
    #[clap(name = "update", alias = "upgrade")]
    Update(meshx::cli::update::UpdateCommand),
    /// Manage WIT dependencies
    #[clap(name = "wit")]
    Wit(meshx::cli::wit::WitArgs),
}

impl CliCommand for MeshXCliCommand {
    /// Handle the MeshX command
    #[instrument(level = "debug", skip_all, name = "meshx")]
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        match self {
            MeshXCliCommand::Auth(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Completion(cmd) => {
                // Handle completion generation directly here since we need access to the full CLI
                let mut meshx_cmd = Cli::command();

                let cli_name = meshx_cmd.get_name().to_owned();
                generate(
                    cmd.shell(),
                    &mut meshx_cmd,
                    cli_name,
                    &mut std::io::stdout(),
                );

                Ok(CommandOutput::ok("", None))
            }
            MeshXCliCommand::Dev(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Host(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Deploy(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Update(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Build(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::New(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Doctor(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Config(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Wit(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Inspect(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Render(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Run(cmd) => cmd.handle(ctx).await,
            MeshXCliCommand::Oci(cmd) => cmd.handle(ctx).await,
        }
    }

    fn enable_pre_hook(&self) -> Option<()> {
        match self {
            MeshXCliCommand::Auth(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Completion(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Dev(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Host(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Deploy(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Update(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Build(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::New(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Doctor(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Config(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Wit(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Inspect(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Render(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Run(cmd) => cmd.enable_pre_hook(),
            MeshXCliCommand::Oci(cmd) => cmd.enable_pre_hook(),
        }
    }

    fn enable_post_hook(&self) -> Option<()> {
        match self {
            MeshXCliCommand::Auth(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Completion(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Dev(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Host(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Deploy(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Update(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Build(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::New(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Doctor(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Config(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Wit(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Inspect(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Render(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Run(cmd) => cmd.enable_post_hook(),
            MeshXCliCommand::Oci(cmd) => cmd.enable_post_hook(),
        }
    }
}

#[tokio::main]
async fn main() {
    let meshx_cmd = Cli::command();

    // Check for --non-interactive flag before parsing (to avoid requiring plugin commands to be registered)
    let non_interactive_flag = std::env::args().any(|arg| arg == "--non-interactive");

    // Auto-detect non-interactive mode if stdin is not a TTY or flag is set
    let non_interactive = non_interactive_flag || !std::io::stdin().is_terminal();

    let matches = meshx_cmd.get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    // As early as possible, so everything below is logged and, when `OTEL_*`
    // asks for it, exported. Console logging always works: an exporter that
    // cannot be built is a warning, not an exit.
    let observability_shutdown = match wash_runtime::observability::initialize_observability(
        cli.log_level,
        !non_interactive,
        cli.verbose,
    ) {
        Ok(shutdown) => shutdown,
        Err(e) => exit_with_output(
            &mut std::io::stderr(),
            CommandOutput::error(format!("failed to initialize observability: {e:#}"), None)
                .with_output_kind(cli.output),
        ),
    };

    // Create global context with output kind and directory paths, honouring
    // `-C <project>` and `--user-config <file>`
    let mut ctx_builder = CliContext::builder()
        .non_interactive(non_interactive)
        .meters(cli.meters)
        .project_dir(cli.project_path.clone());
    if let Some(user_config) = &cli.user_config {
        ctx_builder = ctx_builder.config(user_config.clone());
    }
    let ctx = match ctx_builder.build().await {
        Ok(ctx) => ctx,
        Err(e) => {
            error!(error = ?e, "failed to infer global context");
            observability_shutdown();
            exit_with_output(
                &mut std::io::stdout(),
                CommandOutput::error(format!("{e:#}"), None).with_output_kind(cli.output),
            );
        }
    };
    trace!(ctx = ?ctx, "inferred global context");

    trace!(cli = ?cli, "parsed CLI");

    // Implements clap_markdown for markdown generation of command line documentation. Most straightforward way to invoke is probably `meshx app get --help-markdown > help.md`
    if cli.help_markdown {
        clap_markdown::print_help_markdown::<Cli>();
        std::process::exit(0);
    };

    // Use a buffered writer to prevent broken pipe errors
    let mut stdout_buf = BufWriter::new(std::io::stdout());

    // Recommend a new version of MeshX if available
    if !non_interactive &&
        ctx
        .check_new_version()
        .await
        .is_ok_and(|new_version| new_version)
        // Don't show the update message if the user is updating
        && !matches!(cli.command, Some(MeshXCliCommand::Update(_)))
    {
        info!(
            "a new version of MeshX is available! Update to the latest version with `meshx update`"
        );
    }

    let command_output = if let Some(command) = cli.command {
        run_command(ctx, command).await
    } else {
        Ok(CommandOutput::error(
            "No command provided. Use `meshx --help` to see available commands.",
            None,
        ))
    };

    // `exit_with_output` ends the process, which would drop whatever the
    // exporters are still batching.
    observability_shutdown();

    exit_with_output(
        &mut stdout_buf,
        command_output
            .unwrap_or_else(|e| {
                // Use {e:#} to show the error chain without the backtrace
                CommandOutput::error(format!("{e:#}"), None).with_output_kind(cli.output)
            })
            .with_output_kind(cli.output),
    )
}

/// Helper function to execute a command that impl's [`CliCommand`], returning the output
async fn run_command<C>(ctx: CliContext, command: C) -> anyhow::Result<CommandOutput>
where
    C: CliCommand + std::fmt::Debug,
{
    trace!(command = ?command, "running command pre-hook");
    if let Err(e) = command.pre_hook(&ctx).await {
        error!(error = ?e, "failed to run pre-hook for command");
        return Ok(CommandOutput::error(e, None));
    }

    trace!(command = ?command, "handling command");
    let command_output = command.handle(&ctx).await;

    trace!(command = ?command, "running command post-hook");
    if let Err(e) = command.post_hook(&ctx).await {
        error!(error = ?e, "failed to run post-hook for command");
        return Ok(CommandOutput::error(e, None));
    }

    command_output
}

/// Helper function to ensure that we're exiting the program consistently and with the correct output format.
fn exit_with_output(stdout: &mut impl std::io::Write, output: CommandOutput) -> ! {
    let (message, success) = output.render();
    writeln!(stdout, "{message}").expect("failed to write output to stdout");
    stdout.flush().expect("failed to flush stdout");
    if success {
        std::process::exit(0);
    } else {
        std::process::exit(1);
    }
}

fn find_project_root() -> PathBuf {
    let fallback = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut current_dir = match fallback.canonicalize() {
        Ok(dir) => dir,
        Err(_) => return fallback,
    };

    loop {
        // A meshx project, or an upstream wash project/template
        if current_dir.join(CONFIG_DIR_NAME).exists()
            || current_dir.join(WASH_CONFIG_DIR_NAME).exists()
        {
            return current_dir;
        }

        if let Some(parent) = current_dir.parent() {
            current_dir = parent.to_path_buf();
        } else {
            break;
        }
    }

    fallback
}
