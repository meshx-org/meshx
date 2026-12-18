//! The workspaces signing in gave you (the C++ shell's
//! `identity/directory.{h,cc}`): their apps, where their apps' APIs are, and
//! which app may call which.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::discovery::Origins;
use crate::web::{Failure, FailureKind, Http, Result, fetch_json, is_secure_enough, number_at, parse_url, string_at, url_origin};

/// How the shell authenticates an endpoint's requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Auth {
    /// The open web: sent as the app made it, never with the user's credential.
    #[default]
    None,
    /// An API of the workspace's: the user's credential goes with it.
    Session,
}

/// The platform's half of an endpoint: where it is and how it's authenticated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointDefinition {
    /// `scheme://host[:port]`.
    pub origin: String,
    pub auth: Auth,
}

/// An app's grant of one endpoint: which paths and methods (empty: any).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndpointGrant {
    pub endpoint: String,
    pub paths: Vec<String>,
    pub methods: Vec<String>,
}

/// A workspace you can open: its own apps, and (once open) its own tabs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    /// A URL, if it has one.
    pub logo: String,
    /// Its tile's, `#615FFF`.
    pub color: String,
    /// Where its API is.
    pub api: String,
    /// The shell's app ids, in its order.
    pub apps: Vec<String>,
    pub unread: u32,
    /// Where its apps' APIs are, by the name a grant uses (`mail-jmap`).
    pub endpoints: BTreeMap<String, EndpointDefinition>,
    /// Which of those each app may call (by the shell's app id), and how
    /// narrowly: the registry's grants.
    pub grants: BTreeMap<String, Vec<EndpointGrant>>,
    /// Its store's address (`…/v1/sources`); empty: none.
    pub store: String,
}

/// A name a grant uses, or an app's id: lower-case letters, digits, hyphens.
pub fn is_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn is_path(path: &str) -> bool {
    path.starts_with('/') && !path.contains("..")
}

fn is_method(method: &str) -> bool {
    !method.is_empty() && method.len() <= 16 && method.bytes().all(|c| c.is_ascii_uppercase())
}

/// Where it's safe to send a workspace's calls: https (or http only where
/// that's allowed), and nothing but an origin.
fn safe_origin(url: &str) -> Option<String> {
    let parsed = parse_url(url)?;
    (parsed.path == "/" && is_secure_enough(url)).then(|| url_origin(url)).flatten()
}

fn strings(json: Option<&Value>, fits: fn(&str) -> bool) -> Vec<String> {
    json.and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).filter(|s| fits(s)).map(String::from).collect())
        .unwrap_or_default()
}

/// A workspace off the wire (or the accounts file); none if it has no id or
/// name. An entry that breaks a rule loses only that part.
pub fn parse_workspace(json: &Value) -> Option<Workspace> {
    let mut workspace = Workspace {
        id: string_at(json, "id"),
        name: string_at(json, "name"),
        logo: string_at(json, "logo"),
        color: string_at(json, "color"),
        api: string_at(json, "api"),
        unread: number_at(json, "unread", 0., 1e6).map(|n| n as u32).unwrap_or(0),
        ..Default::default()
    };
    if let Some(apps) = json.get("apps").and_then(Value::as_array) {
        workspace.apps = apps.iter().filter_map(Value::as_str).filter(|a| !a.is_empty()).map(String::from).collect();
    }
    if let Some(endpoints) = json.get("endpoints").and_then(Value::as_object) {
        for (name, value) in endpoints {
            match safe_origin(&string_at(value, "origin")).filter(|_| is_name(name)) {
                Some(origin) => {
                    let auth = if string_at(value, "auth") == "session" {
                        Auth::Session
                    } else {
                        Auth::None
                    };
                    workspace.endpoints.insert(name.clone(), EndpointDefinition { origin, auth });
                }
                None => log::warn!("identity: a workspace's endpoint '{name}' isn't one to use; left out"),
            }
        }
    }
    if let Some(grants) = json.get("grants").and_then(Value::as_object) {
        for (app, list) in grants {
            let Some(list) = list.as_array().filter(|_| is_name(app)) else {
                continue;
            };
            for item in list {
                let endpoint = string_at(item, "endpoint");
                if !is_name(&endpoint) {
                    continue;
                }
                workspace.grants.entry(app.clone()).or_default().push(EndpointGrant {
                    endpoint,
                    paths: strings(item.get("paths"), is_path),
                    methods: strings(item.get("methods"), is_method),
                });
            }
        }
    }
    let store = string_at(json, "store");
    if !store.is_empty() {
        if is_secure_enough(&store) {
            workspace.store = store;
        } else {
            log::warn!("identity: a workspace's store isn't one to use; left out");
        }
    }
    (!workspace.id.is_empty() && !workspace.name.is_empty()).then_some(workspace)
}

/// A workspace as [`parse_workspace`] reads it back (the accounts file's).
pub fn workspace_json(workspace: &Workspace) -> Value {
    let endpoints: serde_json::Map<String, Value> = workspace
        .endpoints
        .iter()
        .map(|(name, definition)| {
            let auth = if definition.auth == Auth::Session { "session" } else { "none" };
            (name.clone(), json!({"origin": definition.origin, "auth": auth}))
        })
        .collect();
    let grants: serde_json::Map<String, Value> = workspace
        .grants
        .iter()
        .map(|(app, list)| {
            let list: Vec<Value> = list
                .iter()
                .map(|grant| json!({"endpoint": grant.endpoint, "paths": grant.paths, "methods": grant.methods}))
                .collect();
            (app.clone(), Value::Array(list))
        })
        .collect();
    json!({
        "id": workspace.id,
        "name": workspace.name,
        "logo": workspace.logo,
        "color": workspace.color,
        "api": workspace.api,
        "unread": workspace.unread,
        "apps": workspace.apps,
        "endpoints": endpoints,
        "grants": grants,
        "store": workspace.store,
    })
}

/// The workspaces signing in gave you: MeshX Cloud's directory
/// (`<cloud>/v1/workspaces`), or a self-hosted server's own (`<server>/api/meta`,
/// behind sign-in: what it's called isn't public).
pub struct Directory {
    http: Arc<dyn Http>,
    origins: Origins,
}

impl Directory {
    pub fn new(http: Arc<dyn Http>, origins: Origins) -> Self {
        Self { http, origins }
    }

    /// `server` a self-hosted server's base URL, or empty for MeshX Cloud.
    pub async fn list(&self, server: &str, access: &str) -> Result<Vec<Workspace>> {
        if !server.is_empty() {
            let meta = fetch_json(&*self.http, &format!("{server}/api/meta"), Some(access), None).await?;
            let one = parse_workspace(&meta.body)
                .ok_or_else(|| Failure::new(FailureKind::Invalid, format!("{server}: its meta names no workspace")))?;
            return Ok(vec![one]);
        }
        let list = fetch_json(&*self.http, &format!("{}/v1/workspaces", self.origins.cloud()), Some(access), None).await?;
        let items = list
            .body
            .get("workspaces")
            .and_then(Value::as_array)
            .ok_or_else(|| Failure::new(FailureKind::Invalid, "MeshX Cloud's directory has no list"))?;
        let workspaces: Vec<Workspace> = items.iter().filter_map(parse_workspace).collect();
        if workspaces.is_empty() {
            return Err(Failure::new(FailureKind::NotFound, "no workspaces"));
        }
        Ok(workspaces)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_keeps_only_what_is_safe() {
        let json = json!({
            "id": "acme", "name": "Acme", "unread": 1e12,
            "apps": ["mail", ""],
            "endpoints": {
                "mail-jmap": {"origin": "https://mail.acme.example", "auth": "session"},
                "lab": {"origin": "http://mail.localhost:8090"},
                "plain": {"origin": "http://mail.acme.example"},
                "pathy": {"origin": "https://mail.acme.example/x"},
                "Bad Name": {"origin": "https://x.example"}
            },
            "grants": {
                "mail": [{"endpoint": "mail-jmap", "paths": ["/jmap/", "../etc", "x"], "methods": ["GET", "post"]}],
                "Bad": [{"endpoint": "mail-jmap"}]
            },
            "store": "http://store.example/v1/sources"
        });
        let workspace = parse_workspace(&json).unwrap();
        assert_eq!(workspace.unread, 1_000_000);
        assert_eq!(workspace.apps, ["mail"]);
        assert_eq!(workspace.endpoints.keys().collect::<Vec<_>>(), ["lab", "mail-jmap"]);
        assert_eq!(workspace.endpoints["mail-jmap"].auth, Auth::Session);
        assert_eq!(workspace.endpoints["lab"].origin, "http://mail.localhost:8090");
        let grant = &workspace.grants["mail"][0];
        assert_eq!((grant.paths.as_slice(), grant.methods.as_slice()), (&["/jmap/".to_string()][..], &["GET".to_string()][..]));
        assert!(!workspace.grants.contains_key("Bad"));
        assert_eq!(workspace.store, "");
        assert_eq!(parse_workspace(&workspace_json(&workspace)).unwrap(), workspace);
        assert!(parse_workspace(&json!({"id": "x"})).is_none());
    }
}
