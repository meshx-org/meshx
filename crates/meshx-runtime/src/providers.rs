//! The data providers an app may import that the web shell hosts from its
//! server and the native shells don't yet: they answer rather than trap (a
//! trap poisons the whole instance), as the C++ shell's do
//! (`runtime/wasmtime_yel.cc`, `LinkProviders`).
//!
//! - `meshx:settings/store`: the app's settings, in the device's store
//!   (`settings.rs`) under its own scope, every one writable.
//! - `meshx:realtime/session`: no shared documents here. `open` fails, so no
//!   session (and none of its methods) ever exists. The WIT's error has no
//!   "unavailable" case; an unsupported version (0) is the one an app shows
//!   as "not available here".

use wasmtime::component::Resource;

use crate::host::Bound;
#[cfg(test)]
use crate::host::State;
use crate::host::bindings::meshx::realtime::{session, types};
use crate::host::bindings::meshx::settings::store as settings;

use crate::settings::Value;

impl From<Value> for settings::Value {
    fn from(value: Value) -> Self {
        match value {
            Value::Boolean(b) => settings::Value::Boolean(b),
            Value::Integer(i) => settings::Value::Integer(i),
            Value::Float(f) => settings::Value::Float(f),
            Value::Text(t) => settings::Value::Text(t),
            Value::Json(j) => settings::Value::Json(j),
        }
    }
}

impl From<settings::Value> for Value {
    fn from(value: settings::Value) -> Self {
        match value {
            settings::Value::Boolean(b) => Value::Boolean(b),
            settings::Value::Integer(i) => Value::Integer(i),
            settings::Value::Float(f) => Value::Float(f),
            settings::Value::Text(t) => Value::Text(t),
            settings::Value::Json(j) => Value::Json(j),
        }
    }
}

impl settings::Host for Bound {
    fn get(&mut self, key: String) -> Result<Option<settings::Value>, settings::SettingsError> {
        Ok(self.settings.get(&key).map(Into::into))
    }

    fn set(&mut self, key: String, value: settings::Value) -> Result<(), settings::SettingsError> {
        self.settings.set(&key, value.into());
        Ok(())
    }

    fn query(&mut self, prefix: String) -> Result<Vec<settings::Entry>, settings::SettingsError> {
        Ok(self
            .settings
            .query(&prefix)
            .into_iter()
            .map(|(key, value)| settings::Entry {
                key,
                value: Some(value.into()),
                writable: true,
            })
            .collect())
    }
}

impl types::Host for Bound {}

impl session::Host for Bound {}

/// What a session's methods answer: there's none to answer for (`open`
/// never gives one), so these only keep the instance standing.
const NONE: types::Error = types::Error::NoSuchPath;

impl session::HostSession for Bound {
    fn open(&mut self, _name: String) -> Result<Resource<session::Session>, types::Error> {
        Err(types::Error::UnsupportedVersion(0))
    }

    fn me(&mut self, _this: Resource<session::Session>) -> types::PeerId {
        0
    }

    fn get(&mut self, _this: Resource<session::Session>, _at: types::Path) -> Option<types::Node> {
        None
    }

    fn to_json(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
    ) -> Result<String, types::Error> {
        Err(NONE)
    }

    fn set(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
        _value: types::Scalar,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn set_map(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn set_array(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn set_text(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
        _initial: String,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn set_json(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
        _json: String,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn remove(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn insert(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
        _index: u32,
        _value: types::Scalar,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn insert_map(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
        _index: u32,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn text_insert(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
        _index: u32,
        _chunk: String,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn text_remove(
        &mut self,
        _this: Resource<session::Session>,
        _at: types::Path,
        _index: u32,
        _length: u32,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn peers(&mut self, _this: Resource<session::Session>) -> Vec<session::Peer> {
        Vec::new()
    }

    fn announce(&mut self, _this: Resource<session::Session>, _at: Option<String>) {}

    fn subscribe(
        &mut self,
        _this: Resource<session::Session>,
        _handler_id: u32,
    ) -> Result<(), types::Error> {
        Err(NONE)
    }

    fn drop(&mut self, _this: Resource<session::Session>) -> wasmtime::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_kept_and_queried_by_prefix() {
        let scope = crate::settings::Settings::in_memory().scope("app:test");
        let state = std::sync::Arc::new(parking_lot::Mutex::new(State::new(None, scope)));
        let mut state = Bound(state.lock_arc());
        settings::Host::set(&mut state, "a.one".into(), settings::Value::Boolean(true)).unwrap();
        settings::Host::set(&mut state, "a.two".into(), settings::Value::Integer(2)).unwrap();
        settings::Host::set(&mut state, "b".into(), settings::Value::Text("x".into())).unwrap();
        let found = settings::Host::query(&mut state, "a.".into()).unwrap();
        assert_eq!(
            found.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            ["a.one", "a.two"]
        );
        assert!(matches!(
            settings::Host::get(&mut state, "b".into()),
            Ok(Some(settings::Value::Text(t))) if t == "x"
        ));
        assert!(matches!(
            session::HostSession::open(&mut state, "doc".into()),
            Err(types::Error::UnsupportedVersion(0))
        ));
    }
}
