//! SearXNG adapter: `GET <endpoint>/search?q=&format=json&categories=general&safesearch=0`.

use base64::Engine as _;
use serde_json::Value;
use url::Url;

use super::{normalize_search_results, read_string, SearchConfig, SearchError, SearchResult};
use crate::transport::HttpRequest;

pub const LABEL: &str = "SearXNG";
const ENDPOINT_MISSING: &str =
    "SearXNG endpoint is not configured. Add it in Settings > AI > Web Search.";
const ENDPOINT_INVALID: &str =
    "SearXNG endpoint is not a valid URL. Add a full http(s) URL in Settings > AI > Web Search.";
const ENDPOINT_SCHEME: &str = "SearXNG endpoint must use http or https.";

fn normalize_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

fn auth_header(config: &SearchConfig) -> Option<String> {
    match config.searxng_auth_type.trim() {
        "basic" => {
            let username = config.searxng_username.trim();
            let password = config.searxng_password.as_deref().unwrap_or_default();
            if username.is_empty() && password.is_empty() {
                return None;
            }
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
            Some(format!("Basic {encoded}"))
        }
        "bearer" => config
            .searxng_password
            .as_deref()
            .filter(|token| !token.is_empty())
            .map(|token| format!("Bearer {token}")),
        _ => None,
    }
}

/// Builds the JSON search request. TLS verification / proxy policy is the
/// transport's responsibility (`webSearchSearxngAllowInsecure` is applied when
/// the app builds its `reqwest::Client`).
pub fn build_request(config: &SearchConfig, query: &str) -> Result<HttpRequest, SearchError> {
    let base = config
        .searxng_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SearchError::new(ENDPOINT_MISSING))?;
    let normalized = normalize_base_url(base);

    let parsed = Url::parse(&normalized).map_err(|_| SearchError::new(ENDPOINT_INVALID))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(SearchError::new(ENDPOINT_SCHEME));
    }

    let mut url = Url::parse(&format!("{normalized}/search"))
        .map_err(|_| SearchError::new(ENDPOINT_INVALID))?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("format", "json")
        .append_pair("categories", "general")
        .append_pair("safesearch", "0");

    let mut request = HttpRequest::get(url.to_string())
        .with_header("Accept", "application/json")
        .with_header("User-Agent", &config.user_agent)
        .with_timeout_ms(Some(config.timeout_ms));
    if let Some(auth) = auth_header(config) {
        request = request.with_header("Authorization", auth);
    }
    Ok(request)
}

/// Parses a SearXNG payload (`results[{url,title,content|snippet,publishedDate}]`).
pub fn parse_payload(payload: &Value) -> Vec<SearchResult> {
    normalize_search_results(Some(payload), &["content", "snippet"], &["publishedDate"])
}

/// Unused re-export guard for the shared string reader (kept for parity with
/// the TypeScript adapter, which composes `readString`).
#[allow(dead_code)]
fn _read_string(value: &Value, key: &str) -> String {
    read_string(value, key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> SearchConfig {
        let mut config = SearchConfig::default();
        config.searxng_url = Some(" https://searx.test/ ".into());
        config
    }

    #[test]
    fn builds_a_json_search_url_with_the_expected_parameters() {
        let request = build_request(&config(), "rust streams").expect("request");
        assert_eq!(request.method, crate::transport::HttpMethod::Get);
        assert!(request.url.starts_with(
            "https://searx.test/search?q=rust+streams&format=json&categories=general&safesearch=0"
        ));
        assert_eq!(request.header("Accept"), Some("application/json"));
        assert_eq!(request.header("User-Agent"), Some("Covenant/1.0"));
        assert_eq!(request.header("Authorization"), None);
    }

    #[test]
    fn basic_auth_encodes_username_and_password() {
        let mut config = config();
        config.searxng_auth_type = "basic".into();
        config.searxng_username = " user ".into();
        config.searxng_password = Some("pass".into());
        let request = build_request(&config, "q").expect("request");
        assert_eq!(request.header("Authorization"), Some("Basic dXNlcjpwYXNz"));
    }

    #[test]
    fn bearer_auth_uses_the_secret_token() {
        let mut config = config();
        config.searxng_auth_type = "bearer".into();
        config.searxng_password = Some("token".into());
        let request = build_request(&config, "q").expect("request");
        assert_eq!(request.header("Authorization"), Some("Bearer token"));
    }

    #[test]
    fn missing_endpoint_and_bad_scheme_are_rejected() {
        let mut config = SearchConfig::default();
        assert_eq!(
            build_request(&config, "q").expect_err("missing").message(),
            ENDPOINT_MISSING
        );
        config.searxng_url = Some("not a url".into());
        assert_eq!(
            build_request(&config, "q").expect_err("invalid").message(),
            ENDPOINT_INVALID
        );
        config.searxng_url = Some("ftp://searx.test".into());
        assert_eq!(
            build_request(&config, "q").expect_err("scheme").message(),
            ENDPOINT_SCHEME
        );
    }

    #[test]
    fn parses_results_with_content_or_snippet() {
        let payload = json!({
            "results": [
                { "url": "https://a.test", "title": "A", "content": "content", "publishedDate": "2026-01-01" },
                { "url": "https://b.test", "title": "B", "snippet": "snippet" }
            ]
        });
        let results = parse_payload(&payload);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].snippet, "content");
        assert_eq!(results[0].published_at.as_deref(), Some("2026-01-01"));
        assert_eq!(results[1].snippet, "snippet");
    }
}
