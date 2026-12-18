//! Signing in end to end against tools/dev_identity.py, through the real HTTP
//! client: discovery, the provider, the sign-in page's answer (as the browser
//! would post it), the browser coming back to a loopback port, the token
//! exchange, the workspaces, a refresh. The C++ shell's
//! tests/identity/live_unittest.cc.
//!
//!   python3 tools/dev_identity.py &
//!   MX_IDENTITY_DEV=http://localhost:8092 cargo test -p meshx-identity --test live

use std::sync::Arc;
use std::time::Duration;

use identity::discovery::RouteKind;
use identity::loopback::LoopbackRedirect;
use identity::oidc::REDIRECT_PATH;
use identity::web::{Client, Request, form_encode, query_fields};
use identity::{Auth, Directory, Discovery, FailureKind, Http, OidcClient, Origins, PendingSignIn};

fn setup() -> Option<(Arc<dyn Http>, Origins)> {
    let dev = std::env::var("MX_IDENTITY_DEV").ok().filter(|dev| !dev.is_empty());
    let Some(dev) = dev else {
        eprintln!("skipped: MX_IDENTITY_DEV isn't set (tools/dev_identity.py's address)");
        return None;
    };
    let origins = Origins {
        dev,
        ..Default::default()
    };
    Some((Arc::new(Client::new()), origins))
}

/// What the person does on the sign-in page: its form, sent. The provider's
/// redirect (`Location`).
async fn approve(http: &dyn Http, pending: &PendingSignIn, email: &str, cancel: bool) -> String {
    let asked = query_fields(&pending.url);
    let mut form: Vec<(&str, &str)> = asked.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    form.push(("email", email));
    if cancel {
        form.push(("cancel", "1"));
    }
    let response = http
        .send(Request {
            method: "POST",
            url: pending.provider.authorization_endpoint.clone(),
            headers: vec![("content-type".into(), "application/x-www-form-urlencoded".into())],
            body: form_encode(&form).into_bytes(),
            timeout: Duration::from_secs(10),
        })
        .await
        .unwrap();
    assert_eq!(response.status, 302);
    response.header("location").unwrap_or_default().to_string()
}

#[tokio::test]
async fn acmes_tenant_and_its_two_workspaces_through_a_loopback_redirect() {
    let Some((http, origins)) = setup() else { return };
    let route = Discovery::new(http.clone(), origins.clone()).find("roland@acme.com").await.unwrap();
    assert_eq!(route.kind, RouteKind::Tenant);
    assert_eq!(route.branding.provider, "Okta");

    let oidc = OidcClient::new(http.clone(), &route.issuer, &route.client, Some(&route.resource));
    let provider = oidc.discover().await.unwrap();
    let mut redirect = LoopbackRedirect::listen(REDIRECT_PATH).unwrap();
    let pending = oidc.begin(&provider, &route.email, redirect.uri()).unwrap();
    let location = approve(&*http, &pending, &route.email, false).await;
    assert!(location.starts_with(&format!("{}?", redirect.uri())), "{location}");
    // The browser following the provider's redirect.
    let page = http
        .send(Request {
            method: "GET",
            url: location.clone(),
            headers: vec![],
            body: vec![],
            timeout: Duration::from_secs(10),
        })
        .await
        .unwrap();
    assert_eq!(page.status, 200);
    let came_back = tokio::time::timeout(Duration::from_secs(5), redirect.answer()).await.unwrap().unwrap();
    assert_eq!(came_back, location);

    let (tokens, claims) = oidc.finish(&pending, &came_back).await.unwrap();
    assert_eq!(claims.email, "roland@acme.com");
    assert_eq!(claims.name, "Roland Kovács");

    let workspaces = Directory::new(http.clone(), origins).list(&route.server, &tokens.access).await.unwrap();
    let names: Vec<_> = workspaces.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["Acme", "Acme Design"]);
    // Each says where its apps' APIs are, which app may call which, and where
    // its store is (the mock's: the local servers).
    let acme = &workspaces[0];
    assert_eq!(acme.endpoints["mail-jmap"].origin, "http://mail-jmap.localhost:8090");
    assert_eq!(acme.endpoints["mail-jmap"].auth, Auth::Session);
    assert_eq!(acme.grants["mail"][0].endpoint, "mail-jmap");
    assert!(!acme.grants.contains_key("axiom"));
    assert!(!acme.store.is_empty());

    let refreshed = oidc.refresh(&provider.token_endpoint, &tokens.refresh).await.unwrap();
    assert_ne!(refreshed.refresh, tokens.refresh);
}

#[tokio::test]
async fn labs_domain_names_its_server() {
    let Some((http, origins)) = setup() else { return };
    let route = Discovery::new(http.clone(), origins.clone()).find("roland@lab.example").await.unwrap();
    assert_eq!(route.kind, RouteKind::Server);
    assert_eq!(route.host, "meshx.lab.local");
    assert_eq!(route.source_domain, "lab.example");
    let oidc = OidcClient::new(http.clone(), &route.issuer, &route.client, Some(&route.resource));
    let provider = oidc.discover().await.unwrap();
    let pending = oidc.begin(&provider, &route.email, "http://127.0.0.1:4000/oauth").unwrap();
    let callback = approve(&*http, &pending, &route.email, false).await;
    let (tokens, _) = oidc.finish(&pending, &callback).await.unwrap();
    let workspaces = Directory::new(http, origins).list(&route.server, &tokens.access).await.unwrap();
    assert_eq!(workspaces[0].name, "Lab");
}

#[tokio::test]
async fn cancelled_and_forged() {
    let Some((http, origins)) = setup() else { return };
    let route = Discovery::new(http.clone(), origins).find("someone@example.org").await.unwrap();
    assert_eq!(route.kind, RouteKind::Personal);
    let oidc = OidcClient::new(http.clone(), &route.issuer, &route.client, Some(&route.resource));
    let provider = oidc.discover().await.unwrap();
    let redirect = "http://127.0.0.1:4000/oauth";
    let pending = oidc.begin(&provider, &route.email, redirect).unwrap();
    let cancelled = oidc.finish(&pending, &approve(&*http, &pending, &route.email, true).await).await;
    assert_eq!(cancelled.unwrap_err().kind, FailureKind::Cancelled);

    // A code exchanged with another request's verifier: refused by the provider.
    let mut other = oidc.begin(&provider, &route.email, redirect).unwrap();
    let callback = approve(&*http, &pending, &route.email, false).await;
    other.state = pending.state.clone();
    assert_eq!(oidc.finish(&other, &callback).await.unwrap_err().kind, FailureKind::Refused);
}
