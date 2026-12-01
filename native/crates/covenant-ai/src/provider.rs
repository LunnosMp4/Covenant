//! Provider resolution: which gateway answers a chat request, which model and
//! wire family it speaks, and the base URL / headers used to reach it.
//!
//! Ported from `src/main/ai/provider.ts` and the endpoint table in the audit
//! (`docs/rust-port/02-business-core-audit.md`, §4.1).

use covenant_core::config::AppConfig;
use covenant_core::models::{
    get_chat_model, AiModelOption, ChatProviderId, NativeApiFamily, OpenCodePlan, WebSearchSupport,
    DEFAULT_CHAT_MODEL, DEFAULT_OPENCODE_CHAT_MODEL,
};
use uuid::Uuid;

use crate::error::{AiError, AiResult};

/// OpenAI API root (`POST /responses`, `/chat/completions`, ...).
pub const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
/// OpenCode origin (models, usage and console routes).
pub const OPENCODE_ORIGIN: &str = "https://opencode.ai";

/// Message shown when the OpenAI key is missing.
pub const OPENAI_KEY_ERROR: &str =
    "OpenAI API key is missing. Add it in Settings > AI > Providers & Keys or set OPENAI_API_KEY.";
/// Message shown when the OpenCode key is missing.
pub const OPENCODE_KEY_ERROR: &str =
    "OpenCode API key is missing. Add it in Settings > AI > Providers & Keys.";

/// Keys and app version needed to build provider requests. The OpenAI key is
/// resolved once (`config.apiKey` first, then `OPENAI_API_KEY`); the OpenCode
/// key comes from the encrypted credential store.
#[derive(Clone)]
pub struct ProviderKeys {
    pub openai_api_key: Option<String>,
    pub opencode_api_key: Option<String>,
    pub app_version: String,
}

impl std::fmt::Debug for ProviderKeys {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderKeys")
            .field(
                "openai_api_key",
                &self.openai_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "opencode_api_key",
                &self.opencode_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field("app_version", &self.app_version)
            .finish()
    }
}

impl Default for ProviderKeys {
    fn default() -> Self {
        Self {
            openai_api_key: None,
            opencode_api_key: None,
            app_version: "0.0.0".into(),
        }
    }
}

impl ProviderKeys {
    /// Resolves the OpenAI key exactly like `getOpenAIKey`: the trimmed config
    /// value wins, then the environment.
    pub fn from_config(config: &AppConfig, env_openai_key: Option<&str>) -> Self {
        Self {
            openai_api_key: resolve_openai_key(&config.api_key, env_openai_key),
            opencode_api_key: None,
            app_version: "0.0.0".into(),
        }
    }

    pub fn with_opencode_key(mut self, key: Option<impl Into<String>>) -> Self {
        self.opencode_api_key = key
            .map(Into::into)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self
    }

    pub fn with_app_version(mut self, version: impl Into<String>) -> Self {
        self.app_version = version.into();
        self
    }

    fn key_for(&self, provider: ChatProviderId) -> Option<&str> {
        match provider {
            ChatProviderId::Openai => self.openai_api_key.as_deref(),
            ChatProviderId::Opencode => self.opencode_api_key.as_deref(),
        }
        .map(str::trim)
        .filter(|value| !value.is_empty())
    }
}

/// `config.apiKey.trim() || process.env.OPENAI_API_KEY || ''`.
pub fn resolve_openai_key(config_key: &str, env_key: Option<&str>) -> Option<String> {
    let trimmed = config_key.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_string());
    }
    env_key
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The exact provider-key error shown by the app.
pub const fn provider_key_error(provider: ChatProviderId) -> &'static str {
    match provider {
        ChatProviderId::Openai => OPENAI_KEY_ERROR,
        ChatProviderId::Opencode => OPENCODE_KEY_ERROR,
    }
}

/// OpenCode plan path segment: `inference/go` (Go) or `inference` (pay-as-you-go).
pub const fn opencode_plan_path(plan: OpenCodePlan) -> &'static str {
    match plan {
        OpenCodePlan::Go => "inference/go",
        OpenCodePlan::Payg => "inference",
    }
}

/// OpenAI-compatible chat base URL for the plan.
pub fn opencode_base_url(plan: OpenCodePlan) -> String {
    format!("{OPENCODE_ORIGIN}/{}/openai/v1", opencode_plan_path(plan))
}

/// `GET .../v1/models` URL used by the catalog (go vs payg).
pub fn opencode_models_url(plan: OpenCodePlan) -> String {
    format!("{OPENCODE_ORIGIN}/{}/v1/models", opencode_plan_path(plan))
}

/// `GET /inference/go/v1/usage`.
pub fn opencode_usage_url() -> String {
    format!("{OPENCODE_ORIGIN}/inference/go/v1/usage")
}

/// Legacy usage route used when the primary one returns 404.
pub fn opencode_legacy_usage_url() -> String {
    format!("{OPENCODE_ORIGIN}/zen/go/v1/usage")
}

/// `GET /console/api/go/status`.
pub fn opencode_go_status_url() -> String {
    format!("{OPENCODE_ORIGIN}/console/api/go/status")
}

/// `GET /console/api/usage/<kind>?range=<n>d`.
pub fn opencode_console_usage_url(kind: &str, range_days: u32) -> String {
    format!("{OPENCODE_ORIGIN}/console/api/usage/{kind}?range={range_days}d")
}

/// OpenAI Responses endpoint.
pub fn openai_responses_url() -> String {
    format!("{OPENAI_API_BASE}/responses")
}

/// OpenAI Chat Completions endpoint.
pub fn openai_chat_completions_url() -> String {
    format!("{OPENAI_API_BASE}/chat/completions")
}

/// OpenAI audio transcription endpoint.
pub fn openai_transcriptions_url() -> String {
    format!("{OPENAI_API_BASE}/audio/transcriptions")
}

/// `ses_<uuid>` unless the caller already supplied a `ses_`-prefixed id.
pub fn normalize_session_id(value: Option<&str>) -> String {
    let trimmed = value.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        return format!("ses_{}", Uuid::new_v4());
    }
    if trimmed.starts_with("ses_") {
        trimmed.to_string()
    } else {
        format!("ses_{trimmed}")
    }
}

/// Permissive per-model fallback used when the catalog does not list a model.
///
/// Matches the audit trap: context 1 000 000, tools allowed, temperature
/// allowed, no reasoning, no vision, web search exposed as a tool.
pub fn fallback_model_option(provider: ChatProviderId, model_id: &str) -> AiModelOption {
    AiModelOption {
        provider,
        id: model_id.to_string(),
        label: model_id.to_string(),
        max_context_tokens: 1_000_000,
        supports_extended_params: false,
        supports_tools: true,
        supports_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_temperature: true,
        supports_vision: false,
        web_search: WebSearchSupport::Tool,
        native_api: None,
        pricing: None,
    }
}

/// Live catalog first, static core catalog second, permissive fallback last.
pub fn resolve_model_option(
    provider: ChatProviderId,
    model_id: &str,
    catalog: &[AiModelOption],
) -> AiModelOption {
    catalog
        .iter()
        .find(|option| option.id == model_id && option.provider == provider)
        .cloned()
        .or_else(|| get_chat_model(provider, model_id))
        .unwrap_or_else(|| fallback_model_option(provider, model_id))
}

/// Optional per-call overrides.
#[derive(Debug, Clone, Default)]
pub struct ResolveProviderOptions {
    /// Conversation id passed as the OpenCode `x-opencode-session` header.
    pub session_id: Option<String>,
    /// Model override (title generation, task evaluation, ...).
    pub model: Option<String>,
}

/// A resolved provider ready to build a request.
#[derive(Clone)]
pub struct ProviderContext {
    pub provider: ChatProviderId,
    pub model: String,
    pub model_option: AiModelOption,
    pub base_url: String,
    pub session_id: String,
    pub is_opencode: bool,
    pub user_agent: String,
    api_key: String,
}

impl std::fmt::Debug for ProviderContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderContext")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("session_id", &self.session_id)
            .field("is_opencode", &self.is_opencode)
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

impl ProviderContext {
    /// The bearer token. Kept behind an accessor so `Debug` never prints it.
    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    /// The wire family the model speaks.
    pub fn request_family(&self) -> crate::params::RequestFamily {
        crate::params::request_family(self.provider, &self.model_option)
    }

    /// Endpoint URL for the model's wire family.
    pub fn endpoint_url(&self) -> String {
        crate::params::endpoint_url(&self.base_url, self.request_family())
    }

    /// Auth + identification headers (`Authorization`, `User-Agent`, and
    /// `x-opencode-session` for OpenCode).
    pub fn request_headers(&self) -> Vec<(String, String)> {
        let mut headers = vec![
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key),
            ),
            ("User-Agent".to_string(), self.user_agent.clone()),
        ];
        if self.is_opencode {
            headers.push(("x-opencode-session".to_string(), self.session_id.clone()));
        }
        headers
    }

    /// True when the model speaks the OpenAI Responses API.
    pub fn uses_responses_api(&self) -> bool {
        self.request_family() == crate::params::RequestFamily::Responses
    }

    /// Static hint for callers that need the model's native API family.
    pub fn native_api(&self) -> Option<NativeApiFamily> {
        self.model_option.native_api
    }
}

/// Resolves the provider, model and model option for a chat request.
///
/// `catalog` is the live OpenCode catalog (may be empty). Provider selection is
/// driven by `chatProvider`, never by which keys happen to exist.
pub fn resolve_chat_provider(
    config: &AppConfig,
    keys: &ProviderKeys,
    options: &ResolveProviderOptions,
    catalog: &[AiModelOption],
) -> AiResult<ProviderContext> {
    let provider = config.chat_provider;
    let session_id = normalize_session_id(options.session_id.as_deref());
    let api_key = keys
        .key_for(provider)
        .ok_or_else(|| AiError::message(provider_key_error(provider)))?
        .to_string();

    let requested_model = options
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let model = match provider {
        ChatProviderId::Opencode => requested_model
            .map(str::to_string)
            .or_else(|| {
                let value = config.opencode_chat_model.trim();
                (!value.is_empty()).then(|| value.to_string())
            })
            .unwrap_or_else(|| DEFAULT_OPENCODE_CHAT_MODEL.to_string()),
        ChatProviderId::Openai => requested_model
            .map(str::to_string)
            .or_else(|| {
                let value = config.chat_model.trim();
                (!value.is_empty()).then(|| value.to_string())
            })
            .unwrap_or_else(|| DEFAULT_CHAT_MODEL.to_string()),
    };

    let model_option = resolve_model_option(provider, &model, catalog);
    let base_url = match provider {
        ChatProviderId::Openai => OPENAI_API_BASE.to_string(),
        ChatProviderId::Opencode => opencode_base_url(config.opencode_plan),
    };

    Ok(ProviderContext {
        provider,
        model,
        model_option,
        base_url,
        session_id,
        is_opencode: provider == ChatProviderId::Opencode,
        user_agent: format!("Covenant/{}", keys.app_version),
        api_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::models::opencode_model_options;

    #[test]
    fn session_ids_are_prefixed_once() {
        assert_eq!(normalize_session_id(Some("abc")), "ses_abc");
        assert_eq!(normalize_session_id(Some(" ses_abc ")), "ses_abc");
        let generated = normalize_session_id(None);
        assert!(generated.starts_with("ses_"));
        assert!(generated.len() > 8);
    }

    #[test]
    fn openai_key_prefers_config_then_env() {
        assert_eq!(
            resolve_openai_key("  sk-config ", Some("sk-env")).as_deref(),
            Some("sk-config")
        );
        assert_eq!(
            resolve_openai_key("   ", Some(" sk-env ")).as_deref(),
            Some("sk-env")
        );
        assert_eq!(resolve_openai_key("", None), None);
        assert_eq!(resolve_openai_key("", Some("  ")), None);
    }

    #[test]
    fn plan_specific_endpoints_match_the_audit() {
        assert_eq!(
            opencode_models_url(OpenCodePlan::Go),
            "https://opencode.ai/inference/go/v1/models"
        );
        assert_eq!(
            opencode_models_url(OpenCodePlan::Payg),
            "https://opencode.ai/inference/v1/models"
        );
        assert_eq!(
            opencode_base_url(OpenCodePlan::Go),
            "https://opencode.ai/inference/go/openai/v1"
        );
        assert_eq!(
            opencode_base_url(OpenCodePlan::Payg),
            "https://opencode.ai/inference/openai/v1"
        );
        assert_eq!(
            opencode_usage_url(),
            "https://opencode.ai/inference/go/v1/usage"
        );
        assert_eq!(
            opencode_legacy_usage_url(),
            "https://opencode.ai/zen/go/v1/usage"
        );
        assert_eq!(
            opencode_go_status_url(),
            "https://opencode.ai/console/api/go/status"
        );
        assert_eq!(
            opencode_console_usage_url("cost-by-day", 7),
            "https://opencode.ai/console/api/usage/cost-by-day?range=7d"
        );
        assert_eq!(
            openai_responses_url(),
            "https://api.openai.com/v1/responses"
        );
        assert_eq!(
            openai_chat_completions_url(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            openai_transcriptions_url(),
            "https://api.openai.com/v1/audio/transcriptions"
        );
    }

    #[test]
    fn provider_keys_debug_redacts_secrets() {
        let keys = ProviderKeys {
            openai_api_key: Some("sk-secret".into()),
            opencode_api_key: Some("go-secret".into()),
            app_version: "1.2.3".into(),
        };
        let rendered = format!("{keys:?}");
        assert!(!rendered.contains("sk-secret"));
        assert!(!rendered.contains("go-secret"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn fallback_model_option_matches_the_audit_trap() {
        let option = fallback_model_option(ChatProviderId::Opencode, "unknown");
        assert_eq!(option.max_context_tokens, 1_000_000);
        assert!(option.supports_tools);
        assert!(option.supports_temperature);
        assert!(!option.supports_reasoning);
        assert!(!option.supports_vision);
        assert_eq!(option.web_search, WebSearchSupport::Tool);
        assert!(option.pricing.is_none());
    }

    #[test]
    fn resolve_model_option_prefers_live_catalog() {
        let mut live = opencode_model_options()[0].clone();
        live.id = "live-only".into();
        live.max_context_tokens = 42;
        let resolved = resolve_model_option(ChatProviderId::Opencode, "live-only", &[live]);
        assert_eq!(resolved.max_context_tokens, 42);

        let static_option = resolve_model_option(ChatProviderId::Opencode, "glm-5.3", &[]);
        assert_eq!(static_option.label, "GLM 5.3");

        let fallback = resolve_model_option(ChatProviderId::Openai, "mystery", &[]);
        assert_eq!(fallback.id, "mystery");
        assert_eq!(fallback.max_context_tokens, 1_000_000);
    }

    #[test]
    fn resolve_chat_provider_uses_the_configured_provider() {
        let mut config = AppConfig::default();
        config.api_key = "sk-openai".into();
        config.chat_provider = ChatProviderId::Openai;
        let keys = ProviderKeys::from_config(&config, None).with_app_version("1.2.3");
        let context =
            resolve_chat_provider(&config, &keys, &ResolveProviderOptions::default(), &[])
                .expect("openai provider");
        assert_eq!(context.model, "gpt-6-luna");
        assert_eq!(context.base_url, OPENAI_API_BASE);
        assert_eq!(context.user_agent, "Covenant/1.2.3");
        assert!(!context.is_opencode);
        assert_eq!(context.api_key(), "sk-openai");
        assert_eq!(
            context.endpoint_url(),
            "https://api.openai.com/v1/responses"
        );
        let headers = context.request_headers();
        assert!(headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer sk-openai"));
        assert!(!headers.iter().any(|(name, _)| name == "x-opencode-session"));
    }

    #[test]
    fn resolve_chat_provider_opencode_uses_plan_base_and_session_headers() {
        let mut config = AppConfig::default();
        config.chat_provider = ChatProviderId::Opencode;
        config.opencode_plan = OpenCodePlan::Payg;
        config.opencode_chat_model = "glm-5.3".into();
        let keys = ProviderKeys::from_config(&config, None)
            .with_opencode_key(Some("go-key"))
            .with_app_version("9.9.9");
        let context = resolve_chat_provider(
            &config,
            &keys,
            &ResolveProviderOptions {
                session_id: Some("conversation-1".into()),
                model: None,
            },
            &[],
        )
        .expect("opencode provider");
        assert_eq!(context.model, "glm-5.3");
        assert_eq!(context.base_url, "https://opencode.ai/inference/openai/v1");
        assert_eq!(context.session_id, "ses_conversation-1");
        assert!(context.is_opencode);
        assert!(context
            .request_headers()
            .iter()
            .any(|(name, value)| name == "x-opencode-session" && value == "ses_conversation-1"));
        // glm-5.3 speaks chat completions in the static catalog.
        assert_eq!(
            context.request_family(),
            crate::params::RequestFamily::ChatCompletions
        );
        assert_eq!(
            context.endpoint_url(),
            "https://opencode.ai/inference/openai/v1/chat/completions"
        );
    }

    #[test]
    fn missing_keys_produce_the_actionable_messages() {
        let mut config = AppConfig::default();
        let keys = ProviderKeys::from_config(&config, None);
        let error = resolve_chat_provider(&config, &keys, &ResolveProviderOptions::default(), &[])
            .expect_err("missing openai key");
        assert_eq!(format!("{error}"), OPENAI_KEY_ERROR);

        config.chat_provider = ChatProviderId::Opencode;
        let error = resolve_chat_provider(&config, &keys, &ResolveProviderOptions::default(), &[])
            .expect_err("missing opencode key");
        assert_eq!(format!("{error}"), OPENCODE_KEY_ERROR);
    }

    #[test]
    fn provider_model_override_wins() {
        let mut config = AppConfig::default();
        config.chat_provider = ChatProviderId::Opencode;
        let keys = ProviderKeys::from_config(&config, None).with_opencode_key(Some("k"));
        let context = resolve_chat_provider(
            &config,
            &keys,
            &ResolveProviderOptions {
                session_id: None,
                model: Some("  gpt-6.1-sol ".into()),
            },
            &[],
        )
        .expect("resolved");
        assert_eq!(context.model, "gpt-6.1-sol");
        assert_eq!(
            context.model_option.pricing.map(|p| p.output_per_million),
            Some(10.0)
        );
    }
}
