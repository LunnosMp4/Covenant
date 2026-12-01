//! Web-search providers and the auto/fallback resolution.
//!
//! Resolution (`resolveWebSearchProviderChoice`) is deliberately independent
//! from the chat provider except for OpenCode native search:
//!
//! 1. explicit provider → keep it;
//! 2. `auto` + a configured SearXNG endpoint → SearXNG;
//! 3. `auto` + an OpenCode model with provider-side search → native;
//! 4. otherwise OpenAI — even without a key, so the caller shows the actionable
//!    "OpenAI API key is missing" error.
//!
//! Failures run one optional fallback provider, then rethrow the *original*
//! error (audit §3.7). Timeouts default to 45 s and are clamped to
//! 3 000..=120 000 ms; each adapter races the request against
//! [`create_search_timeout`].
//!
//! Proxy and TLS policy belong to the [`HttpTransport`] the app builds (see
//! [`crate::http::build_client`] / `accept_invalid_certs`); in particular the
//! SearXNG "bypass proxy for private hosts" rule must be applied when that
//! transport is constructed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use covenant_core::config::{
    AppConfig, SearxngAuthType, MAX_WEB_SEARCH_TIMEOUT_MS, MIN_WEB_SEARCH_TIMEOUT_MS,
};
use covenant_core::models::{
    AiModelOption, ChatProviderId, WebSearchProviderId, WebSearchSupport,
    DEFAULT_WEB_SEARCH_TIMEOUT_MS,
};

use crate::error::AiError;
use crate::provider::get_openai_key;
use crate::transport::{HttpRequest, HttpTransport};

/// `SEARCH_USER_AGENT`.
pub const SEARCH_USER_AGENT: &str = "Covenant/1.0";
/// Timeout used when neither the call nor the config provides one.
pub const SEARCH_TIMEOUT_FALLBACK_MS: u64 = 15_000;
/// Results kept after normalization (`MAX_RESULTS`).
pub const MAX_SEARCH_RESULTS: usize = 8;
/// Results requested from Tavily.
pub const TAVILY_MAX_RESULTS: u32 = 6;
/// Results requested from Exa.
pub const EXA_NUM_RESULTS: u32 = 6;
/// Model used by the OpenAI web-search tool.
pub const SEARCH_MODEL: &str = "gpt-6-luna";
/// `max_output_tokens` of the OpenAI search summary.
pub const SEARCH_MAX_OUTPUT_TOKENS: u32 = 300;
/// Search timeout never drops below this (3 s).
pub const MIN_OPENAI_SEARCH_TIMEOUT_MS: u64 = 3_000;

/// One normalized search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub published_at: Option<String>,
}

impl SearchResult {
    /// Assistive-UI source shape (`{title, url}`).
    pub fn to_source(&self) -> covenant_core::chat::Source {
        covenant_core::chat::Source {
            title: self.title.clone(),
            url: self.url.clone(),
        }
    }
}

/// Per-call search options.
#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub timeout_ms: Option<u64>,
    pub cancel: Option<CancellationToken>,
}

impl SearchOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn with_cancellation(mut self, cancel: CancellationToken) -> Self {
        self.cancel = Some(cancel);
        self
    }
}

/// Text handed to the model plus the sources shown in the reasoning timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOutcome {
    pub text: String,
    pub sources: Vec<SearchResult>,
    pub summary: Option<String>,
}

/// Decrypted search credentials (the app owns `safeStorage`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchSecrets {
    pub searxng: Option<String>,
    pub tavily: Option<String>,
    pub exa: Option<String>,
}

/// Subscription of one search request to `timeout_ms`.
///
/// The timer is a child of the caller's token: cancelling the parent (user
/// pressed stop) cancels the search without setting [`Self::timed_out`].
pub struct SearchTimeout {
    token: CancellationToken,
    timed_out: Arc<AtomicBool>,
    timer: tokio::task::JoinHandle<()>,
}

impl SearchTimeout {
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    /// True when *the timer* cancelled the request.
    pub fn timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Relaxed)
    }
}

impl Drop for SearchTimeout {
    fn drop(&mut self) {
        self.timer.abort();
    }
}

/// Starts the timeout timer for one search.
///
/// Callers pass an already-clamped budget ([`resolve_timeout_ms`] /
/// [`options_timeout_ms`]); this primitive keeps the exact value so tests can
/// exercise short timers.
pub fn create_search_timeout(parent: Option<&CancellationToken>, timeout_ms: u64) -> SearchTimeout {
    let token = match parent {
        Some(parent) => parent.child_token(),
        None => CancellationToken::new(),
    };
    let timer_token = token.clone();
    let timed_out = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&timed_out);

    let timer = tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
                flag.store(true, Ordering::Relaxed);
                timer_token.cancel();
            }
            _ = timer_token.cancelled() => {}
        }
    });

    SearchTimeout {
        token,
        timed_out,
        timer,
    }
}

/// `resolveTimeoutMs`: call override, then config, then 15 s, clamped.
pub fn resolve_timeout_ms(config: &AppConfig, options: &SearchOptions) -> u64 {
    let configured = options.timeout_ms.unwrap_or(config.web_search_timeout_ms);
    let base = if configured == 0 {
        DEFAULT_WEB_SEARCH_TIMEOUT_MS
    } else {
        configured
    };
    base.clamp(MIN_WEB_SEARCH_TIMEOUT_MS, MAX_WEB_SEARCH_TIMEOUT_MS)
}

/// Timeout for adapters that only see [`SearchOptions`] (already resolved by
/// [`resolve_timeout_ms`]).
pub fn options_timeout_ms(options: &SearchOptions) -> u64 {
    options
        .timeout_ms
        .unwrap_or(SEARCH_TIMEOUT_FALLBACK_MS)
        .clamp(MIN_WEB_SEARCH_TIMEOUT_MS, MAX_WEB_SEARCH_TIMEOUT_MS)
}

/// `resolveWebSearchProviderChoice`. `has_openai_key` intentionally does not
/// change the outcome: `auto` still lands on OpenAI so the caller can show the
/// missing-key error.
pub fn resolve_provider(
    config: &AppConfig,
    model_option: Option<&AiModelOption>,
    has_openai_key: bool,
) -> WebSearchProviderId {
    if config.web_search_provider != WebSearchProviderId::Auto {
        return config.web_search_provider;
    }
    let _ = has_openai_key;

    if config
        .web_search_searxng_url
        .as_deref()
        .is_some_and(|url| !url.trim().is_empty())
    {
        return WebSearchProviderId::Searxng;
    }
    if config.chat_provider == ChatProviderId::Opencode
        && model_option.is_some_and(|option| option.web_search == WebSearchSupport::Native)
    {
        return WebSearchProviderId::Native;
    }
    WebSearchProviderId::Openai
}

/// `webSearchProviderLabel`.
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

/// Field names a provider uses for `snippet` / `publishedAt`.
#[derive(Debug, Clone, Copy)]
pub struct ResultFields {
    pub snippet: &'static [&'static str],
    pub published_at: &'static [&'static str],
}

/// SearXNG result fields.
pub const SEARXNG_FIELDS: ResultFields = ResultFields {
    snippet: &["content", "snippet"],
    published_at: &["publishedDate"],
};
/// Tavily result fields.
pub const TAVILY_FIELDS: ResultFields = ResultFields {
    snippet: &["content"],
    published_at: &["published_date"],
};
/// Exa result fields.
pub const EXA_FIELDS: ResultFields = ResultFields {
    snippet: &["text"],
    published_at: &["publishedDate"],
};

/// Reads the first non-empty trimmed string among `keys`.
pub fn read_string(entry: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(value) = entry.get(*key).and_then(Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

/// `normalizeSearchResults`: drops entries without a URL, caps at 8.
pub fn normalize_search_results(payload: &Value, fields: ResultFields) -> Vec<SearchResult> {
    let Some(items) = payload.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut results = Vec::new();
    for item in items {
        let Some(entry) = item.as_object() else {
            continue;
        };
        let url = read_string(entry, &["url"]);
        if url.is_empty() {
            continue;
        }
        let title = read_string(entry, &["title"]);
        let published = read_string(entry, fields.published_at);
        results.push(SearchResult {
            title: if title.is_empty() { url.clone() } else { title },
            url,
            snippet: read_string(entry, fields.snippet),
            published_at: if published.is_empty() {
                None
            } else {
                Some(published)
            },
        });
        if results.len() == MAX_SEARCH_RESULTS {
            break;
        }
    }
    results
}

/// `formatResults`: header, optional summary, numbered results (snippets
/// collapsed and capped at 500 chars), `No results found.` when empty.
pub fn format_results(query: &str, results: &[SearchResult], summary: Option<&str>) -> String {
    let mut lines = vec![format!("Web search results for \"{query}\":")];
    if let Some(summary) = summary.filter(|summary| !summary.trim().is_empty()) {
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
            let collapsed = result
                .snippet
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let snippet: String = collapsed.chars().take(500).collect();
            lines.push(format!("   {snippet}"));
        }
    }
    lines.join("\n")
}

/// One search backend.
#[async_trait]
pub trait WebSearchProvider: Send + Sync {
    fn id(&self) -> WebSearchProviderId;

    fn label(&self) -> &'static str {
        provider_label(self.id())
    }

    async fn search(&self, query: &str, options: &SearchOptions) -> Result<SearchOutcome, AiError>;
}

// ---------------------------------------------------------------------------
// Shared request execution
// ---------------------------------------------------------------------------

async fn execute_search_request(
    transport: &dyn HttpTransport,
    request: HttpRequest,
    provider: &'static str,
    options: &SearchOptions,
    describe_status: Option<fn(u16) -> Option<String>>,
) -> Result<Value, AiError> {
    let timeout_ms = options_timeout_ms(options);
    let timeout = create_search_timeout(options.cancel.as_ref(), timeout_ms);
    let token = timeout.token();

    let response = tokio::select! {
        biased;
        _ = token.cancelled() => {
            return Err(timeout_error(provider, timeout_ms, timeout.timed_out()));
        }
        result = transport.send(request.with_timeout_ms(Some(timeout_ms))) => {
            result.map_err(|error| error.into_ai(provider))?
        }
    };

    if !response.is_success() {
        let custom = describe_status.and_then(|describe| describe(response.status));
        return Err(AiError::Provider(custom.unwrap_or_else(|| {
            format!("{provider} returned {}.", response.status)
        })));
    }

    response
        .json_value()
        .ok_or_else(|| AiError::Provider(format!("{provider} returned an invalid JSON body.")))
}

fn describe_searxng_status(status: u16) -> Option<String> {
    match status {
        403 => Some(
            "SearXNG returned 403. Enable JSON in its settings.yml (search.formats: [html, json]) and make sure the limiter is not blocking Covenant."
                .to_string(),
        ),
        401 => Some(
            "SearXNG requires authentication. Add the username/password or bearer token in settings."
                .to_string(),
        ),
        _ => None,
    }
}

fn timeout_error(provider: &str, timeout_ms: u64, timed_out: bool) -> AiError {
    if timed_out {
        AiError::Provider(format!(
            "{provider} search timed out after {}s.",
            timeout_ms.div_ceil(1_000)
        ))
    } else {
        AiError::Cancelled
    }
}

// ---------------------------------------------------------------------------
// SearXNG
// ---------------------------------------------------------------------------

/// SearXNG authentication.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SearxngAuth {
    #[default]
    None,
    Basic {
        username: String,
        password: String,
    },
    Bearer {
        token: String,
    },
}

impl SearxngAuth {
    /// Builds the header value, or `None` when the credential is empty.
    pub fn header_value(&self) -> Option<String> {
        match self {
            SearxngAuth::None => None,
            SearxngAuth::Basic { username, password } => {
                if username.is_empty() && password.is_empty() {
                    return None;
                }
                let encoded = base64::engine::general_purpose::STANDARD
                    .encode(format!("{username}:{password}"));
                Some(format!("Basic {encoded}"))
            }
            SearxngAuth::Bearer { token } => {
                let token = token.trim();
                if token.is_empty() {
                    None
                } else {
                    Some(format!("Bearer {token}"))
                }
            }
        }
    }
}

fn normalize_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// SearXNG adapter (`GET <endpoint>/search?q=&format=json&...`).
pub struct SearxngProvider {
    transport: Arc<dyn HttpTransport>,
    endpoint: String,
    auth: SearxngAuth,
}

impl SearxngProvider {
    /// Validates the configured endpoint and auth before any request is made.
    pub fn from_config(
        config: &AppConfig,
        secret: Option<&str>,
        transport: Arc<dyn HttpTransport>,
    ) -> Result<Self, AiError> {
        let raw = config
            .web_search_searxng_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                AiError::InvalidRequest(
                    "SearXNG endpoint is not configured. Add it in Settings > AI > Web Search."
                        .to_string(),
                )
            })?;
        let normalized = normalize_base_url(raw);
        let parsed = url::Url::parse(&normalized).map_err(|_| {
            AiError::InvalidRequest(
                "SearXNG endpoint is not a valid URL. Add a full http(s) URL in Settings > AI > Web Search."
                    .to_string(),
            )
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(AiError::InvalidRequest(
                "SearXNG endpoint must use http or https.".to_string(),
            ));
        }

        let auth = match config.web_search_searxng_auth_type {
            SearxngAuthType::Basic => SearxngAuth::Basic {
                username: config.web_search_searxng_username.trim().to_string(),
                password: secret.unwrap_or_default().to_string(),
            },
            SearxngAuthType::Bearer => SearxngAuth::Bearer {
                token: secret.unwrap_or_default().to_string(),
            },
            SearxngAuthType::None => SearxngAuth::None,
        };

        Ok(Self {
            transport,
            endpoint: normalized,
            auth,
        })
    }

    /// Full `/search` URL for a query.
    pub fn search_url(&self, query: &str) -> Result<String, AiError> {
        let mut url = url::Url::parse(&format!("{}/search", self.endpoint)).map_err(|_| {
            AiError::InvalidRequest("SearXNG endpoint is not a valid URL.".to_string())
        })?;
        url.query_pairs_mut()
            .append_pair("q", query)
            .append_pair("format", "json")
            .append_pair("categories", "general")
            .append_pair("safesearch", "0");
        Ok(url.to_string())
    }
}

#[async_trait]
impl WebSearchProvider for SearxngProvider {
    fn id(&self) -> WebSearchProviderId {
        WebSearchProviderId::Searxng
    }

    async fn search(&self, query: &str, options: &SearchOptions) -> Result<SearchOutcome, AiError> {
        let url = self.search_url(query)?;
        let mut request = HttpRequest::get(url).with_headers([
            ("Accept", "application/json"),
            ("User-Agent", SEARCH_USER_AGENT),
        ]);
        if let Some(value) = self.auth.header_value() {
            request = request.with_header("Authorization", value);
        }

        let payload = execute_search_request(
            self.transport.as_ref(),
            request,
            "SearXNG",
            options,
            Some(describe_searxng_status),
        )
        .await?;
        let sources = normalize_search_results(&payload, SEARXNG_FIELDS);
        Ok(SearchOutcome {
            text: format_results(query, &sources, None),
            sources,
            summary: None,
        })
    }
}

// ---------------------------------------------------------------------------
// Tavily
// ---------------------------------------------------------------------------

/// Tavily adapter (key in the JSON body).
pub struct TavilyProvider {
    transport: Arc<dyn HttpTransport>,
    api_key: String,
}

impl TavilyProvider {
    pub fn new(transport: Arc<dyn HttpTransport>, api_key: impl Into<String>) -> Self {
        Self {
            transport,
            api_key: api_key.into(),
        }
    }

    /// Request body (`POST https://api.tavily.com/search`).
    pub fn build_payload(&self, query: &str) -> Value {
        json!({
            "api_key": self.api_key,
            "query": query,
            "search_depth": "basic",
            "max_results": TAVILY_MAX_RESULTS,
            "include_answer": false,
        })
    }
}

#[async_trait]
impl WebSearchProvider for TavilyProvider {
    fn id(&self) -> WebSearchProviderId {
        WebSearchProviderId::Tavily
    }

    async fn search(&self, query: &str, options: &SearchOptions) -> Result<SearchOutcome, AiError> {
        let request =
            HttpRequest::post_json("https://api.tavily.com/search", &self.build_payload(query))
                .with_header("User-Agent", SEARCH_USER_AGENT);
        let payload =
            execute_search_request(self.transport.as_ref(), request, "Tavily", options, None)
                .await?;
        let sources = normalize_search_results(&payload, TAVILY_FIELDS);
        Ok(SearchOutcome {
            text: format_results(query, &sources, None),
            sources,
            summary: None,
        })
    }
}

// ---------------------------------------------------------------------------
// Exa
// ---------------------------------------------------------------------------

/// Exa adapter (bearer auth).
pub struct ExaProvider {
    transport: Arc<dyn HttpTransport>,
    api_key: String,
}

impl ExaProvider {
    pub fn new(transport: Arc<dyn HttpTransport>, api_key: impl Into<String>) -> Self {
        Self {
            transport,
            api_key: api_key.into(),
        }
    }

    /// Request body (`POST https://api.exa.ai/search`).
    pub fn build_payload(&self, query: &str) -> Value {
        json!({
            "query": query,
            "type": "lite",
            "numResults": EXA_NUM_RESULTS,
            "contents": { "text": { "maxCharacters": 1_200 } },
        })
    }
}

#[async_trait]
impl WebSearchProvider for ExaProvider {
    fn id(&self) -> WebSearchProviderId {
        WebSearchProviderId::Exa
    }

    async fn search(&self, query: &str, options: &SearchOptions) -> Result<SearchOutcome, AiError> {
        let request =
            HttpRequest::post_json("https://api.exa.ai/search", &self.build_payload(query))
                .with_header("User-Agent", SEARCH_USER_AGENT)
                .with_header("Authorization", format!("Bearer {}", self.api_key));
        let payload =
            execute_search_request(self.transport.as_ref(), request, "Exa", options, None).await?;
        let sources = normalize_search_results(&payload, EXA_FIELDS);
        Ok(SearchOutcome {
            text: format_results(query, &sources, None),
            sources,
            summary: None,
        })
    }
}

// ---------------------------------------------------------------------------
// OpenAI web_search tool
// ---------------------------------------------------------------------------

/// OpenAI adapter: one `web_search`-tool Responses call, summary + sources.
pub struct OpenAiSearchProvider {
    transport: Arc<dyn HttpTransport>,
    api_key: String,
    base_url: String,
}

impl OpenAiSearchProvider {
    pub fn new(transport: Arc<dyn HttpTransport>, api_key: impl Into<String>) -> Self {
        Self {
            transport,
            api_key: api_key.into(),
            base_url: crate::openai::OPENAI_API_BASE.to_string(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Responses payload (`max_output_tokens: 300`, `reasoning.effort: low`).
    pub fn build_payload(&self, query: &str) -> Value {
        json!({
            "model": SEARCH_MODEL,
            "tools": [{ "type": "web_search" }],
            "max_output_tokens": SEARCH_MAX_OUTPUT_TOKENS,
            "reasoning": { "effort": "low" },
            "input": [{
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": format!(
                        "Search the web for: {query}\n\nReturn a concise, factual summary of the most relevant results. Include source links. Do not answer from memory."
                    )
                }]
            }]
        })
    }
}

#[async_trait]
impl WebSearchProvider for OpenAiSearchProvider {
    fn id(&self) -> WebSearchProviderId {
        WebSearchProviderId::Openai
    }

    async fn search(&self, query: &str, options: &SearchOptions) -> Result<SearchOutcome, AiError> {
        let url = format!(
            "{}{}",
            self.base_url.trim_end_matches('/'),
            crate::openai::RESPONSES_PATH
        );
        let request = HttpRequest::post_json(url, &self.build_payload(query))
            .with_header("User-Agent", SEARCH_USER_AGENT)
            .with_header("Authorization", format!("Bearer {}", self.api_key));

        // The OpenAI search call requires at least 3 s even if the rest of the
        // search budget is smaller.
        let timeout_ms = options_timeout_ms(options).max(MIN_OPENAI_SEARCH_TIMEOUT_MS);
        let mut search_options = options.clone();
        search_options.timeout_ms = Some(timeout_ms);

        let payload = execute_search_request(
            self.transport.as_ref(),
            request,
            "OpenAI",
            &search_options,
            None,
        )
        .await?;

        let summary = payload
            .get("output_text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("No web search summary returned.")
            .to_string();
        let sources = extract_openai_sources(&payload);
        Ok(SearchOutcome {
            text: format_results(query, &sources, Some(&summary)),
            sources,
            summary: Some(summary),
        })
    }
}

/// Sources from `output[].action.sources` / `output[].action.results[].results`.
pub fn extract_openai_sources(payload: &Value) -> Vec<SearchResult> {
    let Some(output) = payload.get("output").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut raw: Vec<&Map<String, Value>> = Vec::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("web_search_call") {
            continue;
        }
        let Some(action) = item.get("action") else {
            continue;
        };
        if let Some(sources) = action.get("sources").and_then(Value::as_array) {
            raw.extend(sources.iter().filter_map(Value::as_object));
        }
        if let Some(results) = action.get("results").and_then(Value::as_array) {
            for entry in results {
                if let Some(nested) = entry.get("results").and_then(Value::as_array) {
                    raw.extend(nested.iter().filter_map(Value::as_object));
                }
            }
        }
    }

    let mut seen: Vec<String> = Vec::new();
    let mut sources = Vec::new();
    for entry in raw {
        let url = read_string(entry, &["url", "link", "href"]);
        if url.is_empty() || seen.contains(&url) {
            continue;
        }
        let title = read_string(entry, &["title", "name"]);
        let snippet = read_string(entry, &["snippet", "description"]);
        seen.push(url.clone());
        sources.push(SearchResult {
            title: if title.is_empty() { url.clone() } else { title },
            url,
            snippet,
            published_at: None,
        });
    }
    sources
}

// ---------------------------------------------------------------------------
// Native
// ---------------------------------------------------------------------------

/// Provider-side search: only reachable inside a chat request, never as a
/// standalone adapter.
pub struct NativeSearchProvider;

#[async_trait]
impl WebSearchProvider for NativeSearchProvider {
    fn id(&self) -> WebSearchProviderId {
        WebSearchProviderId::Native
    }

    async fn search(
        &self,
        _query: &str,
        _options: &SearchOptions,
    ) -> Result<SearchOutcome, AiError> {
        Err(AiError::Provider(
            "Native web search is only available with an OpenCode model that supports it. Choose SearXNG, Tavily, Exa, or OpenAI for this model."
                .to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------

/// Resolves, executes and falls back between search providers.
pub struct WebSearchService {
    transport: Arc<dyn HttpTransport>,
    secrets: SearchSecrets,
    openai_api_key: Option<String>,
}

impl WebSearchService {
    pub fn new(
        transport: Arc<dyn HttpTransport>,
        secrets: SearchSecrets,
        openai_api_key: Option<String>,
    ) -> Self {
        Self {
            transport,
            secrets,
            openai_api_key,
        }
    }

    /// Provider `auto` resolves to (never `Auto`).
    pub fn resolve(
        &self,
        config: &AppConfig,
        model_option: Option<&AiModelOption>,
    ) -> WebSearchProviderId {
        let has_key = !self.openai_key(config).is_empty();
        resolve_provider(config, model_option, has_key)
    }

    fn openai_key(&self, config: &AppConfig) -> String {
        match self.openai_api_key.as_deref() {
            Some(key) => key.trim().to_string(),
            None => get_openai_key(config),
        }
    }

    /// Builds the adapter for one resolved provider.
    pub fn provider(
        &self,
        provider: WebSearchProviderId,
        config: &AppConfig,
    ) -> Result<Arc<dyn WebSearchProvider>, AiError> {
        match provider {
            WebSearchProviderId::Searxng => Ok(Arc::new(SearxngProvider::from_config(
                config,
                self.secrets.searxng.as_deref(),
                self.transport.clone(),
            )?)),
            WebSearchProviderId::Tavily => {
                let key = self
                    .secrets
                    .tavily
                    .as_deref()
                    .map(str::trim)
                    .filter(|key| !key.is_empty())
                    .ok_or_else(|| {
                        AiError::InvalidRequest(
                            "Tavily API key is missing. Add it in Settings > AI > Web Search."
                                .to_string(),
                        )
                    })?;
                Ok(Arc::new(TavilyProvider::new(self.transport.clone(), key)))
            }
            WebSearchProviderId::Exa => {
                let key = self
                    .secrets
                    .exa
                    .as_deref()
                    .map(str::trim)
                    .filter(|key| !key.is_empty())
                    .ok_or_else(|| {
                        AiError::InvalidRequest(
                            "Exa API key is missing. Add it in Settings > AI > Web Search."
                                .to_string(),
                        )
                    })?;
                Ok(Arc::new(ExaProvider::new(self.transport.clone(), key)))
            }
            WebSearchProviderId::Openai => {
                let key = self.openai_key(config);
                if key.is_empty() {
                    return Err(AiError::Provider(
                        "OpenAI API key is missing. Add it in Settings > AI > Providers & Keys to use OpenAI web search."
                            .to_string(),
                    ));
                }
                Ok(Arc::new(OpenAiSearchProvider::new(
                    self.transport.clone(),
                    key,
                )))
            }
            WebSearchProviderId::Native => Ok(Arc::new(NativeSearchProvider)),
            WebSearchProviderId::Auto => {
                let resolved = self.resolve(config, None);
                self.provider(resolved, config)
            }
        }
    }

    /// Runs the resolved provider, then one configured fallback, and finally
    /// rethrows the original error.
    pub async fn search(
        &self,
        query: &str,
        config: &AppConfig,
        model_option: Option<&AiModelOption>,
        options: &SearchOptions,
    ) -> Result<SearchOutcome, AiError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(AiError::InvalidRequest(
                "A search query is required.".to_string(),
            ));
        }

        let resolved = self.resolve(config, model_option);
        let mut search_options = options.clone();
        search_options.timeout_ms = Some(resolve_timeout_ms(config, options));

        let primary = self.provider(resolved, config)?;
        let error = match primary.search(query, &search_options).await {
            Ok(outcome) => return Ok(outcome),
            Err(error) => error,
        };
        tracing::warn!(
            provider = provider_label(resolved),
            error = %error,
            "web search failed"
        );

        if let Some(fallback) = config
            .web_search_fallback()
            .filter(|fallback| *fallback != WebSearchProviderId::Auto && *fallback != resolved)
        {
            match self.provider(fallback, config) {
                Ok(provider) => match provider.search(query, &search_options).await {
                    Ok(outcome) => return Ok(outcome),
                    Err(fallback_error) => tracing::warn!(
                        provider = provider_label(fallback),
                        error = %fallback_error,
                        "web search fallback failed"
                    ),
                },
                Err(fallback_error) => tracing::warn!(
                    provider = provider_label(fallback),
                    error = %fallback_error,
                    "web search fallback unavailable"
                ),
            }
        }

        Err(error)
    }
}

/// `shouldUseNativeWebSearch`: resolved native + model native.
pub fn should_use_native_web_search(
    model_option: &AiModelOption,
    resolved: WebSearchProviderId,
) -> bool {
    resolved == WebSearchProviderId::Native && model_option.web_search == WebSearchSupport::Native
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{MockResponse, MockTransport};

    fn base_config() -> AppConfig {
        AppConfig::default()
    }

    fn transport() -> Arc<MockTransport> {
        Arc::new(MockTransport::new())
    }

    fn searxng_config() -> AppConfig {
        let mut config = base_config();
        config.web_search_searxng_url = Some(" http://localhost:8080/ ".to_string());
        config
    }

    #[test]
    fn auto_prefers_searxng_then_native_then_openai() {
        let config = base_config();
        assert_eq!(
            resolve_provider(&config, None, true),
            WebSearchProviderId::Openai
        );
        assert_eq!(
            resolve_provider(&config, None, false),
            WebSearchProviderId::Openai,
            "auto lands on OpenAI even without a key"
        );

        let config = searxng_config();
        assert_eq!(
            resolve_provider(&config, None, true),
            WebSearchProviderId::Searxng
        );

        let mut config = base_config();
        config.web_search_searxng_url = Some("   ".to_string());
        config.chat_provider = ChatProviderId::Opencode;
        let model = covenant_core::models::get_chat_model(ChatProviderId::Opencode, "gpt-6-luna");
        assert_eq!(
            resolve_provider(&config, model.as_ref(), false),
            WebSearchProviderId::Native
        );

        let tool_model = covenant_core::models::get_chat_model(ChatProviderId::Opencode, "glm-5.3");
        assert_eq!(
            resolve_provider(&config, tool_model.as_ref(), false),
            WebSearchProviderId::Openai
        );

        // OpenAI chat models never resolve to native search.
        let mut config = base_config();
        config.chat_provider = ChatProviderId::Openai;
        let openai_model =
            covenant_core::models::get_chat_model(ChatProviderId::Openai, "gpt-6-luna");
        assert_eq!(
            resolve_provider(&config, openai_model.as_ref(), false),
            WebSearchProviderId::Openai
        );
    }

    #[test]
    fn explicit_providers_win() {
        let mut config = searxng_config();
        config.web_search_provider = WebSearchProviderId::Tavily;
        assert_eq!(
            resolve_provider(&config, None, true),
            WebSearchProviderId::Tavily
        );
        config.web_search_provider = WebSearchProviderId::Native;
        assert_eq!(
            resolve_provider(&config, None, true),
            WebSearchProviderId::Native
        );
    }

    #[test]
    fn labels_match_the_settings_picker() {
        assert_eq!(provider_label(WebSearchProviderId::Auto), "Auto");
        assert_eq!(provider_label(WebSearchProviderId::Searxng), "SearXNG");
        assert_eq!(provider_label(WebSearchProviderId::Openai), "OpenAI");
        assert_eq!(provider_label(WebSearchProviderId::Tavily), "Tavily");
        assert_eq!(provider_label(WebSearchProviderId::Exa), "Exa");
        assert_eq!(
            provider_label(WebSearchProviderId::Native),
            "OpenCode native"
        );
    }

    #[test]
    fn timeouts_are_clamped_to_the_audit_budget() {
        let mut config = base_config();
        config.web_search_timeout_ms = 45_000;
        assert_eq!(resolve_timeout_ms(&config, &SearchOptions::new()), 45_000);
        assert_eq!(
            resolve_timeout_ms(&config, &SearchOptions::new().with_timeout_ms(100)),
            3_000
        );
        assert_eq!(
            resolve_timeout_ms(&config, &SearchOptions::new().with_timeout_ms(999_999)),
            120_000
        );
        config.web_search_timeout_ms = 0;
        assert_eq!(
            resolve_timeout_ms(&config, &SearchOptions::new()),
            DEFAULT_WEB_SEARCH_TIMEOUT_MS
        );
        assert_eq!(
            options_timeout_ms(&SearchOptions::new()),
            SEARCH_TIMEOUT_FALLBACK_MS.clamp(MIN_WEB_SEARCH_TIMEOUT_MS, MAX_WEB_SEARCH_TIMEOUT_MS)
        );
    }

    #[test]
    fn results_are_normalized_and_capped() {
        let mut items = Vec::new();
        for index in 0..12 {
            items.push(json!({
                "title": format!(" Title {index} "),
                "url": format!(" https://example.com/{index} "),
                "content": "  a   snippet  ",
            }));
        }
        items.push(json!({ "title": "no url", "content": "x" }));
        let payload = json!({ "results": items });

        let results = normalize_search_results(&payload, SEARXNG_FIELDS);
        assert_eq!(results.len(), MAX_SEARCH_RESULTS);
        assert_eq!(results[0].title, "Title 0");
        assert_eq!(results[0].url, "https://example.com/0");
        assert_eq!(results[0].snippet, "a   snippet");
        assert_eq!(results[0].published_at, None);
    }

    #[test]
    fn results_fall_back_to_the_url_as_title() {
        let payload =
            json!({ "results": [{ "url": "https://x.test", "published_date": " 2026-01-01 " }] });
        let results = normalize_search_results(&payload, TAVILY_FIELDS);
        assert_eq!(results[0].title, "https://x.test");
        assert_eq!(results[0].published_at.as_deref(), Some("2026-01-01"));
        assert!(normalize_search_results(&json!({}), EXA_FIELDS).is_empty());
    }

    #[test]
    fn results_are_formatted_like_the_tool_output() {
        let results = vec![SearchResult {
            title: "Rust".into(),
            url: "https://rust-lang.org".into(),
            snippet: "A   language\nfor  reliable software".into(),
            published_at: None,
        }];
        assert_eq!(
            format_results("rust", &results, None),
            "Web search results for \"rust\":\n1. Rust\n   https://rust-lang.org\n   A language for reliable software"
        );
        assert_eq!(
            format_results("rust", &results, Some("Summary.")),
            "Web search results for \"rust\":\n\nSummary.\n\n1. Rust\n   https://rust-lang.org\n   A language for reliable software"
        );
        assert_eq!(
            format_results("nothing", &[], None),
            "Web search results for \"nothing\":\nNo results found."
        );
        assert_eq!(
            format_results("nothing", &[], Some("Summary.")),
            "Web search results for \"nothing\":\n\nSummary.\n\nNo results found."
        );
    }

    #[test]
    fn snippets_are_capped_at_500_characters() {
        let results = vec![SearchResult {
            title: "T".into(),
            url: "https://a.test".into(),
            snippet: "x".repeat(600),
            published_at: None,
        }];
        let text = format_results("q", &results, None);
        assert_eq!(text.chars().filter(|ch| *ch == 'x').count(), 500);
    }

    #[test]
    fn searxng_requires_a_valid_http_endpoint() {
        let transport: Arc<dyn HttpTransport> = transport();
        let mut config = base_config();
        assert!(matches!(
            SearxngProvider::from_config(&config, None, transport.clone()),
            Err(AiError::InvalidRequest(_))
        ));

        config.web_search_searxng_url = Some("not a url".to_string());
        assert!(matches!(
            SearxngProvider::from_config(&config, None, transport.clone()),
            Err(AiError::InvalidRequest(message)) if message.contains("not a valid URL")
        ));

        config.web_search_searxng_url = Some("ftp://example.com".to_string());
        assert!(matches!(
            SearxngProvider::from_config(&config, None, transport.clone()),
            Err(AiError::InvalidRequest(message)) if message.contains("http or https")
        ));

        config.web_search_searxng_url = Some("http://localhost:8080/".to_string());
        let provider = SearxngProvider::from_config(&config, None, transport).expect("provider");
        assert_eq!(
            provider.search_url("rust language").expect("url"),
            "http://localhost:8080/search?q=rust+language&format=json&categories=general&safesearch=0"
        );
    }

    #[test]
    fn searxng_auth_headers() {
        assert_eq!(SearxngAuth::None.header_value(), None);
        assert_eq!(
            SearxngAuth::Bearer {
                token: " token ".into()
            }
            .header_value()
            .as_deref(),
            Some("Bearer token")
        );
        assert_eq!(
            SearxngAuth::Basic {
                username: "user".into(),
                password: "pass".into()
            }
            .header_value()
            .as_deref(),
            Some("Basic dXNlcjpwYXNz")
        );
        assert_eq!(
            SearxngAuth::Basic {
                username: String::new(),
                password: String::new()
            }
            .header_value(),
            None
        );
    }

    #[tokio::test]
    async fn searxng_search_sends_the_expected_request() {
        let transport = transport();
        transport.enqueue_json(&json!({
            "results": [{ "title": "Rust", "url": "https://rust-lang.org", "content": "fast" }]
        }));
        let mut config = searxng_config();
        config.web_search_searxng_auth_type = SearxngAuthType::Bearer;
        let provider =
            SearxngProvider::from_config(&config, Some("secret"), transport.clone()).expect("p");

        let outcome = provider
            .search("rust", &SearchOptions::new())
            .await
            .expect("search");
        assert_eq!(outcome.sources.len(), 1);
        assert!(outcome.text.starts_with("Web search results for \"rust\":"));

        let request = transport.last_request().expect("request");
        assert_eq!(request.header("authorization"), Some("Bearer secret"));
        assert_eq!(request.header("user-agent"), Some(SEARCH_USER_AGENT));
        assert!(request.url.contains("q=rust"));
    }

    #[tokio::test]
    async fn tavily_and_exa_build_the_audit_payloads() {
        let transport = transport();
        transport.enqueue_json(&json!({ "results": [{ "url": "https://a", "title": "A" }] }));
        let tavily = TavilyProvider::new(transport.clone(), "tvly-key");
        tavily
            .search("rust", &SearchOptions::new())
            .await
            .expect("tavily");
        let request = transport.last_request().expect("request");
        assert_eq!(
            request.json_body(),
            Some(json!({
                "api_key": "tvly-key",
                "query": "rust",
                "search_depth": "basic",
                "max_results": 6,
                "include_answer": false,
            }))
        );

        transport.enqueue_json(&json!({ "results": [] }));
        let exa = ExaProvider::new(transport.clone(), "exa-key");
        exa.search("rust", &SearchOptions::new())
            .await
            .expect("exa");
        let request = transport.last_request().expect("request");
        assert_eq!(request.header("authorization"), Some("Bearer exa-key"));
        assert_eq!(
            request.json_body(),
            Some(json!({
                "query": "rust",
                "type": "lite",
                "numResults": 6,
                "contents": { "text": { "maxCharacters": 1200 } },
            }))
        );
    }

    #[tokio::test]
    async fn openai_search_parses_the_summary_and_deduplicates_sources() {
        let transport = transport();
        transport.enqueue_json(&json!({
            "output_text": " A summary. ",
            "output": [
                { "type": "web_search_call", "action": { "sources": [
                    { "title": "Rust", "url": "https://rust-lang.org" },
                    { "title": "Rust again", "url": "https://rust-lang.org" }
                ] } },
                { "type": "web_search_call", "action": { "results": [
                    { "results": [{ "name": "Docs", "link": "https://doc.rust-lang.org", "description": "docs" }] }
                ] } }
            ]
        }));
        let provider = OpenAiSearchProvider::new(transport.clone(), "sk-test");
        let outcome = provider
            .search("rust", &SearchOptions::new())
            .await
            .expect("search");

        assert_eq!(outcome.sources.len(), 2);
        assert_eq!(outcome.summary.as_deref(), Some("A summary."));
        assert!(outcome
            .text
            .starts_with("Web search results for \"rust\":\n\nA summary.\n\n"));

        let request = transport.last_request().expect("request");
        assert_eq!(request.header("authorization"), Some("Bearer sk-test"));
        assert!(request.url.ends_with("/responses"));
        assert_eq!(request.timeout_ms, Some(15_000));
        let body = request.json_body().expect("json");
        assert_eq!(body["tools"], json!([{ "type": "web_search" }]));
        assert_eq!(body["max_output_tokens"], json!(300));
        assert_eq!(body["reasoning"], json!({ "effort": "low" }));
    }

    #[tokio::test]
    async fn search_service_runs_the_configured_fallback() {
        let transport = transport();
        transport.enqueue(MockResponse::new(500, b"down".to_vec()));
        transport.enqueue_json(&json!({ "results": [{ "url": "https://x", "title": "X" }] }));

        let mut config = base_config();
        config.web_search_provider = WebSearchProviderId::Openai;
        config.web_search_fallback_provider =
            covenant_core::models::WebSearchFallbackProvider::Tavily;
        let service = WebSearchService::new(
            transport,
            SearchSecrets {
                tavily: Some("tvly".to_string()),
                ..SearchSecrets::default()
            },
            Some("sk-test".to_string()),
        );

        let outcome = service
            .search("rust", &config, None, &SearchOptions::new())
            .await
            .expect("fallback");
        assert_eq!(outcome.sources.len(), 1);
    }

    #[tokio::test]
    async fn search_service_rethrows_the_original_error() {
        let transport = transport();
        transport.enqueue(MockResponse::new(500, b"down".to_vec()));
        transport.enqueue(MockResponse::new(500, b"still down".to_vec()));

        let mut config = base_config();
        config.web_search_provider = WebSearchProviderId::Openai;
        config.web_search_fallback_provider =
            covenant_core::models::WebSearchFallbackProvider::Tavily;
        let service = WebSearchService::new(
            transport,
            SearchSecrets {
                tavily: Some("tvly".to_string()),
                ..SearchSecrets::default()
            },
            Some("sk-test".to_string()),
        );

        let error = service
            .search("rust", &config, None, &SearchOptions::new())
            .await
            .expect_err("primary error");
        assert_eq!(error, AiError::Provider("OpenAI returned 500.".to_string()));
    }

    #[tokio::test]
    async fn native_search_is_chat_only() {
        let error = NativeSearchProvider
            .search("rust", &SearchOptions::new())
            .await
            .expect_err("native");
        assert!(
            matches!(error, AiError::Provider(message) if message.contains("only available with an OpenCode model"))
        );
    }

    #[tokio::test]
    async fn service_reports_missing_keys() {
        let service =
            WebSearchService::new(transport(), SearchSecrets::default(), Some(String::new()));
        let mut config = base_config();
        config.api_key = String::new();
        config.web_search_provider = WebSearchProviderId::Openai;
        let error = service
            .search("rust", &config, None, &SearchOptions::new())
            .await
            .expect_err("missing key");
        assert!(
            matches!(error, AiError::Provider(message) if message.contains("OpenAI API key is missing"))
        );

        config.web_search_provider = WebSearchProviderId::Tavily;
        let error = service
            .search("rust", &config, None, &SearchOptions::new())
            .await
            .expect_err("missing tavily key");
        assert!(
            matches!(error, AiError::InvalidRequest(message) if message.contains("Tavily API key is missing"))
        );
    }

    #[tokio::test]
    async fn timeout_fires_and_flags_the_request() {
        let timeout = create_search_timeout(None, 5);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(timeout.is_cancelled());
        assert!(timeout.timed_out());
        assert_eq!(
            timeout_error("SearXNG", 5, timeout.timed_out()).to_string(),
            "SearXNG search timed out after 1s."
        );
    }

    #[tokio::test]
    async fn parent_cancellation_is_not_a_timeout() {
        let parent = CancellationToken::new();
        let timeout = create_search_timeout(Some(&parent), 60_000);
        parent.cancel();
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(timeout.is_cancelled());
        assert!(!timeout.timed_out());
        assert_eq!(timeout_error("Tavily", 60_000, false), AiError::Cancelled);
    }

    #[test]
    fn should_use_native_web_search_needs_both_sides() {
        let model = covenant_core::models::get_chat_model(ChatProviderId::Opencode, "gpt-6-luna")
            .expect("model");
        assert!(should_use_native_web_search(
            &model,
            WebSearchProviderId::Native
        ));
        assert!(!should_use_native_web_search(
            &model,
            WebSearchProviderId::Openai
        ));

        let tool_model = covenant_core::models::get_chat_model(ChatProviderId::Opencode, "glm-5.3")
            .expect("model");
        assert!(!should_use_native_web_search(
            &tool_model,
            WebSearchProviderId::Native
        ));
    }

    #[test]
    fn search_results_convert_to_chat_sources() {
        let result = SearchResult {
            title: "Rust".into(),
            url: "https://rust-lang.org".into(),
            snippet: String::new(),
            published_at: None,
        };
        assert_eq!(
            result.to_source(),
            covenant_core::chat::Source {
                title: "Rust".into(),
                url: "https://rust-lang.org".into()
            }
        );
    }
}
