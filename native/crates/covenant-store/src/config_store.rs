//! `config.json` persistence.
//!
//! The Electron app normalizes every read through `normalizeConfig` and writes
//! defaults when the file is missing or unreadable. [`ConfigStore`] mirrors
//! that: the full [`AppConfig`] (including API keys) is persisted as pretty
//! JSON and never redacted here — redaction is a renderer-facing concern.
//! Secrets are never logged.

use std::path::{Path, PathBuf};

use covenant_core::config::{normalize_config, AppConfig};
use serde_json::Value;

use crate::json::{read_value, write_json, StoreError};
use crate::paths::DataPaths;

/// Loads and saves `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    /// Creates a store for an explicit file path.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Creates a store rooted at the standard userData layout.
    pub fn from_paths(paths: &DataPaths) -> Self {
        Self::new(paths.config_file())
    }

    /// The `config.json` path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads and normalizes the configuration.
    ///
    /// A missing, corrupt or schema-invalid file yields the default config,
    /// which is written back exactly like `readConfig` does in Electron.
    pub fn load(&self) -> Result<AppConfig, StoreError> {
        match read_value(&self.path)? {
            Some(value) => Ok(normalize_config(value)),
            None => {
                let config = AppConfig::default();
                self.save(&config)?;
                Ok(config)
            }
        }
    }

    /// Writes the configuration as pretty JSON (2-space indent).
    ///
    /// The payload is not redacted: `apiKey`, `adminApiKey` and MCP secrets are
    /// part of the on-disk config and must survive a restart.
    pub fn save(&self, config: &AppConfig) -> Result<(), StoreError> {
        write_json(&self.path, config)
    }

    /// Applies a shallow patch (the port of `updateConfig`), normalizes the
    /// merged document, persists it and returns the result.
    ///
    /// Non-object patches are ignored: the current normalized config is
    /// returned unchanged.
    pub fn update(&self, patch: &Value) -> Result<AppConfig, StoreError> {
        let current = read_value(&self.path)?;
        let mut object = current
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(patch) = patch.as_object() {
            for (key, value) in patch {
                object.insert(key.clone(), value.clone());
            }
        }
        let config = normalize_config(Value::Object(object));
        self.save(&config)?;
        Ok(config)
    }

    /// Writes [`AppConfig::default`] and returns it.
    pub fn reset(&self) -> Result<AppConfig, StoreError> {
        let config = AppConfig::default();
        self.save(&config)?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn store() -> (TempDir, ConfigStore) {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("config.json");
        (dir, ConfigStore::new(path))
    }

    #[test]
    fn missing_config_writes_defaults() {
        let (dir, store) = store();
        let config = store.load().expect("load");
        assert_eq!(config, AppConfig::default());
        assert!(store.path().exists());
        let raw = std::fs::read_to_string(store.path()).expect("raw");
        assert!(raw.ends_with('\n'));
        assert!(dir.path().join("config.json").exists());
    }

    #[test]
    fn roundtrip_preserves_secrets_verbatim() {
        let (_dir, store) = store();
        let config = AppConfig {
            api_key: "sk-secret-value".into(),
            admin_api_key: "admin-secret".into(),
            chat_model: "gpt-6.1-sol".into(),
            ..Default::default()
        };
        store.save(&config).expect("save");
        let loaded = store.load().expect("load");
        assert_eq!(loaded.api_key, "sk-secret-value");
        assert_eq!(loaded.admin_api_key, "admin-secret");
        assert_eq!(loaded.chat_model, "gpt-6.1-sol");
    }

    #[test]
    fn partial_and_legacy_values_are_normalized() {
        let (_dir, store) = store();
        std::fs::write(
            store.path(),
            serde_json::to_vec(&json!({
                "chatModel": "gpt-5.6-luna",
                "launchOnStartup": "yes",
                "textureIntensity": 999,
                "pasteManager": {"maxItems": 4},
                "unknownFutureKey": true
            }))
            .expect("json"),
        )
        .expect("seed");

        let config = store.load().expect("load");
        assert_ne!(config.chat_model, "gpt-5.6-luna");
        assert!(config.launch_on_startup);
        assert_eq!(config.texture_intensity, 100);
        assert_eq!(config.paste_manager.max_items, 10);
    }

    #[test]
    fn update_merges_shallowly_and_persists() {
        let (_dir, store) = store();
        let config = AppConfig {
            proxy_url: "http://127.0.0.1:8080".into(),
            api_key: "keep-me".into(),
            ..Default::default()
        };
        store.save(&config).expect("save");

        let updated = store
            .update(&json!({"chatModel": "gpt-6.1-sol", "notes": {"keepAudio": false}}))
            .expect("update");
        assert_eq!(updated.chat_model, "gpt-6.1-sol");
        assert!(!updated.notes.keep_audio);
        assert_eq!(updated.proxy_url, "http://127.0.0.1:8080");
        assert_eq!(updated.api_key, "keep-me");
        assert_eq!(store.load().expect("reload"), updated);
    }

    fn normalized_defaults() -> AppConfig {
        covenant_core::config::normalize_config(
            serde_json::to_value(AppConfig::default()).expect("serializes"),
        )
    }

    #[test]
    fn non_object_updates_keep_the_document() {
        let (_dir, store) = store();
        store.save(&AppConfig::default()).expect("save");
        let updated = store.update(&json!("nonsense")).expect("update");
        assert_eq!(updated, normalized_defaults());
    }

    #[test]
    fn corrupt_config_is_quarantined_and_replaced() {
        let (dir, store) = store();
        std::fs::write(store.path(), b"{broken").expect("seed");
        let loaded = store.load().expect("load");
        assert_eq!(loaded, AppConfig::default());
        assert!(store.path().exists());
        let quarantined = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("config.json.corrupt-")
            });
        assert!(quarantined);
    }

    #[test]
    fn corrupt_config_recovers_the_previous_backup() {
        let (_dir, store) = store();
        let first = AppConfig {
            proxy_url: "http://first".into(),
            ..Default::default()
        };
        store.save(&first).expect("first");
        let second = AppConfig {
            proxy_url: "http://second".into(),
            ..Default::default()
        };
        store.save(&second).expect("second");

        std::fs::write(store.path(), b"not json").expect("corrupt");
        let loaded = store.load().expect("load");
        assert_eq!(loaded.proxy_url, "http://first");
    }

    #[test]
    fn reset_restores_defaults() {
        let (_dir, store) = store();
        let config = AppConfig {
            has_onboarded: true,
            ..Default::default()
        };
        store.save(&config).expect("save");
        let reset = store.reset().expect("reset");
        assert!(!reset.has_onboarded);
        assert_eq!(store.load().expect("load"), normalized_defaults());
    }
}
