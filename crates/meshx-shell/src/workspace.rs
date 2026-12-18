//! Where the open workspace's services are, and how the shell signs its
//! requests to them (docs/local-mode-design.md). The shell is a client in
//! every case: it asks app-registry for the apps and their builds, and an
//! app's `meshx:query` goes to fiber-server, over HTTP. Only the place
//! differs:
//!
//! - **This device**: the shell runs the services itself (`services::spawn_local`),
//!   on loopback, behind a key only this launch knows.
//! - **A cloud workspace**: the signed-in account's, at its endpoints, with
//!   the account's token.
//! - **Development**: query-demo's (`http://<name>.localhost:8090`), with
//!   `MX_DEV_TOKEN`. `MX_REGISTRY` and `MX_STORE` move either.
//!
//! `MX_WORKSPACE=local|dev` picks one; otherwise a signed-in shell opens the
//! account's workspace, and one that doesn't sign in (`MX_DEV_TOKEN`) opens
//! this device.

use std::sync::{Arc, OnceLock};

use identity::Accounts;
use runtime::egress::{Credentials, DevToken, Endpoint, Grant, Policy, Via};

/// Which workspace the shell has open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    ThisDevice,
    Development,
    /// The signed-in account's open workspace.
    Cloud,
}

impl Place {
    /// Where to start: `MX_WORKSPACE`, else the account's workspace when
    /// the shell signs in, else this device.
    pub fn initial(signs_in: bool) -> Self {
        match std::env::var("MX_WORKSPACE").as_deref() {
            Ok("local" | "this-device") => Self::ThisDevice,
            Ok("dev" | "development") => Self::Development,
            Ok("cloud") => Self::Cloud,
            _ if signs_in => Self::Cloud,
            _ => Self::ThisDevice,
        }
    }
}

/// The open workspace's services.
#[derive(Clone)]
pub struct Connection {
    /// app-registry's origin (`http://app-registry.localhost:8090`).
    pub registry: String,
    /// fiber-server's sources (`…/v1/sources`); empty: none.
    pub store: String,
    /// What signs a request to them; none: nothing.
    pub credentials: Option<Arc<dyn Credentials>>,
    /// A name for the logs and the cache (`this-device`, `dev`, the
    /// workspace's id).
    pub name: String,
    /// The endpoints an app's registry grants resolve against, and what
    /// signs an app's session requests there; none for a cloud workspace,
    /// whose grants and endpoints are its directory's (`network.rs`).
    pub apps: Option<AppNetwork>,
}

/// Where a place's apps' endpoints are, and as whom they're reached.
#[derive(Clone)]
pub struct AppNetwork {
    pub endpoints: Vec<Endpoint>,
    pub session: Option<Arc<dyn Credentials>>,
}

impl Connection {
    /// What an app granted `grants` (its registry rows) may reach; none
    /// when the place's own grants decide (a cloud workspace).
    pub fn policy_for(&self, grants: &[Grant]) -> Option<Policy> {
        let apps = self.apps.as_ref()?;
        Some(Policy::resolve(grants, &apps.endpoints, apps.session.clone()))
    }
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("registry", &self.registry)
            .field("store", &self.store)
            .field("signed", &self.credentials.is_some())
            .finish()
    }
}

impl Connection {
    /// The `Authorization` header for a request to `url`'s origin, if any.
    pub async fn authorization(&self, url: &str) -> Option<String> {
        let origin = identity::web::url_origin(url)?;
        self.credentials.as_ref()?.authorization(&origin).await
    }

    /// The `meshx:query` store an app gets: fiber-server, over HTTP.
    pub fn store_link(&self) -> Option<runtime::StoreLink> {
        if self.store.is_empty() {
            return None;
        }
        let (base, credentials) = (self.store.clone(), self.credentials.clone());
        Some(Box::new(move || {
            let (tx, rx) = async_channel::bounded(1);
            let store: Arc<dyn runtime::Store> = Arc::new(runtime::fiber::FiberStore::new(base, credentials));
            let _ = tx.try_send(Ok(store));
            rx
        }))
    }
}

/// A bearer key, sent only to the origins it's for.
struct Keyed {
    authorization: String,
    origins: Vec<String>,
}

#[async_trait::async_trait]
impl Credentials for Keyed {
    async fn authorization(&self, origin: &str) -> Option<String> {
        self.origins
            .iter()
            .any(|o| o.eq_ignore_ascii_case(origin))
            .then(|| self.authorization.clone())
    }
}

/// This device's services, started once, the first time they're asked for;
/// they run for as long as the shell does.
fn this_device() -> async_channel::Receiver<Result<services::LocalWorkspace, String>> {
    static STARTED: OnceLock<async_channel::Receiver<Result<services::LocalWorkspace, String>>> = OnceLock::new();
    STARTED.get_or_init(|| services::spawn_local(services::LocalConfig::default())).clone()
}

/// Where `place`'s services are. This device's start the first time
/// (seconds, the first time: the components compile).
pub async fn connect(place: &Place, cloud: Option<CloudSide>) -> Result<Connection, String> {
    match place {
        Place::ThisDevice => {
            let started = this_device();
            // The receiver gets one answer; keep it for whoever asks next.
            static ANSWER: OnceLock<Result<services::LocalWorkspace, String>> = OnceLock::new();
            let answer = match ANSWER.get() {
                Some(answer) => answer.clone(),
                None => {
                    let answer = started.recv().await.unwrap_or_else(|_| Err("this device's services stopped".into()));
                    ANSWER.get_or_init(|| answer).clone()
                }
            };
            let local = answer?;
            let (registry, fiber) = (local.origin("app-registry"), local.origin("fiber-server"));
            // The apps' servers, by the names the apps ask for them
            // (`drive-jmap.localhost:8090`), relayed to the ones running
            // here with the key; the user is the local session.
            let endpoints = runtime::egress::catalog(|_| None)
                .into_iter()
                .filter(|endpoint| local.running.contains(&endpoint.name))
                .map(|endpoint| Endpoint {
                    via: Some(Via {
                        origin: local.origin(&endpoint.name),
                        header: Some((services::DEVICE_KEY_HEADER.into(), local.key.clone())),
                    }),
                    ..endpoint
                })
                .collect();
            let session: Arc<dyn Credentials> = Arc::new(DevToken(services::LOCAL_SESSION.into()));
            Ok(Connection {
                apps: Some(AppNetwork { endpoints, session: Some(session) }),
                credentials: Some(Arc::new(Keyed {
                    authorization: local.authorization(),
                    origins: vec![registry.clone(), fiber.clone()],
                })),
                store: format!("{fiber}/v1/sources"),
                registry,
                name: "this-device".into(),
            })
        }
        Place::Development => {
            let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
            let registry = env("MX_REGISTRY").unwrap_or_else(|| "http://app-registry.localhost:8090".into());
            let store = env("MX_STORE").unwrap_or_else(|| "http://fiber-server.localhost:8090/v1/sources".into());
            let token = env("MX_DEV_TOKEN");
            let credentials = token.clone().map(|token| {
                let origins = [&registry, &store].into_iter().filter_map(|u| identity::web::url_origin(u)).collect();
                Arc::new(Keyed { authorization: format!("Bearer {token}"), origins }) as Arc<dyn Credentials>
            });
            // query-demo's servers (tools/dev_backend.py), as the C++ shell
            // has them (`SHELL_<NAME>_URL` moves one).
            let apps = AppNetwork {
                endpoints: runtime::egress::catalog(env),
                session: token.map(|token| Arc::new(DevToken(token)) as Arc<dyn Credentials>),
            };
            Ok(Connection { registry, store, credentials, name: "dev".into(), apps: Some(apps) })
        }
        Place::Cloud => {
            let cloud = cloud.ok_or("no one is signed in")?;
            Ok(Connection {
                registry: cloud.registry,
                store: cloud.store,
                credentials: cloud.credentials,
                name: cloud.workspace,
                apps: None,
            })
        }
    }
}

/// What a cloud workspace's connection is made of, read on the UI thread
/// (the accounts live there).
pub struct CloudSide {
    registry: String,
    store: String,
    credentials: Option<Arc<dyn Credentials>>,
    workspace: String,
}

impl CloudSide {
    /// The open workspace's: its `app-registry` endpoint (else its API's
    /// origin), its store, and the account's credential.
    pub fn of(accounts: &Accounts, secrets: Arc<dyn identity::SecretStore>) -> Option<Self> {
        let workspace = accounts.current_workspace()?;
        let registry = workspace
            .endpoints
            .get("app-registry")
            .map(|e| e.origin.clone())
            .or_else(|| identity::web::url_origin(&workspace.api))?;
        let credentials = crate::network::policy_for("shell", Some((accounts, secrets))).credentials;
        Some(Self {
            registry,
            store: workspace.store.clone(),
            credentials,
            workspace: workspace.id.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_goes_only_where_it_is_for() {
        let keyed = Keyed { authorization: "Bearer k".into(), origins: vec!["http://a.localhost:1".into()] };
        let at = |o: &str| futures::executor::block_on(keyed.authorization(o));
        assert_eq!(at("http://a.localhost:1").as_deref(), Some("Bearer k"));
        assert_eq!(at("http://b.localhost:1"), None);
    }

    /// A signed-in workspace's registry is its `app-registry` endpoint (else
    /// its API's origin), its store its own, and the account's token goes
    /// to the registry only when the registry asks for the session.
    #[test]
    fn a_cloud_workspace_is_its_endpoints() {
        use identity::{EndpointDefinition, Identity, Tokens, Workspace};
        use std::time::{Duration, SystemTime};
        let dir = tempfile::tempdir().unwrap();
        let secrets: Arc<dyn identity::SecretStore> = Arc::new(identity::secrets::MemorySecrets::default());
        let mut accounts = Accounts::new(dir.path().join("accounts.json"), secrets.clone());
        let workspace = Workspace {
            id: "acme".into(),
            name: "Acme".into(),
            api: "https://api.acme.example/v1".into(),
            store: "https://fiber.acme.example/v1/sources".into(),
            endpoints: [(
                "app-registry".to_string(),
                EndpointDefinition { origin: "https://apps.acme.example".into(), auth: identity::Auth::Session },
            )]
            .into(),
            ..Default::default()
        };
        let who = Identity {
            subject: "1".into(),
            issuer: "https://id.acme.example".into(),
            client: "meshx-shell".into(),
            token_endpoint: "https://id.acme.example/token".into(),
            workspaces: vec![workspace],
            ..Default::default()
        };
        let tokens = Tokens { access: "a".into(), refresh: "r".into(), expires: SystemTime::now() + Duration::from_secs(3600) };
        assert!(accounts.add(who, &tokens, "acme"));
        let side = CloudSide::of(&accounts, secrets).unwrap();
        let c = futures::executor::block_on(connect(&Place::Cloud, Some(side))).unwrap();
        assert_eq!((c.registry.as_str(), c.store.as_str(), c.name.as_str()), (
            "https://apps.acme.example",
            "https://fiber.acme.example/v1/sources",
            "acme"
        ));
        let at = |url: &str| futures::executor::block_on(c.authorization(url));
        assert_eq!(at("https://apps.acme.example/v1/apps").as_deref(), Some("Bearer a"));
        assert_eq!(at("https://fiber.acme.example/v1/sources/content/query").as_deref(), Some("Bearer a"));
        assert_eq!(at("https://elsewhere.example/"), None);
        assert!(futures::executor::block_on(connect(&Place::Cloud, None)).is_err(), "signed out");
    }

    #[test]
    fn development_is_query_demos() {
        let c = futures::executor::block_on(connect(&Place::Development, None)).unwrap();
        if std::env::var_os("MX_REGISTRY").is_none() {
            assert_eq!(c.registry, "http://app-registry.localhost:8090");
        }
        assert!(c.store.ends_with("/v1/sources"));
    }
}
