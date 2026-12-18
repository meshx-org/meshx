//! Where an email or a server's address signs in (the C++ shell's
//! `identity/discovery.{h,cc}`).

use std::sync::Arc;
use std::time::Duration;

use crate::web::{
    Failure, FailureKind, Http, Result, Url, allows_plain_http, fetch_json, is_secure_enough, parse_url,
    percent_encode, string_at, trim_slashes,
};

const WELL_KNOWN: &str = "/.well-known/meshx-workspace";
/// A domain that has no document of its own mostly doesn't answer at all:
/// don't keep the person waiting on it long.
const DOMAIN_TIMEOUT: Duration = Duration::from_secs(6);

/// The resource (RFC 8707) a MeshX Cloud sign-in's tokens are for. A
/// self-hosted server's are for that server alone: its base URL.
pub const RESOURCE: &str = "workspace";
/// The client id a server takes when its document names none: the public,
/// PKCE-only client of MeshX's native shells.
pub const DEFAULT_CLIENT: &str = "meshx-shell";

/// Where signing in goes. Production's: an email domain's own
/// `https://<domain>`, a server's `https://<host>`, and MeshX Cloud's sign-in
/// API. With `dev` (`MX_IDENTITY_DEV`, tools/dev_identity.py's address) each
/// is a path under it instead (`/domains/<domain>`, `/servers/<host>`,
/// `/cloud`), so a demo domain never reaches the internet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origins {
    pub cloud: String,
    pub dev: String,
}

impl Default for Origins {
    fn default() -> Self {
        Self {
            cloud: "https://id.meshx.co".into(),
            dev: String::new(),
        }
    }
}

impl Origins {
    /// Production's, unless `MX_IDENTITY_DEV` says (logged).
    pub fn from_environment() -> Self {
        let mut origins = Self::default();
        if let Some(dev) = crate::dev_setting("MX_IDENTITY_DEV") {
            log::warn!("identity: signing in at {dev} (MX_IDENTITY_DEV)");
            origins.dev = trim_slashes(&dev);
        }
        origins
    }

    /// An email domain's origin, for its well-known document.
    pub fn domain(&self, domain: &str) -> String {
        if self.dev.is_empty() {
            format!("https://{domain}")
        } else {
            format!("{}/domains/{domain}", self.dev)
        }
    }

    /// A server's base URL, from what was typed.
    pub fn server(&self, address: &Url) -> String {
        if !self.dev.is_empty() {
            return format!("{}/servers/{}", self.dev, address.address());
        }
        let path = if address.path == "/" { "" } else { address.path.as_str() };
        format!("{}://{}{}", address.scheme, address.address(), trim_slashes(path))
    }

    /// MeshX Cloud's sign-in API.
    pub fn cloud(&self) -> String {
        if self.dev.is_empty() {
            self.cloud.clone()
        } else {
            format!("{}/cloud", self.dev)
        }
    }

    /// Whether `issuer` is MeshX ID's, or one of its tenants': never a
    /// self-hosted server's to name.
    pub fn is_cloud_issuer(&self, issuer: &str) -> bool {
        let base = self.cloud();
        if issuer == base || issuer.starts_with(&format!("{base}/")) {
            return true;
        }
        // MeshX ID's tenants are its subdomains (acme.id.meshx.co).
        let (Some(at), Some(cloud)) = (parse_url(issuer), parse_url(&base)) else {
            return false;
        };
        if !self.dev.is_empty() {
            return false;
        }
        at.host == cloud.host || at.host.ends_with(&format!(".{}", cloud.host))
    }
}

/// Who signs you in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RouteKind {
    /// MeshX ID's own accounts (id.meshx.co).
    #[default]
    Personal,
    /// An organisation's MeshX ID tenant, claiming the email's domain (often
    /// its own SSO).
    Tenant,
    /// A self-hosted server's own sign-in.
    Server,
}

impl RouteKind {
    pub fn name(self) -> &'static str {
        match self {
            RouteKind::Personal => "personal",
            RouteKind::Tenant => "tenant",
            RouteKind::Server => "server",
        }
    }

    pub fn parse(name: &str) -> Self {
        match name {
            "tenant" => RouteKind::Tenant,
            "server" => RouteKind::Server,
            _ => RouteKind::Personal,
        }
    }
}

/// How the one who signs you in looks: a tenant's branding, as MeshX ID keeps
/// it. A server's is only what it says of itself: untrusted, its claim.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Branding {
    pub name: String,
    /// A URL, if any.
    pub logo: String,
    /// `#615FFF`, if any.
    pub color: String,
    /// The organisation's own sign-in, if it says (`Okta`).
    pub provider: String,
}

/// Where an email (or a server's address) signs in, found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SignInRoute {
    pub kind: RouteKind,
    /// Empty for a server typed or scanned.
    pub email: String,
    /// What's shown as where: `acme.id.meshx.co`, `meshx.lab.local`.
    pub host: String,
    /// The OpenID provider to sign in with.
    pub issuer: String,
    /// The client id it takes for this app.
    pub client: String,
    /// A self-hosted server's base URL (empty for MeshX Cloud's).
    pub server: String,
    /// What its tokens are for (RFC 8707): [`RESOURCE`], or a server's base URL.
    pub resource: String,
    /// False: plain http, to a local address (warned).
    pub secure: bool,
    /// The email's domain, when its well-known named the server.
    pub source_domain: String,
    pub branding: Branding,
}

/// An email's domain, lowercased; empty if it isn't an email.
pub fn email_domain(email: &str) -> String {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return String::new();
    };
    if local.is_empty() || domain.is_empty() {
        return String::new();
    }
    let domain = domain.to_ascii_lowercase();
    if !domain.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
    {
        return String::new();
    }
    domain
}

/// Finds where an email or a server signs in.
pub struct Discovery {
    http: Arc<dyn Http>,
    origins: Origins,
}

impl Discovery {
    pub fn new(http: Arc<dyn Http>, origins: Origins) -> Self {
        Self { http, origins }
    }

    /// The email's domain's own `/.well-known/meshx-workspace` first, on this
    /// device: a self-hosted server (the domain's, or one it names). Else
    /// MeshX Cloud, told the domain alone (never the email), which answers
    /// the same way whether or not it knows it: a tenant that claims the
    /// domain, or MeshX ID's own accounts.
    pub async fn find(&self, email: &str) -> Result<SignInRoute> {
        let domain = email_domain(email);
        if domain.is_empty() {
            return Err(Failure::new(FailureKind::Invalid, "not an email"));
        }
        // Its domain's own server, if it has one.
        let own_url = format!("{}{WELL_KNOWN}", self.origins.domain(&domain));
        if let Ok(own) = fetch_json(&*self.http, &own_url, None, Some(DOMAIN_TIMEOUT)).await {
            let named = string_at(&own.body, "server");
            let route = if !named.is_empty() {
                self.check_server(&named).await // the domain names its server
            } else if own.body.get("auth").is_some() {
                self.read_server(&self.origins.domain(&domain), &domain, true).await // the domain is the server
            } else {
                Err(Failure::new(FailureKind::Invalid, format!("{domain}: a document without a server")))
            };
            match route {
                Ok(mut route) => {
                    route.email = email.to_string();
                    route.source_domain = domain;
                    return Ok(route);
                }
                Err(failure) => log::info!("identity: {domain}'s document leads nowhere: {}", failure.detail),
            }
        }
        // MeshX Cloud: the domain, never the email.
        let cloud_url = format!("{}/v1/sign-in/domains/{}", self.origins.cloud(), percent_encode(&domain));
        let cloud = fetch_json(&*self.http, &cloud_url, None, None).await?;
        let body = &cloud.body;
        let mut route = SignInRoute {
            email: email.to_string(),
            kind: if string_at(body, "kind") == "tenant" {
                RouteKind::Tenant
            } else {
                RouteKind::Personal
            },
            issuer: trim_slashes(&string_at(body, "issuer")),
            client: string_at(body, "client"),
            host: string_at(body, "host"),
            secure: true,
            ..Default::default()
        };
        if let Some(branding) = body.get("branding") {
            route.branding = Branding {
                name: string_at(branding, "name"),
                logo: string_at(branding, "logo"),
                color: string_at(branding, "color"),
                provider: string_at(branding, "provider"),
            };
        }
        if route.issuer.is_empty() || !is_secure_enough(&route.issuer) {
            return Err(Failure::new(FailureKind::Invalid, "MeshX Cloud named no usable issuer"));
        }
        if route.client.is_empty() {
            route.client = DEFAULT_CLIENT.into();
        }
        if route.host.is_empty() {
            route.host = parse_url(&route.issuer).map(|url| url.host).unwrap_or_default();
        }
        route.resource = RESOURCE.into();
        Ok(route)
    }

    /// A self-hosted server, by what was typed (`meshx.example.com`, or a
    /// URL): its document, before anything's sent to it. Plain http only to a
    /// local address (Insecure otherwise).
    pub async fn check_server(&self, address: &str) -> Result<SignInRoute> {
        let mut typed = address.trim().to_string();
        if !typed.contains("://") {
            typed = format!("https://{typed}");
        }
        let url = parse_url(&typed)
            .filter(|url| url.scheme == "https" || url.scheme == "http")
            .ok_or_else(|| Failure::new(FailureKind::Invalid, "not a server's address"))?;
        let secure = url.scheme == "https";
        if !secure && !allows_plain_http(&url.host) {
            return Err(Failure::new(FailureKind::Insecure, format!("{} over plain http", url.host)));
        }
        self.read_server(&self.origins.server(&url), &url.address(), secure).await
    }

    /// A server's document at `base`, shown as `host`.
    async fn read_server(&self, base: &str, host: &str, secure: bool) -> Result<SignInRoute> {
        let doc = fetch_json(&*self.http, &format!("{base}{WELL_KNOWN}"), None, None)
            .await
            .map_err(|mut failure| {
                // A server that isn't MeshX's answers 404 here: say so as such.
                if failure.kind == FailureKind::NotFound {
                    failure.kind = FailureKind::Invalid;
                }
                failure
            })?;
        if doc.body.get("version").and_then(|v| v.as_f64()).is_none_or(|v| v < 1.) {
            return Err(Failure::new(FailureKind::Invalid, format!("{host}: no MeshX workspace document")));
        }
        let Some(auth) = doc.body.get("auth").filter(|auth| auth.is_object()) else {
            return Err(Failure::new(
                FailureKind::Invalid,
                format!("{host}: a public workspace (no sign-in), not supported yet"),
            ));
        };
        let mut route = SignInRoute {
            kind: RouteKind::Server,
            host: host.into(),
            server: base.into(),
            secure,
            issuer: trim_slashes(&string_at(auth, "issuer")),
            client: string_at(auth, "client"),
            ..Default::default()
        };
        if route.client.is_empty() {
            route.client = DEFAULT_CLIENT.into();
        }
        // What it says it's called, if it does: its claim.
        route.branding.name = string_at(&doc.body, "name");
        if route.issuer.is_empty() || !is_secure_enough(&route.issuer) {
            return Err(Failure::new(FailureKind::Insecure, format!("{host}: its issuer isn't https")));
        }
        // A server may sign in with its own provider or its organisation's,
        // but never MeshX ID's: a server naming it would be handed a MeshX
        // account's token. And whatever it names, its tokens are for it alone
        // (RFC 8707): one a server receives is no good anywhere else.
        if self.origins.is_cloud_issuer(&route.issuer) {
            return Err(Failure::new(
                FailureKind::Refused,
                format!("{host}: a self-hosted server named MeshX ID as its issuer"),
            ));
        }
        route.resource = base.into();
        Ok(route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::tests::FakeHttp;

    #[test]
    fn email_domains() {
        assert_eq!(email_domain("Roland@Acme.COM"), "acme.com");
        assert_eq!(email_domain("a@b@c.io"), "c.io");
        for bad in ["acme.com", "@acme.com", "a@", "a@.acme.com", "a@acme..com", "a@ac me.com"] {
            assert_eq!(email_domain(bad), "", "{bad}");
        }
    }

    #[test]
    fn cloud_issuers() {
        let origins = Origins::default();
        assert!(origins.is_cloud_issuer("https://id.meshx.co"));
        assert!(origins.is_cloud_issuer("https://acme.id.meshx.co"));
        assert!(!origins.is_cloud_issuer("https://evilid.meshx.co"));
        assert!(!origins.is_cloud_issuer("https://auth.example.com"));
    }

    #[tokio::test]
    async fn a_domain_without_its_own_document_asks_the_cloud_its_domain_only() {
        let http = Arc::new(FakeHttp::default());
        http.answer(
            "https://id.meshx.co/v1/sign-in/domains/acme.com",
            200,
            r#"{"kind":"tenant","issuer":"https://acme.id.meshx.co/","host":"acme.id.meshx.co","branding":{"name":"Acme","provider":"Okta"}}"#,
        );
        let route = Discovery::new(http.clone(), Origins::default()).find("roland@acme.com").await.unwrap();
        assert_eq!(route.kind, RouteKind::Tenant);
        assert_eq!(route.issuer, "https://acme.id.meshx.co");
        assert_eq!(route.client, DEFAULT_CLIENT);
        assert_eq!(route.resource, RESOURCE);
        assert_eq!(route.branding.provider, "Okta");
        assert!(http.asked_urls().iter().all(|url| !url.contains("roland")));
    }

    #[tokio::test]
    async fn a_server_may_not_name_meshx_id() {
        let http = Arc::new(FakeHttp::default());
        http.answer(
            "https://lab.example/.well-known/meshx-workspace",
            200,
            r#"{"version":1,"auth":{"issuer":"https://acme.id.meshx.co"}}"#,
        );
        let failure = Discovery::new(http, Origins::default()).check_server("lab.example").await.unwrap_err();
        assert_eq!(failure.kind, FailureKind::Refused);
    }

    #[tokio::test]
    async fn plain_http_only_locally() {
        let http = Arc::new(FakeHttp::default());
        let discovery = Discovery::new(http.clone(), Origins::default());
        assert_eq!(discovery.check_server("http://example.com").await.unwrap_err().kind, FailureKind::Insecure);
        http.answer(
            "http://lab.local:8080/.well-known/meshx-workspace",
            200,
            r#"{"version":1,"name":"Lab","auth":{"issuer":"http://lab.local:8080/auth"}}"#,
        );
        let route = discovery.check_server("http://lab.local:8080").await.unwrap();
        assert!(!route.secure);
        assert_eq!(route.resource, "http://lab.local:8080");
        assert_eq!(route.branding.name, "Lab");
    }
}
