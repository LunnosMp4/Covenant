//! `ipc/config.ts` — configuration and secrets.
//!
//! `config.json` is shared with the Electron build, so every write goes through
//! [`covenant_store::ConfigStore::update`], which merges the patch and
//! normalizes the result with `covenant_core::config::normalize_config`.
//!
//! Two rules from the audit hold here:
//! * the OpenAI key never reaches the UI: [`redact`] clears both key fields
//!   before an `AppConfig` is emitted;
//! * the OpenCode key lives in the secret store, never in `config.json`.

use std::sync::Arc;

use covenant_core::config::{normalize_theme_gradient, AppConfig};
use covenant_core::protocol::{ConfigCommand, ConfigEvent, ConfigPatch};
use covenant_store::config_store::OPENCODE_SECRET;
use covenant_store::SecretStore;
use serde_json::{json, Value};

use crate::bus::UiEffect;
use crate::commands::Dispatcher;

/// Removes both API keys from a config clone.
pub fn redact(config: &AppConfig) -> AppConfig {
    let mut redacted = config.clone();
    redacted.api_key.clear();
    redacted.admin_api_key.clear();
    redacted
}

/// Serializes a partial patch, dropping the `null`s serde emits for `None`.
///
/// Keeping a `null` would make `normalize_config` fall back to the *default*
/// for that field instead of leaving the stored value untouched.
pub fn patch_value(patch: &ConfigPatch) -> Value {
    match serde_json::to_value(patch) {
        Ok(Value::Object(mut map)) => {
            map.retain(|_, value| !value.is_null());
            Value::Object(map)
        }
        Ok(other) => other,
        Err(error) => {
            tracing::warn!(%error, "config patch could not be serialized");
            Value::Object(serde_json::Map::new())
        }
    }
}

/// Presence of the API keys, without ever reading the values to the renderer.
pub fn key_status(config: &AppConfig, secrets: &dyn SecretStore) -> ConfigEvent {
    let openai = !config.api_key.trim().is_empty()
        || std::env::var("OPENAI_API_KEY").is_ok_and(|value| !value.trim().is_empty());
    let opencode = secrets
        .get(OPENCODE_SECRET)
        .ok()
        .flatten()
        .is_some_and(|value| !value.trim().is_empty());
    ConfigEvent::KeyStatus { openai, opencode }
}

impl Dispatcher {
    pub(crate) async fn config(&self, command: ConfigCommand) {
        match command {
            ConfigCommand::Get => self.emit_config().await,
            ConfigCommand::Update(patch) => {
                self.write_config(patch_value(&patch), "config.update")
                    .await;
            }
            ConfigCommand::SetThemeGradient(gradient) => {
                let value = json!({
                    "themeGradient": normalize_theme_gradient(Some(&gradient)),
                });
                self.write_config(value, "config.theme").await;
            }
            ConfigCommand::SetApiKey(key) => {
                let value = json!({ "apiKey": key.unwrap_or_default().trim() });
                self.write_config(value, "config.api-key").await;
            }
            ConfigCommand::SetOpenCodeKey(key) => self.set_opencode_key(key).await,
            ConfigCommand::KeyStatus => self.emit_key_status().await,
            ConfigCommand::SetShortcuts(shortcuts) => {
                let value = match serde_json::to_value(shortcuts.as_ref()) {
                    Ok(value) => json!({ "shortcuts": value }),
                    Err(error) => {
                        self.ui.fail(
                            "CONFIG_SERIALIZE",
                            format!("shortcuts could not be serialized: {error}"),
                        );
                        return;
                    }
                };
                self.write_config(value, "config.shortcuts").await;
            }
        }
    }

    async fn emit_config(&self) {
        let store = Arc::clone(&self.services.config);
        match self.blocking("read config", move || store.read()).await {
            Ok(config) => {
                self.ui
                    .config(ConfigEvent::Loaded(Box::new(redact(&config))));
                self.emit_theme(&config);
                self.emit_key_status().await;
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn emit_key_status(&self) {
        let store = Arc::clone(&self.services.config);
        let secrets = Arc::clone(&self.services.secrets);
        match self.blocking("read config", move || store.read()).await {
            Ok(config) => {
                self.ui.config(key_status(&config, secrets.as_ref()));
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn write_config(&self, value: Value, what: &'static str) {
        let store = Arc::clone(&self.services.config);
        match self.blocking(what, move || store.update(value)).await {
            Ok(config) => {
                self.ui
                    .config(ConfigEvent::Updated(Box::new(redact(&config))));
                self.emit_theme(&config);
                self.emit_key_status().await;
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn set_opencode_key(&self, key: Option<String>) {
        let store = Arc::clone(&self.services.config);
        let secrets = Arc::clone(&self.services.secrets);
        let key = key.unwrap_or_default();
        let result = self
            .blocking("store opencode key", move || {
                store.set_opencode_key(secrets.as_ref(), &key)
            })
            .await;
        match result {
            Ok(()) => {
                self.ui.toast(
                    "OpenCode key updated",
                    covenant_core::protocol::ToastKind::Success,
                );
                self.emit_key_status().await;
            }
            Err(error) => self.ui.error(error),
        }
    }

    /// Pushes the palette to the UI thread, where the window lives.
    fn emit_theme(&self, config: &AppConfig) {
        self.ui.effect(UiEffect::ApplyTheme {
            gradient: config.theme_gradient.clone(),
            texture_intensity: f64::from(config.texture_intensity),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::protocol::{AppCommand, AppEvent};

    fn harness(name: &str) -> Harness {
        Harness::new(temp_root(name), crate::chat_backend::default_backend())
    }

    #[test]
    fn null_fields_are_dropped_from_patches() {
        let patch = ConfigPatch {
            theme_gradient: Some("aurora".into()),
            ..ConfigPatch::default()
        };
        let value = patch_value(&patch);
        assert_eq!(value["themeGradient"], "aurora");
        assert!(value.get("apiKey").is_none());
        assert_eq!(value.as_object().map(serde_json::Map::len), Some(1));
    }

    #[test]
    fn redaction_clears_both_keys() {
        let mut config = AppConfig::default();
        config.api_key = "sk-secret".into();
        config.admin_api_key = "sk-admin".into();
        let redacted = redact(&config);
        assert!(redacted.api_key.is_empty());
        assert!(redacted.admin_api_key.is_empty());
        assert_eq!(redacted.chat_model, config.chat_model);
    }

    #[test]
    fn key_status_reads_config_and_secret_store() {
        let root = temp_root("config-status");
        let paths = covenant_store::StorePaths::from_root(&root);
        paths.ensure().expect("tree");
        let secrets = covenant_store::FileSecretStore::new(&paths);
        let mut config = AppConfig::default();
        assert!(matches!(
            key_status(&config, &secrets),
            ConfigEvent::KeyStatus {
                opencode: false,
                ..
            }
        ));
        config.api_key = "sk-test".into();
        secrets.set(OPENCODE_SECRET, "oc-test").expect("secret");
        assert!(matches!(
            key_status(&config, &secrets),
            ConfigEvent::KeyStatus { opencode: true, .. }
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn update_persists_and_broadcasts() {
        let mut harness = harness("config-update");
        harness
            .run(AppCommand::Config(ConfigCommand::Update(Box::new(
                ConfigPatch {
                    texture_intensity: Some(42.0),
                    ..ConfigPatch::default()
                },
            ))))
            .await;

        let batch = harness.inbox.drain();
        let updated = batch.events.iter().find_map(|event| match event {
            AppEvent::Config(ConfigEvent::Updated(config)) => Some(config.clone()),
            _ => None,
        });
        let updated = updated.expect("updated event");
        assert_eq!(updated.texture_intensity, 42);
        assert!(batch.effects.iter().any(|effect| matches!(
            effect,
            crate::bus::UiEffect::ApplyTheme {
                texture_intensity,
                ..
            } if (*texture_intensity - 42.0).abs() < f64::EPSILON
        )));

        // The value reached the file, not just the event.
        let stored = harness
            .dispatcher
            .services
            .config
            .read()
            .expect("read back");
        assert_eq!(stored.texture_intensity, 42);
    }

    #[tokio::test]
    async fn theme_updates_are_normalized() {
        let mut harness = harness("config-theme");
        harness
            .run(AppCommand::Config(ConfigCommand::SetThemeGradient(
                "not-a-theme".into(),
            )))
            .await;
        let stored = harness.dispatcher.services.config.read().expect("config");
        assert_eq!(
            stored.theme_gradient,
            covenant_core::theme::normalize_theme_gradient(Some("not-a-theme"))
        );
    }

    #[tokio::test]
    async fn api_keys_are_not_returned() {
        let mut harness = harness("config-apikey");
        harness
            .run(AppCommand::Config(ConfigCommand::SetApiKey(Some(
                "  sk-test  ".into(),
            ))))
            .await;
        let batch = harness.inbox.drain();
        let config = batch
            .events
            .iter()
            .find_map(|event| match event {
                AppEvent::Config(ConfigEvent::Updated(config)) => Some(config.clone()),
                _ => None,
            })
            .expect("config event");
        assert!(config.api_key.is_empty());

        let stored = harness.dispatcher.services.config.read().expect("config");
        assert_eq!(stored.api_key, "sk-test");
    }

    #[tokio::test]
    async fn opencode_key_never_lands_in_config_json() {
        let mut harness = harness("config-opencode");
        harness
            .run(AppCommand::Config(ConfigCommand::SetOpenCodeKey(Some(
                "oc-secret".into(),
            ))))
            .await;
        let raw = std::fs::read_to_string(harness.dispatcher.services.config.path())
            .expect("config file");
        assert!(!raw.contains("oc-secret"));
        let key = harness
            .dispatcher
            .services
            .secrets
            .get(OPENCODE_SECRET)
            .expect("secret read");
        assert_eq!(key.as_deref(), Some("oc-secret"));
    }
}
