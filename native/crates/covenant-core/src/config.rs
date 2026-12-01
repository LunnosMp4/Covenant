//! Application configuration (`config.json`).
//!
//! Replaces `src/shared/config.ts` (`AppConfig`, `DEFAULT_CONFIG`,
//! `normalizeConfig`) and the normalizers that live in
//! `src/main/config/configStore.ts` (`normalizeTerminalFont`,
//! `normalizeButtonVisibility`).
//!
//! `config.json` is user-editable and survives version upgrades, so
//! [`normalize_config`] accepts anything: missing keys, wrong types, retired
//! ids and legacy gradients all resolve to a documented value instead of an
//! error. Field names serialize exactly like the TypeScript object (camelCase).

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::mcp::{normalize_stored_mcp_servers, McpServer};
use crate::models::{
    normalize_chat_provider, normalize_opencode_plan, normalize_web_search_provider,
    ChatProviderId, OpenCodePlan, WebSearchFallbackProvider, WebSearchProviderId,
    DEFAULT_CHAT_MODEL, DEFAULT_OPENCODE_CHAT_MODEL, DEFAULT_REASONING_EFFORT,
    DEFAULT_WEB_SEARCH_PROVIDER, DEFAULT_WEB_SEARCH_TIMEOUT_MS,
};
use crate::settings::{
    normalize_button_visibility, normalize_notes_settings, normalize_shortcuts, ButtonVisibility,
    CodeSettings, NotesSettings, PasteManagerSettings, ShortcutConfig,
};
use crate::theme::{normalize_theme_gradient, DEFAULT_THEME_GRADIENT};

// Re-exported so callers can import the whole config surface from one module,
// mirroring `src/shared/config.ts`.
pub use crate::models::{active_chat_model, normalize_chat_model_id, normalize_reasoning_effort};
pub use crate::settings::{normalize_code_settings, normalize_paste_manager_settings};

/// Terminal font used until the user picks one.
pub const DEFAULT_TERMINAL_FONT: &str = "Cascadia Mono, Consolas, \"Courier New\", monospace";
/// Slider value meaning "no texture overlay".
pub const DEFAULT_TEXTURE_INTENSITY: u32 = 0;
/// Highest accepted texture-slider value.
pub const MAX_TEXTURE_INTENSITY: u32 = 100;
/// Overlay opacity the slider maximum maps to.
pub const TEXTURE_MAX_OPACITY: f64 = 0.22;
/// Lowest accepted web-search timeout.
pub const MIN_WEB_SEARCH_TIMEOUT_MS: u64 = 3_000;
/// Highest accepted web-search timeout.
pub const MAX_WEB_SEARCH_TIMEOUT_MS: u64 = 120_000;

/// Authentication mode for a custom SearXNG endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearxngAuthType {
    #[default]
    None,
    Basic,
    Bearer,
}

impl SearxngAuthType {
    /// The persisted value.
    pub const fn as_str(self) -> &'static str {
        match self {
            SearxngAuthType::None => "none",
            SearxngAuthType::Basic => "basic",
            SearxngAuthType::Bearer => "bearer",
        }
    }

    /// `basic`/`bearer` survive; anything else becomes `none`.
    pub fn normalize(value: Option<&str>) -> Self {
        match value {
            Some("basic") => SearxngAuthType::Basic,
            Some("bearer") => SearxngAuthType::Bearer,
            _ => SearxngAuthType::None,
        }
    }
}

/// The persisted application configuration (`userData/config.json`).
///
/// Optional TS properties that normalize to `''` are plain `String` here; the
/// ones that are genuinely optional (a shell, a SearXNG URL) stay `Option` and
/// are omitted from JSON when unset, exactly like `undefined`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    /// OpenAI API key. Main-process only: never exposed to the renderer.
    pub api_key: String,
    pub admin_api_key: String,
    pub usage_project_id: String,
    pub theme_gradient: String,
    pub proxy_url: String,
    pub launch_on_startup: bool,
    pub terminal_font: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_shell: Option<String>,
    pub mcp_servers: Vec<McpServer>,
    pub button_visibility: ButtonVisibility,
    pub chat_model: String,
    pub chat_provider: ChatProviderId,
    pub opencode_chat_model: String,
    pub opencode_plan: OpenCodePlan,
    pub web_search_provider: WebSearchProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_searxng_url: Option<String>,
    pub web_search_searxng_auth_type: SearxngAuthType,
    pub web_search_searxng_username: String,
    pub web_search_searxng_allow_insecure: bool,
    pub web_search_bypass_proxy_for_local: bool,
    pub web_search_fallback_provider: WebSearchFallbackProvider,
    pub web_search_timeout_ms: u64,
    /// One-time marker for the "Auto" web-search default migration.
    pub web_search_provider_migrated: bool,
    pub reasoning_effort: String,
    pub enable_web_search: bool,
    pub auto_collapse_reasoning: bool,
    /// Publish validated visuals (charts, metrics, tables) inside chat answers.
    pub enable_generative_ui: bool,
    /// Allow the sandboxed HTML/CSS/JS surface path.
    pub enable_generated_ui: bool,
    pub launcher_show_system_apps: bool,
    pub shortcuts: ShortcutConfig,
    /// Texture overlay strength, `0..=100`.
    pub texture_intensity: u32,
    pub paste_manager: PasteManagerSettings,
    pub notes: NotesSettings,
    pub code: CodeSettings,
    pub has_onboarded: bool,
    pub auto_update: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            admin_api_key: String::new(),
            usage_project_id: String::new(),
            theme_gradient: DEFAULT_THEME_GRADIENT.to_string(),
            proxy_url: String::new(),
            launch_on_startup: true,
            terminal_font: DEFAULT_TERMINAL_FONT.to_string(),
            preferred_shell: None,
            mcp_servers: Vec::new(),
            button_visibility: ButtonVisibility::default(),
            chat_model: DEFAULT_CHAT_MODEL.to_string(),
            chat_provider: ChatProviderId::Openai,
            opencode_chat_model: DEFAULT_OPENCODE_CHAT_MODEL.to_string(),
            opencode_plan: OpenCodePlan::Go,
            web_search_provider: DEFAULT_WEB_SEARCH_PROVIDER,
            web_search_searxng_url: None,
            web_search_searxng_auth_type: SearxngAuthType::None,
            web_search_searxng_username: String::new(),
            web_search_searxng_allow_insecure: false,
            web_search_bypass_proxy_for_local: true,
            web_search_fallback_provider: WebSearchFallbackProvider::None,
            web_search_timeout_ms: DEFAULT_WEB_SEARCH_TIMEOUT_MS,
            web_search_provider_migrated: true,
            reasoning_effort: DEFAULT_REASONING_EFFORT.to_string(),
            enable_web_search: true,
            auto_collapse_reasoning: true,
            enable_generative_ui: true,
            enable_generated_ui: true,
            launcher_show_system_apps: false,
            shortcuts: ShortcutConfig::default(),
            texture_intensity: DEFAULT_TEXTURE_INTENSITY,
            paste_manager: PasteManagerSettings::default(),
            notes: NotesSettings::default(),
            code: CodeSettings::default(),
            has_onboarded: false,
            auto_update: true,
        }
    }
}

/// The config written when `config.json` is missing or unreadable.
pub static DEFAULT_CONFIG: Lazy<AppConfig> = Lazy::new(AppConfig::default);

impl AppConfig {
    /// The model the next chat request uses, given the active provider.
    pub fn active_chat_model(&self) -> String {
        active_chat_model(
            self.chat_provider,
            &self.chat_model,
            &self.opencode_chat_model,
        )
    }

    /// The fallback web-search provider, or `None` when fallback is disabled.
    pub fn web_search_fallback(&self) -> Option<WebSearchProviderId> {
        self.web_search_fallback_provider.provider()
    }
}

fn field<'a>(obj: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    obj.and_then(|map| map.get(key))
}

fn bool_or(value: Option<&Value>, fallback: bool) -> bool {
    value.and_then(Value::as_bool).unwrap_or(fallback)
}

fn trimmed(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

fn trimmed_non_empty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// JavaScript truthiness for a JSON value (used by the fallback-provider rule).
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Keeps the primary family of a font stack and strips quotes; an empty or
/// non-string value falls back to [`DEFAULT_TERMINAL_FONT`].
pub fn normalize_terminal_font(font: Option<&str>) -> String {
    let Some(raw) = font else {
        return DEFAULT_TERMINAL_FONT.to_string();
    };
    let primary = raw
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches(|ch| ch == '"' || ch == '\'')
        .trim();
    if primary.is_empty() {
        DEFAULT_TERMINAL_FONT.to_string()
    } else {
        primary.to_string()
    }
}

/// Clamps the texture slider to `0..=100`, rounding like the UI slider.
/// Numbers and numeric strings are accepted; anything else means `0`.
pub fn normalize_texture_intensity(value: Option<&Value>) -> u32 {
    let numeric = match value {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    match numeric.filter(|number| number.is_finite()) {
        Some(number) => number.round().clamp(0.0, MAX_TEXTURE_INTENSITY as f64) as u32,
        None => DEFAULT_TEXTURE_INTENSITY,
    }
}

/// Reads `webSearchFallbackProvider`: `none` and falsy values disable fallback,
/// a provider id is normalized, and an unknown id becomes `auto`.
pub fn normalize_web_search_fallback_provider(
    value: Option<&Value>,
) -> WebSearchFallbackProvider {
    match value {
        Some(Value::String(text)) if text == "none" => WebSearchFallbackProvider::None,
        Some(value) if is_truthy(value) => {
            WebSearchFallbackProvider::from_provider(WebSearchProviderId::normalize(value.as_str()))
        }
        _ => WebSearchFallbackProvider::None,
    }
}

/// Rounds and clamps `webSearchTimeoutMs` to `3 000..=120 000`; non-numbers keep
/// the 45 s default.
pub fn normalize_web_search_timeout_ms(value: Option<&Value>) -> u64 {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
        .map(|number| {
            number
                .round()
                .clamp(MIN_WEB_SEARCH_TIMEOUT_MS as f64, MAX_WEB_SEARCH_TIMEOUT_MS as f64)
                as u64
        })
        .unwrap_or(DEFAULT_WEB_SEARCH_TIMEOUT_MS)
}

/// Normalizes the SearXNG authentication mode.
pub fn normalize_searxng_auth_type(value: Option<&Value>) -> SearxngAuthType {
    SearxngAuthType::normalize(value.and_then(Value::as_str))
}

/// Normalizes an arbitrary JSON payload into a complete [`AppConfig`].
///
/// Takes the value by reference so callers can reuse the parsed file (the store
/// layer writes the normalized object back).
pub fn normalize_config_ref(raw: &Value) -> AppConfig {
    let obj = raw.as_object();

    // One-time migration: the old default was 'openai'. Moving to 'auto' lets a
    // configured SearXNG endpoint win and lets OpenCode models use native
    // search. The marker keeps an explicit 'openai' choice intact afterwards.
    let provider_raw = field(obj, "webSearchProvider");
    let already_migrated = matches!(field(obj, "webSearchProviderMigrated"), Some(Value::Bool(true)));
    let should_migrate_web_search = !already_migrated
        && (provider_raw.is_none()
            || matches!(provider_raw, Some(Value::String(text)) if text == "openai"));
    let web_search_provider = if should_migrate_web_search {
        WebSearchProviderId::Auto
    } else {
        normalize_web_search_provider(provider_raw.and_then(Value::as_str))
    };

    let reasoning_effort = normalize_reasoning_effort(field(obj, "reasoningEffort").and_then(Value::as_str));

    AppConfig {
        api_key: match field(obj, "apiKey") {
            Some(Value::String(text)) => text.clone(),
            _ => String::new(),
        },
        admin_api_key: trimmed(field(obj, "adminApiKey")),
        usage_project_id: trimmed(field(obj, "usageProjectId")),
        theme_gradient: normalize_theme_gradient(
            field(obj, "themeGradient").and_then(Value::as_str),
        ),
        proxy_url: trimmed_non_empty(field(obj, "proxyUrl")).unwrap_or_default(),
        launch_on_startup: bool_or(field(obj, "launchOnStartup"), true),
        terminal_font: normalize_terminal_font(
            field(obj, "terminalFont").and_then(Value::as_str),
        ),
        preferred_shell: trimmed_non_empty(field(obj, "preferredShell")),
        mcp_servers: normalize_stored_mcp_servers(field(obj, "mcpServers")),
        button_visibility: normalize_button_visibility(field(obj, "buttonVisibility")),
        chat_model: normalize_chat_model_id(field(obj, "chatModel").and_then(Value::as_str)),
        chat_provider: normalize_chat_provider(field(obj, "chatProvider").and_then(Value::as_str)),
        opencode_chat_model: trimmed_non_empty(field(obj, "opencodeChatModel"))
            .unwrap_or_else(|| DEFAULT_OPENCODE_CHAT_MODEL.to_string()),
        opencode_plan: normalize_opencode_plan(field(obj, "opencodePlan").and_then(Value::as_str)),
        web_search_provider,
        web_search_searxng_url: trimmed_non_empty(field(obj, "webSearchSearxngUrl")),
        web_search_searxng_auth_type: normalize_searxng_auth_type(field(
            obj,
            "webSearchSearxngAuthType",
        )),
        web_search_searxng_username: trimmed(field(obj, "webSearchSearxngUsername")),
        web_search_searxng_allow_insecure: matches!(
            field(obj, "webSearchSearxngAllowInsecure"),
            Some(Value::Bool(true))
        ),
        web_search_bypass_proxy_for_local: bool_or(
            field(obj, "webSearchBypassProxyForLocal"),
            true,
        ),
        web_search_fallback_provider: normalize_web_search_fallback_provider(field(
            obj,
            "webSearchFallbackProvider",
        )),
        web_search_timeout_ms: normalize_web_search_timeout_ms(field(obj, "webSearchTimeoutMs")),
        web_search_provider_migrated: already_migrated || should_migrate_web_search,
        reasoning_effort: if reasoning_effort.is_empty() {
            DEFAULT_REASONING_EFFORT.to_string()
        } else {
            reasoning_effort
        },
        enable_web_search: bool_or(field(obj, "enableWebSearch"), true),
        auto_collapse_reasoning: bool_or(field(obj, "autoCollapseReasoning"), true),
        enable_generative_ui: bool_or(field(obj, "enableGenerativeUi"), true),
        enable_generated_ui: bool_or(field(obj, "enableGeneratedUi"), true),
        launcher_show_system_apps: bool_or(field(obj, "launcherShowSystemApps"), false),
        shortcuts: normalize_shortcuts(field(obj, "shortcuts")),
        texture_intensity: normalize_texture_intensity(field(obj, "textureIntensity")),
        paste_manager: normalize_paste_manager_settings(field(obj, "pasteManager")),
        notes: normalize_notes_settings(field(obj, "notes")),
        code: normalize_code_settings(field(obj, "code")),
        has_onboarded: bool_or(field(obj, "hasOnboarded"), false),
        auto_update: bool_or(field(obj, "autoUpdate"), true),
    }
}

/// Normalizes an arbitrary JSON payload into a complete [`AppConfig`].
pub fn normalize_config(raw: Value) -> AppConfig {
    normalize_config_ref(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_input_matches_the_default_config() {
        let normalized = normalize_config(Value::Null);
        assert_eq!(normalized, DEFAULT_CONFIG.clone());
        assert_eq!(normalize_config(json!({})), DEFAULT_CONFIG.clone());
        assert_eq!(normalize_config(json!("garbage")), DEFAULT_CONFIG.clone());
    }

    #[test]
    fn default_config_values_are_the_documented_ones() {
        let config = DEFAULT_CONFIG.clone();
        assert_eq!(config.api_key, "");
        assert_eq!(config.admin_api_key, "");
        assert_eq!(config.usage_project_id, "");
        assert_eq!(config.theme_gradient, "from-[#1B1C1F] to-[#161719]");
        assert_eq!(config.proxy_url, "");
        assert!(config.launch_on_startup);
        assert_eq!(
            config.terminal_font,
            "Cascadia Mono, Consolas, \"Courier New\", monospace"
        );
        assert!(config.preferred_shell.is_none());
        assert!(config.mcp_servers.is_empty());
        assert_eq!(config.chat_model, "gpt-6-luna");
        assert_eq!(config.chat_provider, ChatProviderId::Openai);
        assert_eq!(config.opencode_chat_model, "gpt-6-luna");
        assert_eq!(config.opencode_plan, OpenCodePlan::Go);
        assert_eq!(config.web_search_provider, WebSearchProviderId::Auto);
        assert_eq!(config.web_search_searxng_auth_type, SearxngAuthType::None);
        assert_eq!(config.web_search_searxng_username, "");
        assert!(!config.web_search_searxng_allow_insecure);
        assert!(config.web_search_bypass_proxy_for_local);
        assert_eq!(
            config.web_search_fallback_provider,
            WebSearchFallbackProvider::None
        );
        assert_eq!(config.web_search_timeout_ms, 45_000);
        assert!(config.web_search_provider_migrated);
        assert_eq!(config.reasoning_effort, "low");
        assert!(config.enable_web_search);
        assert!(config.auto_collapse_reasoning);
        assert!(config.enable_generative_ui);
        assert!(config.enable_generated_ui);
        assert!(!config.launcher_show_system_apps);
        assert_eq!(config.shortcuts.open_app, "Alt+Space");
        assert_eq!(config.texture_intensity, 0);
        assert_eq!(config.notes.transcription_model.as_str(), "gpt-4o-transcribe-diarize");
        assert!(!config.code.auto_start);
        assert!(!config.has_onboarded);
        assert!(config.auto_update);
    }

    #[test]
    fn api_key_is_kept_verbatim_while_admin_keys_are_trimmed() {
        let config = normalize_config(json!({
            "apiKey": "  sk-raw  ",
            "adminApiKey": "  admin  ",
            "usageProjectId": "  proj  "
        }));
        assert_eq!(config.api_key, "  sk-raw  ");
        assert_eq!(config.admin_api_key, "admin");
        assert_eq!(config.usage_project_id, "proj");

        let wrong_types = normalize_config(json!({
            "apiKey": 42,
            "adminApiKey": null,
            "usageProjectId": ["x"]
        }));
        assert_eq!(wrong_types.api_key, "");
        assert_eq!(wrong_types.admin_api_key, "");
        assert_eq!(wrong_types.usage_project_id, "");
    }

    #[test]
    fn theme_gradient_migrates_and_falls_back() {
        let migrated = normalize_config(json!({
            "themeGradient": "from-[rgb(27_28_31_/_0.96)] to-[rgb(22_23_25_/_0.94)]"
        }));
        assert_eq!(migrated.theme_gradient, "from-[#1B1C1F] to-[#161719]");

        let custom = normalize_config(json!({
            "themeGradient": "from-[#123456] to-[#654321]"
        }));
        assert_eq!(custom.theme_gradient, "from-[#123456] to-[#654321]");

        let bogus = normalize_config(json!({ "themeGradient": "red" }));
        assert_eq!(bogus.theme_gradient, "from-[#1B1C1F] to-[#161719]");
    }

    #[test]
    fn terminal_font_keeps_the_primary_family() {
        assert_eq!(
            normalize_terminal_font(Some("Cascadia Mono, Consolas, \"Courier New\", monospace")),
            "Cascadia Mono"
        );
        assert_eq!(
            normalize_terminal_font(Some("  \"JetBrains Mono\" , monospace")),
            "JetBrains Mono"
        );
        assert_eq!(
            normalize_terminal_font(Some("   ")),
            DEFAULT_TERMINAL_FONT
        );
        assert_eq!(normalize_terminal_font(None), DEFAULT_TERMINAL_FONT);
        assert_eq!(
            normalize_config(json!({ "terminalFont": 12 })).terminal_font,
            DEFAULT_TERMINAL_FONT
        );
    }

    #[test]
    fn texture_intensity_is_clamped_and_rounded() {
        assert_eq!(normalize_texture_intensity(Some(&json!(150))), 100);
        assert_eq!(normalize_texture_intensity(Some(&json!(-20))), 0);
        assert_eq!(normalize_texture_intensity(Some(&json!(42.6))), 43);
        assert_eq!(normalize_texture_intensity(Some(&json!("55"))), 55);
        assert_eq!(normalize_texture_intensity(Some(&json!("abc"))), 0);
        assert_eq!(normalize_texture_intensity(Some(&json!(null))), 0);
        assert_eq!(normalize_texture_intensity(None), 0);
        assert_eq!(
            normalize_config(json!({ "textureIntensity": 250 })).texture_intensity,
            MAX_TEXTURE_INTENSITY
        );
    }

    #[test]
    fn shortcuts_migrate_open_paste_through_the_config() {
        let config = normalize_config(json!({
            "shortcuts": { "openPaste": "Ctrl+Alt+V", "openApp": "Ctrl+Shift+Space" }
        }));
        assert_eq!(config.shortcuts.open_paste, "Alt+V");
        assert_eq!(config.shortcuts.open_app, "Ctrl+Shift+Space");
        assert_eq!(config.shortcuts.open_tasks, "Alt+L");
        assert_eq!(config.shortcuts.toggle_pin, "Alt+P");
    }

    #[test]
    fn chat_models_migrate_legacy_ids() {
        let config = normalize_config(json!({
            "chatModel": " gpt-5.6-terra ",
            "opencodeChatModel": "   "
        }));
        assert_eq!(config.chat_model, "gpt-6.1-sol");
        assert_eq!(config.opencode_chat_model, "gpt-6-luna");

        let legacy_luna = normalize_config(json!({ "chatModel": "gpt-5.6-luna" }));
        assert_eq!(legacy_luna.chat_model, "gpt-6-luna");
    }

    #[test]
    fn reasoning_effort_normalizes_or_defaults() {
        assert_eq!(
            normalize_config(json!({ "reasoningEffort": "HIGH" })).reasoning_effort,
            "high"
        );
        assert_eq!(
            normalize_config(json!({ "reasoningEffort": "xhigh" })).reasoning_effort,
            "xhigh"
        );
        assert_eq!(
            normalize_config(json!({ "reasoningEffort": "not an effort" })).reasoning_effort,
            "low"
        );
        assert_eq!(
            normalize_config(json!({ "reasoningEffort": 3 })).reasoning_effort,
            "low"
        );
    }

    #[test]
    fn web_search_provider_migrates_once() {
        // Nothing stored: migrate to auto and remember it happened.
        let fresh = normalize_config(json!({}));
        assert_eq!(fresh.web_search_provider, WebSearchProviderId::Auto);
        assert!(fresh.web_search_provider_migrated);

        // Old explicit default: migrated to auto.
        let old_default = normalize_config(json!({ "webSearchProvider": "openai" }));
        assert_eq!(old_default.web_search_provider, WebSearchProviderId::Auto);
        assert!(old_default.web_search_provider_migrated);

        // Explicit choice kept once the marker is set.
        let explicit = normalize_config(json!({
            "webSearchProvider": "openai",
            "webSearchProviderMigrated": true
        }));
        assert_eq!(explicit.web_search_provider, WebSearchProviderId::Openai);
        assert!(explicit.web_search_provider_migrated);

        // A non-default provider is never migrated, and the marker is untouched.
        let tavily = normalize_config(json!({ "webSearchProvider": "tavily" }));
        assert_eq!(tavily.web_search_provider, WebSearchProviderId::Tavily);
        assert!(!tavily.web_search_provider_migrated);

        let bogus = normalize_config(json!({
            "webSearchProvider": "duckduckgo",
            "webSearchProviderMigrated": true
        }));
        assert_eq!(bogus.web_search_provider, WebSearchProviderId::Auto);
    }

    #[test]
    fn web_search_timeout_is_clamped() {
        assert_eq!(
            normalize_web_search_timeout_ms(Some(&json!(1_000))),
            MIN_WEB_SEARCH_TIMEOUT_MS
        );
        assert_eq!(
            normalize_web_search_timeout_ms(Some(&json!(999_999))),
            MAX_WEB_SEARCH_TIMEOUT_MS
        );
        assert_eq!(
            normalize_web_search_timeout_ms(Some(&json!(45_000.7))),
            45_001
        );
        assert_eq!(
            normalize_web_search_timeout_ms(Some(&json!("5000"))),
            DEFAULT_WEB_SEARCH_TIMEOUT_MS
        );
        assert_eq!(normalize_web_search_timeout_ms(None), 45_000);
    }

    #[test]
    fn web_search_fallback_provider_is_normalized() {
        assert_eq!(
            normalize_web_search_fallback_provider(Some(&json!("none"))),
            WebSearchFallbackProvider::None
        );
        assert_eq!(
            normalize_web_search_fallback_provider(Some(&json!("exa"))),
            WebSearchFallbackProvider::Exa
        );
        assert_eq!(
            normalize_web_search_fallback_provider(Some(&json!("bogus"))),
            WebSearchFallbackProvider::Auto
        );
        assert_eq!(
            normalize_web_search_fallback_provider(Some(&json!(""))),
            WebSearchFallbackProvider::None
        );
        assert_eq!(
            normalize_web_search_fallback_provider(Some(&json!(0))),
            WebSearchFallbackProvider::None
        );
        assert_eq!(
            normalize_web_search_fallback_provider(None),
            WebSearchFallbackProvider::None
        );

        let config = normalize_config(json!({ "webSearchFallbackProvider": "tavily" }));
        assert_eq!(config.web_search_fallback(), Some(WebSearchProviderId::Tavily));
    }

    #[test]
    fn searxng_settings_are_normalized() {
        let config = normalize_config(json!({
            "webSearchSearxngUrl": "  http://127.0.0.1:8888  ",
            "webSearchSearxngAuthType": "basic",
            "webSearchSearxngUsername": "  covenant  ",
            "webSearchSearxngAllowInsecure": true
        }));
        assert_eq!(
            config.web_search_searxng_url.as_deref(),
            Some("http://127.0.0.1:8888")
        );
        assert_eq!(config.web_search_searxng_auth_type, SearxngAuthType::Basic);
        assert_eq!(config.web_search_searxng_username, "covenant");
        assert!(config.web_search_searxng_allow_insecure);

        let blanks = normalize_config(json!({
            "webSearchSearxngUrl": "   ",
            "webSearchSearxngAuthType": "digest",
            "webSearchSearxngAllowInsecure": "true"
        }));
        assert!(blanks.web_search_searxng_url.is_none());
        assert_eq!(blanks.web_search_searxng_auth_type, SearxngAuthType::None);
        assert!(!blanks.web_search_searxng_allow_insecure);

        assert_eq!(
            normalize_searxng_auth_type(Some(&json!("bearer"))),
            SearxngAuthType::Bearer
        );
    }

    #[test]
    fn booleans_keep_their_defaults_when_mistyped() {
        let config = normalize_config(json!({
            "launchOnStartup": "yes",
            "enableWebSearch": 0,
            "autoCollapseReasoning": null,
            "enableGenerativeUi": false,
            "enableGeneratedUi": false,
            "launcherShowSystemApps": true,
            "webSearchBypassProxyForLocal": "false",
            "hasOnboarded": true,
            "autoUpdate": false
        }));
        assert!(config.launch_on_startup);
        assert!(config.enable_web_search);
        assert!(config.auto_collapse_reasoning);
        assert!(!config.enable_generative_ui);
        assert!(!config.enable_generated_ui);
        assert!(config.launcher_show_system_apps);
        assert!(config.web_search_bypass_proxy_for_local);
        assert!(config.has_onboarded);
        assert!(!config.auto_update);
    }

    #[test]
    fn nested_blocks_use_their_own_normalizers() {
        let config = normalize_config(json!({
            "buttonVisibility": { "workflow": false },
            "shortcuts": { "openNotes": "Ctrl+Alt+N" },
            "pasteManager": { "maxItems": 2, "ocrEnabled": true },
            "notes": { "transcriptionModel": "whisper-1", "keepAudio": false },
            "code": { "serverPort": 70000, "permission": { "bash": "deny" } }
        }));
        assert!(!config.button_visibility.workflow);
        assert!(config.button_visibility.code);
        assert_eq!(config.shortcuts.open_notes, "Ctrl+Alt+N");
        assert_eq!(config.paste_manager.max_items, 10);
        assert!(config.paste_manager.ocr_enabled);
        assert_eq!(config.notes.transcription_model.as_str(), "whisper-1");
        assert!(!config.notes.keep_audio);
        assert_eq!(config.code.server_port, 0);
        assert_eq!(
            config.code.permission.bash,
            crate::settings::CodePermissionEffect::Deny
        );
    }

    #[test]
    fn malformed_payloads_never_fail() {
        let config = normalize_config(json!({
            "apiKey": { "nested": true },
            "mcpServers": "not an array",
            "buttonVisibility": [],
            "shortcuts": 5,
            "pasteManager": false,
            "notes": "x",
            "code": [1, 2, 3],
            "textureIntensity": { "value": 50 },
            "chatProvider": ["opencode"],
            "opencodePlan": 1,
            "preferredShell": 42
        }));
        assert_eq!(config.api_key, "");
        assert!(config.mcp_servers.is_empty());
        assert_eq!(config.button_visibility, ButtonVisibility::default());
        assert_eq!(config.shortcuts, ShortcutConfig::default());
        assert_eq!(config.paste_manager, PasteManagerSettings::default());
        assert_eq!(config.notes, NotesSettings::default());
        assert_eq!(config.code, CodeSettings::default());
        assert_eq!(config.texture_intensity, 0);
        assert_eq!(config.chat_provider, ChatProviderId::Openai);
        assert_eq!(config.opencode_plan, OpenCodePlan::Go);
        assert!(config.preferred_shell.is_none());
    }

    #[test]
    fn serialized_json_uses_typescript_key_names() {
        let value = serde_json::to_value(DEFAULT_CONFIG.clone()).expect("serializes");
        let object = value.as_object().expect("object");
        assert_eq!(object["themeGradient"], json!("from-[#1B1C1F] to-[#161719]"));
        assert_eq!(object["chatProvider"], json!("openai"));
        assert_eq!(object["opencodePlan"], json!("go"));
        assert_eq!(object["webSearchProvider"], json!("auto"));
        assert_eq!(object["webSearchProviderMigrated"], json!(true));
        assert_eq!(object["webSearchFallbackProvider"], json!("none"));
        assert_eq!(object["webSearchTimeoutMs"], json!(45_000));
        assert_eq!(object["enableGenerativeUi"], json!(true));
        assert_eq!(object["textureIntensity"], json!(0));
        assert!(object.get("preferredShell").is_none());
        assert!(object.get("webSearchSearxngUrl").is_none());
        assert!(object.get("mcpServers").is_some());
        assert!(object.get("buttonVisibility").is_some());
        assert!(object.get("code").is_some());
    }

    #[test]
    fn serialized_config_round_trips_through_the_normalizer() {
        let value = serde_json::to_value(DEFAULT_CONFIG.clone()).expect("serializes");
        let normalized = normalize_config(value);
        // `normalizeTerminalFont` keeps only the primary family, exactly like
        // the Electron loader; a second pass must therefore be stable.
        assert_eq!(normalized.terminal_font, "Cascadia Mono");
        let second = normalize_config(
            serde_json::to_value(normalized.clone()).expect("serializes"),
        );
        assert_eq!(second, normalized);

        let customized = normalize_config(json!({
            "apiKey": "sk-test",
            "themeGradient": "from-[#1A1F25] to-[#15181C]",
            "chatProvider": "opencode",
            "chatModel": "gpt-6.1-sol",
            "opencodeChatModel": "glm-5.3",
            "reasoningEffort": "high",
            "webSearchProvider": "searxng",
            "webSearchSearxngUrl": "https://search.example.com",
            "shortcuts": { "openApp": "Alt+Q" },
            "textureIntensity": 65,
            "preferredShell": "/bin/fish"
        }));
        let round_tripped = normalize_config(serde_json::to_value(customized.clone()).expect("serializes"));
        // The first load keeps the full default font stack; the next load
        // trims it to the primary family (Electron behaves the same way), so
        // stability is reached after that migration.
        let stabilized = normalize_config(
            serde_json::to_value(round_tripped.clone()).expect("serializes"),
        );
        assert_eq!(stabilized.terminal_font, "Cascadia Mono");
        let stable_again = normalize_config(
            serde_json::to_value(stabilized.clone()).expect("serializes"),
        );
        assert_eq!(stable_again, stabilized);
        assert_eq!(customized.preferred_shell.as_deref(), Some("/bin/fish"));
        assert_eq!(customized.texture_intensity, 65);
    }

    #[test]
    fn active_chat_model_follows_the_provider() {
        let mut config = DEFAULT_CONFIG.clone();
        assert_eq!(config.active_chat_model(), "gpt-6-luna");
        config.chat_provider = ChatProviderId::Opencode;
        config.opencode_chat_model = "glm-5.3".to_string();
        assert_eq!(config.active_chat_model(), "glm-5.3");
        config.chat_provider = ChatProviderId::Openai;
        config.chat_model = "gpt-6.1-sol".to_string();
        assert_eq!(config.active_chat_model(), "gpt-6.1-sol");
    }
}
