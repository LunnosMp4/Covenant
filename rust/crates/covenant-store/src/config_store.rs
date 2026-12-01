//! `config.json` load/save with the same cache semantics as
//! `src/main/config/configStore.ts`.
//!
//! - values are normalized through [`covenant_core::config::normalize_config`]
//!   on every disk read;
//! - an in-memory clone is reused until the file `mtime` changes, checked at
//!   most once per second ([`MTIME_CHECK_INTERVAL`]);
//! - a missing or corrupt file is replaced with [`AppConfig::default`], and a
//!   corrupt one is backed up to `config.json.bak` first;
//! - the first successful load per store instance rewrites the normalized
//!   document so schema additions land on disk.
//!
//! The OpenAI key stays plaintext in `config.json` (matching Electron); the
//! OpenCode key is delegated to a [`SecretStore`].

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use covenant_core::config::{normalize_config, AppConfig};
use parking_lot::Mutex;
use serde_json::Value;

use crate::atomic::{self, ReadStatus};
use crate::paths::StorePaths;
use crate::secrets::SecretStore;
use crate::StoreError;

/// How often the cache re-stats the file for external changes.
pub const MTIME_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Secret name used for the OpenCode API key.
pub const OPENCODE_SECRET: &str = "opencode";

#[derive(Default)]
struct Cache {
    config: Option<AppConfig>,
    modified: Option<SystemTime>,
    checked_at: Option<Instant>,
    normalized_once: bool,
}

/// Typed handle on `config.json`.
pub struct ConfigStore {
    path: PathBuf,
    check_interval: Duration,
    cache: Mutex<Cache>,
}

impl ConfigStore {
    /// Store at `<userData>/config.json`.
    pub fn new(paths: &StorePaths) -> Self {
        Self::from_path(paths.config_file())
    }

    /// Store at an explicit path with the production cache interval.
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self::with_check_interval(path, MTIME_CHECK_INTERVAL)
    }

    /// Store at an explicit path and cache interval (tests use zero).
    pub fn with_check_interval(path: impl Into<PathBuf>, check_interval: Duration) -> Self {
        Self {
            path: path.into(),
            check_interval,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// Backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Current config, loading or repairing the file when needed.
    pub fn read(&self) -> Result<AppConfig, StoreError> {
        let mut cache = self.cache.lock();
        self.read_locked(&mut cache)
    }

    /// Shallow-merges `patch` over the current config and persists the result,
    /// exactly like `updateConfig({ ...current, ...patch })`.
    pub fn update(&self, patch: Value) -> Result<AppConfig, StoreError> {
        let mut cache = self.cache.lock();
        let current = self.read_locked(&mut cache)?;
        let mut merged =
            serde_json::to_value(&current).map_err(|error| StoreError::json(&self.path, error))?;
        if let (Some(target), Some(patch)) = (merged.as_object_mut(), patch.as_object()) {
            for (key, value) in patch {
                target.insert(key.clone(), value.clone());
            }
        }
        let config = normalize_config(merged);
        self.persist_locked(&config, &mut cache)?;
        cache.config = Some(config.clone());
        cache.normalized_once = true;
        Ok(config)
    }

    /// Replaces the whole document after normalization.
    pub fn write(&self, config: &AppConfig) -> Result<AppConfig, StoreError> {
        let config = normalize_config(
            serde_json::to_value(config).map_err(|error| StoreError::json(&self.path, error))?,
        );
        let mut cache = self.cache.lock();
        self.persist_locked(&config, &mut cache)?;
        cache.config = Some(config.clone());
        cache.normalized_once = true;
        Ok(config)
    }

    /// Stores the OpenAI key, trimmed, in plaintext like Electron does.
    pub fn set_api_key(&self, key: &str) -> Result<AppConfig, StoreError> {
        self.update(serde_json::json!({ "apiKey": key.trim() }))
    }

    /// Stores (or clears, when empty) the OpenCode key in the OS secret store
    /// adapter. It is never written to `config.json`.
    pub fn set_opencode_key(&self, secrets: &dyn SecretStore, key: &str) -> Result<(), StoreError> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            secrets.delete(OPENCODE_SECRET)
        } else {
            secrets.set(OPENCODE_SECRET, trimmed)
        }
    }

    /// Reads the OpenCode key back through the secret store adapter.
    pub fn opencode_key(&self, secrets: &dyn SecretStore) -> Result<Option<String>, StoreError> {
        secrets.get(OPENCODE_SECRET)
    }

    fn read_locked(&self, cache: &mut Cache) -> Result<AppConfig, StoreError> {
        if cache.config.is_some() && !self.is_stale(cache) {
            if let Some(config) = cache.config.clone() {
                return Ok(config);
            }
        }

        let outcome = atomic::read_json_tolerant::<Value>(&self.path)?;
        let (config, must_write) = match outcome.status {
            ReadStatus::Loaded => (normalize_config(outcome.value), !cache.normalized_once),
            ReadStatus::Missing | ReadStatus::Recovered => (AppConfig::default(), true),
        };
        if must_write {
            self.persist_locked(&config, cache)?;
        } else {
            cache.modified = file_modified(&self.path);
        }
        cache.config = Some(config.clone());
        cache.normalized_once = true;
        cache.checked_at = Some(Instant::now());
        Ok(config)
    }

    /// True when the cached copy is older than the file on disk.
    fn is_stale(&self, cache: &mut Cache) -> bool {
        let now = Instant::now();
        if let Some(checked_at) = cache.checked_at {
            if now.duration_since(checked_at) < self.check_interval {
                return false;
            }
        }
        cache.checked_at = Some(now);
        file_modified(&self.path) != cache.modified
    }

    fn persist_locked(&self, config: &AppConfig, cache: &mut Cache) -> Result<(), StoreError> {
        atomic::write_json_atomic(&self.path, config)?;
        cache.modified = file_modified(&self.path);
        cache.checked_at = Some(Instant::now());
        Ok(())
    }
}

fn file_modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::models::ChatProviderId;
    use serde_json::json;

    fn store(temp: &tempfile::TempDir) -> ConfigStore {
        ConfigStore::from_path(temp.path().join("config.json"))
    }

    #[test]
    fn missing_file_is_created_from_defaults() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let config = store.read().expect("read");
        assert_eq!(config, AppConfig::default());
        assert!(store.path().is_file());

        let on_disk: Value = atomic::read_json(store.path())
            .expect("read")
            .expect("file");
        assert_eq!(on_disk["chatProvider"], "openai");
    }

    #[test]
    fn update_round_trips_through_a_new_instance() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let updated = store
            .update(json!({ "chatProvider": "opencode", "apiKey": "sk-test" }))
            .expect("update");
        assert_eq!(updated.api_key, "sk-test");
        assert_eq!(updated.chat_provider, ChatProviderId::Opencode);

        let reloaded = ConfigStore::from_path(store.path()).read().expect("reload");
        assert_eq!(reloaded.api_key, "sk-test");
        assert_eq!(reloaded.chat_provider, ChatProviderId::Opencode);
    }

    #[test]
    fn corrupt_file_is_backed_up_and_replaced() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        fs::write(store.path(), b"not json at all").expect("seed");

        let config = store.read().expect("read");
        assert_eq!(config, AppConfig::default());
        let backup = atomic::backup_path(store.path());
        assert_eq!(fs::read(backup).expect("backup"), b"not json at all");
        let repaired: Value = atomic::read_json(store.path())
            .expect("read")
            .expect("file");
        assert_eq!(repaired["chatModel"], config.chat_model);
    }

    #[test]
    fn api_key_is_trimmed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let config = store.set_api_key("  sk-trimmed  ").expect("set key");
        assert_eq!(config.api_key, "sk-trimmed");
    }

    #[test]
    fn external_writes_invalidate_the_cache() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("config.json");
        let store = ConfigStore::with_check_interval(path.clone(), Duration::ZERO);
        assert!(store.read().expect("initial read").enable_web_search);

        std::thread::sleep(Duration::from_millis(2));
        atomic::write_json_atomic(&path, &json!({ "enableWebSearch": false }))
            .expect("external write");

        assert!(!store.read().expect("reread").enable_web_search);
    }

    #[test]
    fn caching_waits_for_the_check_interval() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("config.json");
        let store = ConfigStore::with_check_interval(path.clone(), Duration::from_secs(60));
        assert!(store.read().expect("initial read").enable_web_search);

        std::thread::sleep(Duration::from_millis(2));
        atomic::write_json_atomic(&path, &json!({ "enableWebSearch": false }))
            .expect("external write");

        // Within the interval the in-memory copy wins.
        assert!(store.read().expect("cached read").enable_web_search);
    }

    #[test]
    fn opencode_key_goes_through_the_secret_store() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = StorePaths::from_root(temp.path().join("user-data"));
        let store = ConfigStore::new(&paths);
        let secrets = crate::secrets::FileSecretStore::new(&paths);
        store.read().expect("materialize config.json");

        store
            .set_opencode_key(&secrets, "  oc-secret  ")
            .expect("set key");
        assert_eq!(
            store.opencode_key(&secrets).expect("get key"),
            Some("oc-secret".to_string())
        );

        let raw = fs::read(paths.config_file()).expect("config");
        assert!(!String::from_utf8_lossy(&raw).contains("oc-secret"));

        store.set_opencode_key(&secrets, "   ").expect("clear");
        assert_eq!(store.opencode_key(&secrets).expect("get key"), None);
    }
}
