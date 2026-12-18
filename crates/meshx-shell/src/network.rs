//! What an app may reach over `wasi:http`, and as whom (runtime's egress
//! [`Policy`]), as the C++ shell's `AccountService::UseAccount` sets it:
//!
//! - Signed in (the shell's `Accounts`: `accounts.json`, the C++ shell's too): the open workspace's
//!   endpoints, the app's grants there (by its id), and the account's token,
//!   refreshed, sent only to the workspace's own origins.
//! - Signed out: the development settings (`MX_ENDPOINT_GRANTS`,
//!   `MX_DEV_TOKEN`).

use std::sync::Arc;

use identity::{AccountCredentials, Accounts, Identity, Session, Workspace};
use runtime::egress::{Auth, Credentials, Endpoint, Grant, Policy};

/// The open workspace's account, as a `session` endpoint's credential.
struct SignedIn(Arc<AccountCredentials>);

#[async_trait::async_trait]
impl Credentials for SignedIn {
    async fn authorization(&self, origin: &str) -> Option<String> {
        self.0.credentials_for(origin).await
    }
}

/// `app`'s policy (its id: the registry's, `mail`): `signed_in`'s open
/// workspace's, or (no one signed in) the development settings.
pub fn policy_for(app: &str, signed_in: Option<(&Accounts, Arc<dyn identity::SecretStore>)>) -> Policy {
    let http: Arc<dyn identity::Http> = Arc::new(identity::web::Client::new());
    signed_in
        .and_then(|(accounts, secrets)| policy_from(accounts, secrets, http, app))
        .unwrap_or_else(Policy::from_dev_settings)
}

/// `app`'s policy in `accounts`' open workspace; none when no one's signed in.
fn policy_from(
    accounts: &Accounts,
    secrets: Arc<dyn identity::SecretStore>,
    http: Arc<dyn identity::Http>,
    app: &str,
) -> Option<Policy> {
    let (who, workspace) = (accounts.current_identity()?, accounts.current_workspace()?);
    let catalog = catalog(workspace);
    let grants: Vec<Grant> = workspace
        .grants
        .get(app)
        .into_iter()
        .flatten()
        .map(|grant| Grant {
            endpoint: grant.endpoint.clone(),
            paths: grant.paths.clone(),
            methods: grant.methods.clone(),
        })
        .collect();
    log::info!(
        "network: {app} in {} ({}): {}",
        workspace.name,
        who.host,
        if grants.is_empty() { "no endpoints granted".to_string() } else { format!("{} endpoints granted", grants.len()) }
    );
    let credentials = accounts.load_tokens(&who.id()).map(|tokens| {
        let refreshed: identity::credentials::Refreshed = Box::new(|identity, tokens| {
            if tokens.is_none() {
                log::warn!("identity: {identity} was signed out at its provider; it signs in again");
            }
        });
        let credentials = AccountCredentials::new(http, Some(secrets), Some(refreshed));
        credentials.use_session(Some(Session {
            identity: who.id(),
            issuer: who.issuer.clone(),
            client: who.client.clone(),
            token_endpoint: who.token_endpoint.clone(),
            tokens,
            origins: token_origins(who, workspace),
        }));
        Arc::new(SignedIn(Arc::new(credentials))) as Arc<dyn Credentials>
    });
    Some(Policy::resolve(&grants, &catalog, credentials))
}

/// The workspace's endpoints, as runtime's.
fn catalog(workspace: &Workspace) -> Vec<Endpoint> {
    workspace
        .endpoints
        .iter()
        .map(|(name, definition)| Endpoint {
            name: name.clone(),
            origin: definition.origin.clone(),
            auth: match definition.auth {
                identity::Auth::Session => Auth::Session,
                identity::Auth::None => Auth::None,
            },
            paths: Vec::new(),
            methods: Vec::new(),
            via: None,
        })
        .collect()
}

/// Where the account's token may go: the workspace's API, the identity's
/// server, the workspace's store, and each endpoint that asks for the user's
/// credential.
fn token_origins(who: &Identity, workspace: &Workspace) -> Vec<String> {
    let session_endpoints = workspace
        .endpoints
        .values()
        .filter(|endpoint| endpoint.auth == identity::Auth::Session)
        .map(|endpoint| &endpoint.origin);
    [&workspace.api, &who.server, &workspace.store]
        .into_iter()
        .chain(session_endpoints)
        .filter_map(|url| identity::web::url_origin(url))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    use identity::{EndpointDefinition, EndpointGrant, Tokens};

    /// Nothing's asked: the token isn't due.
    struct NoNetwork;

    #[async_trait::async_trait]
    impl identity::Http for NoNetwork {
        async fn send(&self, request: identity::web::Request) -> Result<identity::web::Response, String> {
            panic!("asked {}", request.url)
        }
    }

    fn signed_in(dir: &std::path::Path) -> (Accounts, Arc<dyn identity::SecretStore>) {
        let secrets: Arc<dyn identity::SecretStore> = Arc::new(identity::secrets::MemorySecrets::default());
        let mut accounts = Accounts::new(dir.join("accounts.json"), secrets.clone());
        let endpoint = |origin: &str, auth| EndpointDefinition { origin: origin.into(), auth };
        let workspace = Workspace {
            id: "acme".into(),
            name: "Acme".into(),
            api: "https://api.acme.example/v1".into(),
            endpoints: [
                ("mail-jmap".to_string(), endpoint("https://mail.acme.example", identity::Auth::Session)),
                ("public-web".to_string(), endpoint("https://web.example", identity::Auth::None)),
            ]
            .into(),
            grants: [(
                "mail".to_string(),
                vec![
                    EndpointGrant { endpoint: "mail-jmap".into(), paths: vec!["/jmap/".into()], methods: vec![] },
                    EndpointGrant { endpoint: "public-web".into(), ..Default::default() },
                ],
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
        let tokens = Tokens {
            access: "a".into(),
            refresh: "r".into(),
            expires: SystemTime::now() + Duration::from_secs(3600),
        };
        assert!(accounts.add(who, &tokens, "acme"));
        (accounts, secrets)
    }

    #[test]
    fn signed_in_an_app_gets_its_grants_and_the_token_only_at_home() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, secrets) = signed_in(dir.path());
        let policy = policy_from(&accounts, secrets.clone(), Arc::new(NoNetwork), "mail").unwrap();
        let names: Vec<_> = policy.endpoints.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["mail-jmap", "public-web"]);
        assert_eq!(policy.endpoints[0].paths, ["/jmap/"]);
        assert_eq!(policy.endpoints[0].auth, Auth::Session);
        let credentials = policy.credentials.clone().unwrap();
        let at = |origin: &str| futures::executor::block_on(credentials.authorization(origin));
        assert_eq!(at("https://mail.acme.example").as_deref(), Some("Bearer a"));
        assert_eq!(at("https://api.acme.example").as_deref(), Some("Bearer a"));
        assert_eq!(at("https://web.example"), None, "an open-web endpoint isn't the workspace's own");
        let other = policy_from(&accounts, secrets, Arc::new(NoNetwork), "notes").unwrap();
        assert!(other.endpoints.is_empty(), "an app with no grants reaches nothing");
    }

    #[test]
    fn signed_out_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let secrets: Arc<dyn identity::SecretStore> = Arc::new(identity::secrets::MemorySecrets::default());
        let accounts = Accounts::new(dir.path().join("accounts.json"), secrets.clone());
        assert!(policy_from(&accounts, secrets, Arc::new(NoNetwork), "mail").is_none());
    }
}
