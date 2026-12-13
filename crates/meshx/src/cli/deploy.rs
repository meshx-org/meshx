use crate::cli::{CliCommand, CliContext, CommandOutput};
use crate::manifest::{self, HostInterface, Manifest, Metadata};
use anyhow::Context as _;
use anyhow::{bail, ensure};
use clap::Args;
use meshx_client::apis::configuration::Configuration;
use meshx_client::apis::workload_api;
use meshx_client::models::{
    WorkloadCreateRequestDto, WorkloadCreateRequestDtoData,
    WorkloadCreateRequestDtoDataComponentsInner, WorkloadCreateRequestDtoDataHostInterfacesInner,
};
use std::{collections::HashMap, path::PathBuf};
use tracing::{debug, info};

#[derive(Debug, Clone, Args)]
pub struct DeployCommand {
    #[arg(default_value = ".")]
    pub working_directory: String,

    /// The path to the project directory
    #[clap(name = "app", short = 'a')]
    pub app: Option<String>,
}

/// Collect all YAML files from a directory
async fn collect_yaml_files(dir_path: &PathBuf) -> anyhow::Result<Vec<PathBuf>> {
    let mut yaml_files = Vec::new();
    let mut entries = tokio::fs::read_dir(dir_path)
        .await
        .context("Failed to read directory")?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .context("Failed to read directory entry")?
    {
        let path = entry.path();
        // Overrides are for `meshx dev` and `meshx render`, never a deploy.
        if path.is_file()
            && let Some(extension) = path.extension()
            && (extension == "yaml" || extension == "yml")
            && !crate::overrides::is_sibling(&path)
        {
            yaml_files.push(path);
        }
    }

    Ok(yaml_files)
}

/// Read a YAML file as a manifest. A file whose `apiVersion` is not
/// `meshx.co/v2` is not a manifest and is skipped; one that says it is but
/// is invalid is an error.
async fn parse_state_file(file_path: &PathBuf) -> anyhow::Result<Option<Manifest>> {
    debug!("Attempting to parse: {}", file_path.display());
    let content = tokio::fs::read_to_string(file_path)
        .await
        .with_context(|| format!("failed to read '{}'", file_path.display()))?;
    let api_version = serde_yaml::from_str::<serde_yaml::Value>(&content)
        .ok()
        .and_then(|doc| doc.get("apiVersion")?.as_str().map(str::to_string));
    if api_version.as_deref() != Some(manifest::API_VERSION) {
        debug!(
            "Skipping {}: its apiVersion is {:?}, not {}",
            file_path.display(),
            api_version,
            manifest::API_VERSION
        );
        return Ok(None);
    }
    let manifest = manifest::parse(&content)
        .with_context(|| format!("invalid manifest '{}'", file_path.display()))?;
    debug!(
        "Successfully parsed {} with {} workload(s)",
        file_path.display(),
        manifest.workloads.len()
    );
    Ok(Some(manifest))
}

/// What this command can send today: workloads with components and plain
/// host interfaces. Resources, bindings and services need drivers.
fn check_deployable(manifest: &Manifest) -> anyhow::Result<()> {
    ensure!(
        manifest.resources.is_empty(),
        "`meshx deploy` can't deploy resources yet; remove `resources` or run the manifest \
         with `meshx dev`"
    );
    for (name, workload) in &manifest.workloads {
        ensure!(
            workload.service.is_none(),
            "workload `{name}`: `meshx deploy` can't deploy a `service` yet"
        );
        ensure!(
            workload.volumes.is_empty(),
            "workload `{name}`: `meshx deploy` can't deploy `volumes` yet"
        );
        if let Some(component) = workload
            .components()
            .iter()
            .find(|c| c.local_resources != manifest::LocalResources::default())
        {
            bail!(
                "workload `{name}`, component `{}`: `meshx deploy` can't deploy \
                 `localResources` yet",
                component.name
            );
        }
        if let Some(HostInterface::Binding(binding)) = workload
            .host_interfaces
            .iter()
            .find(|e| matches!(e, HostInterface::Binding(_)))
        {
            bail!(
                "workload `{name}`: `meshx deploy` can't deploy the binding `ref: {}` yet",
                binding.resource
            );
        }
    }
    Ok(())
}

/// Get the app name from metadata annotations or fall back to CLI flag
fn get_app_name(metadata: &Metadata, cli_app: &Option<String>) -> Option<String> {
    // First, try to get from meshx.cloud/app annotation
    if let Some(app_name) = metadata.annotations.get("meshx.cloud/app") {
        return Some(app_name.clone());
    }

    // Then the CLI flag, then the manifest's own name
    cli_app.clone().or_else(|| Some(metadata.name.clone()))
}

impl CliCommand for DeployCommand {
    async fn handle(&self, _ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        info!(app = ?self.app, "starting deployment for application");

        // Determine the target path
        let target_path = if let Some(app_path) = &self.app {
            PathBuf::from(app_path)
        } else {
            PathBuf::from(&self.working_directory)
        };

        // Check if path exists
        if !target_path.exists() {
            let error_msg = format!(
                "Path not found: {}\nPlease ensure the path exists and is accessible.",
                target_path.display()
            );
            return Ok(CommandOutput::error(error_msg, None));
        }

        // Collect state files based on whether target is file or directory
        let state_files = if target_path.is_dir() {
            info!(
                "Scanning directory for YAML files: {}",
                target_path.display()
            );
            let yaml_files = match collect_yaml_files(&target_path).await {
                Ok(files) => files,
                Err(e) => {
                    return Ok(CommandOutput::error(
                        format!("Failed to read directory: {}", e),
                        None,
                    ));
                }
            };

            if yaml_files.is_empty() {
                return Ok(CommandOutput::error(
                    format!(
                        "No YAML files found in directory: {}",
                        target_path.display()
                    ),
                    None,
                ));
            }

            info!("Found {} YAML file(s)", yaml_files.len());

            let mut parsed_states = Vec::new();
            for file_path in yaml_files {
                match parse_state_file(&file_path).await {
                    Ok(Some(state)) => parsed_states.push(state),
                    Ok(None) => {}
                    Err(e) => return Ok(CommandOutput::error(format!("{e:#}"), None)),
                }
            }

            if parsed_states.is_empty() {
                return Ok(CommandOutput::error(
                    format!(
                        "No manifests found in directory: {}. A manifest has apiVersion: meshx.co/v2",
                        target_path.display()
                    ),
                    None,
                ));
            }

            parsed_states
        } else {
            // Single file
            info!("Reading state file from: {}", target_path.display());

            // A file named on its own must be a manifest, so any error is the
            // parser's (an older `apiVersion` included).
            match manifest::load(&target_path).await {
                Ok(state) => vec![state],
                Err(e) => return Ok(CommandOutput::error(format!("{e:#}"), None)),
            }
        };
        for state in &state_files {
            if let Err(e) = check_deployable(state) {
                return Ok(CommandOutput::error(
                    format!("can't deploy '{}': {e:#}", state.metadata.name),
                    None,
                ));
            }
        }

        // Configure the API client
        let config = Configuration {
            base_path: "https://api.meshx.net".into(),
            user_agent: Some(format!(
                "meshx-cli/{version} ({os}; {arch})",
                version = env!("CARGO_PKG_VERSION"),
                os = std::env::consts::OS,
                arch = std::env::consts::ARCH,
            )),
            ..Default::default()
        };

        // Deploy each state file separately
        let total_manifests = state_files.len();
        let mut total_deployed_workloads = 0;
        for state in state_files {
            // Get the app name from annotations or CLI flag
            let app_name = get_app_name(&state.metadata, &self.app);

            info!(
                "Processing manifest '{}' with {} workload(s) for app: {:?}",
                state.metadata.name,
                state.workloads.len(),
                app_name
            );

            // Deploy each workload in this manifest
            for (workload_name, workload) in &state.workloads {
                info!("Deploying workload: {workload_name}");

                let components: Vec<WorkloadCreateRequestDtoDataComponentsInner> = workload
                    .components()
                    .iter()
                    .map(|comp| WorkloadCreateRequestDtoDataComponentsInner {
                        name: comp.name.clone(),
                        image: comp.image.to_string(),
                        pool_size: f64::from(comp.pool_size.unwrap_or(0)),
                        max_invocations: f64::from(comp.max_invocations.unwrap_or(0)),
                    })
                    .collect();

                // Bindings were refused by `check_deployable`.
                let host_interfaces: Vec<WorkloadCreateRequestDtoDataHostInterfacesInner> =
                    workload
                        .host_interfaces
                        .iter()
                        .filter_map(|entry| match entry {
                            HostInterface::Wit(wit) => Some(wit),
                            HostInterface::Binding(_) => None,
                        })
                        .map(|wit| WorkloadCreateRequestDtoDataHostInterfacesInner {
                            namespace: wit.namespace.clone(),
                            package: wit.package.clone(),
                            interfaces: wit.interfaces.clone(),
                            config: HashMap::from_iter(wit.config.clone()),
                        })
                        .collect();

                // The manifest's annotations, with the workload's own on top
                let annotations: HashMap<String, String> = state
                    .metadata
                    .annotations
                    .iter()
                    .chain(&workload.annotations)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();

                let request = WorkloadCreateRequestDto {
                    data: Box::new(WorkloadCreateRequestDtoData {
                        name: workload_name.clone(),
                        annotations: (!annotations.is_empty()).then_some(annotations),
                        service: None,
                        components,
                        host_interfaces,
                        volumes: None,
                    }),
                };

                // Send the request
                // TODO: Add app_name as query param when API supports it
                match workload_api::create_workload(&config, 0, request).await {
                    Ok(_) => {
                        info!(
                            "Successfully deployed workload: {workload_name} (app: {app_name:?})"
                        );
                        total_deployed_workloads += 1;
                    }
                    Err(e) => {
                        return Ok(CommandOutput::error(
                            format!("Failed to deploy workload '{workload_name}': {e}"),
                            None,
                        ));
                    }
                }
            }
        }

        Ok(CommandOutput::ok(
            format!(
                "Successfully deployed {} workload(s) from {} manifest(s)",
                total_deployed_workloads, total_manifests
            ),
            None,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_directory_deploy_leaves_overrides_out() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        for name in ["meshx.yaml", "meshx.overrides.yaml", "notes.txt"] {
            std::fs::write(dir.path().join(name), "apiVersion: meshx.co/v2\n")?;
        }
        let files = collect_yaml_files(&dir.path().to_path_buf()).await?;
        assert_eq!(files, [dir.path().join("meshx.yaml")]);
        Ok(())
    }
}
