//! Tavily adapter: `POST https://api.tavily.com/search` with the key in the body.

use serde_json::{json, Value};

use super::{normalize_search_results, SearchConfig, SearchError, SearchResult};
use crate::transport::HttpRequest;

pub const LABEL: &str = "Tavily";
const ENDPOINT: &str = "https://api.tavily.com/search";

fn api_key(config: &SearchConfig) -> Result<&str, SearchError> {
    config
        .tavily_api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            SearchError::new("Tavily API key is missing. Add it in Settings > AI > Web Search.")
        })
}

pub fn build_request(config: &SearchConfig, query: &str) -> Result<HttpRequest, SearchError> {
    let api_key = api_key(config)?;
    let body = json!({
        "api_key": api_key,
        "query": query,
        "search_depth": "basic",
        "max_results": 6,
        "include_answer": false
    });
    Ok(HttpRequest::post_json(ENDPOINT, &body)
        .with_header("Accept", "application/json")
        .with_header("User-Agent", &config.user_agent)
        .with_timeout_ms(Some(config.timeout_ms)))
}

pub fn parse_payload(payload: &Value) -> Vec<SearchResult> {
    normalize_search_results(Some(payload), &["content"], &["published_date"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> SearchConfig {
        let mut config = SearchConfig::default();
        config.tavily_api_key = Some("tvly-key".into());
        config
    }

    #[test]
    fn builds_the_documented_body() {
        let request = build_request(&config(), "rust").expect("request");
        assert_eq!(request.url, ENDPOINT);
        assert_eq!(request.method, crate::transport::HttpMethod::Post);
        let body = request.json_body().expect("body");
        assert_eq!(body["api_key"], "tvly-key");
        assert_eq!(body["query"], "rust");
        assert_eq!(body["search_depth"], "basic");
        assert_eq!(body["max_results"], 6);
        assert_eq!(body["include_answer"], false);
        assert_eq!(request.header("Content-Type"), Some("application/json"));
    }

    #[test]
    fn missing_key_is_actionable() {
        let error = build_request(&SearchConfig::default(), "q").expect_err("missing key");
        assert_eq!(
            error.message(),
            "Tavily API key is missing. Add it in Settings > AI > Web Search."
        );
    }

    #[test]
    fn parses_content_and_published_date() {
        let payload = json!({
            "results": [
                { "url": "https://a.test", "title": " A ", "content": " text ", "published_date": "2026-02-02" }
            ]
        });
        let results = parse_payload(&payload);
        assert_eq!(results[0].title, "A");
        assert_eq!(results[0].snippet, "text");
        assert_eq!(results[0].published_at.as_deref(), Some("2026-02-02"));
    }
}
