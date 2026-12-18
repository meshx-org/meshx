//! The open workspace's credential for its apps' `session` endpoints: its
//! access token, refreshed when it's within a minute of expiring (the C++
//! shell's `identity::AccountCredentials`).

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::accounts::{secret_json, tokens_key};
use crate::oidc::{OidcClient, Tokens};
use crate::secrets::SecretStore;
use crate::web::Http;

const REFRESH_AHEAD: Duration = Duration::from_secs(60);

/// Whose credential to give, and where it may go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    /// [`crate::Identity::id`].
    pub identity: String,
    pub issuer: String,
    pub client: String,
    pub token_endpoint: String,
    pub tokens: Tokens,
    /// Where its token may go (`scheme://host[:port]`): the open workspace's
    /// API, its server, its store, its `session` endpoints. An endpoint
    /// elsewhere gets none.
    pub origins: Vec<String>,
}

impl Session {
    fn due(&self) -> bool {
        !self.tokens.refresh.is_empty() && self.tokens.expires <= SystemTime::now() + REFRESH_AHEAD
    }
}

/// After a refresh, on the task that did it: the new tokens, or none if the
/// provider refused (signed out there: the identity must sign in again).
pub type Refreshed = Box<dyn Fn(&str, Option<&Tokens>) + Send + Sync>;

/// Shared by the UI ([`use_session`](Self::use_session)) and the network's
/// tasks ([`credentials_for`](Self::credentials_for)).
pub struct AccountCredentials {
    http: Arc<dyn Http>,
    secrets: Option<Arc<dyn SecretStore>>,
    refreshed: Option<Refreshed>,
    /// Never held across a request.
    session: Mutex<Option<Session>>,
    /// Held across a refresh: one at a time.
    refreshing: tokio::sync::Mutex<()>,
}

impl AccountCredentials {
    /// `secrets`: where a refresh's new tokens are kept at once (none: only
    /// `refreshed` hears of them).
    pub fn new(http: Arc<dyn Http>, secrets: Option<Arc<dyn SecretStore>>, refreshed: Option<Refreshed>) -> Self {
        Self {
            http,
            secrets,
            refreshed,
            session: Mutex::new(None),
            refreshing: tokio::sync::Mutex::new(()),
        }
    }

    /// Whose credential to give: the open workspace's identity, or none.
    pub fn use_session(&self, session: Option<Session>) {
        let mut current = self.session.lock().unwrap();
        let mut session = session;
        // The same identity's newer tokens (a refresh since the UI read them)
        // stay: the older refresh token is spent.
        if let (Some(new), Some(old)) = (session.as_mut(), current.as_ref())
            && new.identity == old.identity
            && old.tokens.expires > new.tokens.expires
        {
            new.tokens = old.tokens.clone();
        }
        *current = session;
    }

    /// The Authorization header's value for a request to `origin`, if the open
    /// workspace's token may go there.
    pub async fn credentials_for(&self, origin: &str) -> Option<String> {
        let session = self.fresh().await?;
        let allowed = session.origins.iter().any(|one| one == origin);
        (allowed && !session.tokens.access.is_empty()).then(|| format!("Bearer {}", session.tokens.access))
    }

    /// The open workspace's access token (refreshed first, if it's due), for
    /// the shell's own requests (its directory); none with no one signed in.
    pub async fn access_token(&self) -> Option<String> {
        self.fresh().await.map(|session| session.tokens.access).filter(|access| !access.is_empty())
    }

    /// The session as it is now, its tokens refreshed first if they're due.
    async fn fresh(&self) -> Option<Session> {
        let session = self.session.lock().unwrap().clone()?;
        if !session.due() {
            return Some(session);
        }
        // One refresh at a time: a rotated refresh token is good once, and its
        // second use looks like a theft to the provider (it signs you out). One
        // that waited finds the new tokens already there. use_session never
        // waits on a refresh: it takes only the session's lock.
        let report;
        let result = {
            let _refreshing = self.refreshing.lock().await;
            let Some(mut session) = self.session.lock().unwrap().clone() else {
                return None;
            };
            if !session.due() {
                return Some(session);
            }
            let oidc = OidcClient::new(self.http.clone(), &session.issuer, &session.client, None);
            let fresh = oidc.refresh(&session.token_endpoint, &session.tokens.refresh).await;
            // Kept before it's used: the old refresh token is spent, and a
            // shell stopped now must start with the new one.
            if let (Ok(tokens), Some(secrets)) = (&fresh, &self.secrets) {
                let secret = secret_json(&session.issuer, &session.client, &session.token_endpoint, tokens);
                secrets.save(&tokens_key(&session.identity), &secret);
            }
            let mut current = self.session.lock().unwrap();
            let same = current
                .as_ref()
                .is_some_and(|now| now.identity == session.identity && now.tokens.refresh == session.tokens.refresh);
            match fresh {
                Ok(tokens) => {
                    if same && let Some(now) = current.as_mut() {
                        now.tokens = tokens.clone();
                    }
                    session.tokens = tokens.clone();
                    report = Some((session.identity.clone(), Some(tokens)));
                    Some(session)
                }
                Err(failure) if failure.error == "invalid_grant" || failure.error == "invalid_client" => {
                    // Signed out there (or revoked). Anything else (busy, down,
                    // unreachable) keeps the session for another try.
                    log::warn!("identity: {} refused a refresh", session.issuer);
                    if same {
                        *current = None;
                    }
                    report = Some((session.identity.clone(), None));
                    None
                }
                // Unreachable: the old token, which may still do.
                Err(_) => {
                    report = None;
                    Some(session)
                }
            }
        };
        if let (Some((identity, tokens)), Some(refreshed)) = (report, &self.refreshed) {
            refreshed(&identity, tokens.as_ref());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecrets;
    use crate::web::tests::FakeHttp;

    fn session(expires_in: i64) -> Session {
        let now = SystemTime::now();
        let expires = if expires_in >= 0 {
            now + Duration::from_secs(expires_in as u64)
        } else {
            now - Duration::from_secs((-expires_in) as u64)
        };
        Session {
            identity: "https://id.x#1".into(),
            issuer: "https://id.x".into(),
            client: "meshx-shell".into(),
            token_endpoint: "https://id.x/token".into(),
            tokens: Tokens {
                access: "old".into(),
                refresh: "r1".into(),
                expires,
            },
            origins: vec!["https://api.acme.example".into()],
        }
    }

    #[tokio::test]
    async fn the_token_goes_only_where_the_workspace_said() {
        let http = Arc::new(FakeHttp::default());
        let credentials = AccountCredentials::new(http.clone(), None, None);
        assert!(credentials.credentials_for("https://api.acme.example").await.is_none());
        credentials.use_session(Some(session(3600)));
        assert_eq!(credentials.credentials_for("https://api.acme.example").await.as_deref(), Some("Bearer old"));
        assert!(credentials.credentials_for("https://evil.example").await.is_none());
        assert!(http.asked_urls().is_empty(), "no refresh when it isn't due");
    }

    #[tokio::test]
    async fn a_due_token_is_refreshed_and_kept() {
        let http = Arc::new(FakeHttp::default());
        http.answer("https://id.x/token", 200, r#"{"access_token":"new","token_type":"Bearer","refresh_token":"r2","expires_in":3600}"#);
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::default());
        let heard = Arc::new(Mutex::new(Vec::new()));
        let told = heard.clone();
        let refreshed: Refreshed =
            Box::new(move |who, tokens| told.lock().unwrap().push((who.to_string(), tokens.map(|t| t.access.clone()))));
        let credentials = AccountCredentials::new(http.clone(), Some(secrets.clone()), Some(refreshed));
        credentials.use_session(Some(session(30)));
        assert_eq!(credentials.access_token().await.as_deref(), Some("new"));
        assert_eq!(credentials.access_token().await.as_deref(), Some("new"));
        assert_eq!(http.asked_urls().len(), 1, "refreshed once");
        assert!(secrets.load("tokens|https://id.x#1").unwrap().contains("r2"));
        assert_eq!(*heard.lock().unwrap(), [("https://id.x#1".to_string(), Some("new".to_string()))]);
        // The UI's older copy doesn't undo it.
        credentials.use_session(Some(session(30)));
        assert_eq!(credentials.access_token().await.as_deref(), Some("new"));
    }

    #[tokio::test]
    async fn a_refused_refresh_signs_out_a_down_one_does_not() {
        let http = Arc::new(FakeHttp::default());
        http.answer("https://id.x/token", 503, "busy");
        let credentials = AccountCredentials::new(http.clone(), None, None);
        credentials.use_session(Some(session(-10)));
        assert_eq!(credentials.access_token().await.as_deref(), Some("old"));
        http.answers.lock().unwrap().clear();
        http.answer("https://id.x/token", 400, r#"{"error":"invalid_grant"}"#);
        assert!(credentials.access_token().await.is_none());
        assert!(credentials.session.lock().unwrap().is_none());
    }
}
