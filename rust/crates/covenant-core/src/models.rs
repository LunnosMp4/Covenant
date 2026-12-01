//! AI provider/model metadata, ported from `src/shared/ai/models.ts`.
//!
//! The native UI and the request builder both read this catalog. Values mirror
//! the TypeScript tables exactly (ids, context windows, capabilities and
//! per-million pricing), including the offline OpenCode fallback list that keeps
//! the model picker usable before the live catalog is fetched.

use once_cell::sync::Lazy;
use serde::de::Deserializer;
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

/// Which gateway answers chat requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatProviderId {
    #[default]
    Openai,
    Opencode,
}

impl ChatProviderId {
    /// The persisted id (`chatProvider`).
    pub const fn as_str(self) -> &'static str {
        match self {
            ChatProviderId::Openai => "openai",
            ChatProviderId::Opencode => "opencode",
        }
    }

    /// `opencode` survives, everything else becomes `openai`.
    pub fn normalize(value: Option<&str>) -> Self {
        match value {
            Some("opencode") => ChatProviderId::Opencode,
            _ => ChatProviderId::Openai,
        }
    }

    /// The other provider, used for cross-catalog model lookups.
    pub const fn other(self) -> Self {
        match self {
            ChatProviderId::Openai => ChatProviderId::Opencode,
            ChatProviderId::Opencode => ChatProviderId::Openai,
        }
    }
}

/// OpenCode billing plan; selects the inference gateway path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenCodePlan {
    #[default]
    Go,
    Payg,
}

impl OpenCodePlan {
    /// The persisted id (`opencodePlan`).
    pub const fn as_str(self) -> &'static str {
        match self {
            OpenCodePlan::Go => "go",
            OpenCodePlan::Payg => "payg",
        }
    }

    /// `payg` survives, everything else becomes `go`.
    pub fn normalize(value: Option<&str>) -> Self {
        match value {
            Some("payg") => OpenCodePlan::Payg,
            _ => OpenCodePlan::Go,
        }
    }
}

/// Web-search backend resolved for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSearchProviderId {
    #[default]
    Auto,
    Openai,
    Searxng,
    Tavily,
    Exa,
    Native,
}

impl WebSearchProviderId {
    /// The persisted id (`webSearchProvider`).
    pub const fn as_str(self) -> &'static str {
        match self {
            WebSearchProviderId::Auto => "auto",
            WebSearchProviderId::Openai => "openai",
            WebSearchProviderId::Searxng => "searxng",
            WebSearchProviderId::Tavily => "tavily",
            WebSearchProviderId::Exa => "exa",
            WebSearchProviderId::Native => "native",
        }
    }

    /// Enum-normalizes a stored provider; unknown values fall back to `auto`.
    pub fn normalize(value: Option<&str>) -> Self {
        match value {
            Some("openai") => WebSearchProviderId::Openai,
            Some("searxng") => WebSearchProviderId::Searxng,
            Some("tavily") => WebSearchProviderId::Tavily,
            Some("exa") => WebSearchProviderId::Exa,
            Some("native") => WebSearchProviderId::Native,
            _ => WebSearchProviderId::Auto,
        }
    }

    /// Label shown in the settings picker.
    pub const fn label(self) -> &'static str {
        match self {
            WebSearchProviderId::Auto => "Auto (recommended)",
            WebSearchProviderId::Searxng => "SearXNG (custom endpoint)",
            WebSearchProviderId::Openai => "OpenAI",
            WebSearchProviderId::Tavily => "Tavily (free tier)",
            WebSearchProviderId::Exa => "Exa (free tier)",
            WebSearchProviderId::Native => "OpenCode native search",
        }
    }
}

/// `webSearchFallbackProvider`: a real provider, or explicitly no fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSearchFallbackProvider {
    #[default]
    None,
    Auto,
    Openai,
    Searxng,
    Tavily,
    Exa,
    Native,
}

impl WebSearchFallbackProvider {
    /// Wraps a resolved provider as a fallback.
    pub const fn from_provider(provider: WebSearchProviderId) -> Self {
        match provider {
            WebSearchProviderId::Auto => WebSearchFallbackProvider::Auto,
            WebSearchProviderId::Openai => WebSearchFallbackProvider::Openai,
            WebSearchProviderId::Searxng => WebSearchFallbackProvider::Searxng,
            WebSearchProviderId::Tavily => WebSearchFallbackProvider::Tavily,
            WebSearchProviderId::Exa => WebSearchFallbackProvider::Exa,
            WebSearchProviderId::Native => WebSearchFallbackProvider::Native,
        }
    }

    /// The fallback provider, or `None` when fallback is disabled.
    pub const fn provider(self) -> Option<WebSearchProviderId> {
        match self {
            WebSearchFallbackProvider::None => None,
            WebSearchFallbackProvider::Auto => Some(WebSearchProviderId::Auto),
            WebSearchFallbackProvider::Openai => Some(WebSearchProviderId::Openai),
            WebSearchFallbackProvider::Searxng => Some(WebSearchProviderId::Searxng),
            WebSearchFallbackProvider::Tavily => Some(WebSearchProviderId::Tavily),
            WebSearchFallbackProvider::Exa => Some(WebSearchProviderId::Exa),
            WebSearchFallbackProvider::Native => Some(WebSearchProviderId::Native),
        }
    }
}

/// Wire API family an OpenCode model speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NativeApiFamily {
    Responses,
    ChatCompletions,
    Messages,
    GenerateContent,
}

impl NativeApiFamily {
    /// The persisted value.
    pub const fn as_str(self) -> &'static str {
        match self {
            NativeApiFamily::Responses => "responses",
            NativeApiFamily::ChatCompletions => "chat-completions",
            NativeApiFamily::Messages => "messages",
            NativeApiFamily::GenerateContent => "generate-content",
        }
    }
}

/// Whether a model can search the web, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebSearchSupport {
    /// The gateway runs provider-side search.
    Native,
    /// Search is exposed to the model as a callable tool.
    Tool,
    /// No web search (persisted as `false`, like the TypeScript union).
    Disabled,
}

impl WebSearchSupport {
    /// `Some(token)` for an enabled mode, `None` when disabled.
    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            WebSearchSupport::Native => Some("native"),
            WebSearchSupport::Tool => Some("tool"),
            WebSearchSupport::Disabled => None,
        }
    }

    /// True when this model can search the web at all.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, WebSearchSupport::Disabled)
    }
}

impl Serialize for WebSearchSupport {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            WebSearchSupport::Native => serializer.serialize_str("native"),
            WebSearchSupport::Tool => serializer.serialize_str("tool"),
            WebSearchSupport::Disabled => serializer.serialize_bool(false),
        }
    }
}

impl<'de> Deserialize<'de> for WebSearchSupport {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Value::deserialize(deserializer)? {
            Value::String(text) if text == "native" => WebSearchSupport::Native,
            Value::String(text) if text == "tool" => WebSearchSupport::Tool,
            _ => WebSearchSupport::Disabled,
        })
    }
}

// ---------------------------------------------------------------------------
// Model options
// ---------------------------------------------------------------------------

/// Per-million-token pricing for an OpenCode catalog entry.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiModelPricing {
    pub input_per_million: f64,
    pub cached_input_per_million: f64,
    pub output_per_million: f64,
}

/// One selectable chat model with everything the request builder must know.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiModelOption {
    pub provider: ChatProviderId,
    pub id: String,
    pub label: String,
    pub max_context_tokens: u64,
    pub supports_extended_params: bool,
    pub supports_tools: bool,
    pub supports_reasoning: bool,
    pub reasoning_efforts: Vec<String>,
    pub supports_temperature: bool,
    pub supports_vision: bool,
    pub web_search: WebSearchSupport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_api: Option<NativeApiFamily>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<AiModelPricing>,
}

/// The static OpenAI model table (`CHAT_MODEL_OPTIONS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatModelOption {
    pub id: &'static str,
    pub label: &'static str,
    pub supports_extended_params: bool,
    pub max_context_tokens: u64,
}

/// OpenAI models offered by the app, in picker order.
pub const CHAT_MODEL_OPTIONS: &[ChatModelOption] = &[
    ChatModelOption {
        id: "gpt-6-luna",
        label: "GPT-6 Luna",
        supports_extended_params: true,
        max_context_tokens: 1_050_000,
    },
    ChatModelOption {
        id: "gpt-6.1-sol",
        label: "GPT-6.1 Sol",
        supports_extended_params: true,
        max_context_tokens: 1_050_000,
    },
];

/// USD pricing per 1M tokens, including the cache-write rate the ledger needs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatModelPricing {
    pub input_per_million: f64,
    pub cached_input_per_million: f64,
    pub cache_write_per_million: f64,
    pub output_per_million: f64,
}

/// OpenAI cost table (`CHAT_MODEL_PRICING`), per 1M tokens in USD.
pub const CHAT_MODEL_PRICING: &[(&str, ChatModelPricing)] = &[
    (
        "gpt-6-luna",
        ChatModelPricing {
            input_per_million: 0.1,
            cached_input_per_million: 0.01,
            cache_write_per_million: 0.125,
            output_per_million: 0.5,
        },
    ),
    (
        "gpt-6.1-sol",
        ChatModelPricing {
            input_per_million: 2.0,
            cached_input_per_million: 0.1,
            cache_write_per_million: 2.5,
            output_per_million: 10.0,
        },
    ),
];

/// Looks up the OpenAI cost entry for a model id.
pub fn chat_model_pricing(model_id: &str) -> Option<ChatModelPricing> {
    CHAT_MODEL_PRICING
        .iter()
        .find(|(id, _)| *id == model_id)
        .map(|(_, pricing)| *pricing)
}

pub const DEFAULT_CHAT_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_OPENCODE_CHAT_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_CHAT_PROVIDER: ChatProviderId = ChatProviderId::Openai;
pub const DEFAULT_WEB_SEARCH_PROVIDER: WebSearchProviderId = WebSearchProviderId::Auto;
pub const DEFAULT_WEB_SEARCH_TIMEOUT_MS: u64 = 45_000;
pub const DEFAULT_REASONING_EFFORT: &str = "low";

/// Canonical effort levels, weakest to strongest.
pub const REASONING_EFFORT_ORDER: [&str; 7] =
    ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// Efforts offered for OpenAI models and when the catalog is unknown.
pub const REASONING_EFFORT_OPTIONS: [&str; 3] = ["low", "medium", "high"];

/// Display labels for the canonical effort levels.
pub const REASONING_EFFORT_LABELS: [(&str, &str); 7] = [
    ("none", "None"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
];

pub const CHAT_PROVIDERS: &[(ChatProviderId, &str)] = &[
    (ChatProviderId::Openai, "OpenAI"),
    (ChatProviderId::Opencode, "OpenCode"),
];

pub const WEB_SEARCH_PROVIDERS: &[WebSearchProviderId] = &[
    WebSearchProviderId::Auto,
    WebSearchProviderId::Searxng,
    WebSearchProviderId::Openai,
    WebSearchProviderId::Tavily,
    WebSearchProviderId::Exa,
    WebSearchProviderId::Native,
];

/// One row of the offline OpenCode catalog.
struct OpencodeModelSpec {
    id: &'static str,
    label: &'static str,
    max_context_tokens: u64,
    supports_extended_params: bool,
    reasoning_efforts: &'static [&'static str],
    supports_temperature: bool,
    supports_vision: bool,
    web_search: WebSearchSupport,
    native_api: NativeApiFamily,
    pricing: (f64, f64, f64),
}

/// `OPENCODE_MODEL_OPTIONS`, in source order. Every entry supports tools and
/// reasoning; the only differences are listed here.
const OPENCODE_MODEL_SPECS: &[OpencodeModelSpec] = &[
    OpencodeModelSpec {
        id: "gpt-6-luna",
        label: "GPT-6 Luna",
        max_context_tokens: 1_050_000,
        supports_extended_params: true,
        reasoning_efforts: &["none", "low", "medium", "high", "xhigh", "max"],
        supports_temperature: false,
        supports_vision: true,
        web_search: WebSearchSupport::Native,
        native_api: NativeApiFamily::Responses,
        pricing: (0.1, 0.01, 0.5),
    },
    OpencodeModelSpec {
        id: "gpt-6.1-sol",
        label: "GPT-6.1 Sol",
        max_context_tokens: 1_050_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "high"],
        supports_temperature: false,
        supports_vision: true,
        web_search: WebSearchSupport::Native,
        native_api: NativeApiFamily::Responses,
        pricing: (2.0, 0.1, 10.0),
    },
    OpencodeModelSpec {
        id: "deepseek-v4.1-flash",
        label: "DeepSeek V4.1 Flash",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "high", "max"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (0.3, 0.006, 1.2),
    },
    OpencodeModelSpec {
        id: "deepseek-v4-pro",
        label: "DeepSeek V4 Pro",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["high", "max"],
        supports_temperature: true,
        supports_vision: false,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (1.74, 0.145, 3.48),
    },
    OpencodeModelSpec {
        id: "glm-5.3",
        label: "GLM 5.3",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "high", "max"],
        supports_temperature: true,
        supports_vision: false,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (1.4, 0.26, 4.4),
    },
    OpencodeModelSpec {
        id: "glm-5.3-flash",
        label: "GLM 5.3 Flash",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "high", "max"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (0.15, 0.03, 0.5),
    },
    OpencodeModelSpec {
        id: "kimi-k3",
        label: "Kimi K3",
        max_context_tokens: 1_048_576,
        supports_extended_params: true,
        reasoning_efforts: &["max"],
        supports_temperature: false,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (3.0, 0.3, 15.0),
    },
    OpencodeModelSpec {
        id: "kimi-k2.7-code",
        label: "Kimi K2.7 Code",
        max_context_tokens: 262_144,
        supports_extended_params: false,
        reasoning_efforts: &[],
        supports_temperature: false,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (0.95, 0.19, 4.0),
    },
    OpencodeModelSpec {
        id: "claude-haiku-5-5",
        label: "Claude Haiku 5.5",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "high", "xhigh", "max"],
        supports_temperature: false,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::Messages,
        pricing: (0.1, 0.01, 0.5),
    },
    OpencodeModelSpec {
        id: "gemini-4-argon",
        label: "Gemini 4 Argon",
        max_context_tokens: 1_048_576,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "high"],
        supports_temperature: false,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::GenerateContent,
        pricing: (2.0, 0.1, 10.0),
    },
    OpencodeModelSpec {
        id: "minimax-m3",
        label: "MiniMax M3",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &[],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::Messages,
        pricing: (0.3, 0.06, 1.2),
    },
    OpencodeModelSpec {
        id: "qwen3.8-max",
        label: "Qwen3.8 Max",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "xhigh"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::Messages,
        pricing: (2.0, 0.25, 6.0),
    },
    OpencodeModelSpec {
        id: "qwen3.8-flash",
        label: "Qwen3.8 Flash",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "xhigh"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::Messages,
        pricing: (0.15, 0.016, 0.47),
    },
    OpencodeModelSpec {
        id: "grok-4.7",
        label: "Grok 4.7",
        max_context_tokens: 500_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "high", "xhigh"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Native,
        native_api: NativeApiFamily::Responses,
        pricing: (2.0, 0.5, 6.0),
    },
    OpencodeModelSpec {
        id: "hy4",
        label: "Hy4",
        max_context_tokens: 1_048_576,
        supports_extended_params: true,
        reasoning_efforts: &["none", "high"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (0.834, 0.042, 2.501),
    },
    OpencodeModelSpec {
        id: "step-5-preview",
        label: "Step 5 Preview",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "high"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (1.0, 0.1, 2.7),
    },
    OpencodeModelSpec {
        id: "mimo-v2.6-flash",
        label: "MiMo V2.6 Flash",
        max_context_tokens: 1_048_576,
        supports_extended_params: false,
        reasoning_efforts: &[],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (0.14, 0.0028, 0.28),
    },
    OpencodeModelSpec {
        id: "minimax-m3.1-flash",
        label: "MiniMax M3.1 Flash",
        max_context_tokens: 1_000_000,
        supports_extended_params: true,
        reasoning_efforts: &["low", "medium", "high", "xhigh", "max"],
        supports_temperature: true,
        supports_vision: true,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (0.15, 0.015, 0.6),
    },
    OpencodeModelSpec {
        id: "longcat-2.0",
        label: "LongCat 2.0",
        max_context_tokens: 1_000_000,
        supports_extended_params: false,
        reasoning_efforts: &[],
        supports_temperature: true,
        supports_vision: false,
        web_search: WebSearchSupport::Tool,
        native_api: NativeApiFamily::ChatCompletions,
        pricing: (0.3, 0.006, 1.2),
    },
];

fn build_opencode_catalog() -> Vec<AiModelOption> {
    OPENCODE_MODEL_SPECS
        .iter()
        .map(|spec| AiModelOption {
            provider: ChatProviderId::Opencode,
            id: spec.id.to_string(),
            label: spec.label.to_string(),
            max_context_tokens: spec.max_context_tokens,
            supports_extended_params: spec.supports_extended_params,
            supports_tools: true,
            supports_reasoning: true,
            reasoning_efforts: spec
                .reasoning_efforts
                .iter()
                .map(|effort| (*effort).to_string())
                .collect(),
            supports_temperature: spec.supports_temperature,
            supports_vision: spec.supports_vision,
            web_search: spec.web_search,
            native_api: Some(spec.native_api),
            pricing: Some(AiModelPricing {
                input_per_million: spec.pricing.0,
                cached_input_per_million: spec.pricing.1,
                output_per_million: spec.pricing.2,
            }),
        })
        .collect()
}

/// Offline/first-run fallback for the OpenCode model picker (19 models).
pub static OPENCODE_MODEL_OPTIONS: Lazy<Vec<AiModelOption>> = Lazy::new(build_opencode_catalog);

/// The OpenCode fallback catalog as a slice.
pub fn opencode_model_options() -> &'static [AiModelOption] {
    OPENCODE_MODEL_OPTIONS.as_slice()
}

fn openai_model_option(entry: &ChatModelOption) -> AiModelOption {
    AiModelOption {
        provider: ChatProviderId::Openai,
        id: entry.id.to_string(),
        label: entry.label.to_string(),
        max_context_tokens: entry.max_context_tokens,
        supports_extended_params: entry.supports_extended_params,
        supports_tools: true,
        supports_reasoning: entry.supports_extended_params,
        reasoning_efforts: if entry.supports_extended_params {
            REASONING_EFFORT_OPTIONS
                .iter()
                .map(|effort| (*effort).to_string())
                .collect()
        } else {
            Vec::new()
        },
        supports_temperature: model_supports_temperature(entry.id),
        supports_vision: true,
        web_search: if model_supports_web_search(entry.id) {
            WebSearchSupport::Native
        } else {
            WebSearchSupport::Disabled
        },
        native_api: Some(NativeApiFamily::Responses),
        pricing: None,
    }
}

/// The model list a provider picker shows, built the same way as
/// `getModelOptionsForProvider`.
pub fn model_options_for_provider(provider: ChatProviderId) -> Vec<AiModelOption> {
    match provider {
        ChatProviderId::Opencode => OPENCODE_MODEL_OPTIONS.clone(),
        ChatProviderId::Openai => CHAT_MODEL_OPTIONS.iter().map(openai_model_option).collect(),
    }
}

fn catalog_lookup(provider: ChatProviderId, model_id: &str) -> Option<AiModelOption> {
    match provider {
        ChatProviderId::Opencode => OPENCODE_MODEL_OPTIONS
            .iter()
            .find(|option| option.id == model_id)
            .cloned(),
        ChatProviderId::Openai => CHAT_MODEL_OPTIONS
            .iter()
            .find(|entry| entry.id == model_id)
            .map(openai_model_option),
    }
}

/// Resolves one model id inside a provider's catalog. When the id is not listed
/// there, the other catalog is tried so a model can still be labelled right
/// after a provider switch.
pub fn get_chat_model(provider: ChatProviderId, model_id: &str) -> Option<AiModelOption> {
    catalog_lookup(provider, model_id).or_else(|| catalog_lookup(provider.other(), model_id))
}

/// Resolves a model id across both catalogs (OpenAI first).
pub fn get_chat_model_any(model_id: &str) -> Option<AiModelOption> {
    catalog_lookup(ChatProviderId::Openai, model_id)
        .or_else(|| catalog_lookup(ChatProviderId::Opencode, model_id))
}

/// Static OpenAI capabilities for a model id.
pub fn get_model_capabilities(model_id: &str) -> Option<&'static ChatModelOption> {
    CHAT_MODEL_OPTIONS.iter().find(|entry| entry.id == model_id)
}

/// True when the model id is a known OpenAI model with extended params.
pub fn model_supports_extended_params(model_id: &str) -> bool {
    get_model_capabilities(model_id).is_some_and(|entry| entry.supports_extended_params)
}

// ---------------------------------------------------------------------------
// Reasoning effort
// ---------------------------------------------------------------------------

/// Rank of an effort token in [`REASONING_EFFORT_ORDER`]; unknown tokens sort
/// between `medium` and `high`, like the TypeScript helper.
pub fn reasoning_effort_rank(effort: &str) -> f64 {
    let normalized = effort.trim().to_ascii_lowercase();
    REASONING_EFFORT_ORDER
        .iter()
        .position(|value| *value == normalized)
        .map_or(3.5, |index| index as f64)
}

/// Picks the effort a model should actually receive.
///
/// Returns `None` when the model exposes no levels at all. An exact
/// (case-insensitive) match wins; otherwise the closest level is chosen and ties
/// prefer the stronger effort, so `medium` on `low|high` resolves to `high`.
pub fn resolve_reasoning_effort(requested: Option<&str>, supported: &[String]) -> Option<String> {
    if supported.is_empty() {
        return None;
    }
    let normalized = requested.map(|value| value.trim().to_ascii_lowercase());
    if let Some(requested) = normalized.as_deref().filter(|value| !value.is_empty()) {
        if let Some(exact) = supported
            .iter()
            .find(|item| item.trim().to_ascii_lowercase() == requested)
        {
            return Some(exact.clone());
        }
    }
    let target = reasoning_effort_rank(normalized.as_deref().unwrap_or(""));
    let mut best = supported.first()?;
    let mut best_distance = f64::INFINITY;
    for item in supported {
        let distance = (reasoning_effort_rank(item) - target).abs();
        let stronger_tie =
            distance == best_distance && reasoning_effort_rank(item) > reasoning_effort_rank(best);
        if distance < best_distance || stronger_tie {
            best = item;
            best_distance = distance;
        }
    }
    Some(best.clone())
}

/// The effort levels a model accepts; the static list when the model is
/// unknown, an empty list when it reports reasoning without levels.
pub fn get_reasoning_effort_options(option: Option<&AiModelOption>) -> Vec<String> {
    match option {
        None => REASONING_EFFORT_OPTIONS
            .iter()
            .map(|effort| (*effort).to_string())
            .collect(),
        Some(model) => model.reasoning_efforts.clone(),
    }
}

/// Display label for an effort token, title-casing unknown ones.
pub fn format_reasoning_effort(effort: &str) -> String {
    let normalized = effort.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return String::new();
    }
    if let Some((_, label)) = REASONING_EFFORT_LABELS
        .iter()
        .find(|(token, _)| *token == normalized.as_str())
    {
        return (*label).to_string();
    }
    let mut characters = normalized.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().collect::<String>() + characters.as_str(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Normalizers
// ---------------------------------------------------------------------------

/// Trims and lowercases an effort token when it matches
/// `^[a-z][a-z0-9_-]{0,15}$`; returns `''` otherwise.
pub fn normalize_reasoning_effort(value: Option<&str>) -> String {
    let Some(raw) = value else {
        return String::new();
    };
    let trimmed = raw.trim().to_ascii_lowercase();
    let mut characters = trimmed.chars();
    let valid_first = characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase());
    let valid_rest = characters
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-');
    if valid_first && valid_rest && trimmed.len() <= 16 {
        trimmed
    } else {
        String::new()
    }
}

const LEGACY_CHAT_MODEL_IDS: [(&str, &str); 2] = [
    ("gpt-5.6-luna", "gpt-6-luna"),
    ("gpt-5.6-terra", "gpt-6.1-sol"),
];

/// Trims a stored chat model id and migrates retired ids; empty input falls
/// back to [`DEFAULT_CHAT_MODEL`].
pub fn normalize_chat_model_id(model_id: Option<&str>) -> String {
    let Some(raw) = model_id else {
        return DEFAULT_CHAT_MODEL.to_string();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_CHAT_MODEL.to_string();
    }
    LEGACY_CHAT_MODEL_IDS
        .iter()
        .find(|(legacy, _)| *legacy == trimmed)
        .map_or_else(
            || trimmed.to_string(),
            |(_, current)| (*current).to_string(),
        )
}

/// `opencode` survives, everything else becomes `openai`.
pub fn normalize_chat_provider(value: Option<&str>) -> ChatProviderId {
    ChatProviderId::normalize(value)
}

/// `payg` survives, everything else becomes `go`.
pub fn normalize_opencode_plan(value: Option<&str>) -> OpenCodePlan {
    OpenCodePlan::normalize(value)
}

/// Enum-normalizes a web-search provider; unknown values fall back to `auto`.
pub fn normalize_web_search_provider(value: Option<&str>) -> WebSearchProviderId {
    WebSearchProviderId::normalize(value)
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

const REASONING_MODEL_PREFIXES: [&str; 5] = ["gpt-5", "gpt-6", "o1", "o3", "o4"];

/// True for model families that reject `temperature` and emit reasoning.
pub fn model_does_reasoning(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    REASONING_MODEL_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// Reasoning models reject `temperature`; everything else accepts it.
pub fn model_supports_temperature(model_id: &str) -> bool {
    !model_does_reasoning(model_id)
}

/// True when the model can search the web (reasoning families or `gpt-4o`).
pub fn model_supports_web_search(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    REASONING_MODEL_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || lower.starts_with("gpt-4o")
}

/// Catalog-aware reasoning check (falls back to the id prefixes).
pub fn model_does_reasoning_for(provider: ChatProviderId, model_id: &str) -> bool {
    get_chat_model(provider, model_id)
        .map(|option| option.supports_reasoning)
        .unwrap_or_else(|| model_does_reasoning(model_id))
}

/// Catalog-aware temperature check (falls back to the id prefixes).
pub fn model_supports_temperature_for(provider: ChatProviderId, model_id: &str) -> bool {
    get_chat_model(provider, model_id)
        .map(|option| option.supports_temperature)
        .unwrap_or_else(|| model_supports_temperature(model_id))
}

/// The model the next chat request uses, given the active provider.
pub fn active_chat_model(
    provider: ChatProviderId,
    chat_model: &str,
    opencode_chat_model: &str,
) -> String {
    match provider {
        ChatProviderId::Opencode => {
            if opencode_chat_model.is_empty() {
                DEFAULT_OPENCODE_CHAT_MODEL.to_string()
            } else {
                opencode_chat_model.to_string()
            }
        }
        ChatProviderId::Openai => {
            let model = if chat_model.is_empty() {
                DEFAULT_CHAT_MODEL
            } else {
                chat_model
            };
            model.to_string()
        }
    }
}

/// Strips the date suffix of a snapshot model id (`gpt-6-luna-2026-04-01` →
/// `gpt-6-luna`). Ported from `src/main/ai/modelCatalog.ts`.
pub fn base_model_id(model_id: &str) -> &str {
    let Some((prefix, day)) = model_id.rsplit_once('-') else {
        return model_id;
    };
    let Some((prefix, month)) = prefix.rsplit_once('-') else {
        return model_id;
    };
    let Some((base, year)) = prefix.rsplit_once('-') else {
        return model_id;
    };
    let is_date_part = |part: &str, length: usize| {
        part.len() == length && part.chars().all(|ch| ch.is_ascii_digit())
    };
    if is_date_part(year, 4) && is_date_part(month, 2) && is_date_part(day, 2) {
        base
    } else {
        model_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn opencode_catalog_matches_source_order_and_size() {
        let catalog = opencode_model_options();
        assert_eq!(catalog.len(), 19);
        assert_eq!(catalog[0].id, "gpt-6-luna");
        assert_eq!(catalog[7].id, "kimi-k2.7-code");
        assert_eq!(catalog[18].id, "longcat-2.0");
        assert!(catalog
            .iter()
            .all(|model| model.provider == ChatProviderId::Opencode));
        assert!(catalog.iter().all(|model| model.supports_tools));
        assert!(catalog.iter().all(|model| model.supports_reasoning));
        assert!(catalog.iter().all(|model| model.pricing.is_some()));
    }

    #[test]
    fn opencode_catalog_keeps_exact_capabilities() {
        let catalog = opencode_model_options();
        let luna = &catalog[0];
        assert_eq!(luna.max_context_tokens, 1_050_000);
        assert_eq!(
            luna.reasoning_efforts,
            vec!["none", "low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        );
        assert!(!luna.supports_temperature);
        assert_eq!(luna.web_search, WebSearchSupport::Native);
        assert_eq!(luna.native_api, Some(NativeApiFamily::Responses));
        let pricing = luna.pricing.expect("priced model");
        assert_close(pricing.input_per_million, 0.1);
        assert_close(pricing.cached_input_per_million, 0.01);
        assert_close(pricing.output_per_million, 0.5);

        let kimi_code = &catalog[7];
        assert_eq!(kimi_code.max_context_tokens, 262_144);
        assert!(!kimi_code.supports_extended_params);
        assert!(kimi_code.reasoning_efforts.is_empty());
        assert!(kimi_code.supports_reasoning);

        let minimax = &catalog[10];
        assert!(minimax.supports_extended_params);
        assert!(minimax.reasoning_efforts.is_empty());
        assert_eq!(minimax.native_api, Some(NativeApiFamily::Messages));

        let longcat = &catalog[18];
        assert!(!longcat.supports_extended_params);
        assert!(!longcat.supports_vision);
        assert_close(
            longcat.pricing.expect("priced model").output_per_million,
            1.2,
        );
    }

    #[test]
    fn chat_catalog_exposes_the_two_openai_models() {
        assert_eq!(CHAT_MODEL_OPTIONS.len(), 2);
        assert_eq!(CHAT_MODEL_OPTIONS[0].id, "gpt-6-luna");
        assert_eq!(CHAT_MODEL_OPTIONS[0].label, "GPT-6 Luna");
        assert_eq!(CHAT_MODEL_OPTIONS[1].id, "gpt-6.1-sol");
        assert_eq!(CHAT_MODEL_OPTIONS[1].label, "GPT-6.1 Sol");
        assert!(CHAT_MODEL_OPTIONS
            .iter()
            .all(|entry| entry.supports_extended_params && entry.max_context_tokens == 1_050_000));
        assert!(model_supports_extended_params("gpt-6-luna"));
        assert!(!model_supports_extended_params("gpt-4o-mini"));
    }

    #[test]
    fn model_options_for_provider_derives_openai_capabilities() {
        let opencode = model_options_for_provider(ChatProviderId::Opencode);
        assert_eq!(opencode.len(), 19);
        let openai = model_options_for_provider(ChatProviderId::Openai);
        assert_eq!(openai.len(), 2);
        let luna = &openai[0];
        assert_eq!(luna.provider, ChatProviderId::Openai);
        assert!(luna.supports_reasoning);
        assert!(!luna.supports_temperature);
        assert_eq!(luna.web_search, WebSearchSupport::Native);
        assert_eq!(luna.native_api, Some(NativeApiFamily::Responses));
        assert_eq!(luna.reasoning_efforts, vec!["low", "medium", "high"]);
        assert!(luna.pricing.is_none());
    }

    #[test]
    fn chat_model_pricing_matches_the_cost_table() {
        let luna = chat_model_pricing("gpt-6-luna").expect("priced");
        assert_close(luna.input_per_million, 0.1);
        assert_close(luna.cached_input_per_million, 0.01);
        assert_close(luna.cache_write_per_million, 0.125);
        assert_close(luna.output_per_million, 0.5);
        let sol = chat_model_pricing("gpt-6.1-sol").expect("priced");
        assert_close(sol.cache_write_per_million, 2.5);
        assert_close(sol.output_per_million, 10.0);
        assert!(chat_model_pricing("gpt-4o").is_none());
    }

    #[test]
    fn reasoning_effort_rank_orders_known_tokens_and_buckets_unknown_ones() {
        assert_close(reasoning_effort_rank("none"), 0.0);
        assert_close(reasoning_effort_rank("low"), 2.0);
        assert_close(reasoning_effort_rank("max"), 6.0);
        assert_close(reasoning_effort_rank(" HIGH "), 4.0);
        assert_close(reasoning_effort_rank("weird"), 3.5);
    }

    #[test]
    fn resolve_reasoning_effort_prefers_exact_matches() {
        let supported = vec!["low".to_string(), "medium".to_string(), "high".to_string()];
        assert_eq!(
            resolve_reasoning_effort(Some("medium"), &supported),
            Some("medium".to_string())
        );
        assert_eq!(
            resolve_reasoning_effort(Some(" HIGH "), &supported),
            Some("high".to_string())
        );
    }

    #[test]
    fn resolve_reasoning_effort_breaks_ties_towards_the_stronger_level() {
        let low_high = vec!["low".to_string(), "high".to_string()];
        assert_eq!(
            resolve_reasoning_effort(Some("medium"), &low_high),
            Some("high".to_string())
        );
        // Unknown requested effort ranks 3.5: `medium` and `high` tie, `high` wins.
        assert_eq!(
            resolve_reasoning_effort(
                Some("turbo"),
                &["low".to_string(), "medium".to_string(), "high".to_string()]
            ),
            Some("high".to_string())
        );
        // No request at all also lands between medium and high.
        assert_eq!(
            resolve_reasoning_effort(
                None,
                &["low".to_string(), "medium".to_string(), "high".to_string()]
            ),
            Some("high".to_string())
        );
        let sparse = vec!["none".to_string(), "low".to_string(), "max".to_string()];
        assert_eq!(
            resolve_reasoning_effort(Some("medium"), &sparse),
            Some("low".to_string())
        );
        assert_eq!(
            resolve_reasoning_effort(Some("xhigh"), &sparse),
            Some("max".to_string())
        );
    }

    #[test]
    fn resolve_reasoning_effort_needs_a_supported_list() {
        assert_eq!(resolve_reasoning_effort(Some("high"), &[]), None);
        assert_eq!(
            resolve_reasoning_effort(Some("high"), &["max".to_string()]),
            Some("max".to_string())
        );
    }

    #[test]
    fn reasoning_effort_options_follow_the_model() {
        let catalog = opencode_model_options();
        assert_eq!(
            get_reasoning_effort_options(Some(&catalog[7])),
            Vec::<String>::new()
        );
        assert_eq!(
            get_reasoning_effort_options(None),
            vec!["low", "medium", "high"]
        );
        assert_eq!(format_reasoning_effort("xhigh"), "Extra high");
        assert_eq!(format_reasoning_effort("turbo"), "Turbo");
        assert_eq!(format_reasoning_effort("  "), "");
    }

    #[test]
    fn normalize_reasoning_effort_tokens() {
        assert_eq!(normalize_reasoning_effort(Some(" HIGH ")), "high");
        assert_eq!(normalize_reasoning_effort(Some("max")), "max");
        assert_eq!(normalize_reasoning_effort(Some("bad value")), "");
        assert_eq!(normalize_reasoning_effort(Some("9lives")), "");
        assert_eq!(normalize_reasoning_effort(Some("")), "");
        assert_eq!(normalize_reasoning_effort(None), "");
        assert_eq!(normalize_reasoning_effort(Some(&"a".repeat(17))), "");
    }

    #[test]
    fn normalize_chat_model_id_migrates_legacy_ids() {
        assert_eq!(normalize_chat_model_id(None), DEFAULT_CHAT_MODEL);
        assert_eq!(normalize_chat_model_id(Some("")), DEFAULT_CHAT_MODEL);
        assert_eq!(normalize_chat_model_id(Some("   ")), DEFAULT_CHAT_MODEL);
        assert_eq!(
            normalize_chat_model_id(Some(" gpt-5.6-luna ")),
            "gpt-6-luna"
        );
        assert_eq!(
            normalize_chat_model_id(Some("gpt-5.6-terra")),
            "gpt-6.1-sol"
        );
        assert_eq!(normalize_chat_model_id(Some("gpt-6.1-sol")), "gpt-6.1-sol");
        assert_eq!(
            normalize_chat_model_id(Some("custom-model")),
            "custom-model"
        );
    }

    #[test]
    fn provider_normalization() {
        assert_eq!(
            normalize_chat_provider(Some("opencode")),
            ChatProviderId::Opencode
        );
        assert_eq!(
            normalize_chat_provider(Some("OpenCode")),
            ChatProviderId::Openai
        );
        assert_eq!(normalize_chat_provider(None), ChatProviderId::Openai);
        assert_eq!(normalize_opencode_plan(Some("payg")), OpenCodePlan::Payg);
        assert_eq!(normalize_opencode_plan(Some("PRO")), OpenCodePlan::Go);
        assert_eq!(
            normalize_web_search_provider(Some("searxng")),
            WebSearchProviderId::Searxng
        );
        assert_eq!(
            normalize_web_search_provider(Some("bogus")),
            WebSearchProviderId::Auto
        );
    }

    #[test]
    fn capability_prefixes_match_the_typescript_helpers() {
        assert!(model_does_reasoning("gpt-6-luna"));
        assert!(model_does_reasoning("o3-mini"));
        assert!(model_does_reasoning("GPT-5"));
        assert!(!model_does_reasoning("gpt-4o-mini"));
        assert!(!model_supports_temperature("gpt-6-luna"));
        assert!(model_supports_temperature("deepseek-v4-pro"));
        assert!(model_supports_web_search("gpt-6-luna"));
        assert!(model_supports_web_search("gpt-4o"));
        assert!(!model_supports_web_search("gpt-3.5-turbo"));
    }

    #[test]
    fn catalog_aware_capabilities() {
        assert!(model_does_reasoning_for(
            ChatProviderId::Opencode,
            "glm-5.3"
        ));
        assert!(model_supports_temperature_for(
            ChatProviderId::Opencode,
            "glm-5.3"
        ));
        assert!(!model_supports_temperature_for(
            ChatProviderId::Opencode,
            "gpt-6-luna"
        ));
        assert!(model_supports_temperature_for(
            ChatProviderId::Openai,
            "gpt-4o-mini"
        ));
    }

    #[test]
    fn get_chat_model_resolves_both_catalogs() {
        let opencode = get_chat_model(ChatProviderId::Opencode, "gpt-6.1-sol").expect("listed");
        assert_eq!(opencode.provider, ChatProviderId::Opencode);
        assert_close(opencode.pricing.expect("priced").output_per_million, 10.0);

        let openai = get_chat_model(ChatProviderId::Openai, "gpt-6-luna").expect("listed");
        assert_eq!(openai.provider, ChatProviderId::Openai);
        assert_eq!(openai.native_api, Some(NativeApiFamily::Responses));

        assert!(get_chat_model(ChatProviderId::Opencode, "nope").is_none());
        assert_eq!(
            get_chat_model_any("glm-5.3").map(|model| model.label),
            Some("GLM 5.3".to_string())
        );
    }

    #[test]
    fn active_chat_model_follows_the_provider() {
        assert_eq!(
            active_chat_model(ChatProviderId::Openai, "", "glm-5.3"),
            "gpt-6-luna"
        );
        assert_eq!(
            active_chat_model(ChatProviderId::Openai, "gpt-6.1-sol", "glm-5.3"),
            "gpt-6.1-sol"
        );
        assert_eq!(
            active_chat_model(ChatProviderId::Opencode, "gpt-6.1-sol", ""),
            "gpt-6-luna"
        );
        assert_eq!(
            active_chat_model(ChatProviderId::Opencode, "gpt-6.1-sol", "glm-5.3"),
            "glm-5.3"
        );
    }

    #[test]
    fn snapshot_ids_are_undated() {
        assert_eq!(base_model_id("gpt-6-luna-2026-04-01"), "gpt-6-luna");
        assert_eq!(base_model_id("gpt-6-luna"), "gpt-6-luna");
        assert_eq!(base_model_id("o3-mini-2026-01-31"), "o3-mini");
        assert_eq!(base_model_id("deepseek-v4.1-flash"), "deepseek-v4.1-flash");
    }

    #[test]
    fn web_search_support_serializes_like_the_typescript_union() {
        assert_eq!(
            serde_json::to_value(WebSearchSupport::Native).expect("serializes"),
            serde_json::json!("native")
        );
        assert_eq!(
            serde_json::to_value(WebSearchSupport::Tool).expect("serializes"),
            serde_json::json!("tool")
        );
        assert_eq!(
            serde_json::to_value(WebSearchSupport::Disabled).expect("serializes"),
            serde_json::json!(false)
        );
        assert_eq!(
            serde_json::from_value::<WebSearchSupport>(serde_json::json!(false))
                .expect("deserializes"),
            WebSearchSupport::Disabled
        );
        assert_eq!(
            serde_json::from_value::<WebSearchSupport>(serde_json::json!("tool"))
                .expect("deserializes"),
            WebSearchSupport::Tool
        );
        assert!(!WebSearchSupport::Disabled.is_enabled());
        assert_eq!(WebSearchSupport::Native.as_str(), Some("native"));
    }

    #[test]
    fn fallback_provider_round_trips() {
        assert_eq!(
            serde_json::to_value(WebSearchFallbackProvider::None).expect("serializes"),
            serde_json::json!("none")
        );
        assert_eq!(
            WebSearchFallbackProvider::from_provider(WebSearchProviderId::Tavily),
            WebSearchFallbackProvider::Tavily
        );
        assert_eq!(
            WebSearchFallbackProvider::Tavily.provider(),
            Some(WebSearchProviderId::Tavily)
        );
        assert_eq!(WebSearchFallbackProvider::None.provider(), None);
        assert_eq!(
            serde_json::to_value(NativeApiFamily::ChatCompletions).expect("serializes"),
            serde_json::json!("chat-completions")
        );
    }
}
