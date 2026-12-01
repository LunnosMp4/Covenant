//! OpenCode model catalog.
//!
//! Fetches `GET https://opencode.ai/{inference/go|inference}/v1/models`, maps
//! each raw model to [`AiModelOption`] exactly like `mapModel` in
//! `src/main/ai/modelCatalog.ts`, and keeps a 1-hour cache keyed by
//! `"{plan}:{proxy}"`. Any failure returns the static core catalog so the model
//! picker stays usable offline.

use covenant_core::models::{
    model_options_for_provider, opencode_model_options, AiModelOption, AiModelPricing,
    ChatProviderId, NativeApiFamily, OpenCodePlan, WebSearchSupport,
};
use serde_json::Value;

use crate::provider::opencode_models_url;
use crate::transport::{HttpRequest, HttpTransport};

/// Catalog cache lifetime (`1 h`).
pub const MODEL_CATALOG_TTL_MS: i64 = 60 * 60 * 1000;
/// Catalog fetch timeout.
pub const MODEL_CATALOG_TIMEOUT_MS: u64 = 12_000;
/// Context fallback when the catalog omits `limit.context`.
pub const DEFAULT_MODEL_CONTEXT: u64 = 1_000_000;

fn read_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(boolean)) => *boolean,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
    }
}

fn native_api(raw: &Value) -> Option<NativeApiFamily> {
    let api = raw.get("api")?;
    if is_truthy(api.get("responses")) {
        return Some(NativeApiFamily::Responses);
    }
    if is_truthy(api.get("chat-completions")) {
        return Some(NativeApiFamily::ChatCompletions);
    }
    if is_truthy(api.get("messages")) {
        return Some(NativeApiFamily::Messages);
    }
    if is_truthy(api.get("generate-content")) {
        return Some(NativeApiFamily::GenerateContent);
    }
    None
}

fn map_model(raw: &Value) -> Option<AiModelOption> {
    let id = raw
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();

    if let Some(model_type) = raw.get("type") {
        if model_type.as_str() != Some("chat") {
            return None;
        }
    }

    let text_cost = raw.get("cost").and_then(|cost| cost.get("text"));
    let input_cost = text_cost.and_then(|cost| cost.get("input"));
    let output_cost = text_cost.and_then(|cost| cost.get("output"));
    let input_price = read_number(input_cost.and_then(|cost| cost.get("price"))).unwrap_or(0.0);
    let output_price = read_number(output_cost.and_then(|cost| cost.get("price"))).unwrap_or(0.0);
    // Free models are hidden: they may 403 outside OpenCode and skew limits.
    if input_price == 0.0 && output_price == 0.0 {
        return None;
    }
    let cached_price = read_number(
        input_cost
            .and_then(|cost| cost.get("cache"))
            .and_then(|cache| cache.get("read")),
    )
    .unwrap_or(0.0);

    let capabilities = raw.get("capabilities");
    let tools = capabilities.and_then(|value| value.get("tools"));
    let reasoning = capabilities.and_then(|value| value.get("reasoning"));
    let supports_tools = tools
        .and_then(|value| value.get("supported"))
        .and_then(Value::as_bool)
        != Some(false);
    let supports_reasoning = reasoning
        .and_then(|value| value.get("supported"))
        .and_then(Value::as_bool)
        == Some(true);
    let supports_temperature = capabilities
        .and_then(|value| value.get("temperature"))
        .and_then(Value::as_bool)
        != Some(false);

    let input_modalities: Vec<&str> = raw
        .get("modalities")
        .and_then(|value| value.get("input"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let supports_vision = input_modalities
        .iter()
        .any(|modality| modality.starts_with("image/"));

    let native_responses = raw
        .get("api")
        .and_then(|api| api.get("responses"))
        .and_then(|responses| responses.get("capabilities"))
        .and_then(|capabilities| capabilities.get("tools"))
        .and_then(|tools| tools.get("search"))
        .and_then(Value::as_bool)
        == Some(true);

    let web_search = if native_responses {
        WebSearchSupport::Native
    } else if !supports_tools {
        WebSearchSupport::Disabled
    } else {
        WebSearchSupport::Tool
    };

    let reasoning_efforts: Vec<String> = reasoning
        .and_then(|value| value.get("effort"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let max_context_tokens = read_number(raw.get("limit").and_then(|limit| limit.get("context")))
        .filter(|value| *value >= 0.0)
        .map(|value| value as u64)
        .unwrap_or(DEFAULT_MODEL_CONTEXT);

    let label = raw
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&id)
        .to_string();

    Some(AiModelOption {
        provider: ChatProviderId::Opencode,
        id,
        label,
        max_context_tokens,
        supports_extended_params: supports_reasoning,
        supports_tools,
        supports_reasoning,
        reasoning_efforts,
        supports_temperature,
        supports_vision,
        web_search,
        native_api: native_api(raw),
        pricing: Some(AiModelPricing {
            input_per_million: input_price,
            cached_input_per_million: cached_price,
            output_per_million: output_price,
        }),
    })
}

/// Parses `{ data: [raw model] }` and sorts by label (the picker order).
pub fn parse_model_catalog(payload: &Value) -> Vec<AiModelOption> {
    let mut models: Vec<AiModelOption> = payload
        .get("data")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(map_model).collect())
        .unwrap_or_default();
    models.sort_by(|left, right| {
        left.label
            .to_lowercase()
            .cmp(&right.label.to_lowercase())
            .then_with(|| left.label.cmp(&right.label))
    });
    models
}

/// Static fallback used when the network/catalog fails.
pub fn static_model_catalog() -> Vec<AiModelOption> {
    opencode_model_options().to_vec()
}

/// OpenAI's static picker list (`CHAT_MODEL_OPTIONS`).
pub fn openai_model_catalog() -> Vec<AiModelOption> {
    model_options_for_provider(ChatProviderId::Openai)
}

#[derive(Debug, Clone, PartialEq)]
struct CatalogEntry {
    key: String,
    fetched_at: i64,
    models: Vec<AiModelOption>,
}

/// One-entry cache keyed by `"{plan}:{proxyUrl}"`.
#[derive(Debug, Default)]
pub struct ModelCatalogCache {
    entry: Option<CatalogEntry>,
}

impl ModelCatalogCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cached models for this key when the entry is younger than the TTL.
    pub fn get(&self, key: &str, now_ms: i64) -> Option<&[AiModelOption]> {
        let entry = self.entry.as_ref()?;
        if entry.key == key && now_ms.saturating_sub(entry.fetched_at) < MODEL_CATALOG_TTL_MS {
            Some(&entry.models)
        } else {
            None
        }
    }

    pub fn store(&mut self, key: impl Into<String>, models: Vec<AiModelOption>, now_ms: i64) {
        self.entry = Some(CatalogEntry {
            key: key.into(),
            fetched_at: now_ms,
            models,
        });
    }

    pub fn clear(&mut self) {
        self.entry = None;
    }

    pub fn fetched_at(&self) -> Option<i64> {
        self.entry.as_ref().map(|entry| entry.fetched_at)
    }

    pub fn cached_model(&self, model_id: &str) -> Option<AiModelOption> {
        self.entry
            .as_ref()?
            .models
            .iter()
            .find(|model| model.id == model_id)
            .cloned()
    }
}

/// Fetches and parses the live catalog. Any failure (transport, non-2xx,
/// invalid JSON, empty list) returns the static fallback.
pub async fn fetch_model_catalog(
    transport: &dyn HttpTransport,
    plan: OpenCodePlan,
    api_key: Option<&str>,
    user_agent: &str,
) -> Vec<AiModelOption> {
    let mut request = HttpRequest::get(opencode_models_url(plan))
        .with_header("Accept", "application/json")
        .with_header("User-Agent", user_agent)
        .with_timeout_ms(Some(MODEL_CATALOG_TIMEOUT_MS));
    if let Some(api_key) = api_key.map(str::trim).filter(|value| !value.is_empty()) {
        request = request.with_header("Authorization", format!("Bearer {api_key}"));
    }

    let response = match transport.send(request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, "OpenCode model catalog request failed");
            return static_model_catalog();
        }
    };
    if !response.is_success() {
        return static_model_catalog();
    }
    let Some(payload) = response.json_value() else {
        return static_model_catalog();
    };
    let models = parse_model_catalog(&payload);
    if models.is_empty() {
        static_model_catalog()
    } else {
        models
    }
}

/// Options for [`list_models`].
#[derive(Debug, Clone)]
pub struct ListModelsOptions<'a> {
    pub plan: OpenCodePlan,
    pub cache_key: &'a str,
    pub api_key: Option<&'a str>,
    pub user_agent: &'a str,
    pub now_ms: i64,
    pub force: bool,
}

/// Cache-first catalog listing. The fallback list is cached too, matching the
/// Electron cache (it keeps the UI responsive for another hour after a failure).
pub async fn list_models(
    transport: &dyn HttpTransport,
    cache: &mut ModelCatalogCache,
    options: ListModelsOptions<'_>,
) -> Vec<AiModelOption> {
    if !options.force {
        if let Some(models) = cache.get(options.cache_key, options.now_ms) {
            return models.to_vec();
        }
    }
    let models =
        fetch_model_catalog(transport, options.plan, options.api_key, options.user_agent).await;
    cache.store(options.cache_key, models.clone(), options.now_ms);
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::MockTransport;
    use serde_json::json;

    fn raw_model(id: &str) -> Value {
        json!({
            "id": id,
            "name": "Model Z",
            "type": "chat",
            "cost": { "text": {
                "input": { "price": 1.5, "cache": { "read": 0.15 } },
                "output": { "price": 3.0 }
            } },
            "capabilities": {
                "tools": { "supported": true },
                "reasoning": { "supported": true, "effort": ["low", "high"] },
                "temperature": false
            },
            "modalities": { "input": ["text", "image/png"] },
            "limit": { "context": 123_456 },
            "api": {
                "responses": { "capabilities": { "tools": { "search": true } } },
                "chat-completions": {}
            }
        })
    }

    #[test]
    fn maps_every_documented_field() {
        let models = parse_model_catalog(&json!({ "data": [raw_model("model-z")] }));
        assert_eq!(models.len(), 1);
        let model = &models[0];
        assert_eq!(model.provider, ChatProviderId::Opencode);
        assert_eq!(model.id, "model-z");
        assert_eq!(model.label, "Model Z");
        assert_eq!(model.max_context_tokens, 123_456);
        assert!(model.supports_extended_params);
        assert!(model.supports_tools);
        assert!(model.supports_reasoning);
        assert_eq!(model.reasoning_efforts, vec!["low", "high"]);
        assert!(!model.supports_temperature);
        assert!(model.supports_vision);
        assert_eq!(model.web_search, WebSearchSupport::Native);
        assert_eq!(model.native_api, Some(NativeApiFamily::Responses));
        let pricing = model.pricing.expect("priced");
        assert_eq!(pricing.input_per_million, 1.5);
        assert_eq!(pricing.cached_input_per_million, 0.15);
        assert_eq!(pricing.output_per_million, 3.0);
    }

    #[test]
    fn drops_non_chat_and_free_models() {
        let mut image = raw_model("image-model");
        image["type"] = json!("image");
        let mut free = raw_model("free-model");
        free["cost"]["text"]["input"]["price"] = json!(0);
        free["cost"]["text"]["output"]["price"] = json!(0);
        let models = parse_model_catalog(&json!({
            "data": [image, free, raw_model("kept")]
        }));
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "kept");
    }

    #[test]
    fn falls_back_to_default_context_and_tool_search() {
        let raw = json!({
            "id": "basic",
            "cost": { "text": { "input": { "price": 1 }, "output": { "price": 2 } } },
            "capabilities": { "tools": { "supported": true } }
        });
        let models = parse_model_catalog(&json!({ "data": [raw] }));
        let model = &models[0];
        assert_eq!(model.max_context_tokens, DEFAULT_MODEL_CONTEXT);
        assert_eq!(model.web_search, WebSearchSupport::Tool);
        assert_eq!(model.native_api, None);
        assert!(model.reasoning_efforts.is_empty());
        assert!(model.supports_temperature);
        assert!(!model.supports_vision);
        assert_eq!(model.label, "basic");
    }

    #[test]
    fn models_without_tools_disable_web_search() {
        let raw = json!({
            "id": "no-tools",
            "cost": { "text": { "input": { "price": 1 }, "output": { "price": 2 } } },
            "capabilities": { "tools": { "supported": false } }
        });
        let models = parse_model_catalog(&json!({ "data": [raw] }));
        assert_eq!(models[0].web_search, WebSearchSupport::Disabled);
        assert!(!models[0].supports_tools);
    }

    #[test]
    fn sorts_models_by_label() {
        let mut zeta = raw_model("zeta");
        zeta["name"] = json!("Zeta");
        let mut alpha = raw_model("alpha");
        alpha["name"] = json!("alpha");
        let models = parse_model_catalog(&json!({ "data": [zeta, alpha] }));
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "zeta"]
        );
    }

    #[test]
    fn cache_respects_the_ttl_and_key() {
        let mut cache = ModelCatalogCache::new();
        let fallback = static_model_catalog();
        cache.store("go:", fallback.clone(), 1_000);
        assert_eq!(
            cache
                .get("go:", 1_000 + MODEL_CATALOG_TTL_MS - 1)
                .map(<[AiModelOption]>::len),
            Some(fallback.len())
        );
        assert!(cache.get("go:", 1_000 + MODEL_CATALOG_TTL_MS).is_none());
        assert!(cache.get("payg:", 1_000).is_none());
        assert!(cache.cached_model("gpt-6.1-sol").is_some());
        cache.clear();
        assert!(cache.get("go:", 1_000).is_none());
    }

    #[tokio::test]
    async fn fetch_parses_the_live_catalog_and_sends_auth() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({ "data": [raw_model("live-model")] }));
        let models =
            fetch_model_catalog(&transport, OpenCodePlan::Go, Some("go-key"), "Covenant/1.0").await;
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "live-model");
        let request = transport.last_request().expect("request");
        assert_eq!(request.url, "https://opencode.ai/inference/go/v1/models");
        assert_eq!(request.header("Authorization"), Some("Bearer go-key"));
        assert_eq!(request.header("User-Agent"), Some("Covenant/1.0"));
        assert_eq!(request.timeout_ms, Some(MODEL_CATALOG_TIMEOUT_MS));
    }

    #[tokio::test]
    async fn fetch_falls_back_on_errors_empty_catalogs_and_timeouts() {
        let transport = MockTransport::new();
        transport.enqueue_text(500, "nope");
        let models =
            fetch_model_catalog(&transport, OpenCodePlan::Payg, None, "Covenant/1.0").await;
        assert_eq!(models.len(), opencode_model_options().len());
        assert_eq!(
            transport.last_request().map(|request| request.url),
            Some("https://opencode.ai/inference/v1/models".to_string())
        );

        let transport = MockTransport::new();
        transport.enqueue_json(&json!({ "data": [] }));
        let models = fetch_model_catalog(&transport, OpenCodePlan::Go, None, "Covenant/1.0").await;
        assert_eq!(models.len(), opencode_model_options().len());

        let transport = MockTransport::new();
        let models = fetch_model_catalog(&transport, OpenCodePlan::Go, None, "Covenant/1.0").await;
        assert_eq!(models.len(), opencode_model_options().len());
    }

    #[tokio::test]
    async fn list_models_caches_and_force_refreshes() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({ "data": [raw_model("first")] }));
        transport.enqueue_json(&json!({ "data": [raw_model("second")] }));
        let mut cache = ModelCatalogCache::new();

        let first = list_models(
            &transport,
            &mut cache,
            ListModelsOptions {
                plan: OpenCodePlan::Go,
                cache_key: "go:",
                api_key: None,
                user_agent: "Covenant/1.0",
                now_ms: 1_000,
                force: false,
            },
        )
        .await;
        assert_eq!(first[0].id, "first");

        let cached = list_models(
            &transport,
            &mut cache,
            ListModelsOptions {
                plan: OpenCodePlan::Go,
                cache_key: "go:",
                api_key: None,
                user_agent: "Covenant/1.0",
                now_ms: 2_000,
                force: false,
            },
        )
        .await;
        assert_eq!(cached[0].id, "first");
        assert_eq!(transport.request_count(), 1);

        let refreshed = list_models(
            &transport,
            &mut cache,
            ListModelsOptions {
                plan: OpenCodePlan::Go,
                cache_key: "go:",
                api_key: None,
                user_agent: "Covenant/1.0",
                now_ms: 3_000,
                force: true,
            },
        )
        .await;
        assert_eq!(refreshed[0].id, "second");
        assert_eq!(transport.request_count(), 2);
    }

    #[test]
    fn openai_catalog_is_the_static_core_list() {
        let models = openai_model_catalog();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-6-luna");
        assert!(models
            .iter()
            .all(|model| model.provider == ChatProviderId::Openai));
    }
}
