//! OS-keychain secret storage with an encrypted-file fallback.
//!
//! The Electron app used `safeStorage` (Keychain, Credential Manager,
//! libsecret). This adapter talks to the native credential store through
//! `keyring` v3 and keeps [`covenant_store::FileSecretStore`] as the fallback
//! for headless sessions, locked keychains and Linux boxes without a Secret
//! Service daemon.
//!
//! Both secret traits are implemented on the same type:
//!
//! * [`covenant_store::secrets::SecretStore`] — raw `name`/`value` pairs used by
//!   the store layer;
//! * [`covenant_core::secrets::SecretStore`] — the typed `SecretKey` contract
//!   used by `save_go_api_key` / `save_search_secret`.
//!
//! # Security
//!
//! The keychain write happens first. When it succeeds the fallback copy is
//! deleted, so a secret is not duplicated in the weaker at-rest format. The
//! fallback is only written when the OS store refuses the operation; that is
//! exactly the headless-Linux case where Electron threw "secure credential
//! storage is not available". Callers that require keychain-only behaviour can
//! construct [`KeyringSecretStore::without_fallback`] and inspect errors.

use covenant_core::secrets::{SecretError, SecretKey};
use covenant_store::secrets::{FileSecretStore, SecretStore as StoreSecretStore};
use covenant_store::StoreError;

/// Prefix for keychain entries so Covenant can list/delete its own items.
pub const KEYRING_SERVICE: &str = "Covenant";

/// Keychain-backed secret store.
pub struct KeyringSecretStore {
    service: String,
    fallback: Option<FileSecretStore>,
    keyring_enabled: bool,
}

impl KeyringSecretStore {
    /// Creates a store backed by the OS keychain and `fallback`.
    pub fn new(service: impl Into<String>, fallback: FileSecretStore) -> Self {
        Self {
            service: service.into(),
            fallback: Some(fallback),
            keyring_enabled: true,
        }
    }

    /// Creates a keychain-only store; errors are surfaced to the caller.
    pub fn without_fallback(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            fallback: None,
            keyring_enabled: true,
        }
    }

    /// Creates a file-only store. Used by tests and by `--no-keyring` installs.
    pub fn file_only(service: impl Into<String>, fallback: FileSecretStore) -> Self {
        Self {
            service: service.into(),
            fallback: Some(fallback),
            keyring_enabled: false,
        }
    }

    /// Keychain service name.
    pub fn service(&self) -> &str {
        &self.service
    }

    /// Fallback file store, when configured.
    pub fn fallback(&self) -> Option<&FileSecretStore> {
        self.fallback.as_ref()
    }

    fn fallback_get(&self, account: &str) -> Result<Option<String>, String> {
        match &self.fallback {
            Some(fallback) => {
                StoreSecretStore::get(fallback, account).map_err(|error| error.to_string())
            }
            None => Ok(None),
        }
    }

    fn fallback_set(&self, account: &str, value: &str) -> Result<(), String> {
        match &self.fallback {
            Some(fallback) => {
                StoreSecretStore::set(fallback, account, value).map_err(|error| error.to_string())
            }
            None => Err("secure credential storage is not available on this system".to_string()),
        }
    }

    fn fallback_delete(&self, account: &str) -> Result<(), String> {
        match &self.fallback {
            Some(fallback) => {
                StoreSecretStore::delete(fallback, account).map_err(|error| error.to_string())
            }
            None => Ok(()),
        }
    }

    fn keychain_get(&self, account: &str) -> Result<Option<String>, String> {
        if !self.keyring_enabled {
            return Err("keychain disabled".to_string());
        }
        keychain_get(&self.service, account)
    }

    fn keychain_set(&self, account: &str, value: &str) -> Result<(), String> {
        if !self.keyring_enabled {
            return Err("keychain disabled".to_string());
        }
        keychain_set(&self.service, account, value)
    }

    fn keychain_delete(&self, account: &str) -> Result<(), String> {
        if !self.keyring_enabled {
            return Err("keychain disabled".to_string());
        }
        keychain_delete(&self.service, account)
    }

    fn get_secret(&self, account: &str) -> Result<Option<String>, String> {
        match self.keychain_get(account) {
            Ok(Some(value)) => Ok(Some(value)),
            Ok(None) => self.fallback_get(account),
            Err(error) => {
                tracing::debug!(
                    "keychain read for {account:?} unavailable ({error}); using the file fallback"
                );
                self.fallback_get(account)
            }
        }
    }

    fn set_secret(&self, account: &str, value: &str) -> Result<(), String> {
        match self.keychain_set(account, value) {
            Ok(()) => {
                // Do not leave a stale weaker copy behind after a successful
                // keychain write.
                if let Err(error) = self.fallback_delete(account) {
                    tracing::debug!("could not remove fallback secret {account:?}: {error}");
                }
                Ok(())
            }
            Err(error) => {
                tracing::debug!(
                    "keychain write for {account:?} unavailable ({error}); using the file fallback"
                );
                self.fallback_set(account, value)
            }
        }
    }

    fn delete_secret(&self, account: &str) -> Result<(), String> {
        let keychain_result = self.keychain_delete(account);
        let fallback_result = self.fallback_delete(account);
        match (keychain_result, fallback_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(fallback_error)) => {
                tracing::debug!("fallback secret delete failed for {account:?}: {fallback_error}");
                Ok(())
            }
            (Err(keychain_error), Ok(())) => {
                tracing::debug!(
                    "keychain delete for {account:?} failed ({keychain_error}); fallback copy removed"
                );
                Ok(())
            }
            (Err(keychain_error), Err(fallback_error)) => Err(format!(
                "keychain: {keychain_error}; file fallback: {fallback_error}"
            )),
        }
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn keychain_entry(service: &str, account: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(service, account)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn keychain_get(service: &str, account: &str) -> Result<Option<String>, String> {
    let entry = keychain_entry(service, account).map_err(|error| error.to_string())?;
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn keychain_set(service: &str, account: &str, value: &str) -> Result<(), String> {
    let entry = keychain_entry(service, account).map_err(|error| error.to_string())?;
    entry.set_password(value).map_err(|error| error.to_string())
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn keychain_delete(service: &str, account: &str) -> Result<(), String> {
    let entry = keychain_entry(service, account).map_err(|error| error.to_string())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn keychain_get(_service: &str, _account: &str) -> Result<Option<String>, String> {
    Err("no keychain backend for this platform".to_string())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn keychain_set(_service: &str, _account: &str, _value: &str) -> Result<(), String> {
    Err("no keychain backend for this platform".to_string())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn keychain_delete(_service: &str, _account: &str) -> Result<(), String> {
    Err("no keychain backend for this platform".to_string())
}

impl StoreSecretStore for KeyringSecretStore {
    fn get(&self, name: &str) -> Result<Option<String>, StoreError> {
        self.get_secret(name).map_err(StoreError::Secret)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        if name.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "secret name is required".to_string(),
            ));
        }
        self.set_secret(name, value).map_err(StoreError::Secret)
    }

    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.delete_secret(name).map_err(StoreError::Secret)
    }
}

impl covenant_core::secrets::SecretStore for KeyringSecretStore {
    fn is_available(&self) -> bool {
        // The encrypted-file fallback keeps storage available even when the
        // keychain daemon is missing; `read`/`write` surface the real error.
        true
    }

    fn read(&self, key: &SecretKey) -> Result<Option<String>, SecretError> {
        self.get_secret(&key.cache_key())
            .map_err(SecretError::failed)
    }

    fn write(&self, key: &SecretKey, plaintext: &str) -> Result<(), SecretError> {
        if plaintext.trim().is_empty() {
            return Err(SecretError::failed("secret value is required"));
        }
        self.set_secret(&key.cache_key(), plaintext)
            .map_err(SecretError::failed)
    }

    fn delete(&self, key: &SecretKey) -> Result<(), SecretError> {
        self.delete_secret(&key.cache_key())
            .map_err(SecretError::failed)
    }
}

/// Redacts a secret for logs: first/last four characters, or `…` when short.
pub fn redact(secret: &str) -> String {
    covenant_core::secrets::redact_secret(secret)
}

/// Builds the default keychain store for a user-data root.
///
/// Keychain-only failures fall back to the encrypted file under
/// `<root>/ai/auth.enc` + `auth.key`.
pub fn default_secret_store(root: impl Into<std::path::PathBuf>) -> KeyringSecretStore {
    let paths = covenant_store::StorePaths::from_root(root);
    let fallback = FileSecretStore::new(&paths);
    KeyringSecretStore::new(KEYRING_SERVICE, fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn file_only_store(temp: &TempDir) -> KeyringSecretStore {
        let fallback = FileSecretStore::from_files(
            temp.path().join("secrets.enc"),
            temp.path().join("secrets.key"),
        );
        KeyringSecretStore::file_only("CovenantTests", fallback)
    }

    #[test]
    fn store_trait_round_trips_through_the_file_fallback() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let store = file_only_store(&temp);
        let store_trait: &dyn StoreSecretStore = &store;
        assert_eq!(store_trait.get("opencode").unwrap_or(None), None);
        assert!(store_trait.set("opencode", "oc-key").is_ok());
        assert_eq!(
            store_trait.get("opencode").unwrap_or(None),
            Some("oc-key".to_string())
        );
        assert!(store_trait.delete("opencode").is_ok());
        assert_eq!(store_trait.get("opencode").unwrap_or(None), None);
        assert!(store_trait.set("   ", "value").is_err());
    }

    #[test]
    fn core_trait_maps_secret_keys() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let store = file_only_store(&temp);
        let core_store: &dyn covenant_core::secrets::SecretStore = &store;
        assert!(core_store.is_available());
        assert_eq!(
            core_store.read(&SecretKey::OpenCodeApiKey).unwrap_or(None),
            None
        );
        assert!(core_store
            .write(&SecretKey::SearchSecret("tavily".to_string()), "tv-key")
            .is_ok());
        assert_eq!(
            core_store
                .read(&SecretKey::SearchSecret("tavily".to_string()))
                .unwrap_or(None),
            Some("tv-key".to_string())
        );
        assert!(core_store
            .delete(&SecretKey::SearchSecret("tavily".to_string()))
            .is_ok());
        assert!(core_store.write(&SecretKey::OpenCodeApiKey, "   ").is_err());
    }

    #[test]
    fn file_only_store_never_touches_the_keychain() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let store = file_only_store(&temp);
        assert!(!store.keyring_enabled);
        assert!(store.fallback().is_some());
        assert!(store.keychain_get("anything").is_err());
    }

    #[test]
    fn redaction_keeps_only_the_edges() {
        assert_eq!(super::redact("short"), "…");
        assert_eq!(super::redact("  super-secret-value  "), "supe…alue");
        assert_eq!(super::redact(""), "");
    }

    #[test]
    fn default_store_builds_without_touching_the_keychain() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let store = default_secret_store(temp.path().join("user-data"));
        assert!(store.fallback().is_some());
        assert_eq!(store.service(), KEYRING_SERVICE);
    }
}
