//! Web search: provider resolution, result normalization and context
//! formatting. Ported from `src/shared/ai/webSearch.ts`,
//! `src/main/ai/webSearch.ts` and the pure half of `src/main/ai/search/*.ts`.
//!
//! The HTTP calls stay in `covenant-ai`; everything that decides *which*
//! provider runs, how a payload becomes `SearchResult`s and how those land in
//! the model's context is here and fully unit-tested.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AppConfig, SearxngAuthType};
use crate::models::{AiModelOption, ChatProviderId, WebSearchProviderId, WebSearchSupport};

pub use crate::paste::is_probably_url;

/// User agent every adapter sends (`search/http.ts`).
pub const SEARCH_USER_AGENT: &str = "Covenant/1.0";
/// Timeout used when neither the caller nor the config provides one.
pub const SEARCH_TIMEOUT_FALLBACK_MS: u64 = 15_000;
/// Hard cap on results handed to the model (`MAX_RESULTS`).
pub const MAX_SEARCH_RESULTS: usize = 8;
/// Snippets are collapsed and clipped to this length when formatted.
pub const MAX_SNIPPET_LENGTH: usize = 500;
/// Model that writes the OpenAI web-search summary.
pub const SEARCH_SUMMARY_MODEL: &str = "gpt-6-luna";
/// `max_output_tokens` for that summary.
pub const SEARCH_SUMMARY_MAX_OUTPUT_TOKENS: u32 = 300;
/// OpenAI's search tool needs a little headroom even when the caller is terse.
pub const MIN_OPENAI_SEARCH_TIMEOUT_MS: u64 = 3_000;
/// Shown when `native` is selected for a model without provider-side search.
pub const NATIVE_SEARCH_UNAVAILABLE_MESSAGE: &str = "Native web search is only available with an OpenCode model that supports it. Choose SearXNG, Tavily, Exa, or OpenAI for this model.";

/// A provider that can actually run a search (`WebSearchProviderId` minus
/// `auto`). Explicit choices round-trip through [`ResolvedWebSearchProvider::from_id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedWebSearchProvider {
    Openai,
    Searxng,
    Tavily,
    Exa,
    Native,
}

impl ResolvedWebSearchProvider {
    pub const ALL: [ResolvedWebSearchProvider; 5] = [
        ResolvedWebSearchProvider::Openai,
        ResolvedWebSearchProvider::Searxng,
        ResolvedWebSearchProvider::Tavily,
        ResolvedWebSearchProvider::Exa,
        ResolvedWebSearchProvider::Native,
    ];

    /// The persisted id (`openai`, `searxng`, …).
    pub const fn as_str(self) -> &'static str {
        match self {
            ResolvedWebSearchProvider::Openai => "openai",
            ResolvedWebSearchProvider::Searxng => "searxng",
            ResolvedWebSearchProvider::Tavily => "tavily",
            ResolvedWebSearchProvider::Exa => "exa",
            ResolvedWebSearchProvider::Native => "native",
        }
    }

    /// `None` for `auto` (which is not a provider, only a resolver input).
    pub const fn from_id(id: WebSearchProviderId) -> Option<Self> {
        match id {
            WebSearchProviderId::Auto => None,
            WebSearchProviderId::Openai => Some(ResolvedWebSearchProvider::Openai),
            WebSearchProviderId::Searxng => Some(ResolvedWebSearchProvider::Searxng),
            WebSearchProviderId::Tavily => Some(ResolvedWebSearchProvider::Tavily),
            WebSearchProviderId::Exa => Some(ResolvedWebSearchProvider::Exa),
            WebSearchProviderId::Native => Some(ResolvedWebSearchProvider::Native),
        }
    }
}

impl From<ResolvedWebSearchProvider> for WebSearchProviderId {
    fn from(provider: ResolvedWebSearchProvider) -> Self {
        match provider {
            ResolvedWebSearchProvider::Openai => WebSearchProviderId::Openai,
            ResolvedWebSearchProvider::Searxng => WebSearchProviderId::Searxng,
            ResolvedWebSearchProvider::Tavily => WebSearchProviderId::Tavily,
            ResolvedWebSearchProvider::Exa => WebSearchProviderId::Exa,
            ResolvedWebSearchProvider::Native => WebSearchProviderId::Native,
        }
    }
}

/// One search hit, as every adapter produces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

/// Inputs of `resolveWebSearchProviderChoice`.
#[derive(Debug, Clone)]
pub struct WebSearchResolutionInput<'a> {
    pub provider: WebSearchProviderId,
    pub chat_provider: ChatProviderId,
    pub searxng_url: Option<&'a str>,
    pub model_option: Option<&'a AiModelOption>,
    pub has_openai_key: bool,
}

/// Extra inputs of `resolveWebSearchProviderForConfig`.
#[derive(Debug, Clone, Default)]
pub struct ResolveWebSearchProviderOptions<'a> {
    pub model_option: Option<&'a AiModelOption>,
    /// Overrides the `config.apiKey` check (e.g. a key coming from the env).
    pub has_openai_key: Option<bool>,
}

/// Resolves the effective provider.
///
/// Auto keeps the user's intent simple and predictable:
/// 1. a configured SearXNG endpoint always wins;
/// 2. OpenCode models with provider-side search use native search;
/// 3. everything else falls back to OpenAI — *including* the no-key case, so the
///    caller surfaces the actionable "key is missing" error instead of a
///    confusing provider error.
pub fn resolve_web_search_provider_choice(
    input: WebSearchResolutionInput<'_>,
) -> ResolvedWebSearchProvider {
    if let Some(explicit) = ResolvedWebSearchProvider::from_id(input.provider) {
        return explicit;
    }
    if input
        .searxng_url
        .map(str::trim)
        .is_some_and(|url| !url.is_empty())
    {
        return ResolvedWebSearchProvider::Searxng;
    }
    if input.chat_provider == ChatProviderId::Opencode
        && input
            .model_option
            .is_some_and(|option| option.web_search == WebSearchSupport::Native)
    {
        return ResolvedWebSearchProvider::Native;
    }
    let _ = input.has_openai_key;
    ResolvedWebSearchProvider::Openai
}

/// Resolves the provider from a stored config.
pub fn resolve_web_search_provider_for_config(
    config: &AppConfig,
    options: &ResolveWebSearchProviderOptions<'_>,
) -> ResolvedWebSearchProvider {
    resolve_web_search_provider_choice(WebSearchResolutionInput {
        provider: config.web_search_provider,
        chat_provider: config.chat_provider,
        searxng_url: config.web_search_searxng_url.as_deref(),
        model_option: options.model_option,
        has_openai_key: options
            .has_openai_key
            .unwrap_or_else(|| !config.api_key.trim().is_empty()),
    })
}

/// Label shown in the picker and in error messages (`webSearchProviderLabel`).
pub fn web_search_provider_label(provider: WebSearchProviderId) -> &'static str {
    match provider {
        WebSearchProviderId::Auto => "Auto",
        WebSearchProviderId::Searxng => "SearXNG",
        WebSearchProviderId::Tavily => "Tavily",
        WebSearchProviderId::Exa => "Exa",
        WebSearchProviderId::Native => "OpenCode native",
        WebSearchProviderId::Openai => "OpenAI",
    }
}

/// The same label for a resolved provider.
pub fn resolved_provider_label(provider: ResolvedWebSearchProvider) -> &'static str {
    web_search_provider_label(provider.into())
}

/// `options.timeoutMs ?? config.webSearchTimeoutMs ?? SEARCH_TIMEOUT_FALLBACK_MS`.
pub fn resolve_timeout_ms(config: &AppConfig, options_timeout_ms: Option<u64>) -> u64 {
    match options_timeout_ms {
        Some(value) => value,
        None => {
            let configured = config.web_search_timeout_ms;
            if configured == 0 {
                SEARCH_TIMEOUT_FALLBACK_MS
            } else {
                configured
            }
        }
    }
}

/// `Math.max(timeout, MIN_SEARCH_TIMEOUT_MS)` for the OpenAI search tool.
pub fn openai_search_timeout_ms(config: &AppConfig, options_timeout_ms: Option<u64>) -> u64 {
    resolve_timeout_ms(config, options_timeout_ms).max(MIN_OPENAI_SEARCH_TIMEOUT_MS)
}

/// `"<Provider> search timed out after Ns."`, with `Math.round` on the divisor.
pub fn search_timeout_message(provider: ResolvedWebSearchProvider, timeout_ms: u64) -> String {
    let seconds = (timeout_ms as f64 / 1000.0).round() as u64;
    format!(
        "{} search timed out after {seconds}s.",
        resolved_provider_label(provider)
    )
}

/// `"<Provider> returned <status>."` for a non-OK response.
pub fn search_status_message(provider: &str, status: u16) -> String {
    format!("{provider} returned {status}.")
}

/// Which provider to retry with when the primary one fails.
///
/// Mirrors `searchWeb`'s fallback gate: `none` and `auto` never retry, and a
/// fallback equal to the provider that just failed is skipped.
pub fn fallback_provider(
    config: &AppConfig,
    primary: ResolvedWebSearchProvider,
) -> Option<ResolvedWebSearchProvider> {
    let fallback =
        ResolvedWebSearchProvider::from_id(config.web_search_fallback_provider.provider()?)?;
    if fallback == primary {
        None
    } else {
        Some(fallback)
    }
}

/// `shouldUseNativeWebSearch`: the provider must be native *and* the model must
/// advertise provider-side search.
pub fn should_use_native_web_search(
    model_option: &AiModelOption,
    resolved: ResolvedWebSearchProvider,
) -> bool {
    resolved == ResolvedWebSearchProvider::Native
        && model_option.web_search == WebSearchSupport::Native
}

/// `entry[key]` when it is a string, trimmed; empty string otherwise.
pub fn read_string(entry: &serde_json::Map<String, Value>, key: &str) -> String {
    entry
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

/// First non-empty string among `keys`, trimmed.
fn first_string(entry: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .map(|key| read_string(entry, key))
        .find(|value| !value.is_empty())
}

/// Provider-specific field names, kept out of the shared loop exactly like the
/// `ResultSelectors` interface in `search/http.ts`.
#[derive(Debug, Clone, Default)]
pub struct ResultSelectors<'a> {
    /// e.g. `["content"]` (Tavily) or `["snippet", "description"]`.
    pub snippet_keys: &'a [&'a str],
    /// e.g. `["published_date"]`; empty disables the field.
    pub published_keys: &'a [&'a str],
}

impl<'a> ResultSelectors<'a> {
    pub fn new(snippet_keys: &'a [&'a str]) -> Self {
        Self {
            snippet_keys,
            published_keys: &[],
        }
    }

    pub fn with_published(mut self, keys: &'a [&'a str]) -> Self {
        self.published_keys = keys;
        self
    }
}

/// `normalizeSearchResults`: maps provider fields, drops entries without a
/// usable URL, defaults the title to the URL and caps the list at
/// [`MAX_SEARCH_RESULTS`].
pub fn normalize_search_results(
    payload: &Value,
    selectors: &ResultSelectors<'_>,
) -> Vec<SearchResult> {
    let raw = payload
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    raw.iter()
        .filter_map(Value::as_object)
        .filter_map(|entry| {
            let url = read_string(entry, "url");
            if url.is_empty() {
                return None;
            }
            let title = match read_string(entry, "title") {
                title if !title.is_empty() => title,
                _ => url.clone(),
            };
            let snippet = selectors
                .snippet_keys
                .iter()
                .map(|key| read_string(entry, key))
                .find(|value| !value.is_empty())
                .unwrap_or_default();
            let published_at = if selectors.published_keys.is_empty() {
                None
            } else {
                first_string(entry, selectors.published_keys)
            };
            Some(SearchResult {
                title,
                url,
                snippet,
                published_at,
            })
        })
        .take(MAX_SEARCH_RESULTS)
        .collect()
}

/// `formatResults` — the exact context block the model receives.
///
/// ```text
/// Web search results for "<query>":
///
/// <summary, if any>
///
/// 1. <title>
///    <url>
///    <snippet, collapsed, max 500>
/// ```
/// No results appends `No results found.`.
pub fn format_search_context(
    query: &str,
    results: &[SearchResult],
    summary: Option<&str>,
) -> String {
    let mut lines: Vec<String> = vec![format!("Web search results for \"{query}\":")];
    if let Some(summary) = summary.filter(|text| !text.trim().is_empty()) {
        lines.push(String::new());
        lines.push(summary.trim().to_string());
        lines.push(String::new());
    }
    if results.is_empty() {
        lines.push("No results found.".to_string());
        return lines.join("\n");
    }
    for (index, result) in results.iter().enumerate() {
        lines.push(format!("{}. {}", index + 1, result.title));
        lines.push(format!("   {}", result.url));
        let snippet = collapse_and_clip(&result.snippet, MAX_SNIPPET_LENGTH);
        if !snippet.is_empty() {
            lines.push(format!("   {snippet}"));
        }
    }
    lines.join("\n")
}

fn collapse_and_clip(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        collapsed
    } else {
        collapsed.chars().take(max).collect()
    }
}

/// `buildAuthHeader` for a configured SearXNG endpoint.
///
/// `None` for `none`, and for `basic`/`bearer` without any credential, so the
/// request is sent unauthenticated instead of with an empty header.
pub fn searxng_auth_header(
    auth_type: SearxngAuthType,
    username: &str,
    secret: Option<&str>,
) -> Option<String> {
    match auth_type {
        SearxngAuthType::None => None,
        SearxngAuthType::Basic => {
            let username = username.trim();
            let password = secret.unwrap_or("").trim();
            if username.is_empty() && password.is_empty() {
                return None;
            }
            let encoded = STANDARD.encode(format!("{username}:{password}"));
            Some(format!("Basic {encoded}"))
        }
        SearxngAuthType::Bearer => secret
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(|token| format!("Bearer {token}")),
    }
}

/// Strips the trailing slashes every adapter removes before appending a path.
pub fn normalize_searxng_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// Prompt sent to the OpenAI search model.
pub fn openai_search_prompt(query: &str) -> String {
    format!(
        "Search the web for: {query}\n\nReturn a concise, factual summary of the most relevant results. Include source links. Do not answer from memory."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opencode_model(web_search: WebSearchSupport) -> AiModelOption {
        AiModelOption {
            provider: ChatProviderId::Opencode,
            id: "gpt-6-luna".to_string(),
            label: "GPT-6 Luna".to_string(),
            max_context_tokens: 1_000_000,
            supports_extended_params: true,
            supports_tools: true,
            supports_reasoning: true,
            reasoning_efforts: Vec::new(),
            supports_temperature: false,
            supports_vision: true,
            web_search,
            native_api: None,
            pricing: None,
        }
    }

    fn input(provider: WebSearchProviderId) -> WebSearchResolutionInput<'static> {
        WebSearchResolutionInput {
            provider,
            chat_provider: ChatProviderId::Openai,
            searxng_url: None,
            model_option: None,
            has_openai_key: true,
        }
    }

    #[test]
    fn explicit_providers_are_never_rewritten() {
        for id in [
            WebSearchProviderId::Tavily,
            WebSearchProviderId::Exa,
            WebSearchProviderId::Searxng,
            WebSearchProviderId::Native,
            WebSearchProviderId::Openai,
        ] {
            let resolved = resolve_web_search_provider_choice(input(id));
            assert_eq!(Some(resolved), ResolvedWebSearchProvider::from_id(id));
            assert_eq!(WebSearchProviderId::from(resolved), id);
        }
    }

    #[test]
    fn auto_prefers_searxng_then_native_then_openai() {
        let searxng = resolve_web_search_provider_choice(WebSearchResolutionInput {
            provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Opencode,
            searxng_url: Some(" http://192.168.1.50:8080 "),
            model_option: Some(&opencode_model(WebSearchSupport::Native)),
            has_openai_key: true,
        });
        assert_eq!(searxng, ResolvedWebSearchProvider::Searxng);

        let native = resolve_web_search_provider_choice(WebSearchResolutionInput {
            provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Opencode,
            searxng_url: Some("   "),
            model_option: Some(&opencode_model(WebSearchSupport::Native)),
            has_openai_key: true,
        });
        assert_eq!(native, ResolvedWebSearchProvider::Native);

        let tool_model = resolve_web_search_provider_choice(WebSearchResolutionInput {
            provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Opencode,
            searxng_url: None,
            model_option: Some(&opencode_model(WebSearchSupport::Tool)),
            has_openai_key: true,
        });
        assert_eq!(tool_model, ResolvedWebSearchProvider::Openai);

        let openai_chat = resolve_web_search_provider_choice(WebSearchResolutionInput {
            provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Openai,
            searxng_url: None,
            model_option: Some(&opencode_model(WebSearchSupport::Native)),
            has_openai_key: true,
        });
        assert_eq!(openai_chat, ResolvedWebSearchProvider::Openai);

        // Auto lands on OpenAI even without a key so the caller raises the key error.
        let no_key = resolve_web_search_provider_choice(WebSearchResolutionInput {
            provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Openai,
            searxng_url: None,
            model_option: None,
            has_openai_key: false,
        });
        assert_eq!(no_key, ResolvedWebSearchProvider::Openai);
    }

    #[test]
    fn config_resolution_uses_the_stored_key_presence() {
        let config = AppConfig {
            web_search_provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Opencode,
            ..AppConfig::default()
        };
        let model = opencode_model(WebSearchSupport::Native);
        assert_eq!(
            resolve_web_search_provider_for_config(
                &config,
                &ResolveWebSearchProviderOptions {
                    model_option: Some(&model),
                    has_openai_key: None,
                }
            ),
            ResolvedWebSearchProvider::Native
        );

        let mut config = AppConfig {
            web_search_provider: WebSearchProviderId::Auto,
            chat_provider: ChatProviderId::Opencode,
            web_search_searxng_url: Some("http://localhost:8080".to_string()),
            ..AppConfig::default()
        };
        assert_eq!(
            resolve_web_search_provider_for_config(&config, &Default::default()),
            ResolvedWebSearchProvider::Searxng
        );

        config.web_search_provider = WebSearchProviderId::Exa;
        assert_eq!(
            resolve_web_search_provider_for_config(&config, &Default::default()),
            ResolvedWebSearchProvider::Exa
        );
    }

    #[test]
    fn labels_match_the_settings_copy() {
        assert_eq!(web_search_provider_label(WebSearchProviderId::Auto), "Auto");
        assert_eq!(
            web_search_provider_label(WebSearchProviderId::Searxng),
            "SearXNG"
        );
        assert_eq!(
            web_search_provider_label(WebSearchProviderId::Native),
            "OpenCode native"
        );
        assert_eq!(
            web_search_provider_label(WebSearchProviderId::Openai),
            "OpenAI"
        );
        assert_eq!(
            resolved_provider_label(ResolvedWebSearchProvider::Tavily),
            "Tavily"
        );
        assert_eq!(
            resolved_provider_label(ResolvedWebSearchProvider::Exa),
            "Exa"
        );
    }

    #[test]
    fn timeouts_prefer_the_caller_then_the_config_then_the_fallback() {
        let mut config = AppConfig {
            web_search_timeout_ms: 15_000,
            ..AppConfig::default()
        };
        assert_eq!(resolve_timeout_ms(&config, Some(1_234)), 1_234);
        assert_eq!(resolve_timeout_ms(&config, None), 15_000);
        config.web_search_timeout_ms = 0;
        assert_eq!(
            resolve_timeout_ms(&config, None),
            SEARCH_TIMEOUT_FALLBACK_MS
        );
        assert_eq!(
            openai_search_timeout_ms(&config, None),
            SEARCH_TIMEOUT_FALLBACK_MS
        );
        config.web_search_timeout_ms = 1_000;
        assert_eq!(
            openai_search_timeout_ms(&config, None),
            MIN_OPENAI_SEARCH_TIMEOUT_MS
        );
        assert_eq!(openai_search_timeout_ms(&config, Some(9_000)), 9_000);
        assert_eq!(
            search_timeout_message(ResolvedWebSearchProvider::Searxng, 3_000),
            "SearXNG search timed out after 3s."
        );
        assert_eq!(
            search_timeout_message(ResolvedWebSearchProvider::Openai, 15_400),
            "OpenAI search timed out after 15s."
        );
        assert_eq!(search_status_message("Exa", 500), "Exa returned 500.");
    }

    #[test]
    fn results_are_normalized_and_capped() {
        let payload = json!({
            "results": [
                {"url": " https://a.test/x ", "title": " A ", "content": " snippet "},
                {"url": "https://b.test", "content": "other"}
            ]
        });
        let results = normalize_search_results(&payload, &ResultSelectors::new(&["content"]));
        assert_eq!(
            results,
            vec![
                SearchResult {
                    title: "A".to_string(),
                    url: "https://a.test/x".to_string(),
                    snippet: "snippet".to_string(),
                    published_at: None,
                },
                SearchResult {
                    title: "https://b.test".to_string(),
                    url: "https://b.test".to_string(),
                    snippet: "other".to_string(),
                    published_at: None,
                },
            ]
        );

        let junk =
            json!({"results": [null, {}, {"url": ""}, {"url": 42}, {"url": "https://ok.test"}]});
        let kept = normalize_search_results(&junk, &ResultSelectors::new(&[]));
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].url, "https://ok.test");
        assert_eq!(kept[0].title, "https://ok.test");
        assert!(kept[0].snippet.is_empty());

        let many = json!({
            "results": (0..20).map(|i| json!({"url": format!("https://x.test/{i}")})).collect::<Vec<_>>()
        });
        assert_eq!(
            normalize_search_results(&many, &ResultSelectors::new(&[])).len(),
            MAX_SEARCH_RESULTS
        );

        assert!(normalize_search_results(&Value::Null, &ResultSelectors::new(&[])).is_empty());
        assert!(
            normalize_search_results(&json!({"results": "nope"}), &ResultSelectors::new(&[]))
                .is_empty()
        );
    }

    #[test]
    fn published_dates_come_through_the_selector() {
        let payload =
            json!({"results": [{"url": "https://x.test", "published_date": "2024-01-01"}]});
        let results = normalize_search_results(
            &payload,
            &ResultSelectors::new(&["snippet"]).with_published(&["published_date"]),
        );
        assert_eq!(results[0].published_at.as_deref(), Some("2024-01-01"));
        let none = normalize_search_results(&payload, &ResultSelectors::new(&[]));
        assert_eq!(none[0].published_at, None);
    }

    #[test]
    fn context_block_matches_the_prompt_format() {
        let results = vec![SearchResult {
            title: "Rust 1.85".to_string(),
            url: "https://blog.rust-lang.org".to_string(),
            snippet: "  Released\n\ttoday  ".to_string(),
            published_at: None,
        }];
        let text = format_search_context("rust release", &results, None);
        assert_eq!(
            text,
            "Web search results for \"rust release\":\n1. Rust 1.85\n   https://blog.rust-lang.org\n   Released today"
        );

        let with_summary = format_search_context("q", &results, Some(" A summary. "));
        assert!(with_summary.starts_with("Web search results for \"q\":\n\nA summary.\n\n1. "));

        assert_eq!(
            format_search_context("nothing", &[], None),
            "Web search results for \"nothing\":\nNo results found."
        );

        let long = vec![SearchResult {
            title: "T".to_string(),
            url: "https://x.test".to_string(),
            snippet: "a".repeat(900),
            published_at: None,
        }];
        let clipped = format_search_context("q", &long, None);
        assert!(clipped.contains(&"a".repeat(MAX_SNIPPET_LENGTH)));
        assert!(!clipped.contains(&"a".repeat(MAX_SNIPPET_LENGTH + 1)));
    }

    #[test]
    fn searxng_auth_and_base_url_helpers() {
        assert_eq!(
            searxng_auth_header(SearxngAuthType::None, "u", Some("s")),
            None
        );
        assert_eq!(
            searxng_auth_header(SearxngAuthType::Basic, " user ", Some(" pass ")),
            Some(format!("Basic {}", STANDARD.encode("user:pass")))
        );
        assert_eq!(
            searxng_auth_header(SearxngAuthType::Basic, "", Some("")),
            None
        );
        assert_eq!(
            searxng_auth_header(SearxngAuthType::Bearer, "", Some(" token ")),
            Some("Bearer token".to_string())
        );
        assert_eq!(searxng_auth_header(SearxngAuthType::Bearer, "", None), None);
        assert_eq!(
            normalize_searxng_base_url("  http://localhost:8080/// "),
            "http://localhost:8080"
        );
        assert_eq!(
            openai_search_prompt("q"),
            "Search the web for: q\n\nReturn a concise, factual summary of the most relevant results. Include source links. Do not answer from memory."
        );
    }

    #[test]
    fn native_search_and_fallback_rules() {
        let native = opencode_model(WebSearchSupport::Native);
        assert!(should_use_native_web_search(
            &native,
            ResolvedWebSearchProvider::Native
        ));
        assert!(!should_use_native_web_search(
            &native,
            ResolvedWebSearchProvider::Openai
        ));
        let tool = opencode_model(WebSearchSupport::Tool);
        assert!(!should_use_native_web_search(
            &tool,
            ResolvedWebSearchProvider::Native
        ));

        let mut config = AppConfig {
            web_search_fallback_provider: crate::models::WebSearchFallbackProvider::None,
            ..AppConfig::default()
        };
        assert_eq!(
            fallback_provider(&config, ResolvedWebSearchProvider::Openai),
            None
        );

        config.web_search_fallback_provider = crate::models::WebSearchFallbackProvider::Auto;
        assert_eq!(
            fallback_provider(&config, ResolvedWebSearchProvider::Openai),
            None
        );

        config.web_search_fallback_provider = crate::models::WebSearchFallbackProvider::Tavily;
        assert_eq!(
            fallback_provider(&config, ResolvedWebSearchProvider::Openai),
            Some(ResolvedWebSearchProvider::Tavily)
        );
        // A fallback identical to the failing provider is skipped.
        assert_eq!(
            fallback_provider(&config, ResolvedWebSearchProvider::Tavily),
            None
        );
    }

    #[test]
    fn url_detection_is_shared_with_paste() {
        assert!(is_probably_url("https://example.com"));
        assert!(is_probably_url("www.example.com"));
        assert!(!is_probably_url("example"));
        assert!(!is_probably_url("two words"));
        assert!(!is_probably_url(""));
    }
}
