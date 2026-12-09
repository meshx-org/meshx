//! Workload `secrets` in a `meshx dev` manifest: the component sees a
//! placeholder in an environment variable, and the host writes the real value
//! into outgoing requests, only to the listed destinations and routes.
//!
//! Adapted from upstream `wash dev`'s `dev.secrets`. Values are read when a
//! workload starts (and again on every manifest reload that restarts it), not
//! refreshed in the background.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use serde::Deserialize;
use wash_runtime::host::egress_credential::{
    CredentialError, EgressCredentialSource, EgressSecret, SecretBytes, SecretForm, SecretRoute,
    mint_placeholder, validate_placeholder_prefix,
};

/// The largest secret file read.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// One secret entry under a workload's `secrets` in the manifest.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkloadSecret {
    /// The component environment variable that receives the placeholder.
    pub env: String,
    /// A variable in `meshx dev`'s own environment holding the value.
    /// Exactly one of `fromEnv` and `fromFile`.
    #[serde(default)]
    pub from_env: Option<String>,
    /// A file holding the value, relative to the manifest's directory.
    /// Trailing whitespace is dropped.
    #[serde(default)]
    pub from_file: Option<PathBuf>,
    /// Exact https hosts the secret may be sent to, e.g. `https://api.github.com`.
    pub destinations: Vec<String>,
    /// The header whose whole value is the placeholder. Without `header` or
    /// `query` (or with `header: authorization`) the placeholder is sent as a
    /// bearer token.
    #[serde(default)]
    pub header: Option<String>,
    /// The query parameter whose whole value is the placeholder.
    #[serde(default)]
    pub query: Option<String>,
    /// Routes the secret may be sent on, as `/path` or `METHOD /path`. Empty
    /// allows any.
    #[serde(default)]
    pub routes: Vec<String>,
    /// Prepended to the placeholder for SDKs that check a key's shape.
    #[serde(default)]
    pub placeholder_prefix: Option<String>,
}

/// A secret ready to bind: the variable carrying its placeholder and the
/// secret the host substitutes for it.
pub(crate) struct Minted {
    pub env: String,
    pub secret: EgressSecret,
}

/// A value read once.
struct Captured(SecretBytes);

impl EgressCredentialSource for Captured {
    fn current(&self) -> Result<SecretBytes, CredentialError> {
        Ok(SecretBytes::new(self.0.as_bytes().to_vec()))
    }
}

/// Read each secret's value and mint its placeholder. `base_dir` resolves
/// relative `fromFile` paths (the manifest's directory).
pub(crate) fn mint(secrets: &[WorkloadSecret], base_dir: &Path) -> anyhow::Result<Vec<Minted>> {
    let mut names = HashSet::new();
    secrets
        .iter()
        .map(|entry| {
            ensure!(
                names.insert(&entry.env),
                "`secrets` names `{}` twice",
                entry.env
            );
            let secret = entry
                .mint(base_dir)
                .with_context(|| format!("invalid `secrets` entry for `{}`", entry.env))?;
            Ok(Minted {
                env: entry.env.clone(),
                secret,
            })
        })
        .collect()
}

/// Put each placeholder into `environment`, refusing a variable that is
/// already set there.
pub(crate) fn deliver(
    minted: &[Minted],
    environment: &mut HashMap<String, String>,
) -> anyhow::Result<()> {
    for m in minted {
        ensure!(
            !environment.contains_key(&m.env),
            "`{}` is set in both `environment` and `secrets`",
            m.env
        );
        environment.insert(m.env.clone(), m.secret.placeholder().to_string());
    }
    Ok(())
}

impl WorkloadSecret {
    fn mint(&self, base_dir: &Path) -> anyhow::Result<EgressSecret> {
        let valid_env = |key: &str| !key.is_empty() && !key.contains(['=', '\0']);
        ensure!(valid_env(&self.env), "`env` needs a valid variable name");

        let value = match (self.from_env.as_deref(), self.from_file.as_deref()) {
            (Some(key), None) => {
                ensure!(valid_env(key), "`fromEnv` needs a valid variable name");
                let value = std::env::var_os(key)
                    .with_context(|| format!("`{key}` is not set in meshx dev's environment"))?;
                SecretBytes::new(value.into_encoded_bytes())
            }
            (None, Some(path)) => read_file(&base_dir.join(path))?,
            _ => bail!("set exactly one of `fromEnv` and `fromFile`"),
        };
        ensure!(!value.is_empty(), "the secret value is empty");

        let prefix = self.placeholder_prefix.as_deref().unwrap_or("");
        validate_placeholder_prefix(prefix)?;
        ensure!(
            !self.destinations.is_empty(),
            "a secret needs a destination"
        );
        let destinations = self
            .destinations
            .iter()
            .map(|d| {
                d.parse()
                    .with_context(|| format!("`{d}` is not an https host"))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let routes = self
            .routes
            .iter()
            .map(|r| route(r))
            .collect::<anyhow::Result<Vec<_>>>()?;

        let secret = EgressSecret::new(
            mint_placeholder(prefix, 0)?,
            Arc::new(Captured(value)),
            self.form()?,
        )?
        .for_destinations(destinations)?;
        if routes.is_empty() {
            Ok(secret.any_route())
        } else {
            secret.for_routes(routes)
        }
    }

    /// Where the placeholder goes: one header, one query parameter, or by
    /// default a bearer token.
    fn form(&self) -> anyhow::Result<SecretForm> {
        let form = match (&self.header, &self.query) {
            (Some(_), Some(_)) => bail!("a secret goes in one header or one query parameter"),
            (None, Some(name)) => SecretForm::Query(name.clone()),
            (None, None) => SecretForm::Bearer,
            (Some(name), None) if name.eq_ignore_ascii_case("authorization") => SecretForm::Bearer,
            (Some(name), None) => SecretForm::Header(
                name.parse()
                    .with_context(|| format!("`{name}` is not a header name"))?,
            ),
        };
        form.validate()?;
        Ok(form)
    }
}

fn read_file(path: &Path) -> anyhow::Result<SecretBytes> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("cannot read secret file '{}'", path.display()))?;
    ensure!(
        meta.is_file(),
        "secret file '{}' is not a regular file",
        path.display()
    );
    ensure!(
        meta.len() <= MAX_FILE_BYTES,
        "secret file '{}' is larger than {MAX_FILE_BYTES} bytes",
        path.display()
    );
    let mut bytes = std::fs::read(path)
        .with_context(|| format!("cannot read secret file '{}'", path.display()))?;
    while bytes.last().is_some_and(|b| b.is_ascii_whitespace()) {
        bytes.pop();
    }
    Ok(SecretBytes::new(bytes))
}

/// The standard methods a route may name, in any case.
const METHODS: [&str; 9] = [
    "GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS", "TRACE", "CONNECT",
];

/// `/path` or `METHOD /path`.
fn route(route: &str) -> anyhow::Result<SecretRoute> {
    let mut words = route.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some(path), None, None) => SecretRoute::new(None, path),
        (Some(method), Some(path), None) => {
            let method = METHODS
                .iter()
                .find(|m| m.eq_ignore_ascii_case(method))
                .with_context(|| format!("`{method}` is not a standard HTTP method"))?;
            SecretRoute::new(Some(method.parse()?), path)
        }
        _ => bail!("`{route}` is not `/path` or `METHOD /path`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUE: &str = "synthetic-credential-0123456789";

    fn entry() -> WorkloadSecret {
        WorkloadSecret {
            env: "API_TOKEN".into(),
            from_file: Some("token".into()),
            destinations: vec!["https://api.example.com".into()],
            ..Default::default()
        }
    }

    fn dir_with_token() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("token"), format!("{VALUE}\n")).unwrap();
        dir
    }

    #[test]
    fn components_get_a_placeholder_not_the_value() {
        let dir = dir_with_token();
        let minted = mint(&[entry()], dir.path()).unwrap();
        let mut env = HashMap::new();
        deliver(&minted, &mut env).unwrap();
        let placeholder = &env["API_TOKEN"];
        assert_eq!(placeholder, minted[0].secret.placeholder());
        assert!(!placeholder.contains(VALUE));
    }

    #[test]
    fn environment_cannot_also_set_the_variable() {
        let dir = dir_with_token();
        let minted = mint(&[entry()], dir.path()).unwrap();
        let mut env = HashMap::from([("API_TOKEN".to_string(), "x".to_string())]);
        assert!(deliver(&minted, &mut env).is_err());
    }

    #[test]
    fn bad_entries_are_refused() {
        let dir = dir_with_token();
        let refused = [
            WorkloadSecret {
                destinations: vec![],
                ..entry()
            },
            WorkloadSecret {
                from_env: Some("X".into()),
                ..entry()
            },
            WorkloadSecret {
                from_file: None,
                ..entry()
            },
            WorkloadSecret {
                header: Some("x-key".into()),
                query: Some("key".into()),
                ..entry()
            },
            WorkloadSecret {
                routes: vec!["GET /a extra".into()],
                ..entry()
            },
            WorkloadSecret {
                from_file: Some("missing".into()),
                ..entry()
            },
        ];
        for secret in refused {
            assert!(
                mint(std::slice::from_ref(&secret), dir.path()).is_err(),
                "{secret:?}"
            );
        }
        assert!(
            mint(&[entry(), entry()], dir.path()).is_err(),
            "duplicate env"
        );
    }

    #[test]
    fn routes_are_a_path_or_a_standard_method_and_path() {
        for refused in [
            "GET v1",
            "FETCH /v1",
            "GET /v1 extra",
            "GET",
            "",
            "/v1/../x",
        ] {
            assert!(route(refused).is_err(), "{refused:?}");
        }
        for allowed in ["/v1", "GET /v1", "get /v1", "  DELETE   /v1/x  "] {
            assert!(route(allowed).is_ok(), "{allowed:?}");
        }
    }

    #[test]
    fn the_form_follows_the_header_or_query_named() {
        let form_of = |header: Option<&str>, query: Option<&str>| {
            WorkloadSecret {
                header: header.map(Into::into),
                query: query.map(Into::into),
                ..entry()
            }
            .form()
            .unwrap()
        };
        assert_eq!(form_of(None, None), SecretForm::Bearer);
        assert_eq!(form_of(Some("Authorization"), None), SecretForm::Bearer);
        assert_eq!(
            form_of(Some("x-api-key"), None),
            SecretForm::Header("x-api-key".parse().unwrap())
        );
        assert_eq!(form_of(None, Some("key")), SecretForm::Query("key".into()));
    }

    #[test]
    fn a_missing_variable_is_named_but_a_value_never_shown() {
        let err = mint(
            &[WorkloadSecret {
                from_env: Some("MESHX_DEV_SECRET_THAT_IS_NOT_SET".into()),
                from_file: None,
                ..entry()
            }],
            Path::new("."),
        )
        .err()
        .expect("an unset variable is refused");
        assert!(
            format!("{err:#}").contains("MESHX_DEV_SECRET_THAT_IS_NOT_SET"),
            "{err:#}"
        );

        // A file that can't be used is named; its contents are never echoed
        let dir = dir_with_token();
        let err = mint(
            &[WorkloadSecret {
                destinations: vec!["not a host".into()],
                ..entry()
            }],
            dir.path(),
        )
        .err()
        .expect("a bad destination is refused");
        assert!(!format!("{err:#}").contains(VALUE), "{err:#}");
    }

    #[test]
    fn prefixes_and_routes_are_honoured() {
        let dir = dir_with_token();
        let minted = mint(
            &[WorkloadSecret {
                placeholder_prefix: Some("ghp_".into()),
                routes: vec!["GET /repos".into(), "/search".into()],
                ..entry()
            }],
            dir.path(),
        )
        .unwrap();
        assert!(minted[0].secret.placeholder().starts_with("ghp_"));
        assert_eq!(minted[0].secret.routes().len(), 2);
    }

    #[test]
    fn entries_are_camel_case_and_refuse_unknown_fields() {
        let parsed: WorkloadSecret = serde_yaml::from_str(
            "env: API_TOKEN\nfromFile: token\ndestinations: [https://api.example.com]\nplaceholderPrefix: ghp_\n",
        )
        .unwrap();
        assert_eq!(
            parsed.from_file.as_deref(),
            Some(std::path::Path::new("token"))
        );
        assert_eq!(parsed.placeholder_prefix.as_deref(), Some("ghp_"));
        assert!(serde_yaml::from_str::<WorkloadSecret>("env: A\nfrom_file: token\n").is_err());
    }
}
