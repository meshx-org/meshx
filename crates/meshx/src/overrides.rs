//! Overrides: partial manifests merged into a manifest before it is checked,
//! the way kustomize patches a resource. `meshx dev` and `meshx render` apply
//! them; `meshx deploy` never does.
//!
//! A manifest's own overrides sit beside it, `meshx.yaml` taking
//! `meshx.overrides.yaml`, and are applied when the file exists. Files given
//! with `--overrides` can live anywhere; each names the app it patches in
//! `metadata.name`. Sibling overrides apply first, then given ones in order.
//!
//! The merge is JSON Merge Patch (RFC 7396), as `kubectl patch --type merge`
//! does it: maps merge key by key, a `null` removes the key, and anything
//! else, lists included, replaces what was there. So to change one
//! component's image, an overrides file restates the workload's
//! `components`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use serde_json::Value;

use crate::manifest::{self, API_VERSION};

/// One overrides file, read.
#[derive(Debug, Clone)]
pub struct Overrides {
    pub path: PathBuf,
    /// The app it patches: its `metadata.name`, if it says.
    pub app: Option<String>,
    document: Value,
}

impl Overrides {
    /// Read the overrides file at `path`.
    pub async fn load(path: &Path) -> anyhow::Result<Self> {
        let text = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("failed to read overrides '{}'", path.display()))?;
        Self::parse(path, &text).with_context(|| format!("invalid overrides '{}'", path.display()))
    }

    fn parse(path: &Path, text: &str) -> anyhow::Result<Self> {
        let mut document = manifest::to_json(text)?;
        // An empty or all-comment file overrides nothing.
        if document.is_null() {
            document = Value::Object(Default::default());
        }
        let Value::Object(top) = &document else {
            bail!("overrides are a mapping: a partial manifest");
        };
        match top.get("apiVersion") {
            None => {}
            Some(Value::String(v)) if v == API_VERSION => {}
            Some(other) => {
                bail!("`apiVersion` is {other}; overrides patch `{API_VERSION}` manifests")
            }
        }
        let app = match top.get("metadata").and_then(|m| m.get("name")) {
            None => None,
            Some(Value::String(name)) => Some(name.clone()),
            Some(other) => bail!("`metadata.name` is {other}, not an app name"),
        };
        Ok(Self {
            path: path.to_path_buf(),
            app,
            document,
        })
    }

    /// Merge these overrides into a manifest document.
    pub fn apply_to(&self, document: &mut Value) {
        json_patch::merge(document, &self.document);
    }
}

/// Where a manifest's own overrides are: `meshx.yaml` beside it takes
/// `meshx.overrides.yaml`, `shop.yml` takes `shop.overrides.yml`.
pub fn sibling(manifest: &Path) -> PathBuf {
    let stem = manifest
        .file_stem()
        .map_or_else(|| "meshx".into(), |s| s.to_string_lossy().into_owned());
    let name = match manifest.extension() {
        Some(ext) => format!("{stem}.overrides.{}", ext.to_string_lossy()),
        None => format!("{stem}.overrides"),
    };
    manifest.with_file_name(name)
}

/// Whether `path` is named as a manifest's own overrides are:
/// `<stem>.overrides.<ext>`.
pub fn is_sibling(path: &Path) -> bool {
    path.file_stem()
        .is_some_and(|stem| stem.to_string_lossy().ends_with(".overrides"))
}

/// The manifest at `path` as a document, with its sibling overrides and then
/// the `given` ones that name its app merged in; and the overrides applied.
pub async fn load_document(
    path: &Path,
    given: &[Overrides],
) -> anyhow::Result<(Value, Vec<PathBuf>)> {
    let text = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("failed to read manifest '{}'", path.display()))?;
    let mut document = manifest::to_json(&text)
        .with_context(|| format!("invalid manifest '{}'", path.display()))?;
    let app = document
        .get("metadata")
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut applied = Vec::new();
    let own = sibling(path);
    let exists = tokio::fs::try_exists(&own)
        .await
        .with_context(|| format!("failed to read '{}'", own.display()))?;
    if exists {
        let overrides = Overrides::load(&own).await?;
        if let Some(named) = &overrides.app {
            ensure!(
                app.as_deref() == Some(named.as_str()),
                "overrides '{}' name the app `{named}`, but '{}' is `{}`",
                own.display(),
                path.display(),
                app.as_deref().unwrap_or("unnamed")
            );
        }
        overrides.apply_to(&mut document);
        applied.push(own);
    }
    for overrides in given {
        if overrides.app.is_some() && overrides.app == app {
            overrides.apply_to(&mut document);
            applied.push(overrides.path.clone());
        }
    }
    Ok((document, applied))
}

/// Check that every given overrides file names one of the `apps`: one that
/// matches nothing is a typo, not a no-op.
pub fn check_targets(given: &[Overrides], apps: &[&str]) -> anyhow::Result<()> {
    for overrides in given {
        let Some(app) = &overrides.app else {
            bail!(
                "overrides '{}' don't say which app they patch: set `metadata.name`",
                overrides.path.display()
            );
        };
        ensure!(
            apps.contains(&app.as_str()),
            "overrides '{}' patch the app `{app}`, which none of the manifests declares",
            overrides.path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn apply(base: Value, patch: &str) -> Value {
        let mut document = base;
        Overrides::parse(Path::new("o.yaml"), patch)
            .unwrap()
            .apply_to(&mut document);
        document
    }

    #[test]
    fn maps_merge_null_removes_and_lists_are_replaced() {
        let base = json!({
            "metadata": {"name": "shop", "label": "Shop"},
            "workloads": {"server": {
                "components": [{"name": "server", "image": "oci://ghcr.io/x/server:main"}],
                "hostInterfaces": [{"ref": "api"}, {"ref": "content"}],
            }},
            "resources": {"issuer": {"type": "http-client", "id": "identity-provider"}},
        });
        let patched = apply(
            base,
            r#"
metadata: { label: null }
workloads:
  server:
    components: [ { name: server, image: "file://target/server.wasm" } ]
resources:
  issuer: { params: { url: "http://id.localhost:8080" } }
"#,
        );
        assert_eq!(
            patched,
            json!({
                "metadata": {"name": "shop"},
                "workloads": {"server": {
                    "components": [{"name": "server", "image": "file://target/server.wasm"}],
                    "hostInterfaces": [{"ref": "api"}, {"ref": "content"}],
                }},
                "resources": {"issuer": {
                    "type": "http-client",
                    "id": "identity-provider",
                    "params": {"url": "http://id.localhost:8080"},
                }},
            })
        );
    }

    #[test]
    fn an_empty_file_overrides_nothing() {
        let base = json!({"metadata": {"name": "shop"}});
        assert_eq!(apply(base.clone(), ""), base);
        assert_eq!(apply(base.clone(), "# workloads: {}\n"), base);
    }

    #[test]
    fn a_sibling_is_recognised_by_name() {
        assert!(is_sibling(Path::new("/p/meshx.overrides.yaml")));
        assert!(is_sibling(Path::new("shop.overrides.yml")));
        assert!(!is_sibling(Path::new("/p/meshx.yaml")));
        assert!(!is_sibling(Path::new("/p/overrides.yaml")));
    }

    #[test]
    fn a_sibling_is_named_after_its_manifest() {
        assert_eq!(
            sibling(Path::new("/p/meshx.yaml")),
            Path::new("/p/meshx.overrides.yaml")
        );
        assert_eq!(
            sibling(Path::new("shop.yml")),
            Path::new("shop.overrides.yml")
        );
    }

    #[test]
    fn overrides_say_which_app_and_version() {
        let path = Path::new("o.yaml");
        let o = Overrides::parse(path, "metadata: { name: shop }\n").unwrap();
        assert_eq!(o.app.as_deref(), Some("shop"));
        let err = Overrides::parse(path, "apiVersion: meshx.co/v1\n").unwrap_err();
        assert!(
            format!("{err:#}").contains("overrides patch `meshx.co/v2`"),
            "{err:#}"
        );
        // `!ref` reads as it does in a manifest.
        let o =
            Overrides::parse(path, "workloads: { s: { hostInterfaces: [ !ref api ] } }\n").unwrap();
        assert_eq!(
            o.document["workloads"]["s"]["hostInterfaces"],
            json!([{"ref": "api"}])
        );
    }

    #[test]
    fn given_overrides_must_name_a_rendered_app() {
        let path = Path::new("o.yaml");
        let shop = Overrides::parse(path, "metadata: { name: shop }\n").unwrap();
        let unnamed = Overrides::parse(path, "workloads: {}\n").unwrap();
        assert!(check_targets(std::slice::from_ref(&shop), &["shop", "mail"]).is_ok());
        let err = check_targets(&[shop], &["mail"]).unwrap_err();
        assert!(
            format!("{err:#}").contains("none of the manifests"),
            "{err:#}"
        );
        let err = check_targets(&[unnamed], &["mail"]).unwrap_err();
        assert!(
            format!("{err:#}").contains("set `metadata.name`"),
            "{err:#}"
        );
    }
}
