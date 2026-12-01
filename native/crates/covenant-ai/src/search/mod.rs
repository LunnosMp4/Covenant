//! Web search: provider resolution, the auto fallback chain, per-provider
//! request builders/parsers and result formatting.
//!
//! Ported from `src/shared/ai/webSearch.ts`, `src/main/ai/webSearch.ts` and
//! `src/main/ai/search/*`. Network I/O goes through
//! [`crate::transport::HttpTransport`]; every adapter's request and response
//! parsing is a pure function so the suite stays offline.

pub mod exa;
pub mod openai;
pub mod searxng;
pub mod tavily;

use std::sync::Arc;
use std::time::Duration;

use covenant_core::config::AppConfig;
use covenant_core::models::{
    AiModelOption, ChatProviderId, WebSearchProviderId, DEFAULT_WEB_SEARCH_TIMEOUT_MS,
};
use serde_json::Value;

use crate::provider::OPENAI_API_BASE;
use crate::transport::{HttpRequest, HttpTransport};

/// User-Agent used by every search adapter.
pub const SEARCH_USER_AGENT: &str = "Covenant/1.0";
/// Fallback timeout when the config has no `webSearchTimeoutMs`.
pub const SEARCH_TIMEOUT_FALLBACK_MS: u64 = 15_000;
/// Results kept from any provider payload.
pub const MAX_SEARCH_RESULTS: usize = 8;
/// Snippet length in the formatted tool result.
pub const MAX_SNIPPET_CHARS: usize = 500;

/// Label for a resolved provider.
pub const fn provider_label(provider: WebSearchProviderId) -> &'static str {
    match provider {
        WebSearchProviderId::Auto => "Auto",
        WebSearchProviderId::Searxng => "SearXNG",
        WebSearchProviderId::Tavily => "Tavily",
        WebSearchProviderId::Exa => "Exa",
        WebSearchProviderId::Native => "OpenCode native",
        WebSearchProviderId::Openai => "OpenAI",
    }
}

/// Error raised by a search adapter. The message is already user-actionable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SearchError {
    message: String,
}

impl SearchError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

/// One normalized search hit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub published_at: Option<String>,
}

/// What the chat tool receives back.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebSearchResult {
    pub text: String,
    pub sources: Vec<SearchResult>,
}

/// Non-secret search configuration plus the decrypted per-provider secrets.
#[derive(Clone)]
pub struct SearchConfig {
    pub provider: WebSearchProviderId,
    pub chat_provider: ChatProviderId,
    pub searxng_url: Option<String>,
    pub searxng_auth_type: String,
    pub searxng_username: String,
    pub searxng_password: Option<String>,
    pub tavily_api_key: Option<String>,
    pub exa_api_key: Option<String>,
    pub openai_api_key: Option<String>,
    pub openai_base_url: String,
    /// `none`, `auto` or a provider id.
    pub fallback_provider: String,
    pub timeout_ms: u64,
    pub user_agent: String,
}

impl std::fmt::Debug for SearchConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SearchConfig")
            .field("provider", &self.provider)
            .field("chat_provider", &self.chat_provider)
            .field("searxng_url", &self.searxng_url)
            .field("searxng_auth_type", &self.searxng_auth_type)
            .field("fallback_provider", &self.fallback_provider)
            .field("timeout_ms", &self.timeout_ms)
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

/// Secrets sourced from the encrypted credential store.
#[derive(Debug, Clone, Default)]
pub struct SearchSecrets {
    pub searxng: Option<String>,
    pub tavily: Option<String>,
    pub exa: Option<String>,
    pub openai: Option<String>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Openai,
            searxng_url: None,
            searxng_auth_type: "none".into(),
            searxng_username: String::new(),
            searxng_password: None,
            tavily_api_key: None,
            exa_api_key: None,
            openai_api_key: None,
            openai_base_url: OPENAI_API_BASE.to_string(),
            fallback_provider: "none".into(),
            timeout_ms: DEFAULT_WEB_SEARCH_TIMEOUT_MS,
            user_agent: SEARCH_USER_AGENT.to_string(),
        }
    }
}

impl SearchConfig {
    pub fn from_config(
        config: &AppConfig,
        secrets: SearchSecrets,
        user_agent: impl Into<String>,
    ) -> Self {
        Self {
            provider: config.web_search_provider,
            chat_provider: config.chat_provider,
            searxng_url: config
                .web_search_searxng_url
                .as_ref()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            searxng_auth_type: config.web_search_searxng_auth_type.as_str().to_string(),
            searxng_username: config.web_search_searxng_username.clone(),
            searxng_password: secrets.searxng,
            tavily_api_key: secrets.tavily,
            exa_api_key: secrets.exa,
            openai_api_key: secrets.openai,
            openai_base_url: OPENAI_API_BASE.to_string(),
            fallback_provider: config
                .web_search_fallback_provider
                .provider()
                .map(|provider| provider.as_str().to_string())
                .unwrap_or_else(|| "none".to_string()),
            timeout_ms: config.web_search_timeout_ms,
            user_agent: user_agent.into(),
        }
    }

    pub fn has_openai_key(&self) -> bool {
        self.openai_api_key
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
    }
}

/// Resolved (never `auto`) web-search provider.
///
/// Auto chain: SearXNG endpoint → OpenCode native → OpenAI (even without a key,
/// so the caller can surface the actionable key error).
pub fn resolve_provider(
    provider: WebSearchProviderId,
    chat_provider: ChatProviderId,
    searxng_url: Option<&str>,
    model_option: Option<&AiModelOption>,
    has_openai_key: bool,
) -> WebSearchProviderId {
    if provider != WebSearchProviderId::Auto {
        return provider;
    }
    if searxng_url
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
    {
        return WebSearchProviderId::Searxng;
    }
    if chat_provider == ChatProviderId::Opencode
        && model_option
            .map(|option| option.web_search == covenant_core::models::WebSearchSupport::Native)
            .unwrap_or(false)
    {
        return WebSearchProviderId::Native;
    }
    let _ = has_openai_key;
    WebSearchProviderId::Openai
}

/// [`resolve_provider`] driven by [`SearchConfig`].
pub fn resolve_provider_for_config(
    config: &SearchConfig,
    model_option: Option<&AiModelOption>,
) -> WebSearchProviderId {
    resolve_provider(
        config.provider,
        config.chat_provider,
        config.searxng_url.as_deref(),
        model_option,
        config.has_openai_key(),
    )
}

fn collapse_whitespace(text: &str) -> String {
    let mut collapsed = String::new();
    let mut in_whitespace = false;
    for character in text.chars() {
        if character.is_whitespace() {
            if !in_whitespace {
                collapsed.push(' ');
                in_whitespace = true;
            }
        } else {
            collapsed.push(character);
            in_whitespace = false;
        }
    }
    collapsed
}

/// `formatResults`: the exact text handed back to the model as the tool result.
pub fn format_results(query: &str, results: &[SearchResult], summary: Option<&str>) -> String {
    let mut lines = vec![format!("Web search results for \"{query}\":")];
    if let Some(summary) = summary.filter(|value| !value.is_empty()) {
        lines.push(String::new());
        lines.push(summary.to_string());
        lines.push(String::new());
    }
    if results.is_empty() {
        lines.push("No results found.".to_string());
        return lines.join("\n");
    }
    for (index, result) in results.iter().enumerate() {
        lines.push(format!("{}. {}", index + 1, result.title));
        lines.push(format!("   {}", result.url));
        if !result.snippet.is_empty() {
            let snippet: String = collapse_whitespace(&result.snippet)
                .chars()
                .take(MAX_SNIPPET_CHARS)
                .collect();
            lines.push(format!("   {snippet}"));
        }
    }
    lines.join("\n")
}

/// Normalizes a provider payload into at most [`MAX_SEARCH_RESULTS`] hits.
/// Entries without a URL are dropped; the title falls back to the URL.
pub fn normalize_search_results(
    payload: Option<&Value>,
    snippet_keys: &[&str],
    published_keys: &[&str],
) -> Vec<SearchResult> {
    let Some(payload) = payload else {
        return Vec::new();
    };
    let Some(items) = payload.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(|item| {
            let object = item.as_object()?;
            let url = object
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            if url.is_empty() {
                return None;
            }
            let title = object
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or(url)
                .to_string();
            let snippet = snippet_keys
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .unwrap_or_default()
                .to_string();
            let published_at = published_keys
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
                .map(str::to_string);
            Some(SearchResult {
                title,
                url: url.to_string(),
                snippet,
                published_at,
            })
        })
        .take(MAX_SEARCH_RESULTS)
        .collect()
}

/// Reads a trimmed string field.
pub fn read_string(object: &Value, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// SearXNG-specific status hints (missing JSON format, auth required).
pub(crate) fn searxng_status_message(status: u16) -> Option<String> {
    match status {
        401 => Some(
            SearchError::new(
                "SearXNG requires authentication. Add the username/password or bearer token in settings.",
            )
            .to_string(),
        ),
        403 => Some(
            SearchError::new(
                "SearXNG returned 403. Enable JSON in its settings.yml (search.formats: [html, json]) and make sure the limiter is not blocking Covenant.",
            )
            .to_string(),
        ),
        _ => None,
    }
}

pub(crate) fn rounded_seconds(timeout_ms: u64) -> u64 {
    (timeout_ms as f64 / 1000.0).round() as u64
}

/// Executes the resolved provider, then the configured fallback once. A failed
/// fallback never replaces the original error.
pub struct WebSearchService {
    transport: Arc<dyn HttpTransport>,
    config: SearchConfig,
}

impl WebSearchService {
    pub fn new(transport: Arc<dyn HttpTransport>, config: SearchConfig) -> Self {
        Self { transport, config }
    }

    pub fn config(&self) -> &SearchConfig {
        &self.config
    }

    pub fn resolve(&self, model_option: Option<&AiModelOption>) -> WebSearchProviderId {
        resolve_provider_for_config(&self.config, model_option)
    }

    pub async fn search(
        &self,
        query: &str,
        model_option: Option<&AiModelOption>,
    ) -> Result<WebSearchResult, SearchError> {
        let provider = self.resolve(model_option);
        match self.run_provider(provider, query).await {
            Ok(result) => Ok(result),
            Err(original) => {
                let fallback = match self.config.fallback_provider.trim() {
                    "" | "none" => None,
                    "auto" => Some(WebSearchProviderId::Auto),
                    value => Some(WebSearchProviderId::normalize(Some(value))),
                };
                if let Some(fallback) = fallback {
                    if fallback != WebSearchProviderId::Auto && fallback != provider {
                        match self.run_provider(fallback, query).await {
                            Ok(result) => return Ok(result),
                            Err(error) => {
                                tracing::warn!(
                                    provider = provider_label(fallback),
                                    error = %error,
                                    "web search fallback failed"
                                );
                            }
                        }
                    }
                }
                Err(original)
            }
        }
    }

    pub async fn run_provider(
        &self,
        provider: WebSearchProviderId,
        query: &str,
    ) -> Result<WebSearchResult, SearchError> {
        match provider {
            WebSearchProviderId::Searxng => {
                let request = searxng::build_request(&self.config, query)?;
                let payload = self.send_json("SearXNG", request, true).await?;
                let sources = searxng::parse_payload(&payload);
                Ok(WebSearchResult {
                    text: format_results(query, &sources, None),
                    sources,
                })
            }
            WebSearchProviderId::Tavily => {
                let request = tavily::build_request(&self.config, query)?;
                let payload = self.send_json("Tavily", request, false).await?;
                let sources = tavily::parse_payload(&payload);
                Ok(WebSearchResult {
                    text: format_results(query, &sources, None),
                    sources,
                })
            }
            WebSearchProviderId::Exa => {
                let request = exa::build_request(&self.config, query)?;
                let payload = self.send_json("Exa", request, false).await?;
                let sources = exa::parse_payload(&payload);
                Ok(WebSearchResult {
                    text: format_results(query, &sources, None),
                    sources,
                })
            }
            WebSearchProviderId::Openai => self.search_openai(query).await,
            WebSearchProviderId::Native => Err(SearchError::new(
                "Native web search is only available with an OpenCode model that supports it. Choose SearXNG, Tavily, Exa, or OpenAI for this model.",
            )),
            WebSearchProviderId::Auto => Err(SearchError::new(
                "Web search provider was not resolved.",
            )),
        }
    }

    async fn search_openai(&self, query: &str) -> Result<WebSearchResult, SearchError> {
        let request = openai::build_request(&self.config, query)?;
        let payload = self.send_json("OpenAI", request, false).await?;
        let (summary, sources) = openai::parse_payload(&payload);
        Ok(WebSearchResult {
            text: format_results(query, &sources, Some(&summary)),
            sources,
        })
    }

    async fn send_json(
        &self,
        label: &str,
        request: HttpRequest,
        searxng: bool,
    ) -> Result<Value, SearchError> {
        let timeout_ms = self.config.timeout_ms.max(1);
        let response = tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            self.transport.send(request),
        )
        .await;

        let response = match response {
            Err(_) => {
                return Err(SearchError::new(format!(
                    "{label} search timed out after {}s.",
                    rounded_seconds(timeout_ms)
                )))
            }
            Ok(Err(error)) => return Err(SearchError::new(error.to_string())),
            Ok(Ok(response)) => response,
        };

        if !response.is_success() {
            if searxng {
                if let Some(message) = searxng_status_message(response.status) {
                    return Err(SearchError::new(message));
                }
            }
            return Err(SearchError::new(format!(
                "{label} returned {}.",
                response.status
            )));
        }

        response
            .json_value()
            .ok_or_else(|| SearchError::new(format!("{label} returned an invalid JSON response.")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{MockResponse, MockTransport};
    use covenant_core::models::{opencode_model_options, WebSearchSupport};
    use serde_json::json;

    fn openai_model() -> AiModelOption {
        covenant_core::models::get_chat_model(ChatProviderId::Openai, "gpt-6-luna")
            .expect("openai model")
    }

    fn searxng_model() -> AiModelOption {
        opencode_model_options()
            .iter()
            .find(|model| model.id == "deepseek-v4-pro")
            .cloned()
            .expect("opencode model")
    }

    #[test]
    fn auto_prefers_searxng_then_native_then_openai() {
        assert_eq!(
            resolve_provider(
                WebSearchProviderId::Auto,
                ChatProviderId::Opencode,
                Some(" https://searx.test "),
                Some(&openai_model()),
                true
            ),
            WebSearchProviderId::Searxng
        );
        assert_eq!(
            resolve_provider(
                WebSearchProviderId::Auto,
                ChatProviderId::Opencode,
                None,
                Some(&openai_model()),
                false
            ),
            WebSearchProviderId::Native
        );
        assert_eq!(
            resolve_provider(
                WebSearchProviderId::Auto,
                ChatProviderId::Opencode,
                None,
                Some(&searxng_model()),
                false
            ),
            WebSearchProviderId::Openai
        );
        // No key still resolves to OpenAI so the actionable error is surfaced.
        assert_eq!(
            resolve_provider(
                WebSearchProviderId::Auto,
                ChatProviderId::Openai,
                Some("   "),
                None,
                false
            ),
            WebSearchProviderId::Openai
        );
    }

    #[test]
    fn explicit_choices_are_never_replaced() {
        assert_eq!(
            resolve_provider(
                WebSearchProviderId::Tavily,
                ChatProviderId::Opencode,
                Some("https://searx.test"),
                Some(&openai_model()),
                true
            ),
            WebSearchProviderId::Tavily
        );
        assert_eq!(
            resolve_provider(
                WebSearchProviderId::Native,
                ChatProviderId::Openai,
                None,
                None,
                true
            ),
            WebSearchProviderId::Native
        );
    }

    #[test]
    fn provider_labels_match_the_settings_ui() {
        assert_eq!(provider_label(WebSearchProviderId::Auto), "Auto");
        assert_eq!(provider_label(WebSearchProviderId::Searxng), "SearXNG");
        assert_eq!(provider_label(WebSearchProviderId::Tavily), "Tavily");
        assert_eq!(provider_label(WebSearchProviderId::Exa), "Exa");
        assert_eq!(
            provider_label(WebSearchProviderId::Native),
            "OpenCode native"
        );
        assert_eq!(provider_label(WebSearchProviderId::Openai), "OpenAI");
    }

    #[test]
    fn format_results_matches_the_source_layout() {
        let results = vec![SearchResult {
            title: "Title".into(),
            url: "https://x.test".into(),
            snippet: "  a   b  ".into(),
            published_at: None,
        }];
        assert_eq!(
            format_results("q", &results, None),
            "Web search results for \"q\":\n1. Title\n   https://x.test\n    a b "
        );

        let with_summary = format_results("q", &results, Some("summary"));
        assert_eq!(
            with_summary,
            "Web search results for \"q\":\n\nsummary\n\n1. Title\n   https://x.test\n    a b "
        );

        assert_eq!(
            format_results("q", &[], Some("summary")),
            "Web search results for \"q\":\n\nsummary\n\nNo results found."
        );
        assert_eq!(
            format_results("q", &[], None),
            "Web search results for \"q\":\nNo results found."
        );
    }

    #[test]
    fn format_results_caps_snippets_at_500_chars() {
        let results = vec![SearchResult {
            title: "T".into(),
            url: "https://x.test".into(),
            snippet: "x".repeat(600),
            published_at: None,
        }];
        let formatted = format_results("q", &results, None);
        let snippet_line = formatted.lines().last().unwrap_or_default();
        assert_eq!(snippet_line.chars().count(), 3 + 500);
    }

    #[test]
    fn normalize_drops_missing_urls_and_caps_at_eight() {
        let payload = json!({
            "results": [
                { "url": " https://a.test ", "title": " A ", "content": " s " },
                { "url": "https://b.test", "content": "other" },
                { "url": "" },
                { "url": 42 },
                { "title": "no url" }
            ]
        });
        let results = normalize_search_results(Some(&payload), &["content", "snippet"], &[]);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "A");
        assert_eq!(results[1].title, "https://b.test");
        assert_eq!(results[1].snippet, "other");

        let many = json!({
            "results": (0..20).map(|index| json!({ "url": format!("https://x.test/{index}") })).collect::<Vec<_>>()
        });
        assert_eq!(
            normalize_search_results(Some(&many), &[], &[]).len(),
            MAX_SEARCH_RESULTS
        );
        assert!(normalize_search_results(None, &[], &[]).is_empty());
        assert!(normalize_search_results(Some(&json!({ "results": "nope" })), &[], &[]).is_empty());
    }

    fn service(transport: Arc<MockTransport>, config: SearchConfig) -> WebSearchService {
        WebSearchService::new(transport, config)
    }

    #[tokio::test]
    async fn searxng_search_returns_formatted_results() {
        let transport = Arc::new(MockTransport::new());
        transport.enqueue_json(&json!({
            "results": [{ "url": "https://a.test", "title": "A", "content": "snippet" }]
        }));
        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Searxng;
        config.searxng_url = Some("https://searx.test".into());
        let result = service(transport.clone(), config)
            .search("rust", None)
            .await
            .expect("search");
        assert_eq!(result.sources.len(), 1);
        assert!(result.text.contains("1. A"));
        let request = transport.last_request().expect("request");
        assert!(request.url.starts_with("https://searx.test/search?"));
        assert!(request.url.contains("q=rust"));
        assert!(request.url.contains("format=json"));
    }

    #[tokio::test]
    async fn fallback_runs_once_and_preserves_success() {
        let transport = Arc::new(MockTransport::new());
        // SearXNG fails, Tavily succeeds.
        transport.enqueue(MockResponse::new(500, b"nope".to_vec()));
        transport.enqueue_json(&json!({
            "results": [{ "url": "https://a.test", "title": "A", "content": "s" }]
        }));
        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Searxng;
        config.searxng_url = Some("https://searx.test".into());
        config.tavily_api_key = Some("tvly-key".into());
        config.fallback_provider = "tavily".into();

        let result = service(transport.clone(), config)
            .search("rust", None)
            .await
            .expect("fallback result");
        assert_eq!(result.sources.len(), 1);
        assert_eq!(transport.request_count(), 2);
        assert!(transport
            .last_request()
            .expect("tavily")
            .url
            .contains("api.tavily.com"));
    }

    #[tokio::test]
    async fn failed_fallback_returns_the_original_error() {
        let transport = Arc::new(MockTransport::new());
        transport.enqueue(MockResponse::new(403, b"blocked".to_vec()));
        transport.enqueue(MockResponse::new(500, b"tavily down".to_vec()));
        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Searxng;
        config.searxng_url = Some("https://searx.test".into());
        config.tavily_api_key = Some("tvly-key".into());
        config.fallback_provider = "tavily".into();

        let error = service(transport, config)
            .search("rust", None)
            .await
            .expect_err("original error");
        assert!(error.message().contains("SearXNG returned 403"));
        assert!(error.message().contains("search.formats"));
    }

    #[tokio::test]
    async fn missing_secrets_produce_actionable_errors() {
        let transport = Arc::new(MockTransport::new());
        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Tavily;
        let error = service(transport.clone(), config)
            .search("q", None)
            .await
            .expect_err("missing key");
        assert_eq!(
            error.message(),
            "Tavily API key is missing. Add it in Settings > AI > Web Search."
        );

        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Exa;
        let error = service(transport.clone(), config)
            .search("q", None)
            .await
            .expect_err("missing key");
        assert_eq!(
            error.message(),
            "Exa API key is missing. Add it in Settings > AI > Web Search."
        );

        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Openai;
        let error = service(transport, config)
            .search("q", None)
            .await
            .expect_err("missing key");
        assert_eq!(
            error.message(),
            "OpenAI API key is missing. Add it in Settings > AI > Providers & Keys to use OpenAI web search."
        );
    }

    #[tokio::test]
    async fn native_search_without_a_native_model_is_rejected() {
        let transport = Arc::new(MockTransport::new());
        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Native;
        let error = service(transport, config)
            .search("q", None)
            .await
            .expect_err("native error");
        assert!(error
            .message()
            .contains("Native web search is only available"));
    }

    #[tokio::test]
    async fn timeouts_use_the_provider_message() {
        let transport = Arc::new(MockTransport::new());
        transport.enqueue(MockResponse::json(&json!({ "results": [] })).with_delay_ms(100));
        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Tavily;
        config.tavily_api_key = Some("k".into());
        config.timeout_ms = 10;
        let error = service(transport, config)
            .search("q", None)
            .await
            .expect_err("timeout");
        assert_eq!(error.message(), "Tavily search timed out after 0s.");
    }

    #[tokio::test]
    async fn openai_search_uses_the_summary_and_extracts_sources() {
        let transport = Arc::new(MockTransport::new());
        transport.enqueue_json(&json!({
            "output_text": "A concise summary.",
            "output": [{
                "type": "web_search_call",
                "action": {
                    "sources": [
                        { "title": "A", "url": "https://a.test" },
                        { "name": "B", "link": "https://b.test" },
                        { "title": "A again", "url": "https://a.test" }
                    ]
                }
            }]
        }));
        let mut config = SearchConfig::default();
        config.provider = WebSearchProviderId::Openai;
        config.openai_api_key = Some("sk-test".into());
        let result = service(transport.clone(), config)
            .search("q", None)
            .await
            .expect("openai search");
        assert!(result.text.contains("A concise summary."));
        assert_eq!(result.sources.len(), 2);
        let request = transport.last_request().expect("request");
        assert_eq!(request.url, "https://api.openai.com/v1/responses");
        let body = request.json_body().expect("body");
        assert_eq!(body["tools"][0], json!({ "type": "web_search" }));
        assert_eq!(body["max_output_tokens"], 300);
    }

    #[test]
    fn config_from_app_config_reads_every_field() {
        let mut app = AppConfig::default();
        app.chat_provider = ChatProviderId::Opencode;
        app.web_search_provider = WebSearchProviderId::Exa;
        app.web_search_searxng_url = Some("  https://searx.test  ".into());
        app.web_search_searxng_auth_type = covenant_core::config::SearxngAuthType::Bearer;
        app.web_search_fallback_provider = covenant_core::models::WebSearchFallbackProvider::Tavily;
        app.web_search_timeout_ms = 7_000;
        let config = SearchConfig::from_config(
            &app,
            SearchSecrets {
                searxng: Some("token".into()),
                ..SearchSecrets::default()
            },
            "Covenant/1.0",
        );
        assert_eq!(config.provider, WebSearchProviderId::Exa);
        assert_eq!(config.chat_provider, ChatProviderId::Opencode);
        assert_eq!(config.searxng_url.as_deref(), Some("https://searx.test"));
        assert_eq!(config.searxng_password.as_deref(), Some("token"));
        assert_eq!(config.fallback_provider, "tavily");
        assert_eq!(config.timeout_ms, 7_000);
        assert!(!config.has_openai_key());
    }

    #[test]
    fn native_support_flag_is_respected_by_auto() {
        let mut model = openai_model();
        model.web_search = WebSearchSupport::Tool;
        assert_eq!(
            resolve_provider(
                WebSearchProviderId::Auto,
                ChatProviderId::Opencode,
                None,
                Some(&model),
                true
            ),
            WebSearchProviderId::Openai
        );
    }
}
