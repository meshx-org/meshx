//! OpenID Connect's authorization code flow with PKCE (RFC 7636, S256), as a
//! public client (the C++ shell's `identity/oidc.{h,cc}`).

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use oauth2::basic::{BasicErrorResponse, BasicRevocationErrorResponse, BasicTokenIntrospectionResponse, BasicTokenType};
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, CsrfToken, ExtraTokenFields, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, RefreshToken, RequestTokenError, RevocationUrl, Scope, StandardRevocableToken,
    StandardTokenResponse, TokenResponse as _, TokenUrl,
};
use serde_json::Value;

use crate::discovery::RESOURCE;
use crate::web::{
    Failure, FailureKind, Http, JsonAnswer, Request, Result, base64url_decode, fetch_json, is_secure_enough,
    number_at, post_form, query_fields, random_token, string_at, trim_slashes,
};

/// Where the redirect comes back to on Linux and Windows: the loopback's
/// path (`http://127.0.0.1:<port>/oauth`).
pub const REDIRECT_PATH: &str = "/oauth";
/// Where a platform's browser sheet hands the answer back (RFC 8252 §7.1).
pub const REDIRECT_URI: &str = "com.meshx.shell:/oauth";
/// What a workspace's sign-in asks for: who you are, and a refresh token.
pub const SCOPES: &str = "openid profile email offline_access";

const LEEWAY: Duration = Duration::from_secs(60);
/// An answer without `expires_in`: assume a short life, and refresh early.
const DEFAULT_LIFE: Duration = Duration::from_secs(5 * 60);

/// An OpenID provider's endpoints (its `/.well-known/openid-configuration`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    /// RFC 7009's, if it has one.
    pub revocation_endpoint: String,
}

/// A sign-in's tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    /// The access token's.
    pub expires: SystemTime,
}

/// Who the ID token says you are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Claims {
    pub subject: String,
    pub email: String,
    pub name: String,
    pub picture: String,
}

/// A sign-in under way: what the browser opens, and what its answer is
/// checked against. Held only in memory, while it's under way.
#[derive(Clone, Debug)]
pub struct PendingSignIn {
    pub provider: ProviderMetadata,
    pub client: String,
    /// The authorization request.
    pub url: String,
    /// Where it's to come back to.
    pub redirect: String,
    /// Ties the answer to this request (CSRF).
    pub state: String,
    /// Ties the ID token to it (replay).
    pub nonce: String,
    /// PKCE's: the token request proves it made this request.
    pub verifier: String,
}

/// PKCE's S256 challenge for `verifier`: base64url(SHA-256(verifier)).
pub fn code_challenge(verifier: &str) -> String {
    PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(verifier.into())).as_str().into()
}

// --- OAuth 2.0, through the oauth2 crate ------------------------------------------

/// What OpenID Connect adds to a token answer: the ID token.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct OidcFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id_token: Option<String>,
}

impl ExtraTokenFields for OidcFields {}

type TokenAnswer = StandardTokenResponse<OidcFields, BasicTokenType>;
/// A public client (no secret: its id goes in the form), no endpoint set yet.
type OAuthClient = oauth2::Client<
    BasicErrorResponse,
    TokenAnswer,
    BasicTokenIntrospectionResponse,
    StandardRevocableToken,
    BasicRevocationErrorResponse,
>;

/// Nothing answered: what our client said.
#[derive(Debug)]
struct NoAnswer(String);

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoAnswer {}

/// The oauth2 crate's requests, sent by ours ([`Http`]): no redirects
/// followed, no cookies, a MiB at most.
async fn send(http: &dyn Http, request: oauth2::HttpRequest) -> std::result::Result<oauth2::HttpResponse, NoAnswer> {
    let method = match *request.method() {
        http::Method::GET => "GET",
        http::Method::POST => "POST",
        ref other => return Err(NoAnswer(format!("{other} isn't sent"))),
    };
    let headers = request
        .headers()
        .iter()
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_string())))
        .collect();
    let url = request.uri().to_string();
    let response = http
        .send(Request {
            method,
            url,
            headers,
            body: request.into_body(),
            timeout: Duration::from_secs(15),
        })
        .await
        .map_err(NoAnswer)?;
    let mut answer = http::Response::builder().status(response.status);
    for (name, value) in &response.headers {
        answer = answer.header(name, value);
    }
    answer.body(response.body).map_err(|error| NoAnswer(error.to_string()))
}

/// Our client, as the oauth2 crate's: its futures boxed, and Send. Owned
/// (no lifetime of its own): rustc can't see a borrowed one's futures as
/// Send for every lifetime.
struct Via(Arc<dyn Http>);

impl<'c> oauth2::AsyncHttpClient<'c> for Via {
    type Error = NoAnswer;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = std::result::Result<oauth2::HttpResponse, NoAnswer>> + Send + 'c>,
    >;

    fn call(&'c self, request: oauth2::HttpRequest) -> Self::Future {
        Box::pin(send(&*self.0, request))
    }
}

fn bad_url(what: &str) -> impl Fn(oauth2::url::ParseError) -> Failure + '_ {
    move |error| Failure::new(FailureKind::Invalid, format!("{what} isn't a URL ({error})"))
}

/// The token endpoint's no, as a [`Failure`]: OAuth's error answer is Refused
/// with its code (`invalid_grant`), nothing answering Unreachable.
fn token_failure(url: &str, error: RequestTokenError<NoAnswer, BasicErrorResponse>) -> Failure {
    match error {
        RequestTokenError::ServerResponse(answer) => {
            let code = answer.error().as_ref().to_string();
            let description = answer.error_description().map(String::as_str).unwrap_or_default();
            let mut failure = Failure::new(FailureKind::Refused, format!("{url}: {code} {description}"));
            failure.error = code;
            failure
        }
        RequestTokenError::Request(error) => Failure::new(FailureKind::Unreachable, format!("{url}: no answer ({error})")),
        RequestTokenError::Parse(error, _) => Failure::new(FailureKind::Invalid, format!("{url}: {error}")),
        RequestTokenError::Other(error) => Failure::new(FailureKind::Invalid, format!("{url}: {error}")),
    }
}

fn has_audience(claims: &Value, client: &str) -> bool {
    match claims.get("aud") {
        Some(Value::String(aud)) => aud == client,
        Some(Value::Array(list)) => list.iter().any(|one| one.as_str() == Some(client)),
        _ => false,
    }
}

/// An ID token's claims, checked: its issuer, its audience (with several,
/// `azp` must name the client), its nonce (when one was sent), and that it
/// hasn't expired at `now` (a minute's leeway). Its signature isn't: it came
/// straight from the token endpoint over TLS, which OpenID Connect Core
/// §3.1.3.7 (6) allows in its place.
pub fn check_id_token(id_token: &str, issuer: &str, client: &str, nonce: &str, now: SystemTime) -> Result<Claims> {
    let invalid = |detail: &str| Failure::new(FailureKind::Invalid, detail);
    let mut parts = id_token.split('.');
    let (Some(_), Some(payload), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(invalid("the ID token isn't a JWT"));
    };
    let claims: Value = base64url_decode(payload)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .ok_or_else(|| invalid("the ID token's claims aren't JSON"))?;
    if trim_slashes(&string_at(&claims, "iss")) != trim_slashes(issuer) {
        return Err(invalid("the ID token is another issuer's"));
    }
    if !has_audience(&claims, client) {
        return Err(invalid("the ID token is for another client"));
    }
    // OpenID Connect Core §3.1.3.7 (4, 5): with several audiences, the party
    // it was issued to must be this client.
    if claims.get("aud").and_then(Value::as_array).is_some_and(|aud| aud.len() > 1) && string_at(&claims, "azp") != client {
        return Err(invalid("the ID token was issued to another party"));
    }
    if !nonce.is_empty() && string_at(&claims, "nonce") != nonce {
        return Err(invalid("the ID token's nonce isn't this sign-in's"));
    }
    let exp = number_at(&claims, "exp", 0., 1e11).ok_or_else(|| invalid("the ID token has no expiry"))?;
    let expires = SystemTime::UNIX_EPOCH + Duration::from_secs(exp as u64);
    if expires + LEEWAY < now {
        return Err(invalid("the ID token has expired"));
    }
    let out = Claims {
        subject: string_at(&claims, "sub"),
        email: string_at(&claims, "email"),
        name: string_at(&claims, "name"),
        picture: string_at(&claims, "picture"),
    };
    if out.subject.is_empty() {
        return Err(invalid("the ID token names no one"));
    }
    Ok(out)
}

/// One provider's client: discovering it, signing in, refreshing, revoking.
pub struct OidcClient {
    http: Arc<dyn Http>,
    issuer: String,
    client: String,
    resource: String,
}

impl OidcClient {
    /// `resource`: what the tokens are for (RFC 8707), sent with the request
    /// and the exchange; a refresh keeps the audience the tokens have.
    pub fn new(http: Arc<dyn Http>, issuer: &str, client: &str, resource: Option<&str>) -> Self {
        Self {
            http,
            issuer: trim_slashes(issuer),
            client: client.into(),
            resource: resource.unwrap_or(RESOURCE).into(),
        }
    }

    /// The provider's metadata, its `issuer` exactly the one asked for (else
    /// Invalid: a document that names another isn't this provider's).
    pub async fn discover(&self) -> Result<ProviderMetadata> {
        let url = format!("{}/.well-known/openid-configuration", self.issuer);
        let answer = fetch_json(&*self.http, &url, None, None).await?;
        let body = &answer.body;
        let mut provider = ProviderMetadata {
            issuer: string_at(body, "issuer"),
            authorization_endpoint: string_at(body, "authorization_endpoint"),
            token_endpoint: string_at(body, "token_endpoint"),
            userinfo_endpoint: string_at(body, "userinfo_endpoint"),
            revocation_endpoint: string_at(body, "revocation_endpoint"),
        };
        if trim_slashes(&provider.issuer) != self.issuer {
            return Err(Failure::new(FailureKind::Invalid, format!("{}: its metadata names another issuer", self.issuer)));
        }
        if !provider.revocation_endpoint.is_empty() && !is_secure_enough(&provider.revocation_endpoint) {
            provider.revocation_endpoint.clear(); // (never a token over plain http to the internet)
        }
        for endpoint in [&provider.authorization_endpoint, &provider.token_endpoint] {
            if !is_secure_enough(endpoint) {
                return Err(Failure::new(FailureKind::Insecure, format!("{}: an endpoint isn't https", self.issuer)));
            }
        }
        Ok(provider)
    }

    fn oauth(&self) -> OAuthClient {
        OAuthClient::new(ClientId::new(self.client.clone()))
    }

    /// A new request, its state, nonce and verifier fresh (PKCE's S256, by
    /// the oauth2 crate). `login_hint` (an email, if known) saves typing it
    /// again; `redirect`, where it's to come back to.
    pub fn begin(&self, provider: &ProviderMetadata, login_hint: &str, redirect: &str) -> Result<PendingSignIn> {
        let state = random_token(32);
        let nonce = random_token(32);
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256(); // 43 characters: RFC 7636's least
        let client = self
            .oauth()
            .set_auth_uri(AuthUrl::new(provider.authorization_endpoint.clone()).map_err(bad_url("its authorization endpoint"))?);
        let redirect_url = RedirectUrl::new(redirect.into()).map_err(bad_url("the redirect"))?;
        let mut request = client
            .authorize_url(|| CsrfToken::new(state.clone()))
            .add_scopes(SCOPES.split(' ').map(|scope| Scope::new(scope.into())))
            .set_pkce_challenge(challenge)
            .set_redirect_uri(Cow::Owned(redirect_url))
            .add_extra_param("resource", self.resource.clone())
            .add_extra_param("nonce", nonce.clone());
        if !login_hint.is_empty() {
            request = request.add_extra_param("login_hint", login_hint.to_string());
        }
        let (url, _) = request.url();
        Ok(PendingSignIn {
            url: url.into(),
            provider: provider.clone(),
            client: self.client.clone(),
            redirect: redirect.into(),
            state,
            nonce,
            verifier: verifier.secret().clone(),
        })
    }

    /// The browser came back to `callback_url`: its state checked, its code
    /// exchanged (with the verifier), the ID token's claims checked.
    pub async fn finish(&self, pending: &PendingSignIn, callback_url: &str) -> Result<(Tokens, Claims)> {
        // Exactly the redirect URI, then its query: not one it only begins with.
        let redirect = pending.redirect.as_str();
        let rest = callback_url.strip_prefix(redirect).filter(|_| !redirect.is_empty());
        if rest.is_none_or(|rest| !rest.is_empty() && !rest.starts_with('?')) {
            return Err(Failure::new(FailureKind::Invalid, "the browser came back somewhere else"));
        }
        let answer = query_fields(callback_url);
        let field = |name: &str| answer.get(name).cloned().unwrap_or_default();
        if field("state") != pending.state {
            return Err(Failure::new(FailureKind::Invalid, "the answer isn't to this sign-in (state)"));
        }
        let error = field("error");
        if !error.is_empty() {
            let kind = if error == "access_denied" {
                FailureKind::Cancelled
            } else {
                FailureKind::Refused
            };
            return Err(Failure::new(kind, format!("{error} {}", field("error_description"))));
        }
        // RFC 9207: where it says which issuer answered, it must be this one.
        let iss = field("iss");
        if !iss.is_empty() && trim_slashes(&iss) != self.issuer {
            return Err(Failure::new(FailureKind::Invalid, "the answer is another issuer's"));
        }
        let code = field("code");
        if code.is_empty() {
            return Err(Failure::new(FailureKind::Invalid, "the answer has no code"));
        }
        let endpoint = &pending.provider.token_endpoint;
        let client = self
            .oauth()
            .set_token_uri(TokenUrl::new(endpoint.clone()).map_err(bad_url("its token endpoint"))?);
        let redirect_url = RedirectUrl::new(pending.redirect.clone()).map_err(bad_url("the redirect"))?;
        let http = Via(self.http.clone());
        let answer = client
            .exchange_code(AuthorizationCode::new(code))
            .set_pkce_verifier(PkceCodeVerifier::new(pending.verifier.clone()))
            .set_redirect_uri(Cow::Owned(redirect_url))
            .add_extra_param("resource", self.resource.clone())
            .request_async(&http)
            .await
            .map_err(|error| token_failure(endpoint, error))?;
        let tokens = tokens_from(&answer);
        let id_token = answer.extra_fields().id_token.as_deref().unwrap_or_default();
        let claims = check_id_token(id_token, &self.issuer, &self.client, &pending.nonce, SystemTime::now())?;
        Ok((tokens, claims))
    }

    /// A new access token for `refresh` (and the refresh token that replaces
    /// it, when the provider rotates them).
    pub async fn refresh(&self, token_endpoint: &str, refresh: &str) -> Result<Tokens> {
        let client = self
            .oauth()
            .set_token_uri(TokenUrl::new(token_endpoint.into()).map_err(bad_url("its token endpoint"))?);
        let http = Via(self.http.clone());
        let refresh_token = RefreshToken::new(refresh.into());
        let answer = client
            .exchange_refresh_token(&refresh_token)
            .request_async(&http)
            .await
            .map_err(|error| token_failure(token_endpoint, error))?;
        let mut tokens = tokens_from(&answer);
        // A provider that doesn't rotate keeps the one it had.
        if tokens.refresh.is_empty() {
            tokens.refresh = refresh.into();
        }
        Ok(tokens)
    }

    /// A one-time code another of your devices showed (MeshX's "Scan a
    /// code"), exchanged for tokens at the provider (its `connect-code` grant:
    /// MeshX's own, so not the oauth2 crate's).
    pub async fn connect(&self, provider: &ProviderMetadata, code: &str) -> Result<(Tokens, Claims)> {
        let answer = post_form(
            &*self.http,
            &provider.token_endpoint,
            &[
                ("grant_type", "urn:meshx:params:oauth:grant-type:connect-code"),
                ("code", code),
                ("client_id", &self.client),
                ("resource", &self.resource),
            ],
        )
        .await;
        self.parse_connect(answer)
    }

    /// Signing out: `refresh` revoked at the provider (RFC 7009), where it
    /// can: over https only (the oauth2 crate's rule, RFC 7009 §2). Whether
    /// it said so.
    pub async fn revoke(&self, provider: &ProviderMetadata, refresh: &str) -> bool {
        if provider.revocation_endpoint.is_empty() || refresh.is_empty() {
            return false;
        }
        let Ok(url) = RevocationUrl::new(provider.revocation_endpoint.clone()) else {
            return false;
        };
        let token = StandardRevocableToken::RefreshToken(RefreshToken::new(refresh.into()));
        let client = self.oauth().set_revocation_url(url);
        let Ok(request) = client.revoke_token(token) else {
            return false; // (not https)
        };
        let http = Via(self.http.clone());
        // RFC 7009 §2.2: 200 whether or not the token was valid.
        request.request_async(&http).await.is_ok()
    }

    /// A `connect-code` answer, as tokens and the ID token's claims.
    fn parse_connect(&self, answer: Result<JsonAnswer>) -> Result<(Tokens, Claims)> {
        let answer = answer?;
        let body = &answer.body;
        let access = string_at(body, "access_token");
        if access.is_empty() {
            return Err(Failure::new(FailureKind::Invalid, "no access token"));
        }
        let now = SystemTime::now();
        let life = number_at(body, "expires_in", 0., 365. * 86400.).map(|seconds| Duration::from_secs(seconds as u64));
        let tokens = Tokens {
            access,
            refresh: string_at(body, "refresh_token"),
            expires: now + life_of(life),
        };
        let claims = check_id_token(&string_at(body, "id_token"), &self.issuer, &self.client, "", now)?;
        Ok((tokens, claims))
    }
}

/// An access token's life: a minute to a year. Less would refresh before
/// every request, more isn't a token's life; none said, a short one.
fn life_of(said: Option<Duration>) -> Duration {
    said.map_or(DEFAULT_LIFE, |life| life.clamp(Duration::from_secs(60), Duration::from_secs(365 * 86400)))
}

fn tokens_from(answer: &TokenAnswer) -> Tokens {
    Tokens {
        access: answer.access_token().secret().clone(),
        refresh: answer.refresh_token().map(|token| token.secret().clone()).unwrap_or_default(),
        expires: SystemTime::now() + life_of(answer.expires_in()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::base64url;

    fn jwt(claims: &str) -> String {
        format!("e30.{}.sig", base64url(claims.as_bytes()))
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
    }

    #[test]
    fn pkce_s256() {
        // RFC 7636 appendix B.
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn id_tokens_are_checked() {
        let good = r#"{"iss":"https://id.x/","aud":"c","nonce":"n","exp":1000000,"sub":"42","email":"a@x"}"#;
        let claims = check_id_token(&jwt(good), "https://id.x", "c", "n", now()).unwrap();
        assert_eq!((claims.subject.as_str(), claims.email.as_str()), ("42", "a@x"));
        let cases = [
            (r#"{"iss":"https://evil","aud":"c","nonce":"n","exp":1000000,"sub":"42"}"#, "issuer"),
            (r#"{"iss":"https://id.x","aud":"d","nonce":"n","exp":1000000,"sub":"42"}"#, "client"),
            (r#"{"iss":"https://id.x","aud":["c","d"],"nonce":"n","exp":1000000,"sub":"42"}"#, "party"),
            (r#"{"iss":"https://id.x","aud":"c","nonce":"m","exp":1000000,"sub":"42"}"#, "nonce"),
            (r#"{"iss":"https://id.x","aud":"c","nonce":"n","exp":999000,"sub":"42"}"#, "expired"),
            (r#"{"iss":"https://id.x","aud":"c","nonce":"n","exp":1000000}"#, "no one"),
        ];
        for (claims, why) in cases {
            let failure = check_id_token(&jwt(claims), "https://id.x", "c", "n", now()).unwrap_err();
            assert!(failure.detail.contains(why), "{why}: {}", failure.detail);
        }
        let several = r#"{"iss":"https://id.x","aud":["c","d"],"azp":"c","nonce":"n","exp":1000000,"sub":"42"}"#;
        assert!(check_id_token(&jwt(several), "https://id.x", "c", "n", now()).is_ok());
    }

    #[tokio::test]
    async fn the_answer_must_be_to_this_request() {
        let http = Arc::new(crate::web::tests::FakeHttp::default());
        let client = OidcClient::new(http, "https://id.x", "c", None);
        let provider = ProviderMetadata {
            issuer: "https://id.x".into(),
            authorization_endpoint: "https://id.x/authorize".into(),
            token_endpoint: "https://id.x/token".into(),
            ..Default::default()
        };
        let pending = client.begin(&provider, "a@x", "http://127.0.0.1:4000/oauth").unwrap();
        let asked = query_fields(&pending.url);
        assert_eq!(asked["code_challenge"], code_challenge(&pending.verifier));
        assert_eq!(asked["login_hint"], "a@x");
        let state = &pending.state;
        for (callback, kind) in [
            (format!("http://127.0.0.1:4000/oauthx?state={state}&code=1"), FailureKind::Invalid),
            (format!("http://127.0.0.1:4001/oauth?state={state}&code=1"), FailureKind::Invalid),
            ("http://127.0.0.1:4000/oauth?state=other&code=1".to_string(), FailureKind::Invalid),
            (format!("http://127.0.0.1:4000/oauth?state={state}&error=access_denied"), FailureKind::Cancelled),
            (format!("http://127.0.0.1:4000/oauth?state={state}&iss=https://evil&code=1"), FailureKind::Invalid),
        ] {
            assert_eq!(client.finish(&pending, &callback).await.unwrap_err().kind, kind, "{callback}");
        }
    }
}
