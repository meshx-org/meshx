//! The apps the open workspace has, as its app-registry lists them
//! (`GET /v1/apps`, each app's launcher from `/v1/apps/{id}/handlers`), and
//! their builds (`GET /v1/apps/{id}/component`), kept on disk by their ETag
//! so an unchanged build isn't fetched again and the last one still opens
//! when the registry can't be reached.
//!
//! The registry is the same component in every place the shell opens
//! (`workspace.rs`); the web shell reads the same rows and loads the same
//! builds, transpiled.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::workspace::Connection;

/// An app the shell can open.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellApp {
    /// The registry's id (`meshx.axiom-next`).
    pub id: String,
    pub name: String,
    /// The URI it opens at, its launcher's (`meshx://axiom-next`).
    pub home: String,
    /// Whether the registry has a build of it a native shell runs (a wasm
    /// renderer); the web shell's built-in pages it hasn't.
    pub runs_here: bool,
    /// A build on disk named on the command line, in place of the
    /// registry's.
    pub build: Option<PathBuf>,
    /// An SVG file, if it has one.
    pub logo: Option<PathBuf>,
    /// A MeshX icon, drawn when there's no logo.
    pub icon: String,
    /// A palette family (`rose`); empty for the theme's accent.
    pub accent: String,
    /// The endpoints its handlers may call (`app_handler_endpoint`).
    pub grants: Vec<runtime::egress::Grant>,
    /// Its handlers' layouts, by the URI patterns they handle, in the
    /// registry's order: the first that matches decides.
    pub layouts: Vec<(String, Layout)>,
}

/// How the shell frames an app's screen (`app_handler.layout`, the C++
/// shell's `AppLayout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// The bar over one framed pane.
    #[default]
    TwoColumn,
    /// A list column beside the open item's (`app-detail`).
    ThreeColumn,
    /// The bar ruled off over an unframed pane.
    Settings,
}

impl Layout {
    fn from_name(name: &str) -> Self {
        match name {
            "three-column" => Self::ThreeColumn,
            "settings" => Self::Settings,
            _ => Self::TwoColumn,
        }
    }
}

impl ShellApp {
    /// What the shell calls it to its plugins and grants: the id without
    /// MeshX's prefix (`axiom-next`).
    pub fn short_id(&self) -> &str {
        self.id.strip_prefix("meshx.").unwrap_or(&self.id)
    }

    /// The layout for a screen at `uri` (`app_handlers.cc`'s `LayoutFor`):
    /// the first handler's whose pattern matches; else two columns.
    pub fn layout_for(&self, uri: &str) -> Layout {
        self.layouts
            .iter()
            .find(|(pattern, _)| matches(pattern, uri))
            .map_or(Layout::TwoColumn, |&(_, layout)| layout)
    }
}

/// Whether `uri` is one `pattern` handles, as `app_handlers.cc` matches:
/// the query and fragment don't count; `/**` is anything further down;
/// else the URI itself, or with a slash after.
fn matches(pattern: &str, uri: &str) -> bool {
    let uri = uri.split(['?', '#']).next().unwrap_or_default();
    match pattern.strip_suffix("**") {
        Some(prefix) if prefix.ends_with('/') => uri.len() > prefix.len() && uri.starts_with(prefix),
        _ => uri == pattern || uri.strip_suffix('/') == Some(pattern),
    }
}

// --- The registry's answers ---------------------------------------------------------

#[derive(Deserialize)]
struct List<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct AppDto {
    id: String,
    name: Option<String>,
    icon: Option<IconDto>,
    accent: Option<String>,
    renderer: Option<RendererDto>,
}

#[derive(Deserialize)]
struct IconDto {
    #[serde(rename = "type")]
    kind: Option<String>,
    value: Option<String>,
}

#[derive(Deserialize)]
struct RendererDto {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
}

#[derive(Deserialize)]
struct HandlerDto {
    #[serde(default)]
    layout: Option<String>,
    #[serde(default)]
    intent_filters: Vec<FilterDto>,
    #[serde(default)]
    http_endpoints: Vec<GrantDto>,
}

#[derive(Deserialize)]
struct GrantDto {
    endpoint: String,
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    methods: Option<Vec<String>>,
}

/// Its handlers' grants, each once.
fn grants(handlers: &[HandlerDto]) -> Vec<runtime::egress::Grant> {
    let mut out: Vec<runtime::egress::Grant> = Vec::new();
    for dto in handlers.iter().flat_map(|h| &h.http_endpoints) {
        let grant = runtime::egress::Grant {
            endpoint: dto.endpoint.clone(),
            paths: dto.paths.clone().unwrap_or_default(),
            methods: dto.methods.clone().unwrap_or_default(),
        };
        if !out.contains(&grant) {
            out.push(grant);
        }
    }
    out
}

#[derive(Deserialize)]
struct FilterDto {
    uri_pattern: Option<String>,
    #[serde(default)]
    categories: Option<Vec<String>>,
}

/// An app's launcher: the first filter in the launcher category, as a URI
/// (`meshx://chat/**` opens at `meshx://chat`).
fn launcher(handlers: &[HandlerDto]) -> Option<String> {
    handlers
        .iter()
        .flat_map(|h| &h.intent_filters)
        .find(|f| f.categories.as_ref().is_some_and(|c| c.iter().any(|c| c == "launcher")))
        .and_then(|f| f.uri_pattern.as_deref())
        .map(|uri| uri.trim_end_matches("/**").trim_end_matches("/*").to_string())
}

/// Its handlers' layouts by pattern, in order; a handler with none says
/// nothing.
fn layouts(handlers: &[HandlerDto]) -> Vec<(String, Layout)> {
    handlers
        .iter()
        .filter_map(|h| Some((h, Layout::from_name(h.layout.as_deref()?))))
        .flat_map(|(h, layout)| {
            h.intent_filters
                .iter()
                .filter_map(move |f| Some((f.uri_pattern.clone()?, layout)))
        })
        .collect()
}

/// The registry's app as the selector shows it: one with a launcher, whose
/// mark is a logo the shell has or an icon.
fn to_app(dto: AppDto, handlers: &[HandlerDto]) -> Option<ShellApp> {
    let home = launcher(handlers)?;
    let renderer = dto.renderer.as_ref();
    let runs_here = renderer.and_then(|r| r.kind.as_deref()) == Some("wasm")
        && renderer.and_then(|r| r.reference.as_deref()).is_some_and(|r| r.starts_with('/'));
    let (mut logo, mut icon) = (None, "cube".to_string());
    match dto.icon {
        Some(IconDto { kind: Some(kind), value: Some(value) }) if kind == "avatar" => logo = logo_file(&value),
        Some(IconDto { kind: Some(kind), value: Some(value) }) if kind == "icon" => icon = value,
        _ => {}
    }
    Some(ShellApp {
        grants: grants(handlers),
        layouts: layouts(handlers),
        name: dto.name.unwrap_or_else(|| dto.id.clone()),
        id: dto.id,
        home,
        runs_here,
        build: None,
        logo,
        icon,
        accent: dto.accent.unwrap_or_default(),
    })
}

/// This checkout.
fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A logo the registry names (`/axiom_logo.svg`), from the shell's own
/// copies.
fn logo_file(path: &str) -> Option<PathBuf> {
    let name = Path::new(path).file_name()?;
    let apps = std::env::var_os("MX_YEL_APPS").map_or_else(|| checkout().join("../meshx-shell/apps"), PathBuf::from);
    [checkout().join("app/resources/logos").join(name), apps.join("workspace/static").join(name)]
        .into_iter()
        .find(|p| p.is_file())
}

// --- Asking -------------------------------------------------------------------------

fn client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("an HTTP client")
    })
}

async fn get(connection: &Connection, url: &str, headers: &[(&str, &str)]) -> Result<reqwest::Response, String> {
    let mut request = client().get(url);
    if let Some(authorization) = connection.authorization(url).await {
        request = request.header("authorization", authorization);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.map_err(|e| format!("{url}: {e}"))
}

async fn get_json<T: serde::de::DeserializeOwned>(connection: &Connection, url: &str) -> Result<T, String> {
    let response = get(connection, url, &[("accept", "application/json")]).await?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url}: {status}"));
    }
    response.json().await.map_err(|e| format!("{url}: {e}"))
}

/// The id as a path segment: the registry's ids are names and dots.
fn segment(id: &str) -> Option<&str> {
    let starts = id.bytes().next().is_some_and(|c| c.is_ascii_alphanumeric());
    (starts && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))).then_some(id)
}

/// The workspace's apps, in the registry's order: those with a launcher.
pub async fn list(connection: &Connection) -> Result<Vec<ShellApp>, String> {
    let base = connection.registry.trim_end_matches('/');
    let apps: List<AppDto> = get_json(connection, &format!("{base}/v1/apps")).await?;
    let handlers = futures::future::join_all(apps.data.iter().map(|app| async {
        let Some(id) = segment(&app.id) else {
            return Vec::new();
        };
        get_json::<List<HandlerDto>>(connection, &format!("{base}/v1/apps/{id}/handlers"))
            .await
            .map(|list| list.data)
            .unwrap_or_else(|e| {
                log::warn!("apps: {e}");
                Vec::new()
            })
    }))
    .await;
    let mut listed: Vec<ShellApp> =
        apps.data.into_iter().zip(handlers).filter_map(|(app, handlers)| to_app(app, &handlers)).collect();
    // A wasm row whose build is the browser's alone (a jco bundle with no
    // component.wasm) is listed as web-only before anyone tries it.
    let published = futures::future::join_all(listed.iter().map(|app| async {
        let Some(id) = segment(&app.id).filter(|_| app.runs_here) else {
            return app.runs_here;
        };
        let url = format!("{base}/v1/apps/{id}/component");
        let mut request = client().head(&url);
        if let Some(authorization) = connection.authorization(&url).await {
            request = request.header("authorization", authorization);
        }
        // Can't ask: let it be tried.
        request.send().await.map_or(true, |response| response.status().as_u16() != 404)
    }))
    .await;
    for (app, published) in listed.iter_mut().zip(published) {
        app.runs_here &= published;
    }
    Ok(listed)
}

/// Where the builds are kept: `$XDG_CACHE_HOME/meshx/components/<workspace>`.
fn cache_dir(connection: &Connection) -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    let name: String = connection
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    cache.join("meshx/components").join(name)
}

/// Why a build didn't come.
#[derive(Debug)]
pub enum NoBuild {
    /// The registry has none a native shell runs (a browser build only).
    NotPublished(String),
    Failed(String),
}

impl std::fmt::Display for NoBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotPublished(why) | Self::Failed(why) => f.write_str(why),
        }
    }
}

impl From<String> for NoBuild {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

/// `app`'s build, on disk: the one kept, if the registry says it's still
/// current (or can't be asked); else fetched and kept.
pub async fn component(connection: &Connection, app: &ShellApp) -> Result<PathBuf, NoBuild> {
    if let Some(build) = &app.build {
        return Ok(build.clone());
    }
    let id = segment(&app.id).ok_or_else(|| format!("{:?} isn't an app id", app.id))?;
    let dir = cache_dir(connection);
    let (file, tag_file) = (dir.join(format!("{id}.wasm")), dir.join(format!("{id}.etag")));
    let kept = std::fs::read_to_string(&tag_file).ok().filter(|_| file.is_file());
    let url = format!("{}/v1/apps/{id}/component", connection.registry.trim_end_matches('/'));
    let headers: Vec<(&str, &str)> = kept.as_deref().map(|tag| ("if-none-match", tag)).into_iter().collect();
    let response = match get(connection, &url, &headers).await {
        Ok(response) => response,
        Err(e) if kept.is_some() => {
            log::warn!("apps: {e}; opening the build kept from before");
            return Ok(file);
        }
        Err(e) => return Err(e.into()),
    };
    match response.status().as_u16() {
        304 => Ok(file),
        200 => {
            let tag = response.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_string);
            let bytes = response.bytes().await.map_err(|e| format!("{url}: {e}"))?;
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            // Written whole, then moved in place: an open never sees half.
            let partial = dir.join(format!("{id}.wasm.part"));
            std::fs::write(&partial, &bytes)
                .and_then(|()| std::fs::rename(&partial, &file))
                .map_err(|e| format!("{}: {e}", file.display()))?;
            match tag {
                Some(tag) => std::fs::write(&tag_file, tag).map_err(|e| format!("{}: {e}", tag_file.display()))?,
                None => {
                    let _ = std::fs::remove_file(&tag_file);
                }
            }
            log::info!("apps: {id}'s build, {} KiB, from {}", bytes.len() / 1024, connection.registry);
            Ok(file)
        }
        404 => Err(NoBuild::NotPublished(format!("{} has no build a native shell runs", app.name))),
        status => Err(format!("{url}: {status}").into()),
    }
}

/// `app`'s accent as [`tokens::Traits`] has it: its family's place in
/// [`tokens::ACCENT_NAMES`] plus one; 0, the theme's own.
pub fn accent_trait(app: Option<&ShellApp>) -> u8 {
    app.and_then(|a| tokens::ACCENT_NAMES.iter().position(|n| *n == a.accent))
        .map_or(0, |i| i as u8 + 1)
}

/// The app among `apps` that `what` names: its id, with or without
/// MeshX's prefix (`axiom-next`).
pub fn find<'a>(apps: &'a [ShellApp], what: &str) -> Option<&'a ShellApp> {
    apps.iter().find(|a| a.id == what || a.short_id() == what)
}

/// A build named on the command line, as an app of its own.
pub fn from_build(path: &Path) -> ShellApp {
    let stem = path.file_stem().map_or("app".into(), |s| s.to_string_lossy().into_owned());
    let id = stem.split('.').next().unwrap_or("app").to_string();
    ShellApp {
        name: id[..1].to_uppercase() + &id[1..],
        home: String::new(),
        runs_here: true,
        build: Some(path.into()),
        logo: None,
        icon: "cube".into(),
        accent: String::new(),
        grants: Vec::new(),
        layouts: Vec::new(),
        id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handlers(json: &str) -> Vec<HandlerDto> {
        serde_json::from_str::<List<HandlerDto>>(json).unwrap().data
    }

    #[test]
    fn an_app_opens_at_its_launcher() {
        let h = handlers(
            r#"{"data":[{"intent_filters":[{"uri_pattern":"meshx://chat/x","categories":["browsable"]},
                {"uri_pattern":"meshx://chat/**","categories":["launcher","browsable"]}]}]}"#,
        );
        assert_eq!(launcher(&h).as_deref(), Some("meshx://chat"));
        assert_eq!(launcher(&handlers(r#"{"data":[{"intent_filters":[]}]}"#)), None);
    }

    #[test]
    fn the_registrys_rows_become_the_selectors() {
        let dto: AppDto = serde_json::from_str(
            r#"{"id":"meshx.axiom-next","name":"Axiom Next","icon":{"type":"avatar","value":"/axiom_logo.svg"},
               "accent":"blue","renderer":{"type":"wasm","ref":"/axiom-yel"}}"#,
        )
        .unwrap();
        let h = handlers(r#"{"data":[{"intent_filters":[{"uri_pattern":"meshx://axiom-next","categories":["launcher"]}]}]}"#);
        let app = to_app(dto, &h).unwrap();
        assert_eq!((app.short_id(), app.home.as_str(), app.runs_here), ("axiom-next", "meshx://axiom-next", true));
        let two = handlers(
            r#"{"data":[{"http_endpoints":[{"endpoint":"drive-jmap","paths":["/jmap"],"methods":["GET"]}]},
                {"http_endpoints":[{"endpoint":"drive-jmap","paths":["/jmap"],"methods":["GET"]}]}]}"#,
        );
        assert_eq!(grants(&two).len(), 1, "a grant two handlers share is one");
        assert!(accent_trait(Some(&app)) > 0);
        let builtin: AppDto =
            serde_json::from_str(r#"{"id":"meshx.mail","icon":{"type":"icon","value":"envelope"},"renderer":{"type":"builtin"}}"#)
                .unwrap();
        let mail = to_app(builtin, &h).unwrap();
        assert!(!mail.runs_here);
        assert_eq!((mail.name.as_str(), mail.icon.as_str()), ("meshx.mail", "envelope"));
        let apps = [app, mail];
        assert_eq!(find(&apps, "axiom-next").map(|a| a.name.as_str()), Some("Axiom Next"));
        assert_eq!(find(&apps, "meshx.mail").map(|a| a.id.as_str()), Some("meshx.mail"));
    }

    #[test]
    fn a_screens_layout_is_its_handlers() {
        let app = to_app(
            serde_json::from_str(r#"{"id":"meshx.mail-next"}"#).unwrap(),
            &handlers(
                r#"{"data":[{"layout":"three-column","intent_filters":[
                    {"uri_pattern":"meshx://mail-next","categories":["launcher"]},
                    {"uri_pattern":"meshx://mail-next/**"}]},
                {"layout":"settings","intent_filters":[{"uri_pattern":"meshx://mail-next-settings"}]},
                {"intent_filters":[{"uri_pattern":"meshx://mail-next-other"}]}]}"#,
            ),
        )
        .unwrap();
        for (uri, layout) in [
            ("meshx://mail-next", Layout::ThreeColumn),
            ("meshx://mail-next/", Layout::ThreeColumn),
            ("meshx://mail-next?q=x#y", Layout::ThreeColumn),
            ("meshx://mail-next/inbox/42", Layout::ThreeColumn),
            ("meshx://mail-next-settings", Layout::Settings),
            ("meshx://mail-next-other", Layout::TwoColumn),
            ("meshx://mail-nextx", Layout::TwoColumn),
            ("", Layout::TwoColumn),
        ] {
            assert_eq!(app.layout_for(uri), layout, "{uri}");
        }
    }

    #[test]
    fn ids_are_only_safe_path_segments() {
        assert_eq!(segment("meshx.axiom-next"), Some("meshx.axiom-next"));
        assert_eq!(segment("../x"), None);
        assert_eq!(segment("a/b"), None);
        assert_eq!(segment(""), None);
        assert_eq!(segment(".."), None);
    }
}
