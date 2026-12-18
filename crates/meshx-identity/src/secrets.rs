//! Where tokens are kept: the system's secret store (the C++ shell's
//! `SecretStore`; on Linux `platform/linux/linux_secrets.cc`'s items, which
//! this reads and writes the same way).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Keys are the store's own names; values its secrets. Blocking: off the UI
/// thread where it can be.
pub trait SecretStore: Send + Sync {
    fn save(&self, key: &str, value: &str) -> bool;
    fn load(&self, key: &str) -> Option<String>;
    fn delete(&self, key: &str);
    fn keys(&self) -> Vec<String>;
}

/// Secrets in memory only: gone when the shell quits (tests, and systems with
/// no store).
#[derive(Default)]
pub struct MemorySecrets(Mutex<BTreeMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn save(&self, key: &str, value: &str) -> bool {
        self.0.lock().unwrap().insert(key.into(), value.into());
        true
    }
    fn load(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().get(key).cloned()
    }
    fn delete(&self, key: &str) {
        self.0.lock().unwrap().remove(key);
    }
    fn keys(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }
}

/// The system's store; where there's none that answers, memory (said in the
/// log: signed in until the shell quits).
///
/// `MX_SECRETS=memory` (development builds): memory, whatever there is, so a
/// test run never touches the desktop's keyring.
pub fn system_store() -> Arc<dyn SecretStore> {
    if crate::dev_setting("MX_SECRETS").as_deref() == Some("memory") {
        log::warn!("identity: MX_SECRETS=memory: sign-ins last until the shell quits");
        return Arc::new(MemorySecrets::default());
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(store) = linux::SecretService::open() {
            return Arc::new(store);
        }
    }
    log::warn!("identity: no secret store answers; sign-ins last until the shell quits");
    Arc::new(MemorySecrets::default())
}

#[cfg(target_os = "linux")]
mod linux {
    //! The desktop's Secret Service (GNOME Keyring, KWallet, KeePassXC): an
    //! item each in the default (login) collection, with libsecret's schema
    //! attribute, so the C++ shell's items are these.

    use futures::executor::block_on;

    const SCHEMA: &str = "co.meshx.shell.identity";

    pub struct SecretService {
        keyring: oo7::Keyring,
    }

    impl SecretService {
        pub fn open() -> Option<Self> {
            let keyring = block_on(oo7::Keyring::new())
                .map_err(|error| log::warn!("identity: the Secret Service: {error}"))
                .ok()?;
            Some(Self { keyring })
        }

        fn attributes(key: &str) -> Vec<(&'static str, &str)> {
            vec![("xdg:schema", SCHEMA), ("key", key)]
        }
    }

    impl super::SecretStore for SecretService {
        fn save(&self, key: &str, value: &str) -> bool {
            let label = format!("MeshX sign-in ({key})");
            block_on(async {
                self.keyring.unlock().await?;
                self.keyring
                    .create_item(&label, &Self::attributes(key), value.as_bytes(), true)
                    .await
            })
            .map_err(|error| log::warn!("identity: couldn't keep a secret: {error}"))
            .is_ok()
        }

        fn load(&self, key: &str) -> Option<String> {
            block_on(async {
                let items = self.keyring.search_items(&Self::attributes(key)).await.ok()?;
                let item = items.into_iter().next()?;
                item.unlock().await.ok()?;
                let secret = item.secret().await.ok()?;
                String::from_utf8(secret.to_vec()).ok()
            })
        }

        fn delete(&self, key: &str) {
            if let Err(error) = block_on(self.keyring.delete(&Self::attributes(key))) {
                log::warn!("identity: couldn't delete a secret: {error}");
            }
        }

        fn keys(&self) -> Vec<String> {
            // Every item of ours, by its attributes only: nothing unlocked for it.
            block_on(async {
                let Ok(items) = self.keyring.search_items(&[("xdg:schema", SCHEMA)]).await else {
                    return Vec::new();
                };
                let mut keys = Vec::new();
                for item in items {
                    if let Ok(attributes) = item.attributes().await
                        && let Some(key) = attributes.get("key")
                    {
                        keys.push(key.clone());
                    }
                }
                keys
            })
        }
    }
}
