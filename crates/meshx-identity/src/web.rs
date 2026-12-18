//! What signing in needs of the web: why a step failed, URLs and forms, and
//! JSON over an HTTP client with no cookies, no cache and no redirects
//! followed (the C++ shell's `identity/web.{h,cc}`).

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;

/// Why a step of signing in didn't work, in a word the screens can say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// Nothing answered (offline, a wrong address, a timeout).
    Unreachable,
    /// It answered no (401, 403, an OAuth error).
    Refused,
    /// What it answered isn't what it should be (a bad document, a mismatched
    /// issuer, state or nonce).
    Invalid,
    /// Plain http where it isn't allowed.
    Insecure,
    /// You closed the browser, or said no there.
    Cancelled,
    /// Nothing's there (a domain without a workspace of its own).
    NotFound,
}

/// A step's failure: its kind, and for the log what happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    /// For the log, not the screen.
    pub detail: String,
    /// OAuth's error code, where the answer had one (`invalid_grant`).
    pub error: String,
}

impl Failure {
    pub fn new(kind: FailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            error: String::new(),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.detail)
    }
}

impl std::error::Error for Failure {}

pub type Result<T> = std::result::Result<T, Failure>;

// --- HTTP ------------------------------------------------------------------------

/// A request: no cookies are added and no redirect is followed.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: Duration,
}

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// The HTTP client signing in goes through; `Err` when nothing answered.
#[async_trait::async_trait]
pub trait Http: Send + Sync {
    async fn send(&self, request: Request) -> std::result::Result<Response, String>;
}

/// The platform's client: rustls with the system's roots, no cookies, no
/// redirects followed.
pub struct Client(reqwest::Client);

impl Client {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("MeshX-Shell/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("an HTTP client");
        Self(client)
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl Http for Client {
    async fn send(&self, request: Request) -> std::result::Result<Response, String> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|e| e.to_string())?;
        let mut builder = self.0.request(method, &request.url).timeout(request.timeout);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if !request.body.is_empty() {
            builder = builder.body(request.body);
        }
        let response = builder.send().await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_string())))
            .collect();
        // A sign-in's documents are small: anything past a MiB isn't one.
        let body = response.bytes().await.map_err(|e| e.to_string())?;
        if body.len() > 1 << 20 {
            return Err("an answer over a MiB".into());
        }
        Ok(Response {
            status,
            headers,
            body: body.to_vec(),
        })
    }
}

/// An answer's JSON: its status and body.
#[derive(Clone, Debug)]
pub struct JsonAnswer {
    pub status: u16,
    pub body: Value,
}

const TIMEOUT: Duration = Duration::from_secs(15);

fn parse_answer(answer: std::result::Result<Response, String>, url: &str) -> Result<JsonAnswer> {
    let response =
        answer.map_err(|error| Failure::new(FailureKind::Unreachable, format!("{url}: no answer ({error})")))?;
    let json: Option<Value> = serde_json::from_slice(&response.body).ok();
    if !(200..300).contains(&response.status) {
        let mut failure = Failure::new(FailureKind::Invalid, format!("{url}: {}", response.status));
        match response.status {
            404 => failure.kind = FailureKind::NotFound,
            401 | 403 => failure.kind = FailureKind::Refused,
            _ => {}
        }
        if let Some(json) = &json
            && !string_at(json, "error").is_empty()
        {
            // OAuth's error answer (RFC 6749 §5.2): refused, saying why.
            failure.kind = FailureKind::Refused;
            failure.error = string_at(json, "error");
            failure.detail += &format!(" {} {}", failure.error, string_at(json, "error_description"));
        }
        return Err(failure);
    }
    match json {
        Some(body @ Value::Object(_)) => Ok(JsonAnswer {
            status: response.status,
            body,
        }),
        _ => Err(Failure::new(FailureKind::Invalid, format!("{url}: not a JSON object"))),
    }
}

/// GETs `url` (with `bearer`, if any), for JSON. A non-2xx answer is a failure
/// (401/403 Refused, 404 NotFound).
pub async fn fetch_json(http: &dyn Http, url: &str, bearer: Option<&str>, timeout: Option<Duration>) -> Result<JsonAnswer> {
    let mut headers = vec![("accept".to_string(), "application/json".to_string())];
    if let Some(bearer) = bearer.filter(|b| !b.is_empty()) {
        headers.push(("authorization".into(), format!("Bearer {bearer}")));
    }
    let request = Request {
        method: "GET",
        url: url.to_string(),
        headers,
        body: Vec::new(),
        timeout: timeout.unwrap_or(TIMEOUT),
    };
    parse_answer(http.send(request).await, url)
}

/// POSTs `fields` as a form to `url`, for JSON. A 400 or 401 with an OAuth
/// error is Refused, with the error in the failure.
pub async fn post_form(http: &dyn Http, url: &str, fields: &[(&str, &str)]) -> Result<JsonAnswer> {
    let request = Request {
        method: "POST",
        url: url.to_string(),
        headers: vec![
            ("accept".into(), "application/json".into()),
            ("content-type".into(), "application/x-www-form-urlencoded".into()),
        ],
        body: form_encode(fields).into_bytes(),
        timeout: TIMEOUT,
    };
    parse_answer(http.send(request).await, url)
}

// --- JSON ------------------------------------------------------------------------

/// A JSON object's string member, or empty.
pub fn string_at(json: &Value, key: &str) -> String {
    json.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// A JSON number held to [`least`, `most`] (a server's: it may be anything);
/// none if it isn't a number.
pub fn number_at(json: &Value, key: &str, least: f64, most: f64) -> Option<f64> {
    let number = json.get(key)?.as_f64()?;
    (!number.is_nan()).then(|| number.clamp(least, most))
}

// --- URLs and forms --------------------------------------------------------------

/// RFC 3986's unreserved characters, which percent-encoding leaves alone.
const UNRESERVED: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// RFC 3986's percent-encoding: everything but unreserved characters (a path
/// segment's).
pub fn percent_encode(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, UNRESERVED).to_string()
}

/// `application/x-www-form-urlencoded`: `a=1&b=2`.
pub fn form_encode(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish()
}

/// A URL's query's fields, decoded (a repeated one: its first). Any URL,
/// a custom scheme's (`com.meshx.shell:/oauth?…`) too.
pub fn query_fields(url: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let Some((_, query)) = url.split_once('?') else {
        return fields;
    };
    let query = query.split('#').next().unwrap_or_default();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if !name.is_empty() {
            fields.entry(name.into_owned()).or_insert_with(|| value.into_owned());
        }
    }
    fields
}

/// `url` with `fields` added to its query.
pub fn append_query(url: &str, fields: &[(&str, &str)]) -> String {
    if fields.is_empty() {
        return url.to_string();
    }
    let joint = if url.contains('?') { '&' } else { '?' };
    format!("{url}{joint}{}", form_encode(fields))
}

/// Base64url without padding (RFC 4648 §5), as PKCE and JWTs have it.
pub fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Base64url decoded, padded or not (and standard base64's alphabet too).
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').replace('+', "-").replace('/', "_");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text).ok()
}

/// `bytes` random bytes, base64url: a state, a nonce, a verifier.
pub fn random_token(bytes: usize) -> String {
    let mut random = vec![0u8; bytes];
    rand::fill(&mut random[..]);
    base64url(&random)
}

/// An absolute URL's parts: `https://host:port/path?query`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    /// From its `/`, with the query.
    pub path: String,
    pub port: Option<u16>,
}

impl Url {
    /// `host[:port]`, as shown.
    pub fn address(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        }
    }
}

/// An absolute URL's parts (the `url` crate's reading, as a browser's); none
/// for one with user info (it hides where a URL really goes) or no host.
pub fn parse_url(url: &str) -> Option<Url> {
    if !url.contains("://") {
        return None; // (`https:host` isn't one written whole)
    }
    let parsed = url::Url::parse(url).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str().filter(|host| !host.is_empty())?.to_string();
    let path = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_string(),
    };
    Some(Url {
        scheme: parsed.scheme().to_string(),
        host,
        path,
        port: parsed.port(),
    })
}

/// `scheme://host[:port]` of an http(s) URL, the port only when it isn't the
/// scheme's, as an endpoint's origin is written; none if it isn't one.
pub fn url_origin(url: &str) -> Option<String> {
    let parts = parse_url(url)?;
    if parts.scheme != "http" && parts.scheme != "https" {
        return None;
    }
    // (`port` is none for the scheme's own: the crate leaves it out.)
    Some(match parts.port {
        Some(port) => format!("{}://{}:{port}", parts.scheme, parts.host),
        None => format!("{}://{}", parts.scheme, parts.host),
    })
}

fn ipv4(name: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut out = [0u8; 4];
    for (slot, part) in out.iter_mut().zip(parts) {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    Some(out)
}

/// This machine: localhost (and what's under it), 127/8, ::1.
fn is_loopback(name: &str) -> bool {
    name == "localhost" || name.ends_with(".localhost") || name == "[::1]" || ipv4(name).is_some_and(|ip| ip[0] == 127)
}

/// Whether `host` is this machine or its local network's (localhost and
/// what's under it, `.local`, loopback and private IPv4 addresses).
pub fn is_local_host(host: &str) -> bool {
    let name = host.to_ascii_lowercase();
    if is_loopback(&name) || (name.len() > 6 && name.ends_with(".local")) {
        return true;
    }
    ipv4(&name).is_some_and(|ip| ip[0] == 10 || (ip[0] == 172 && (16..=31).contains(&ip[1])) || (ip[0] == 192 && ip[1] == 168))
}

/// Whether plain http may go to `host`: this machine only in a production
/// build; in development, any local host. A name on the local network isn't
/// anyone's for sure: another network answers to it too.
pub fn allows_plain_http(host: &str) -> bool {
    if crate::production_build() {
        is_loopback(&host.to_ascii_lowercase())
    } else {
        is_local_host(host)
    }
}

/// Whether `url` is https, or http where [`allows_plain_http`].
pub fn is_secure_enough(url: &str) -> bool {
    parse_url(url).is_some_and(|parts| parts.scheme == "https" || (parts.scheme == "http" && allows_plain_http(&parts.host)))
}

pub(crate) fn trim_slashes(text: &str) -> String {
    text.trim_end_matches('/').to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers by URL, as the C++ tests' fake_http.h; records what was asked.
    #[derive(Default)]
    pub struct FakeHttp {
        pub answers: Mutex<Vec<(String, u16, String)>>,
        pub asked: Mutex<Vec<Request>>,
    }

    impl FakeHttp {
        pub fn answer(&self, url: &str, status: u16, body: &str) {
            self.answers.lock().unwrap().push((url.into(), status, body.into()));
        }
        pub fn asked_urls(&self) -> Vec<String> {
            self.asked.lock().unwrap().iter().map(|r| r.url.clone()).collect()
        }
    }

    #[async_trait::async_trait]
    impl Http for FakeHttp {
        async fn send(&self, request: Request) -> std::result::Result<Response, String> {
            let url = request.url.clone();
            self.asked.lock().unwrap().push(request);
            let answers = self.answers.lock().unwrap();
            let (_, status, body) = answers
                .iter()
                .find(|(at, _, _)| *at == url || (at.ends_with('*') && url.starts_with(at.trim_end_matches('*'))))
                .ok_or_else(|| format!("nothing at {url}"))?;
            Ok(Response {
                status: *status,
                headers: vec![],
                body: body.clone().into_bytes(),
            })
        }
    }

    #[test]
    fn encodes_as_forms_and_paths_want() {
        assert_eq!(percent_encode("a b/é~"), "a%20b%2F%C3%A9~");
        let fields = query_fields(&append_query("com.meshx.shell:/oauth", &[("a", "b c&d"), ("é", "~")]));
        assert_eq!((fields["a"].as_str(), fields["é"].as_str()), ("b c&d", "~"));
    }

    #[test]
    fn queries_are_read_and_written() {
        let url = append_query("https://x/authorize", &[("a", "1"), ("redirect_uri", "http://127.0.0.1:5/oauth")]);
        assert_eq!(url, "https://x/authorize?a=1&redirect_uri=http%3A%2F%2F127.0.0.1%3A5%2Foauth");
        let fields = query_fields(&format!("{url}&a=2#frag"));
        assert_eq!(fields["a"], "1");
        assert_eq!(fields["redirect_uri"], "http://127.0.0.1:5/oauth");
    }

    #[test]
    fn urls_without_user_info() {
        let url = parse_url("HTTPS://Example.COM:8443/a?b").unwrap();
        assert_eq!((url.scheme.as_str(), url.host.as_str(), url.port, url.path.as_str()), ("https", "example.com", Some(8443), "/a?b"));
        assert!(parse_url("https://evil.com@good.com/").is_none());
        assert!(parse_url("https://:80/").is_none());
        assert!(parse_url("https://h:x/").is_none());
        assert_eq!(url_origin("https://h:443/x").as_deref(), Some("https://h"));
        assert_eq!(url_origin("http://h:8090/x").as_deref(), Some("http://h:8090"));
        assert_eq!(url_origin("ftp://h/"), None);
        // Read as a browser reads it: a short IPv4 is the address it is.
        assert_eq!(parse_url("http://127.1:8/").unwrap().host, "127.0.0.1");
    }

    #[test]
    fn local_hosts() {
        for host in ["localhost", "mail.localhost", "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "lab.local"] {
            assert!(is_local_host(host), "{host}");
        }
        for host in ["example.com", "172.32.0.1", "8.8.8.8", "local", "127.0.0.1.example.com"] {
            assert!(!is_local_host(host), "{host}");
        }
        assert!(is_secure_enough("https://example.com"));
        assert!(!is_secure_enough("http://example.com"));
        assert!(is_secure_enough("http://localhost:8092"));
    }

    #[test]
    fn base64url_both_ways() {
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64url_decode("-_8").unwrap(), vec![0xfb, 0xff]);
        assert_eq!(base64url_decode("+/8=").unwrap(), vec![0xfb, 0xff]);
        assert_eq!(random_token(32).len(), 43);
    }
}
