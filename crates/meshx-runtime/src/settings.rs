//! The settings store behind `meshx:settings/store`, and the shell's own
//! settings: one store on this device, each owner's keys apart. An app's
//! instance reaches only its app's ([`Settings::scope`] `app:<name>`), as
//! the WIT has it (no app id in the interface); the shell's are `shell`,
//! as Android's `Settings.System` sits beside each app's
//! `SharedPreferences`.
//!
//! It's kept in `$XDG_DATA_HOME/meshx/settings.json` (`MESHX_SETTINGS`
//! names another file), written whole on each change: it's small. Scope
//! per workspace or per user, and keys an organisation locks, are the
//! host's to add here; every key is writable for now.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use serde_json::{Map, Value as Json, json};

/// A setting's value (`meshx:settings/store`'s `value`).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Boolean(bool),
    Integer(i32),
    Float(f64),
    Text(String),
    /// A JSON document, for anything structured.
    Json(String),
}

impl Value {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    fn to_json(&self) -> Json {
        match self {
            Value::Boolean(b) => json!({ "boolean": b }),
            Value::Integer(i) => json!({ "integer": i }),
            Value::Float(f) => json!({ "float": f }),
            Value::Text(t) => json!({ "text": t }),
            Value::Json(j) => json!({ "json": j }),
        }
    }

    fn from_json(json: &Json) -> Option<Self> {
        let (kind, value) = json.as_object()?.iter().next()?;
        Some(match kind.as_str() {
            "boolean" => Value::Boolean(value.as_bool()?),
            "integer" => Value::Integer(i32::try_from(value.as_i64()?).ok()?),
            "float" => Value::Float(value.as_f64()?),
            "text" => Value::Text(value.as_str()?.to_string()),
            "json" => Value::Json(value.as_str()?.to_string()),
            _ => return None,
        })
    }
}

type Keys = BTreeMap<String, Value>;

/// Every owner's settings, and where they're kept.
pub struct Settings {
    /// None: in memory only.
    path: Option<PathBuf>,
    scopes: Mutex<BTreeMap<String, Keys>>,
}

impl Settings {
    /// This device's, read from its file the first time.
    pub fn shared() -> Arc<Settings> {
        static SHARED: OnceLock<Arc<Settings>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(Settings::open(default_path()))).clone()
    }

    /// Kept nowhere: gone when it's dropped.
    pub fn in_memory() -> Arc<Settings> {
        Arc::new(Settings { path: None, scopes: Mutex::new(BTreeMap::new()) })
    }

    /// Read from `path`; none there (or not readable) is none set.
    pub fn open(path: PathBuf) -> Settings {
        let scopes = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Json>(&bytes).ok())
            .map(|json| parse(&json))
            .unwrap_or_default();
        Settings { path: Some(path), scopes: Mutex::new(scopes) }
    }

    /// One owner's keys.
    pub fn scope(self: &Arc<Self>, scope: impl Into<String>) -> Scope {
        Scope { store: self.clone(), scope: scope.into() }
    }

    fn save(&self, scopes: &BTreeMap<String, Keys>) {
        let Some(path) = &self.path else {
            return;
        };
        let json = Json::Object(
            scopes
                .iter()
                .map(|(scope, keys)| {
                    let keys: Map<String, Json> = keys.iter().map(|(k, v)| (k.clone(), v.to_json())).collect();
                    (scope.clone(), Json::Object(keys))
                })
                .collect(),
        );
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // Whole or not at all: written beside it, then moved over it.
            let next = path.with_extension("json.new");
            std::fs::write(&next, serde_json::to_vec_pretty(&json).unwrap_or_default())?;
            std::fs::rename(&next, path)
        };
        if let Err(e) = write() {
            log::warn!("settings: couldn't save {}: {e}", path.display());
        }
    }
}

/// `$MESHX_SETTINGS`, else `$XDG_DATA_HOME/meshx/settings.json`
/// (`~/.local/share/meshx/settings.json`).
fn default_path() -> PathBuf {
    if let Some(path) = std::env::var_os("MESHX_SETTINGS") {
        return PathBuf::from(path);
    }
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("meshx/settings.json")
}

fn parse(json: &Json) -> BTreeMap<String, Keys> {
    let Some(scopes) = json.as_object() else {
        return BTreeMap::new();
    };
    scopes
        .iter()
        .filter_map(|(scope, keys)| {
            let keys = keys
                .as_object()?
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), Value::from_json(v)?)))
                .collect();
            Some((scope.clone(), keys))
        })
        .collect()
}

/// One owner's settings in the store.
#[derive(Clone)]
pub struct Scope {
    store: Arc<Settings>,
    scope: String,
}

impl Scope {
    /// What it's the scope of (`app:<name>`).
    pub(crate) fn name(&self) -> &str {
        &self.scope
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        self.store.scopes.lock().get(&self.scope)?.get(key).cloned()
    }

    /// Sets it, and keeps it.
    pub fn set(&self, key: &str, value: Value) {
        let mut scopes = self.store.scopes.lock();
        let keys = scopes.entry(self.scope.clone()).or_default();
        if keys.get(key) == Some(&value) {
            return;
        }
        keys.insert(key.to_string(), value);
        self.store.save(&scopes);
    }

    /// Every key starting with `prefix`, in order.
    pub fn query(&self, prefix: &str) -> Vec<(String, Value)> {
        let scopes = self.store.scopes.lock();
        let Some(keys) = scopes.get(&self.scope) else {
            return Vec::new();
        };
        keys.range(prefix.to_string()..)
            .take_while(|(key, _)| key.starts_with(prefix))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_keys_are_apart_and_kept() {
        let dir = std::env::temp_dir().join(format!("meshx-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let _ = std::fs::remove_file(&path);
        {
            let store = Arc::new(Settings::open(path.clone()));
            let shell = store.scope("shell");
            let app = store.scope("app:notes");
            shell.set("appearance.mode", Value::Text("light".into()));
            app.set("appearance.mode", Value::Integer(2));
            app.set("a.one", Value::Boolean(true));
            assert_eq!(shell.get("appearance.mode"), Some(Value::Text("light".into())));
            assert_eq!(app.query("a.").len(), 1);
        }
        let store = Arc::new(Settings::open(path));
        assert_eq!(store.scope("shell").get("appearance.mode"), Some(Value::Text("light".into())));
        assert_eq!(store.scope("app:notes").get("appearance.mode"), Some(Value::Integer(2)));
        assert_eq!(store.scope("app:other").get("a.one"), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
