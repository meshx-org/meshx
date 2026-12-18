//! An app's egress (`wasi:http`'s outgoing handler): what the C++ shell's
//! `NetworkService` does (runtime/network_service.h), on wash's own client.
//!
//! An app reaches the network only through **endpoints** it was granted. An
//! endpoint is a named API the shell defines (where it is, how it's
//! authenticated); the app asks for one by name and never says where it
//! points. A request whose origin is no granted endpoint's is refused before
//! a connection is made. To a `session` endpoint the shell adds the user's
//! credential, which the app never sees.
//!
//! The shell says what each app gets ([`Policy`]): signed in, the open
//! workspace's endpoints and the app's grants (paths and methods too), and
//! the account's [`Credentials`]. Signed out, the development settings the
//! C++ shell reads (app/services/dev_credentials.cc): `MX_ENDPOINT_GRANTS`
//! (names, comma-separated) and `MX_DEV_TOKEN`. Neither set: nothing goes out.
//!
//! The requests go through wash's [`DefaultOutgoingHandler`]: pooled
//! connections per app, the system's TLS roots, redirects not followed.

use std::sync::Arc;

use wash_runtime::engine::workload::ResolvedWorkload;
use wash_runtime::host::allowed_hosts::AllowedHost;
use wash_runtime::host::egress_credential::EgressCaller;
use wash_runtime::host::egress_policy::EgressAddressGate;
use wash_runtime::host::http::{
    DefaultOutgoingHandler, HostEgress, HostHandler, OutgoingHandler, RequestIoFuture, SendFuture,
};
use wash_runtime::host::workload_identity::WorkloadCredentials;
use wasmtime_wasi_http::{RequestOptions, WasiBody};

/// How the shell authenticates an endpoint's requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auth {
    /// The open web: sent as the app made it.
    None,
    /// An API of ours: the user's credential goes with it.
    Session,
}

/// One API an app may reach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub name: String,
    /// `scheme://host[:port]`, the port only when it isn't the scheme's.
    pub origin: String,
    pub auth: Auth,
    /// Path prefixes its grant allows; empty: any.
    pub paths: Vec<String>,
    /// Methods its grant allows, upper-case; empty: any.
    pub methods: Vec<String>,
    /// Where its requests really go, when that isn't `origin`: the app asks
    /// for the endpoint by its name (`http://drive-jmap.localhost:8090`),
    /// and the shell relays it (This device's server, on a port of its own).
    pub via: Option<Via>,
}

/// Where an endpoint's requests are relayed, and what they carry there.
#[derive(Clone, PartialEq, Eq)]
pub struct Via {
    /// `scheme://host[:port]`.
    pub origin: String,
    /// A header the relay adds (This device's key), which the app never
    /// sees; what the app sent under that name doesn't go.
    pub header: Option<(String, String)>,
}

impl std::fmt::Debug for Via {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Via")
            .field("origin", &self.origin)
            .field("header", &self.header.as_ref().map(|(name, _)| name))
            .finish()
    }
}

/// An app's grant of an endpoint, by name: which paths and methods (empty:
/// any). The registry's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    pub endpoint: String,
    pub paths: Vec<String>,
    pub methods: Vec<String>,
}

impl Grant {
    /// All of `endpoint`.
    pub fn any(endpoint: &str) -> Self {
        Self {
            endpoint: endpoint.into(),
            ..Default::default()
        }
    }
}

/// The user's credential for a `session` endpoint's requests: the open
/// workspace's account's, which the app never sees.
#[async_trait::async_trait]
pub trait Credentials: Send + Sync {
    /// The `Authorization` header's value for a request to `origin`; none if
    /// the credential may not go there (or there's none now).
    async fn authorization(&self, origin: &str) -> Option<String>;
}

/// `MX_DEV_TOKEN`: one bearer token, to every `session` endpoint.
pub struct DevToken(pub String);

#[async_trait::async_trait]
impl Credentials for DevToken {
    async fn authorization(&self, _: &str) -> Option<String> {
        Some(format!("Bearer {}", self.0))
    }
}

/// The endpoints this shell defines: the web shell's (`cloud-api`,
/// `public-web`; apps/workspace/src/lib/services/endpoints.ts) and the C++
/// shell's dev servers (`DefaultEndpointCatalog`), the latter at
/// `SHELL_<NAME>_URL` when it's set.
pub fn catalog(env: impl Fn(&str) -> Option<String>) -> Vec<Endpoint> {
    let at = |variable: &str, fallback: &str| {
        let set = env(variable).filter(|value| !value.is_empty());
        set.unwrap_or_else(|| fallback.to_string())
            .trim_end_matches('/')
            .to_string()
    };
    let endpoint = |name: &str, origin: String, auth| Endpoint {
        name: name.into(),
        origin,
        auth,
        paths: Vec::new(),
        methods: Vec::new(),
        via: None,
    };
    vec![
        endpoint("cloud-api", "https://api.meshx.co".into(), Auth::Session),
        endpoint(
            "public-web",
            "https://jsonplaceholder.typicode.com".into(),
            Auth::None,
        ),
        endpoint(
            "drive-jmap",
            at("SHELL_DRIVE_JMAP_URL", "http://drive-jmap.localhost:8090"),
            Auth::Session,
        ),
        endpoint(
            "mail-jmap",
            at("SHELL_MAIL_JMAP_URL", "http://mail-jmap.localhost:8090"),
            Auth::Session,
        ),
        endpoint(
            "calendar-jmap",
            at("SHELL_CALENDAR_JMAP_URL", "http://calendar-jmap.localhost:8090"),
            Auth::Session,
        ),
        endpoint(
            "matrix",
            at("SHELL_MATRIX_URL", "http://matrix.localhost:8090"),
            Auth::Session,
        ),
    ]
}

/// What an app may reach, and as whom.
#[derive(Clone, Default)]
pub struct Policy {
    pub endpoints: Vec<Endpoint>,
    /// What a `session` endpoint's requests carry; none: they go without
    /// (and the API answers that they're not signed in).
    pub credentials: Option<Arc<dyn Credentials>>,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy")
            .field("endpoints", &self.endpoints)
            .field("credentials", &self.credentials.is_some())
            .finish()
    }
}

impl Policy {
    /// `grants` resolved against `catalog` (the endpoints there are). A name
    /// the catalog doesn't define is dropped, not guessed at.
    pub fn resolve(grants: &[Grant], catalog: &[Endpoint], credentials: Option<Arc<dyn Credentials>>) -> Self {
        let mut endpoints = Vec::new();
        for grant in grants {
            match catalog.iter().find(|endpoint| endpoint.name == grant.endpoint) {
                Some(endpoint) => endpoints.push(Endpoint {
                    paths: grant.paths.clone(),
                    methods: grant.methods.iter().map(|method| method.to_ascii_uppercase()).collect(),
                    ..endpoint.clone()
                }),
                None => log::warn!("network: an app is granted unknown endpoint '{}'; ignoring", grant.endpoint),
            }
        }
        Self { endpoints, credentials }
    }

    /// The development grants and token (`MX_ENDPOINT_GRANTS`,
    /// `MX_DEV_TOKEN`), as the C++ shell reads them.
    pub fn from_dev_settings() -> Self {
        let env = |name: &str| std::env::var(name).ok();
        let names = env("MX_ENDPOINT_GRANTS").unwrap_or_default();
        let grants: Vec<Grant> = names.split(',').filter(|name| !name.is_empty()).map(Grant::any).collect();
        if !grants.is_empty() {
            log::warn!("network: MX_ENDPOINT_GRANTS grants the app {names}");
        }
        let token = env("MX_DEV_TOKEN").filter(|token| !token.is_empty());
        if token.is_some() {
            log::warn!("network: MX_DEV_TOKEN signs the app's session endpoints in");
        }
        let credentials = token.map(|token| Arc::new(DevToken(token)) as Arc<dyn Credentials>);
        Self::resolve(&grants, &catalog(env), credentials)
    }

    /// The workload's `allowed_hosts`: each endpoint's origin. Empty: wash
    /// and this handler refuse everything.
    pub fn allowed_hosts(&self) -> Vec<AllowedHost> {
        self.endpoints
            .iter()
            .filter_map(|endpoint| endpoint.origin.parse().ok())
            .collect()
    }

    /// The granted endpoint `method` `uri` is on: its origin, and its path
    /// and method where the grant narrows them. None for a path that hides a
    /// `..` (or `.`, or a backslash), however it's encoded.
    pub fn endpoint_for(&self, method: &str, uri: &http::Uri) -> Option<&Endpoint> {
        let origin = origin(uri)?;
        let path = uri.path();
        if hides_traversal(path) {
            return None;
        }
        let method = method.to_ascii_uppercase();
        self.endpoints.iter().find(|endpoint| {
            endpoint.origin.eq_ignore_ascii_case(&origin)
                && (endpoint.methods.is_empty() || endpoint.methods.contains(&method))
                && (endpoint.paths.is_empty() || endpoint.paths.iter().any(|prefix| path.starts_with(prefix.as_str())))
        })
    }
}

/// Whether `path` names a `.` or `..` segment (or a backslash), decoded as
/// many times as a server might: a prefix grant must not be walked out of.
fn hides_traversal(path: &str) -> bool {
    let mut path = path.to_string();
    for _ in 0..4 {
        let Ok(decoded) = percent_decode(&path) else {
            return true;
        };
        if decoded.contains('\\') || decoded.split('/').any(|segment| segment == "." || segment == "..") {
            return true;
        }
        if decoded == path {
            return false;
        }
        path = decoded;
    }
    true // (still encoded after that many rounds: no one's honest path)
}

/// `%XX` decoded once; an error if one is malformed or it isn't UTF-8.
fn percent_decode(text: &str) -> Result<String, ()> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3).ok_or(())?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| ())?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

/// `scheme://host[:port]` of an http(s) URI, the port only when it isn't the
/// scheme's; nothing for another scheme.
fn origin(uri: &http::Uri) -> Option<String> {
    let scheme = uri.scheme_str()?;
    let default = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let host = uri.host()?;
    Some(match uri.port_u16() {
        Some(port) if port != default => format!("{scheme}://{host}:{port}"),
        _ => format!("{scheme}://{host}"),
    })
}

/// Points `request` at `via`'s origin, the path and query as they were,
/// with `via`'s header.
fn relay(request: &mut hyper::Request<WasiBody>, via: &Via) -> anyhow::Result<()> {
    let to: http::Uri = via.origin.parse()?;
    let (Some(scheme), Some(authority)) = (to.scheme().cloned(), to.authority().cloned()) else {
        anyhow::bail!("the relay's origin isn't one");
    };
    let mut parts = request.uri().clone().into_parts();
    parts.scheme = Some(scheme);
    parts.authority = Some(authority.clone());
    *request.uri_mut() = http::Uri::from_parts(parts)?;
    let headers = request.headers_mut();
    headers.insert(http::header::HOST, http::HeaderValue::from_str(authority.as_str())?);
    if let Some((name, value)) = &via.header {
        let name = http::HeaderName::from_bytes(name.as_bytes())?;
        headers.remove(&name);
        headers.insert(name, http::HeaderValue::from_str(value)?);
    }
    Ok(())
}

/// The app host's HTTP handler: egress only, as the shell serves no
/// incoming requests.
pub struct Egress {
    client: Arc<DefaultOutgoingHandler>,
    /// For the endpoints the shell itself puts on this machine (This
    /// device's relay, a `*.localhost` development server): wash's address
    /// gate refuses loopback, rightly for a name an app chose, but these
    /// the shell chose. Never given the gate.
    on_device: Arc<DefaultOutgoingHandler>,
    policy: Arc<Policy>,
}

impl Egress {
    pub fn new(policy: Arc<Policy>) -> Self {
        Self {
            client: Arc::new(DefaultOutgoingHandler::default()),
            on_device: Arc::new(DefaultOutgoingHandler::default()),
            policy,
        }
    }
}

/// Whether the shell put `endpoint` on this machine: it's relayed (This
/// device), or its origin is a `localhost` name.
fn on_device(endpoint: &Endpoint) -> bool {
    let local = |origin: &str| {
        origin
            .parse::<http::Uri>()
            .ok()
            .and_then(|uri| uri.host().map(str::to_ascii_lowercase))
            .is_some_and(|host| host == "localhost" || host.ends_with(".localhost"))
    };
    endpoint.via.as_ref().is_some_and(|via| local(&via.origin)) || (endpoint.via.is_none() && local(&endpoint.origin))
}

fn refused() -> SendFuture {
    Box::new(async { Err(wasmtime_wasi_http::Error::HttpRequestDenied) })
}

#[async_trait::async_trait]
impl HostHandler for Egress {
    fn egress(&self) -> &dyn HostEgress {
        self
    }

    async fn start(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn stop(&self) -> anyhow::Result<()> {
        Ok(())
    }

    fn port(&self) -> u16 {
        0
    }

    async fn on_workload_resolved(&self, _: &ResolvedWorkload, _: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn on_workload_unbind(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

impl HostEgress for Egress {
    fn install_egress_gate(&self, gate: EgressAddressGate) {
        self.client.install_egress_gate(gate);
    }

    fn install_workload_credentials(&self, credentials: WorkloadCredentials) {
        self.client.install_workload_credentials(credentials.clone());
        self.on_device.install_workload_credentials(credentials);
    }

    fn sends_brokered_requests(&self) -> bool {
        false
    }

    fn allow_brokered_request(
        &self,
        _: EgressCaller<'_>,
        _: &hyper::Request<WasiBody>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("the shell brokers no requests")
    }

    fn outgoing_request_from(
        &self,
        caller: EgressCaller<'_>,
        request: hyper::Request<WasiBody>,
        options: Option<RequestOptions>,
        fut: RequestIoFuture,
        allowed_hosts: &[AllowedHost],
    ) -> SendFuture {
        wash_runtime::host::http::outgoing_request_without_credentials(
            self,
            caller,
            request,
            options,
            fut,
            allowed_hosts,
        )
    }

    fn outgoing_request(
        &self,
        workload_id: &str,
        mut request: hyper::Request<WasiBody>,
        options: Option<RequestOptions>,
        fut: RequestIoFuture,
        allowed_hosts: &[AllowedHost],
    ) -> SendFuture {
        let method = request.method().clone();
        let uri = request.uri().clone();
        // Both: wash's list (what the workload was started with) and the
        // shell's own reading of the origin, path and method.
        let endpoint = self.policy.endpoint_for(method.as_str(), &uri);
        let Some(endpoint) = endpoint.filter(|_| {
            wash_runtime::host::http::check_allowed_hosts(&request, allowed_hosts).is_ok()
        }) else {
            log::warn!("network: refused {method} {uri}: no granted endpoint matches");
            return refused();
        };
        let credentials = match endpoint.auth {
            Auth::Session => self.policy.credentials.clone(),
            Auth::None => None,
        };
        let origin = endpoint.origin.clone();
        let via = endpoint.via.clone();
        let client = if on_device(endpoint) { self.on_device.clone() } else { self.client.clone() };
        let workload_id = workload_id.to_string();
        Box::new(async move {
            if let Some(via) = &via {
                if let Err(e) = relay(&mut request, via) {
                    log::warn!("network: refused {method} {uri}: {e}");
                    return Err(wasmtime_wasi_http::Error::HttpRequestDenied);
                }
            }
            // The user's credential, added here and never seen by the app;
            // what the app put there itself doesn't go.
            request.headers_mut().remove(http::header::AUTHORIZATION);
            if let Some(credentials) = credentials {
                match credentials.authorization(&origin).await {
                    Some(value) => match http::HeaderValue::from_str(&value) {
                        Ok(value) => {
                            request.headers_mut().insert(http::header::AUTHORIZATION, value);
                        }
                        Err(_) => log::warn!("network: the credential isn't a header value; sent without"),
                    },
                    None => log::info!("network: no credential for {origin} now; sent without"),
                }
            }
            log::debug!("network: {method} {uri}");
            Box::into_pin(client.send_request(&workload_id, request, options, fut)).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_shells_own_local_endpoints_skip_the_address_gate() {
        let endpoint = |origin: &str, via: Option<&str>| Endpoint {
            name: "e".into(),
            origin: origin.into(),
            auth: Auth::Session,
            paths: vec![],
            methods: vec![],
            via: via.map(|origin| Via { origin: origin.into(), header: None }),
        };
        assert!(on_device(&endpoint("http://drive-jmap.localhost:8090", None)));
        assert!(on_device(&endpoint("http://drive-jmap.localhost:8090", Some("http://drive-jmap.localhost:4000"))));
        assert!(!on_device(&endpoint("https://api.meshx.co", None)));
        assert!(!on_device(&endpoint("http://drive-jmap.localhost:8090", Some("http://10.0.0.1"))));
        assert!(!on_device(&endpoint("http://localhost.evil.example", None)));
    }

    #[test]
    fn a_relayed_endpoint_goes_to_its_relay_with_its_header() {
        let via = Via { origin: "http://drive-jmap.localhost:41234".into(), header: Some(("x-meshx-device".into(), "k".into())) };
        let mut request = hyper::Request::builder()
            .uri("http://drive-jmap.localhost:8090/jmap/session?x=1")
            .header("x-meshx-device", "forged")
            .body(WasiBody::default())
            .unwrap();
        relay(&mut request, &via).unwrap();
        assert_eq!(request.uri().to_string(), "http://drive-jmap.localhost:41234/jmap/session?x=1");
        assert_eq!(request.headers()["host"], "drive-jmap.localhost:41234");
        assert_eq!(request.headers().get_all("x-meshx-device").iter().collect::<Vec<_>>(), ["k"]);
        assert!(!format!("{via:?}").contains("\"k\""), "the key isn't logged");
    }

    fn policy(grants: &[&str]) -> Policy {
        let grants: Vec<Grant> = grants.iter().map(|name| Grant::any(name)).collect();
        Policy::resolve(&grants, &catalog(|_| None), Some(Arc::new(DevToken("t".into()))))
    }

    #[test]
    fn nothing_granted_reaches_nothing() {
        let policy = policy(&[]);
        assert!(policy.allowed_hosts().is_empty());
        let uri: http::Uri = "https://jsonplaceholder.typicode.com/posts/1".parse().unwrap();
        assert!(policy.endpoint_for("GET", &uri).is_none());
    }

    #[test]
    fn a_grant_reaches_its_origin_only() {
        let policy = policy(&["public-web", "made-up"]);
        assert_eq!(policy.endpoints.len(), 1);
        assert_eq!(policy.allowed_hosts().len(), 1);
        let on = |uri: &str| policy.endpoint_for("GET", &uri.parse().unwrap()).map(|e| e.name.clone());
        assert_eq!(on("https://jsonplaceholder.typicode.com/posts/1").as_deref(), Some("public-web"));
        assert_eq!(on("https://jsonplaceholder.typicode.com:443/x").as_deref(), Some("public-web"));
        assert_eq!(on("http://jsonplaceholder.typicode.com/posts/1"), None);
        assert_eq!(on("https://jsonplaceholder.typicode.com.evil.example/"), None);
        assert_eq!(on("https://api.meshx.co/v1/organizations"), None);
    }

    fn get(uri: &str) -> hyper::Request<WasiBody> {
        use http_body_util::BodyExt as _;
        let body = http_body_util::Empty::<bytes::Bytes>::new()
            .map_err(|never| match never {})
            .boxed_unsync();
        hyper::Request::get(uri).body(body).unwrap()
    }

    async fn send(egress: &Egress, hosts: &[AllowedHost], uri: &str) -> Result<u16, String> {
        let io: RequestIoFuture = Box::new(async { Ok(()) });
        Box::into_pin(egress.outgoing_request("app-test", get(uri), None, io, hosts))
            .await
            .map(|(response, _)| response.status().as_u16())
            .map_err(|error| format!("{error:?}"))
    }

    // `cargo test -p meshx-runtime --lib egress -- --ignored`
    #[tokio::test]
    #[ignore = "reaches jsonplaceholder.typicode.com"]
    async fn a_granted_get_comes_back_and_others_are_refused() {
        let policy = Arc::new(policy(&["public-web"]));
        let hosts = policy.allowed_hosts();
        let egress = Egress::new(policy);
        let posts = "https://jsonplaceholder.typicode.com/posts/1";
        assert_eq!(send(&egress, &hosts, posts).await, Ok(200));
        let refused = send(&egress, &hosts, "https://example.com/").await;
        assert!(matches!(&refused, Err(e) if e.contains("Denied")), "{refused:?}");
        // wash's list is the other half: without it, nothing goes either.
        assert!(send(&egress, &[], posts).await.is_err());
    }

    #[test]
    fn a_grant_narrows_paths_and_methods_and_cannot_be_walked_out_of() {
        let grant = Grant {
            endpoint: "mail-jmap".into(),
            paths: vec!["/jmap/".into()],
            methods: vec!["get".into(), "POST".into()],
        };
        let policy = Policy::resolve(&[grant], &catalog(|_| None), None);
        let on = |method: &str, uri: &str| policy.endpoint_for(method, &uri.parse().unwrap()).is_some();
        let base = "http://mail-jmap.localhost:8090";
        assert!(on("GET", &format!("{base}/jmap/session")));
        assert!(on("post", &format!("{base}/jmap/api?x=1")));
        assert!(!on("DELETE", &format!("{base}/jmap/session")));
        assert!(!on("GET", &format!("{base}/admin")));
        for sneaky in ["/jmap/../admin", "/jmap/%2e%2e/admin", "/jmap/%252e%252e/admin", "/jmap/.%2E/admin", "/jmap/%5c..%5cadmin", "/jmap/%zz"] {
            assert!(!on("GET", &format!("{base}{sneaky}")), "{sneaky}");
        }
    }

    #[test]
    fn the_catalog_follows_shell_urls() {
        let catalog = catalog(|name| (name == "SHELL_MAIL_JMAP_URL").then(|| "http://mail:9000/".into()));
        let mail = catalog.iter().find(|e| e.name == "mail-jmap").unwrap();
        assert_eq!(mail.origin, "http://mail:9000");
        assert_eq!(mail.auth, Auth::Session);
    }
}
