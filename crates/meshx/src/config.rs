//! Contains the [Config] struct and related functions for managing
//! meshx configuration, including loading, saving, and merging configurations
//! with explicit defaults.

use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use figment::{
    Figment,
    providers::{Env, Format, Json, Toml, Yaml},
};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::{
    cli::{CONFIG_DIR_NAME, CONFIG_FILE_NAME, VALID_CONFIG_FILES, WASH_CONFIG_DIR_NAME},
    wit::{WitConfig, WitRegistry},
};

/// Main meshx configuration structure with hierarchical merging support and explicit defaults
///
/// The "global" [Config] is stored under the user's XDG_CONFIG_HOME directory
/// (typically `~/.config/meshx/config.yaml`), while the "local" project configuration
/// is stored in the project's `.meshx/config.yaml` file. This allows for both reasonable
/// global defaults and project-specific overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Version of the configuration schema (default: current Cargo package version)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Build configuration for different project types (default: empty/optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildConfig>,

    /// MeshX dev configuration (default: empty/optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dev: Option<DevConfig>,

    /// WIT dependency management configuration (default: empty/optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wit: Option<WitConfig>,

    /// Template settings read by `meshx new` from a freshly cloned template
    /// (default: empty/optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<NewConfig>,
    // TODO(#15): Support dev config which can be overridden in local project config
    // e.g. for runtime config, http ports, etc
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            build: None,
            dev: None,
            wit: None,
            new: None,
        }
    }
}

/// Settings a template ships for `meshx new`
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewConfig {
    /// Setup command run in the new project after it is created, e.g.
    /// `cargo update`. `meshx new` asks before running it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl Config {
    /// Get the WIT directory from the configuration, defaulting to "./wit" if not set
    pub fn wit_dir(&self) -> PathBuf {
        if let Some(wit_config) = &self.wit
            && let Some(wit_dir) = &wit_config.wit_dir
        {
            return wit_dir.clone();
        }
        PathBuf::from("wit")
    }

    /// Get the development configuration, defaulting to [DevConfig::default()] if not set
    pub fn dev(&self) -> DevConfig {
        self.dev.clone().unwrap_or_default()
    }

    pub fn build(&self) -> BuildConfig {
        self.build.clone().unwrap_or_default()
    }

    /// Check values that parse fine but that meshx would reject or misuse at runtime.
    ///
    /// All problems are reported at once, one per line of the returned error.
    /// Check values the schema can't express. `project_dir` resolves relative
    /// paths, such as local `wit.sources`.
    pub fn validate(&self, project_dir: &Path) -> Result<()> {
        let mut errors = Vec::new();

        if let Some(build) = &self.build {
            if build
                .command
                .as_deref()
                .is_some_and(|c| c.trim().is_empty())
            {
                errors.push("build.command must not be empty".to_string());
            }
            if build
                .component_path
                .as_ref()
                .is_some_and(|p| p.as_os_str().is_empty())
            {
                errors.push("build.component_path must not be empty".to_string());
            }
        }

        if let Some(dev) = &self.dev {
            if let Some(address) = &dev.address
                && let Err(e) = address.parse::<SocketAddr>()
            {
                errors.push(format!(
                    "dev.address '{address}' is not a valid socket address (e.g. 0.0.0.0:8080): {e}"
                ));
            }
            match (&dev.tls_cert_path, &dev.tls_key_path) {
                (Some(_), None) => errors
                    .push("dev.tls_cert_path is set but dev.tls_key_path is missing".to_string()),
                (None, Some(_)) => errors
                    .push("dev.tls_key_path is set but dev.tls_cert_path is missing".to_string()),
                (None, None) if dev.tls_ca_path.is_some() => errors.push(
                    "dev.tls_ca_path requires dev.tls_cert_path and dev.tls_key_path".to_string(),
                ),
                _ => {}
            }
        }

        if let Some(wit) = &self.wit
            && let Err(e) = wit.validate(project_dir)
        {
            errors.extend(e.to_string().lines().map(str::to_string));
        }

        if errors.is_empty() {
            Ok(())
        } else {
            bail!("{}", errors.join("\n"))
        }
    }
}

/// Configuration for building WebAssembly components
///
/// # Example
///
/// ```yaml
/// build:
///   command: cargo build --target wasm32-wasip2 --release
///   component_path: target/wasm32-wasip2/release/my_component.wasm
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BuildConfig {
    /// Command to build the component
    pub command: Option<String>,
    /// Environment variables to set when running the build command
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    /// Expected path to the built Wasm component artifact
    /// If not specified, defaults to `<project-dir>.wasm`.
    /// Relative paths are resolved against the project directory.
    /// Exposed to build commands via `MESHX_COMPONENT_PATH` env var.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DevConfig {
    /// Address for the dev server to bind to (default: "0.0.0.0:8080")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,

    /// TLS for the dev server: cert and key go together, the CA (for client
    /// certificates) is optional. `--tls-*` flags override these.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_cert_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_key_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_ca_path: Option<PathBuf>,

    /// Offer `wasi:otel` to components, so they export their own spans, logs
    /// and metrics through meshx's OpenTelemetry exporters (`OTEL_*`).
    #[serde(default)]
    pub wasi_otel: bool,

    /// Optional path for WASI keyvalue filesystem storage. If not set, an in-memory store is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wasi_keyvalue_path: Option<PathBuf>,

    /// Optional path for WASI blobstore filesystem storage, relative to the
    /// project directory. `--blobstore-root` overrides it; unset, a folder in
    /// the meshx data directory is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wasi_blobstore_path: Option<PathBuf>,

    /// Keys under `dev:` that meshx doesn't read, so `meshx dev` can say so
    /// instead of silently ignoring them. Never written back out.
    #[serde(flatten, default, skip_serializing)]
    pub unused: BTreeMap<String, serde_json::Value>,
}

/// `dev:` keys that earlier meshx versions advertised but `meshx dev` never
/// read: what runs comes from the manifest.
pub const RETIRED_DEV_KEYS: [&str; 6] = [
    "command",
    "service",
    "service_file",
    "components",
    "volumes",
    "host_interfaces",
];

/// `dev.wasi_webgpu`: meshx no longer builds in `wasi:webgpu`, so the key is
/// reported rather than rejected, and old configs keep loading.
pub const RETIRED_WEBGPU_KEY: &str = "wasi_webgpu";

impl DevConfig {
    /// One warning per `dev:` key that has no effect.
    pub fn unused_key_warnings(&self) -> Vec<String> {
        self.unused
            .keys()
            .map(|key| {
                if key == RETIRED_WEBGPU_KEY {
                    format!(
                        "dev.{key} has no effect: this version of meshx does not offer \
                         wasi:webgpu"
                    )
                } else if RETIRED_DEV_KEYS.contains(&key.as_str()) {
                    format!(
                        "dev.{key} has no effect: `meshx dev` runs the workloads in its manifest \
                         file; declare components, services, volumes and host interfaces there"
                    )
                } else {
                    format!("dev.{key} is not a meshx setting and is ignored")
                }
            })
            .collect()
    }
}

/// Load configuration with hierarchical merging
/// Order of precedence (lowest to highest):
/// 1. Default values
/// 2. Global config (~/.meshx/config.yaml)
/// 3. Local project config (.meshx/config.yaml)
/// 4. Environment variables (MESHX_ prefix)
/// 5. Command line arguments
///
/// # Arguments
/// - `global_config_path`:
pub fn load_config<T>(
    global_config_path: &Path,
    project_dir: Option<&Path>,
    cli_args: Option<T>,
) -> Result<Config>
where
    T: Serialize + Into<Config>,
{
    let mut figment = Figment::new();

    // Start with defaults
    figment = figment.merge(figment::providers::Serialized::defaults(Config::default()));

    // Global config file
    if global_config_path.exists() {
        figment = figment.merge(load_config_file(global_config_path)?);
    }

    // Local project config: `.meshx/config.*`, or an upstream `.wash/config.*`
    if let Some(project_dir) = project_dir
        && let Some(project_config_path) = find_project_config(project_dir)
    {
        if is_wash_config(&project_config_path) {
            // A wash config may use keys or shapes meshx doesn't share; read
            // what fits and skip the file rather than fail every command.
            match load_config_from_file(&project_config_path) {
                Ok(_) => {
                    debug!(path = %project_config_path.display(), "using wash project config");
                    figment = figment.merge(load_config_file(&project_config_path)?);
                }
                Err(e) => warn!(
                    path = %project_config_path.display(),
                    "ignoring wash project config that meshx cannot read: {e:#}"
                ),
            }
        } else {
            figment = figment.merge(load_config_file(&project_config_path)?);
        }
    }

    // Environment variables with MESHX_ prefix
    figment = figment.merge(Env::prefixed("MESHX_"));

    // TODO(#16): There's more testing to be done here to ensure that CLI args can override existing
    // config without replacing present values with empty values.
    if let Some(args) = cli_args {
        // Convert CLI args to configuration format
        let cli_config: Config = args.into();
        figment = figment.merge(figment::providers::Serialized::defaults(cli_config));
    }

    figment
        .extract()
        .context("Failed to load meshx configuration")
}

/// Load one config file on its own, without defaults, user config or
/// environment overrides. Unknown keys are ignored, as in normal loading.
pub fn load_config_from_file(path: &Path) -> Result<Config> {
    Figment::new()
        .merge(load_config_file(path)?)
        .extract()
        .with_context(|| format!("failed to load config file '{}'", path.display()))
}

/// The project config meshx reads, if any: `.meshx/config.*` first, then an
/// upstream wash project's `.wash/config.*`. To find where meshx writes its
/// own project config, use [`locate_project_config`].
pub fn find_project_config(project_dir: &Path) -> Option<PathBuf> {
    [CONFIG_DIR_NAME, WASH_CONFIG_DIR_NAME]
        .iter()
        .flat_map(|dir| {
            VALID_CONFIG_FILES
                .iter()
                .map(move |file| project_dir.join(dir).join(file))
        })
        .find(|path| path.is_file())
}

/// Whether `path` is a config file in a `.wash` directory.
pub fn is_wash_config(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|dir| dir == WASH_CONFIG_DIR_NAME)
}

/// Where meshx's own project config is (or would be created): the existing
/// `.meshx/config.*`, else `.meshx/config.yaml`. Never a `.wash` file.
pub fn locate_project_config(project_dir: &Path) -> PathBuf {
    for file_name in VALID_CONFIG_FILES.iter() {
        let config_path = project_dir.join(CONFIG_DIR_NAME).join(file_name);
        if config_path.exists() {
            return config_path;
        }
    }

    project_dir.join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME)
}

pub fn locate_user_config(dot_dir: &Path) -> PathBuf {
    for file_name in VALID_CONFIG_FILES.iter() {
        let config_path = dot_dir.join(file_name);
        if config_path.exists() {
            return config_path;
        }
    }

    dot_dir.join(CONFIG_FILE_NAME)
}

fn load_config_file(file_path: &Path) -> Result<Figment> {
    let mut figment = Figment::new();

    match file_path.extension().and_then(|s| s.to_str()) {
        Some("yaml") | Some("yml") => {
            figment = figment.merge(Yaml::file_exact(file_path));
        }
        Some("json") => {
            figment = figment.merge(Json::file_exact(file_path));
        }
        Some("toml") => {
            figment = figment.merge(Toml::file_exact(file_path));
        }
        Some(ext) => {
            bail!("Unsupported global config file extension: {}", ext);
        }
        None => {
            bail!(
                "Global config file has no extension: {}",
                file_path.display()
            );
        }
    }

    Ok(figment)
}

/// Save configuration to specified path
pub async fn save_config(config: &Config, path: &Path) -> Result<()> {
    // Ensure directory exists
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            format!(
                "Failed to create config directory: {parent}",
                parent = parent.display()
            )
        })?;
    }

    let yaml_config =
        serde_yaml_ng::to_string(config).context("Failed to serialize configuration")?;

    tokio::fs::write(path, yaml_config)
        .await
        .with_context(|| format!("failed to write config file: {}", path.display()))?;

    Ok(())
}

/// Get the local project configuration file path
pub fn local_config_path(project_dir: &Path) -> PathBuf {
    project_dir.join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME)
}

/// Generate a default configuration file with all explicit defaults
/// This is useful for `meshx config init` command
pub async fn generate_default_config(path: &Path, force: bool) -> Result<()> {
    generate_config(path, force, false).await
}

/// Write a new configuration file at `path`, in the format given by its extension
/// (`.yaml`/`.yml`, `.json` or `.toml`).
///
/// With `example` set the file is populated with every field meshx supports (see
/// [example_config]); otherwise it contains [Config::default()]. Refuses to overwrite an
/// existing file unless `force` is set, and refuses to create a second config file next
/// to an existing one in another format, since only one of them would be loaded.
pub async fn generate_config(path: &Path, force: bool, example: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "Configuration file already exists at {}. Use --force to overwrite",
            path.display()
        );
    }

    if let Some(other) = sibling_config_files(path).first() {
        bail!(
            "another configuration file already exists at {}; meshx only loads one config file per directory, so remove it before creating {}",
            other.display(),
            path.display()
        );
    }

    let content = render_config(path, example)?;

    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("failed to create config directory: {}", parent.display()))?;
    }

    tokio::fs::write(path, content)
        .await
        .with_context(|| format!("failed to write config file: {}", path.display()))?;

    info!(config_path = %path.display(), example, "generated configuration");
    Ok(())
}

/// Other recognised config files (see [VALID_CONFIG_FILES]) in the same directory as `path`.
/// Empty when `path` itself is not named like a recognised config file.
fn sibling_config_files(path: &Path) -> Vec<PathBuf> {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    if !VALID_CONFIG_FILES.contains(&file_name) {
        return Vec::new();
    }
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    VALID_CONFIG_FILES
        .iter()
        .filter(|name| **name != file_name)
        .map(|name| dir.join(name))
        .filter(|p| p.exists())
        .collect()
}

/// Serialize a default or example config in the format implied by the extension of `path`.
fn render_config(path: &Path, example: bool) -> Result<String> {
    const HEADER: &str = "# meshx configuration. Run `meshx config init --example` to see every \
                          supported field, and `meshx config validate` to check this file.\n";

    let config = if example {
        example_config()
    } else {
        Config::default()
    };

    match path.extension().and_then(|e| e.to_str()) {
        Some("yaml") | Some("yml") => {
            if example {
                Ok(example_yaml())
            } else {
                let yaml = serde_yaml_ng::to_string(&config)
                    .context("failed to serialize config to YAML")?;
                Ok(format!("{HEADER}{yaml}"))
            }
        }
        Some("json") => {
            let mut json = serde_json::to_string_pretty(&config)
                .context("failed to serialize config to JSON")?;
            json.push('\n');
            Ok(json)
        }
        Some("toml") => {
            let toml = toml::to_string(&config).context("failed to serialize config to TOML")?;
            Ok(format!("{HEADER}{toml}"))
        }
        Some(ext) => bail!(
            "unsupported config file extension '{ext}' for {}; use .yaml, .yml, .json or .toml",
            path.display()
        ),
        None => bail!("config file has no extension: {}", path.display()),
    }
}

/// A [Config] with every field meshx supports filled in with illustrative values.
///
/// Struct literals are spelled out in full (no `..Default::default()`) on purpose: adding a
/// field to any of these structs then fails to compile here until the example covers it,
/// which keeps `meshx config init --example` and the unknown-key check of
/// [validate_config_file] in step with the schema.
pub fn example_config() -> Config {
    Config {
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        build: Some(BuildConfig {
            command: Some("cargo build --target wasm32-wasip2 --release".to_string()),
            env: HashMap::from([("RUSTFLAGS".to_string(), "-C opt-level=s".to_string())]),
            component_path: Some(PathBuf::from("target/wasm32-wasip2/release/component.wasm")),
        }),
        dev: Some(DevConfig {
            address: Some("0.0.0.0:8080".to_string()),
            tls_cert_path: Some(PathBuf::from("certs/server.crt")),
            tls_key_path: Some(PathBuf::from("certs/server.key")),
            tls_ca_path: Some(PathBuf::from("certs/ca.crt")),
            wasi_otel: false,
            wasi_keyvalue_path: Some(PathBuf::from("./data/keyvalue")),
            wasi_blobstore_path: Some(PathBuf::from("./data/blobstore")),
            unused: BTreeMap::new(),
        }),
        wit: Some(WitConfig {
            registries: vec![WitRegistry {
                url: "https://wasm.pkg".to_string(),
                // Left unset so a generated example never ships a placeholder credential.
                username: None,
                token: None,
            }],
            skip_fetch: false,
            wit_dir: Some(PathBuf::from("wit")),
            sources: HashMap::from([(
                "example:http".to_string(),
                "https://example.com/wit.tar.gz".to_string(),
            )]),
        }),
        new: Some(NewConfig {
            command: Some("cargo update".to_string()),
        }),
    }
}

/// Commented YAML rendering of [example_config]. A unit test checks the two stay identical.
fn example_yaml() -> String {
    const TEMPLATE: &str = r#"# meshx configuration (example with every supported field)
#
# The project config lives in `.meshx/config.{yaml,yml,json,toml}`; the user config lives in
# the meshx config directory (see `meshx config info`). Project values override user values
# and `MESHX_*` environment variables override both. Every field is optional: delete what you
# don't need, then run `meshx config validate`.

# Config schema version this file was written for
version: "{version}"

# How the component is built
build:
  # Command that builds the component
  command: cargo build --target wasm32-wasip2 --release
  # Extra environment variables for the build command
  env:
    RUSTFLAGS: "-C opt-level=s"
  # Built component, relative to the project directory (default: `<project-dir>.wasm`).
  # Exposed to the build command as MESHX_COMPONENT_PATH.
  component_path: target/wasm32-wasip2/release/component.wasm

# `meshx dev` settings. What runs comes from the manifest file (`meshx dev <manifest>`).
dev:
  # Address the dev HTTP server binds to (default: 0.0.0.0:8080)
  address: 0.0.0.0:8080
  # Serve the dev server over TLS: cert and key go together, the CA is optional
  tls_cert_path: certs/server.crt
  tls_key_path: certs/server.key
  tls_ca_path: certs/ca.crt
  # Offer wasi:otel, so components export telemetry through meshx's OTEL_* exporters
  wasi_otel: false
  # Filesystem storage, relative to the project directory. Unset, wasi:keyvalue
  # is in memory and wasi:blobstore uses a folder in the meshx data directory.
  wasi_keyvalue_path: ./data/keyvalue
  wasi_blobstore_path: ./data/blobstore

# WIT dependency management
wit:
  # Registries WIT packages are fetched from
  registries:
    - url: https://wasm.pkg
      # Optional basic auth for this registry; set both or neither
      # username: <username>
      # token: <token>
  # Skip fetching WIT dependencies
  skip_fetch: false
  # WIT directory, relative to the project directory (default: wit)
  wit_dir: wit
  # Source overrides for WIT dependencies (package -> source)
  sources:
    "example:http": https://example.com/wit.tar.gz

# Set by a template: `meshx new` offers to run this in the project it creates
new:
  # Setup command, run in the new project directory
  command: cargo update
"#;
    TEMPLATE.replace("{version}", env!("CARGO_PKG_VERSION"))
}

/// Keys whose values are free-form maps; their entries are not checked against the schema.
const FREEFORM_MAPS: [&str; 2] = ["build.env", "wit.sources"];

/// Load and strictly validate a single config file, without merging defaults, other config
/// files or environment variables.
///
/// Fails when the file is missing or has a syntax or type error, when it contains keys meshx
/// does not know (normal loading silently ignores those), or when [Config::validate] rejects
/// a value. Parse errors name the file; otherwise the error lists every problem, one per line.
/// The project a config file belongs to: the folder holding its `.meshx` (or
/// `.wash`) directory, else the file's own folder (e.g. the user config).
fn config_file_project_dir(path: &Path) -> PathBuf {
    let dir = path.parent().unwrap_or(Path::new("."));
    match dir.file_name() {
        Some(name) if name == CONFIG_DIR_NAME || name == WASH_CONFIG_DIR_NAME => {
            dir.parent().unwrap_or(dir).to_path_buf()
        }
        _ => dir.to_path_buf(),
    }
}

pub fn validate_config_file(path: &Path) -> Result<Config> {
    if !path.exists() {
        bail!("config file does not exist: {}", path.display());
    }

    let figment = load_config_file(path)?;
    let raw: serde_json::Value = figment
        .extract()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let config: Config = figment
        .extract()
        .with_context(|| format!("invalid configuration in {}", path.display()))?;

    let mut errors: Vec<String> = unknown_config_keys(&raw)
        .into_iter()
        .map(|key| format!("unknown key '{key}'"))
        .collect();
    if let Err(e) = config.validate(&config_file_project_dir(path)) {
        errors.extend(e.to_string().lines().map(str::to_string));
    }

    if errors.is_empty() {
        Ok(config)
    } else {
        bail!("{}", errors.join("\n"))
    }
}

/// Dotted paths of keys in `raw` that are not part of the meshx config schema.
///
/// The schema is taken from the serialized [example_config], which sets every field.
fn unknown_config_keys(raw: &serde_json::Value) -> Vec<String> {
    let mut reference = example_config();
    // The example leaves the token out on purpose; it is still a valid key.
    if let Some(registry) = reference
        .wit
        .as_mut()
        .and_then(|w| w.registries.first_mut())
    {
        registry.username = Some(String::new());
        registry.token = Some(String::new());
    }
    let reference = serde_json::to_value(reference).unwrap_or_default();

    let mut unknown = Vec::new();
    collect_unknown_keys(raw, &reference, "", "", &mut unknown);
    unknown
}

fn collect_unknown_keys(
    raw: &serde_json::Value,
    reference: &serde_json::Value,
    path: &str,
    schema_path: &str,
    unknown: &mut Vec<String>,
) {
    use serde_json::Value;

    match (raw, reference) {
        (Value::Object(raw), Value::Object(reference)) => {
            if FREEFORM_MAPS.contains(&schema_path) {
                return;
            }
            for (key, value) in raw {
                let join = |base: &str| {
                    if base.is_empty() {
                        key.clone()
                    } else {
                        format!("{base}.{key}")
                    }
                };
                match reference.get(key) {
                    Some(expected) => collect_unknown_keys(
                        value,
                        expected,
                        &join(path),
                        &join(schema_path),
                        unknown,
                    ),
                    None => unknown.push(join(path)),
                }
            }
        }
        (Value::Array(raw), Value::Array(reference)) => {
            if let Some(expected) = reference.first() {
                for (i, value) in raw.iter().enumerate() {
                    collect_unknown_keys(
                        value,
                        expected,
                        &format!("{path}[{i}]"),
                        &format!("{schema_path}[]"),
                        unknown,
                    );
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXTENSIONS: [&str; 4] = ["yaml", "yml", "json", "toml"];

    fn config_path(dir: &tempfile::TempDir, ext: &str) -> PathBuf {
        dir.path()
            .join(CONFIG_DIR_NAME)
            .join(format!("config.{ext}"))
    }

    #[tokio::test]
    async fn config_init_validate_round_trip_all_formats() -> Result<()> {
        for ext in EXTENSIONS {
            for example in [false, true] {
                let dir = tempfile::tempdir()?;
                let path = config_path(&dir, ext);
                generate_config(&path, false, example).await?;

                let config = validate_config_file(&path)
                    .with_context(|| format!("format {ext}, example {example}"))?;
                let expected = if example {
                    example_config()
                } else {
                    Config::default()
                };
                assert_eq!(
                    serde_json::to_value(&config)?,
                    serde_json::to_value(&expected)?,
                    "format {ext}, example {example}"
                );

                // The file must also be picked up by normal hierarchical loading.
                let missing_user_config = dir.path().join("user").join("config.yaml");
                let loaded = load_config(&missing_user_config, Some(dir.path()), None::<Config>)?;
                assert_eq!(
                    serde_json::to_value(&loaded)?,
                    serde_json::to_value(&expected)?
                );
            }
        }
        Ok(())
    }

    #[test]
    fn config_example_yaml_matches_example_config() -> Result<()> {
        let parsed: Config = Figment::new()
            .merge(Yaml::string(&example_yaml()))
            .extract()?;
        assert_eq!(
            serde_json::to_value(&parsed)?,
            serde_json::to_value(example_config())?
        );
        assert!(unknown_config_keys(&serde_json::to_value(example_config())?).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn config_init_requires_force_to_overwrite() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = config_path(&dir, "yaml");
        generate_config(&path, false, false).await?;
        let original = tokio::fs::read_to_string(&path).await?;

        let err = generate_config(&path, false, true).await.unwrap_err();
        assert!(err.to_string().contains("--force"), "{err}");
        assert_eq!(tokio::fs::read_to_string(&path).await?, original);

        generate_config(&path, true, true).await?;
        let replaced = tokio::fs::read_to_string(&path).await?;
        assert_ne!(replaced, original);
        assert!(replaced.contains("wasi_keyvalue_path"));
        Ok(())
    }

    #[tokio::test]
    async fn config_init_refuses_second_format_in_same_dir() -> Result<()> {
        let dir = tempfile::tempdir()?;
        generate_config(&config_path(&dir, "yaml"), false, false).await?;
        for force in [false, true] {
            let err = generate_config(&config_path(&dir, "toml"), force, false)
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("another configuration file"),
                "{err}"
            );
        }
        assert!(!config_path(&dir, "toml").exists());
        Ok(())
    }

    #[tokio::test]
    async fn config_validate_rejects_unknown_keys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.yaml");
        tokio::fs::write(
            &path,
            "bogus: 1\nbuild:\n  comand: make\n  env:\n    ANY_KEY: ok\ndev:\n  components:\n    - name: a\n      file: a.wasm\n",
        )
        .await?;
        let err = validate_config_file(&path).unwrap_err().to_string();
        assert!(err.contains("unknown key 'bogus'"), "{err}");
        assert!(err.contains("unknown key 'build.comand'"), "{err}");
        assert!(err.contains("unknown key 'dev.components'"), "{err}");
        assert!(!err.contains("ANY_KEY"), "{err}");

        // Normal loading still tolerates unknown keys.
        let project = tempfile::tempdir()?;
        let project_config = config_path(&project, "yaml");
        tokio::fs::create_dir_all(project_config.parent().unwrap()).await?;
        tokio::fs::copy(&path, &project_config).await?;
        let missing_user_config = project.path().join("user").join("config.yaml");
        load_config(&missing_user_config, Some(project.path()), None::<Config>)?;
        Ok(())
    }

    #[tokio::test]
    async fn config_validate_reports_syntax_type_and_value_errors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (file, contents, expected) in [
            ("bad.yaml", "build: [unclosed\n", "bad.yaml"),
            ("bad.json", "{\"build\": ", "bad.json"),
            ("bad.toml", "[build\ncommand = 1\n", "bad.toml"),
            ("type.yaml", "dev:\n  wasi_otel: maybe\n", "type.yaml"),
            (
                "values.yaml",
                "dev:\n  address: not-an-address\n  tls_cert_path: cert.pem\n",
                "dev.tls_key_path is missing",
            ),
        ] {
            let path = dir.path().join(file);
            tokio::fs::write(&path, contents).await?;
            let err = validate_config_file(&path).unwrap_err();
            let message = format!("{err:#}");
            assert!(message.contains(expected), "{file}: {message}");
        }

        let err = validate_config_file(&dir.path().join("missing.yaml")).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
        Ok(())
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn build_command(project: &Path) -> Option<String> {
        let no_user_config = project.join("no-user-config.yaml");
        load_config(&no_user_config, Some(project), None::<Config>)
            .unwrap()
            .build
            .and_then(|b| b.command)
    }

    #[test]
    fn wash_config_is_read_when_there_is_no_meshx_config() {
        let dir = tempfile::tempdir().unwrap();
        let wash = dir.path().join(".wash/config.yaml");
        write(
            &wash,
            "build:\n  command: cargo build --release\n  component_path: out.wasm\nsome_wash_only_key: 1\n",
        );
        assert_eq!(find_project_config(dir.path()), Some(wash));
        assert_eq!(
            build_command(dir.path()).as_deref(),
            Some("cargo build --release")
        );
        // meshx still writes its own config to .meshx, never to .wash
        assert_eq!(
            locate_project_config(dir.path()),
            dir.path().join(".meshx/config.yaml")
        );
    }

    #[test]
    fn meshx_config_wins_over_wash_config() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join(".wash/config.yaml"),
            "build:\n  command: wash-cmd\n",
        );
        let meshx = dir.path().join(".meshx/config.json");
        write(&meshx, r#"{"build": {"command": "meshx-cmd"}}"#);
        assert_eq!(find_project_config(dir.path()), Some(meshx));
        assert_eq!(build_command(dir.path()).as_deref(), Some("meshx-cmd"));
    }

    #[test]
    fn unreadable_wash_config_is_skipped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        // `build` with the wrong shape for meshx
        write(&dir.path().join(".wash/config.yaml"), "build: [1, 2]\n");
        assert_eq!(build_command(dir.path()), None);
    }

    #[test]
    fn no_project_config_at_all() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(find_project_config(dir.path()), None);
        assert!(!is_wash_config(&dir.path().join("config.yaml")));
    }

    fn validate_yaml(yaml: &str) -> std::result::Result<(), String> {
        let config: Config = serde_yaml::from_str(yaml).expect("test yaml parses");
        config.validate(Path::new(".")).map_err(|e| e.to_string())
    }

    fn assert_invalid(yaml: &str, expected: &str) {
        let err = validate_yaml(yaml).expect_err(yaml);
        assert!(err.contains(expected), "expected {expected:?} in: {err}");
    }

    #[test]
    fn build_command_validation() {
        assert!(validate_yaml("build: {}\n").is_ok(), "no command is fine");
        assert!(validate_yaml("build:\n  command: cargo build\n").is_ok());
        assert_invalid("build:\n  command: ''\n", "build.command must not be empty");
        assert_invalid(
            "build:\n  command: '   '\n",
            "build.command must not be empty",
        );
        assert_invalid("build:\n  component_path: ''\n", "build.component_path");
    }

    #[test]
    fn dev_defaults_and_example_are_valid() {
        assert!(Config::default().validate(Path::new(".")).is_ok());
        assert!(validate_yaml("dev: {}\n").is_ok());
        assert!(example_config().validate(Path::new(".")).is_ok());
    }

    #[test]
    fn dev_address_validation() {
        assert!(validate_yaml("dev:\n  address: 127.0.0.1:8080\n").is_ok());
        assert!(validate_yaml("dev:\n  address: '[::1]:8443'\n").is_ok());
        for bad in ["localhost:8080", "0.0.0.0", ":8080", "0.0.0.0:99999"] {
            assert_invalid(&format!("dev:\n  address: '{bad}'\n"), "dev.address");
        }
    }

    #[test]
    fn dev_tls_validation() {
        assert!(validate_yaml("dev:\n  tls_cert_path: c.pem\n  tls_key_path: k.pem\n").is_ok());
        assert!(
            validate_yaml(
                "dev:\n  tls_cert_path: c.pem\n  tls_key_path: k.pem\n  tls_ca_path: ca.pem\n"
            )
            .is_ok()
        );
        assert_invalid(
            "dev:\n  tls_cert_path: c.pem\n",
            "dev.tls_key_path is missing",
        );
        assert_invalid(
            "dev:\n  tls_key_path: k.pem\n",
            "dev.tls_cert_path is missing",
        );
        assert_invalid("dev:\n  tls_ca_path: ca.pem\n", "dev.tls_ca_path requires");
    }

    #[test]
    fn retired_dev_keys_still_load_and_are_reported() {
        let config: Config = serde_yaml::from_str(
            "dev:\n  address: 127.0.0.1:8080\n  components:\n    - {name: a, file: a.wasm}\n  command: make\n  typo_key: 1\n",
        )
        .unwrap();
        let dev = config.dev.unwrap();
        assert_eq!(dev.address.as_deref(), Some("127.0.0.1:8080"));
        let warnings = dev.unused_key_warnings();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("dev.components has no effect"))
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("dev.command has no effect"))
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("dev.typo_key is not a meshx setting"))
        );
        // Never written back
        let yaml = serde_yaml::to_string(&dev).unwrap();
        assert!(
            !yaml.contains("components") && !yaml.contains("typo_key"),
            "{yaml}"
        );
    }

    #[test]
    fn retired_dev_keys_load_through_figment_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, "dev:\n  service: true\n  wasi_webgpu: true\n").unwrap();
        let config = load_config_from_file(&path).unwrap();
        let dev = config.dev.unwrap();
        let warnings = dev.unused_key_warnings();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("dev.wasi_webgpu has no effect")),
            "{warnings:?}"
        );
    }

    #[test]
    fn dev_multiple_errors_are_all_reported() {
        let err = validate_yaml(
            "build:\n  command: ''\ndev:\n  address: nope\n  tls_cert_path: c.pem\nwit:\n  registries:\n    - url: ''\n",
        )
        .unwrap_err();
        for expected in [
            "build.command",
            "dev.address",
            "dev.tls_key_path",
            "wit.registries entry ''",
        ] {
            assert!(err.contains(expected), "missing {expected:?} in: {err}");
        }
    }

    #[test]
    fn saved_yaml_loads_back_unchanged() {
        let config = example_config();
        let yaml = serde_yaml::to_string(&config).unwrap();
        let reloaded: Config = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(serde_yaml::to_string(&reloaded).unwrap(), yaml);
    }
}
